// Package agentworker runs the ADK orchestration loop in a disposable process.
// Credentials, durable sessions and device authority remain in the supervisor.
// The private stdio protocol exposes only the tools registered for this run.
package agentworker

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"iter"
	"os"
	"os/exec"
	"strings"
	"sync"
	"time"

	"github.com/arloor/tuka/daemon/internal/contracts"
	"github.com/google/uuid"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/agent/llmagent"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/runner"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/session/compaction"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tool/toolconfirmation"
	"google.golang.org/adk/v2/tool/toolutils"
	"google.golang.org/adk/v2/tuka/compactionbridge"
	"google.golang.org/genai"
)

const Argument = "--automation-worker"

type CompactionEvent struct {
	AttemptID    string
	Status       string
	EventID      string
	SummaryText  string
	BudgetBefore int
	BudgetAfter  int
	Threshold    int
	EventCount   int
	Err          string
}

type CompactionOptions struct {
	Config   *compaction.Config
	Estimate func(context.Context, *model.LLMRequest) (int, error)
	OnEvent  func(CompactionEvent)
	OnUsage  func(*genai.GenerateContentResponseUsageMetadata)
}

type start struct {
	Name, Description, Instruction, Model, UserID, SessionID string
	Config                                                   *genai.GenerateContentConfig
	Tools                                                    []*genai.FunctionDeclaration
	Content                                                  *genai.Content
	MaxLLMCalls                                              int
	CompactionThreshold, CompactionRetention                 int
}

type message struct {
	Kind                              string
	InvocationID, CallID, Tool, Error string
	Request                           *model.LLMRequest
	Responses                         []*model.LLMResponse
	Args, Result                      map[string]any
	Event                             *session.Event
	Budget                            int
	Events                            []*session.Event
	Summary                           *compaction.SummarizeResult
	Compaction                        *CompactionEvent
}

type runnable interface {
	tool.Tool
	Declaration() *genai.FunctionDeclaration
	Run(agent.Context, any) (map[string]any, error)
}

// Runner uses the in-process runner only for explicit embedders without a
// worker executable. Production supplies the signed tukad executable itself.
type Runner struct {
	cfg        llmagent.Config
	executable string
	parent     agent.Context
	sessions   session.Service
	onPID      func(int)
	local      *runner.Runner
	compaction *CompactionOptions
}

func New(cfg llmagent.Config, executable string, parent agent.Context, sessions session.Service, onPID func(int)) (*Runner, error) {
	return NewWithOptions(cfg, executable, parent, sessions, onPID, nil)
}

// BindWorker runs before constructing either a local runner or a child process.
func (o *CompactionOptions) BindWorker(ctx context.Context, cfg llmagent.Config) context.Context {
	if o == nil || o.Config == nil || cfg.GenerateContentConfig == nil {
		return ctx
	}
	if b, ok := cfg.Model.(interface {
		BindWorker(context.Context, int32, int) (context.Context, int)
	}); ok {
		snapshot := *o.Config
		ctx, snapshot.TokenThreshold = b.BindWorker(ctx, cfg.GenerateContentConfig.MaxOutputTokens, snapshot.TokenThreshold)
		o.Config = &snapshot
	}
	return ctx
}

func NewWithOptions(cfg llmagent.Config, executable string, parent agent.Context, sessions session.Service, onPID func(int), opts *CompactionOptions) (*Runner, error) {
	if opts != nil && (opts.Config == nil || opts.Config.Summarizer == nil || opts.Estimate == nil ||
		opts.Config.TokenThreshold <= 0 || opts.Config.EventRetentionSize <= 0) {
		opts = nil
	}
	r := &Runner{cfg: cfg, executable: executable, parent: parent, sessions: sessions, onPID: onPID, compaction: opts}
	if executable == "" {
		var compactionCfg *compaction.Config
		if opts != nil {
			compactionCfg = compactionbridge.RunnerConfig(opts.Config)
			compactionCfg.Summarizer = usageSummarizer{Summarizer: compactionCfg.Summarizer, onUsage: opts.OnUsage}
			cfg.Model = &compactingModel{LLM: cfg.Model, options: opts, beforeModel: cfg.BeforeModelCallbacks}
			cfg.BeforeModelCallbacks = nil
		}
		a, err := llmagent.New(cfg)
		if err != nil {
			return nil, err
		}
		r.local, err = runner.New(runner.Config{AppName: cfg.Name, Agent: a, SessionService: sessions, Compaction: compactionCfg})
		return r, err
	}
	for _, t := range cfg.Tools {
		if _, ok := t.(runnable); !ok {
			return nil, fmt.Errorf("worker tool %s is not callable", t.Name())
		}
	}
	return r, nil
}

func (r *Runner) Run(ctx context.Context, userID, sessionID string, content *genai.Content, rc agent.RunConfig) iter.Seq2[*session.Event, error] {
	if r.local != nil {
		return r.local.Run(ctx, userID, sessionID, content, rc)
	}
	return func(yield func(*session.Event, error) bool) {
		childCtx, cancel := context.WithCancel(ctx)
		defer cancel()
		cmd := exec.CommandContext(childCtx, r.executable, Argument)
		configureCommand(cmd)
		// No provider credentials or daemon bearer token enter the worker environment.
		cmd.Env = []string{}
		for _, entry := range os.Environ() {
			key, _, _ := strings.Cut(entry, "=")
			switch strings.ToUpper(key) {
			case "PATH", "HOME", "USERPROFILE", "SYSTEMROOT", "WINDIR", "TMPDIR", "TMP", "TEMP", "LANG", "LC_ALL":
				cmd.Env = append(cmd.Env, entry)
			}
		}
		cmd.WaitDelay = 2 * time.Second
		stdin, err := cmd.StdinPipe()
		if err != nil {
			yield(nil, err)
			return
		}
		stdout, err := cmd.StdoutPipe()
		if err != nil {
			stdin.Close()
			yield(nil, err)
			return
		}
		cmd.Stderr = os.Stderr
		if err = cmd.Start(); err != nil {
			stdin.Close()
			yield(nil, err)
			return
		}
		defer func() { cancel(); stdin.Close(); _ = cmd.Wait() }()
		if r.onPID != nil {
			r.onPID(cmd.Process.Pid)
		}
		enc, dec := json.NewEncoder(stdin), json.NewDecoder(stdout)
		init := start{Name: r.cfg.Name, Description: r.cfg.Description, Instruction: r.cfg.Instruction, Model: r.cfg.Model.Name(), Config: r.cfg.GenerateContentConfig, UserID: userID, SessionID: sessionID, Content: content, MaxLLMCalls: rc.MaxLLMCalls}
		if r.compaction != nil {
			init.CompactionThreshold = r.compaction.Config.TokenThreshold
			init.CompactionRetention = r.compaction.Config.EventRetentionSize
		}
		registered := map[string]runnable{}
		for _, t := range r.cfg.Tools {
			rt := t.(runnable)
			init.Tools = append(init.Tools, rt.Declaration())
			registered[t.Name()] = rt
		}
		if err = enc.Encode(init); err != nil {
			yield(nil, err)
			return
		}
		for {
			var req message
			if err = dec.Decode(&req); err != nil {
				if ctx.Err() != nil {
					err = ctx.Err()
				}
				yield(nil, fmt.Errorf("automation worker disconnected: %w", err))
				return
			}
			if ctx.Err() != nil {
				yield(nil, ctx.Err())
				return
			}
			if req.Kind == "done" {
				if req.Error != "" {
					yield(nil, errors.New(req.Error))
				}
				return
			}
			if req.Kind == "yield" {
				if !yield(req.Event, nil) {
					return
				}
				continue
			}
			reply := message{}
			switch req.Kind {
			case "estimate", "summarize", "compaction_event":
				reply = r.handleCompactionRPC(ctx, req)
				if err = enc.Encode(reply); err != nil {
					yield(nil, err)
					return
				}
				continue
			}
			stored, getErr := r.sessions.Get(ctx, &session.GetRequest{AppName: r.cfg.Name, UserID: userID, SessionID: sessionID})
			if getErr != nil {
				yield(nil, getErr)
				return
			}
			ac := &callContext{Context: r.parent, base: ctx, current: stored.Session, invocationID: req.InvocationID, callID: req.CallID, actions: &session.EventActions{}}
			switch req.Kind {
			case "append":
				err = r.sessions.AppendEvent(ctx, stored.Session, req.Event)
			case "model":
				var response *model.LLMResponse
				for _, cb := range r.cfg.BeforeModelCallbacks {
					response, err = cb(ac, req.Request)
					if err != nil || response != nil {
						break
					}
				}
				if err == nil && response != nil {
					reply.Responses = []*model.LLMResponse{response}
				}
				if err == nil && response == nil {
					modelCtx := workerModelContext{
						Context: ctx,
						session: stored.Session,
						agent:   workerAgentIdentity{name: r.cfg.Name},
					}
					for response, modelErr := range r.cfg.Model.GenerateContent(modelCtx, req.Request, false) {
						if modelErr != nil {
							err = modelErr
							break
						}
						reply.Responses = append(reply.Responses, response)
					}
				}
			case "tool":
				t, ok := registered[req.Tool]
				if !ok {
					err = fmt.Errorf("unregistered worker tool %q", req.Tool)
					break
				}
				for _, cb := range r.cfg.BeforeToolCallbacks {
					reply.Result, err = cb(ac, t, req.Args)
					if err != nil || reply.Result != nil {
						break
					}
				}
				if err == nil && reply.Result == nil {
					reply.Result, err = t.Run(ac, req.Args)
				}
				if err != nil {
					for _, cb := range r.cfg.OnToolErrorCallbacks {
						recovered, recoveryErr := cb(ac, t, req.Args, err)
						if recovered != nil {
							reply.Result, err = recovered, recoveryErr
							break
						}
					}
				}
				for _, cb := range r.cfg.AfterToolCallbacks {
					result, cbErr := cb(ac, t, req.Args, reply.Result, err)
					if result != nil {
						reply.Result = result
					}
					if cbErr != nil {
						err = cbErr
					}
				}
			default:
				err = fmt.Errorf("unknown worker request %q", req.Kind)
			}
			if err != nil {
				reply.Error = err.Error()
			}
			if err = enc.Encode(reply); err != nil {
				yield(nil, err)
				return
			}
		}
	}
}

func (r *Runner) handleCompactionRPC(ctx context.Context, req message) (reply message) {
	if r.compaction == nil {
		reply.Error = "worker compaction is disabled"
		return reply
	}
	var err error
	switch req.Kind {
	case "estimate":
		reply.Budget, err = r.compaction.Estimate(ctx, req.Request)
	case "summarize":
		summarizer := usageSummarizer{Summarizer: r.compaction.Config.Summarizer, onUsage: r.compaction.OnUsage}
		result, summarizeErr := summarizer.SummarizeEvents(ctx, req.Events)
		reply.Summary, err = &result, summarizeErr
	case "compaction_event":
		if r.compaction.OnEvent != nil && req.Compaction != nil {
			r.compaction.OnEvent(*req.Compaction)
		}
	}
	if err != nil {
		reply.Error = err.Error()
	}
	return reply
}

func maybeCompactBeforeModel(
	ctx context.Context, req *model.LLMRequest, threshold int,
	estimate func(context.Context, *model.LLMRequest) (int, error), notify func(CompactionEvent),
) {
	budget, err := estimate(ctx, req)
	if err != nil {
		return
	}
	if budget < threshold {
		compactionbridge.Compact(ctx, req, budget, threshold)
		return
	}
	event := CompactionEvent{BudgetBefore: budget, Threshold: threshold}
	result := compactionbridge.CompactWithHooks(ctx, req, budget, threshold, compactionbridge.Hooks{
		OnStart: func(eventCount int) {
			event.AttemptID = uuid.NewString()
			event.Status = contracts.CompactionStatusCompacting
			event.EventCount = eventCount
			if notify != nil {
				notify(event)
			}
		},
	})
	recovered := false
	if result.Compacted {
		event.Status = contracts.CompactionStatusCompleted
		event.EventID, event.SummaryText = result.EventID, result.SummaryText
		if budgetAfter, err := estimate(ctx, req); err == nil {
			event.BudgetAfter = budgetAfter
			recovered = budgetAfter < threshold
		}
	} else if result.Started {
		event.Status = contracts.CompactionStatusFailed
		event.Err = "no compaction summary was persisted"
		if result.Err != nil {
			event.Err = result.Err.Error()
		}
	} else {
		return
	}
	if notify != nil {
		notify(event)
	}
	if recovered {
		compactionbridge.Compact(ctx, req, event.BudgetAfter, threshold)
	}
}

type usageSummarizer struct {
	compaction.Summarizer
	onUsage func(*genai.GenerateContentResponseUsageMetadata)
}

func (s usageSummarizer) SummarizeEvents(ctx context.Context, events []*session.Event) (compaction.SummarizeResult, error) {
	result, err := s.Summarizer.SummarizeEvents(ctx, events)
	if result.Usage != nil && s.onUsage != nil {
		s.onUsage(result.Usage)
	}
	return result, err
}

type compactingModel struct {
	model.LLM
	options     *CompactionOptions
	beforeModel []llmagent.BeforeModelCallback
}

type modelSessionKey struct{}

// ModelSession returns the live local ADK session for model callback bookkeeping.
func ModelSession(ctx context.Context) session.Session {
	sess, _ := ctx.Value(modelSessionKey{}).(session.Session)
	return sess
}

func (m *compactingModel) GenerateContent(ctx context.Context, req *model.LLMRequest, stream bool) iter.Seq2[*model.LLMResponse, error] {
	return func(yield func(*model.LLMResponse, error) bool) {
		maybeCompactBeforeModel(ctx, req, m.options.Config.TokenThreshold, m.options.Estimate, m.options.OnEvent)
		if err := ctx.Err(); err != nil {
			yield(nil, err)
			return
		}
		if len(m.beforeModel) != 0 {
			// The subagent callbacks inject run-local steering and images.
			// Run them after compaction, as the subprocess supervisor does.
			ic, ok := ctx.(agent.InvocationContext)
			if ok {
				callbackCtx := agent.NewCallbackContext(ic.WithContext(context.WithValue(ctx, modelSessionKey{}, ic.Session())), &session.EventActions{})
				for _, before := range m.beforeModel {
					if response, err := before(callbackCtx, req); response != nil || err != nil {
						yield(response, err)
						return
					}
				}
			}
		}
		m.LLM.GenerateContent(ctx, req, stream)(yield)
	}
}

// workerModelContext supplies the child session and agent identity expected by
// adkbridge's promptCacheContext so subprocess workers keep stable
// prompt_cache_key and SIWC session_id routing across every subagent step.
type workerModelContext struct {
	context.Context
	session session.Session
	agent   agent.Agent
}

func (c workerModelContext) Session() session.Session { return c.session }
func (c workerModelContext) Agent() agent.Agent       { return c.agent }

type workerAgentIdentity struct {
	agent.Agent
	name string
}

func (a workerAgentIdentity) Name() string { return a.name }

// callContext binds callbacks to the child session rather than the parent chat.
type callContext struct {
	agent.Context
	base                 context.Context
	current              session.Session
	invocationID, callID string
	actions              *session.EventActions
}

func (c *callContext) Deadline() (time.Time, bool)          { return c.base.Deadline() }
func (c *callContext) Done() <-chan struct{}                { return c.base.Done() }
func (c *callContext) Err() error                           { return c.base.Err() }
func (c *callContext) Value(k any) any                      { return c.base.Value(k) }
func (c *callContext) Session() session.Session             { return c.current }
func (c *callContext) SessionID() string                    { return c.current.ID() }
func (c *callContext) AppName() string                      { return c.current.AppName() }
func (c *callContext) AgentName() string                    { return c.current.AppName() }
func (c *callContext) UserID() string                       { return c.current.UserID() }
func (c *callContext) InvocationID() string                 { return c.invocationID }
func (c *callContext) FunctionCallID() string               { return c.callID }
func (c *callContext) State() session.State                 { return c.current.State() }
func (c *callContext) ReadonlyState() session.ReadonlyState { return c.current.State() }
func (c *callContext) Actions() *session.EventActions       { return c.actions }
func (c *callContext) WithAgentContext(ctx context.Context) agent.Context {
	copy := *c
	copy.base = ctx
	return &copy
}

type client struct {
	mu  sync.Mutex
	enc *json.Encoder
	in  <-chan message
}

func (c *client) call(req message) (message, error) {
	c.mu.Lock()
	defer c.mu.Unlock()
	if err := c.enc.Encode(req); err != nil {
		return message{}, err
	}
	reply, ok := <-c.in
	if !ok {
		return message{}, io.EOF
	}
	if reply.Error != "" {
		return reply, errors.New(reply.Error)
	}
	return reply, nil
}
func (c *client) send(req message) error { c.mu.Lock(); defer c.mu.Unlock(); return c.enc.Encode(req) }

type remoteModel struct {
	name         string
	c            *client
	invocationID string
	threshold    int
}

func (m *remoteModel) Name() string { return m.name }
func (m *remoteModel) GenerateContent(ctx context.Context, req *model.LLMRequest, _ bool) iter.Seq2[*model.LLMResponse, error] {
	return func(yield func(*model.LLMResponse, error) bool) {
		if m.threshold > 0 {
			maybeCompactBeforeModel(ctx, req, m.threshold,
				func(_ context.Context, req *model.LLMRequest) (int, error) {
					reply, err := m.c.call(message{Kind: "estimate", Request: req})
					return reply.Budget, err
				},
				func(event CompactionEvent) {
					_, _ = m.c.call(message{Kind: "compaction_event", Compaction: &event})
				},
			)
		}
		reply, err := m.c.call(message{Kind: "model", InvocationID: m.invocationID, Request: req})
		if err != nil {
			yield(nil, err)
			return
		}
		for _, r := range reply.Responses {
			if !yield(r, nil) {
				return
			}
		}
	}
}

type remoteSummarizer struct{ c *client }

func (s remoteSummarizer) SummarizeEvents(_ context.Context, events []*session.Event) (compaction.SummarizeResult, error) {
	reply, err := s.c.call(message{Kind: "summarize", Events: events})
	if reply.Summary != nil {
		return *reply.Summary, err
	}
	return compaction.SummarizeResult{}, err
}

type remoteTool struct {
	decl *genai.FunctionDeclaration
	c    *client
}

func (t *remoteTool) Name() string                            { return t.decl.Name }
func (t *remoteTool) Description() string                     { return t.decl.Description }
func (t *remoteTool) IsLongRunning() bool                     { return false }
func (t *remoteTool) Declaration() *genai.FunctionDeclaration { return t.decl }
func (t *remoteTool) ProcessRequest(ctx agent.Context, req *model.LLMRequest) error {
	return toolutils.PackTool(req, t)
}
func (t *remoteTool) Run(ctx agent.Context, args any) (map[string]any, error) {
	raw, err := json.Marshal(args)
	if err != nil {
		return nil, err
	}
	var values map[string]any
	if err = json.Unmarshal(raw, &values); err != nil {
		return nil, err
	}
	reply, err := t.c.call(message{Kind: "tool", Tool: t.Name(), InvocationID: ctx.InvocationID(), CallID: ctx.FunctionCallID(), Args: values})
	return reply.Result, err
}

type workerSessions struct {
	session.Service
	c *client
}

func (s *workerSessions) AppendEvent(ctx context.Context, sess session.Session, e *session.Event) error {
	if _, err := s.c.call(message{Kind: "append", Event: e}); err != nil {
		return err
	}
	return s.Service.AppendEvent(ctx, sess, e)
}

// Serve is entered before daemon bootstrap. EOF terminates the worker even if
// the orchestration loop is stuck: a dead supervisor must never leave a worker.
func Serve() error {
	dec := json.NewDecoder(os.Stdin)
	var init start
	if err := dec.Decode(&init); err != nil {
		return err
	}
	incoming := make(chan message)
	go func() {
		for {
			var m message
			if dec.Decode(&m) != nil {
				os.Exit(0)
			}
			incoming <- m
		}
	}()
	c := &client{enc: json.NewEncoder(os.Stdout), in: incoming}
	m := &remoteModel{name: init.Model, c: c}
	var compactionCfg *compaction.Config
	if init.CompactionThreshold > 0 && init.CompactionRetention > 0 {
		m.threshold = init.CompactionThreshold
		compactionCfg = compactionbridge.RunnerConfig(&compaction.Config{
			TokenThreshold: init.CompactionThreshold, EventRetentionSize: init.CompactionRetention,
			Summarizer: remoteSummarizer{c: c},
		})
	}
	var ts []tool.Tool
	for _, decl := range init.Tools {
		ts = append(ts, &remoteTool{decl: decl, c: c})
	}
	a, err := llmagent.New(llmagent.Config{Name: init.Name, Description: init.Description, Instruction: init.Instruction, Model: m, Tools: ts, GenerateContentConfig: init.Config, DisallowTransferToParent: true, DisallowTransferToPeers: true, BeforeModelCallbacks: []llmagent.BeforeModelCallback{func(ctx agent.Context, _ *model.LLMRequest) (*model.LLMResponse, error) {
		m.invocationID = ctx.InvocationID()
		return nil, nil
	}}})
	if err != nil {
		return err
	}
	sessions := &workerSessions{Service: session.InMemoryService(), c: c}
	if _, err = sessions.Create(context.Background(), &session.CreateRequest{AppName: init.Name, UserID: init.UserID, SessionID: init.SessionID}); err != nil {
		return err
	}
	r, err := runner.New(runner.Config{AppName: init.Name, Agent: a, SessionService: sessions, Compaction: compactionCfg})
	if err != nil {
		return err
	}
	for event, runErr := range r.Run(context.Background(), init.UserID, init.SessionID, init.Content, agent.RunConfig{MaxLLMCalls: init.MaxLLMCalls}) {
		if runErr != nil {
			return c.send(message{Kind: "done", Error: runErr.Error()})
		}
		if err = c.send(message{Kind: "yield", Event: event}); err != nil {
			return err
		}
	}
	return c.send(message{Kind: "done"})
}

func (c *callContext) ToolConfirmation() *toolconfirmation.ToolConfirmation { return nil }
func (c *callContext) RequestConfirmation(string, any) error {
	return errors.New("worker tool confirmation requires handing control back to the user")
}
