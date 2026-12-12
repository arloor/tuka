package agentworker

import (
	"context"
	"errors"
	"fmt"
	"iter"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/contracts"
	tukemodel "github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/model/adkbridge"
	tukaruntime "github.com/arloor/tuka/daemon/internal/runtime"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/agent/llmagent"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/session/compaction"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tool/functiontool"
	"google.golang.org/genai"
)

func TestMain(m *testing.M) {
	if len(os.Args) == 2 && os.Args[1] == Argument {
		if err := Serve(); err != nil {
			fmt.Fprintln(os.Stderr, err)
			os.Exit(1)
		}
		os.Exit(0)
	}
	os.Exit(m.Run())
}

type workerTestModel struct {
	calls    atomic.Int32
	block    bool
	entered  chan struct{}
	twoSteps bool
}

func (m *workerTestModel) Name() string { return "worker-test" }
func (m *workerTestModel) GenerateContent(ctx context.Context, req *model.LLMRequest, _ bool) iter.Seq2[*model.LLMResponse, error] {
	return func(yield func(*model.LLMResponse, error) bool) {
		if m.block {
			close(m.entered)
			<-ctx.Done()
			yield(nil, ctx.Err())
			return
		}
		switch call := m.calls.Add(1); {
		case call == 1:
			yield(&model.LLMResponse{Content: &genai.Content{Role: "model", Parts: []*genai.Part{genai.NewPartFromFunctionCall("probe", map[string]any{"value": "hello"})}}}, nil)
		case call == 2 && m.twoSteps:
			yield(&model.LLMResponse{Content: &genai.Content{Role: "model", Parts: []*genai.Part{genai.NewPartFromFunctionCall("probe", map[string]any{"value": "retained result"})}}}, nil)
		default:
			yield(&model.LLMResponse{Content: genai.NewContentFromText("finished", "model")}, nil)
		}
	}
}

type compactionTestSessions struct {
	session.Service
	order *[]string
}

func (s compactionTestSessions) AppendEvent(ctx context.Context, sess session.Session, event *session.Event) error {
	if err := s.Service.AppendEvent(ctx, sess, event); err != nil {
		return err
	}
	if event.Actions.Compaction != nil {
		*s.order = append(*s.order, "append")
	}
	return nil
}

type compactionTestSummarizer struct {
	order *[]string
	fail  bool
}

func (s compactionTestSummarizer) SummarizeEvents(_ context.Context, events []*session.Event) (compaction.SummarizeResult, error) {
	*s.order = append(*s.order, fmt.Sprintf("summarize:%d", len(events)))
	result := compaction.SummarizeResult{Usage: &genai.GenerateContentResponseUsageMetadata{TotalTokenCount: 17}}
	if s.fail {
		return result, errors.New("fixture summarizer unavailable")
	}
	result.Content = genai.NewContentFromText("compacted handoff", genai.RoleModel)
	return result, nil
}

func TestWorkerCompaction(t *testing.T) {
	exe, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	for _, tc := range []struct {
		name, executable string
		fail             bool
	}{
		{name: "subprocess", executable: exe},
		{name: "subprocess_failure", executable: exe, fail: true},
		{name: "in_process"},
		{name: "in_process_failure", fail: true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			ctx, cancel := context.WithTimeout(t.Context(), 10*time.Second)
			defer cancel()
			store, err := tukaruntime.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "sessions.db"))
			if err != nil {
				t.Fatal(err)
			}
			defer store.Close()
			var order []string
			sessions := compactionTestSessions{Service: store.Sessions, order: &order}
			get := &session.GetRequest{AppName: "worker_compaction", UserID: "u", SessionID: "s"}
			if _, err := sessions.Create(ctx, &session.CreateRequest{AppName: get.AppName, UserID: get.UserID, SessionID: get.SessionID}); err != nil {
				t.Fatal(err)
			}
			probe, err := functiontool.New(functiontool.Config{Name: "probe", Description: "probe"}, func(_ agent.Context, args struct {
				Value string `json:"value"`
			}) (map[string]any, error) {
				return map[string]any{"echo": args.Value}, nil
			})
			if err != nil {
				t.Fatal(err)
			}
			llm := &workerTestModel{twoSteps: true}
			var notifications []CompactionEvent
			opts := &CompactionOptions{
				Config: &compaction.Config{TokenThreshold: 100, EventRetentionSize: 2, Summarizer: compactionTestSummarizer{order: &order, fail: tc.fail}},
				Estimate: func(_ context.Context, req *model.LLMRequest) (int, error) {
					order = append(order, "estimate")
					var old, ephemeral bool
					for _, content := range req.Contents {
						for _, part := range content.Parts {
							old = old || part.FunctionResponse != nil && part.FunctionResponse.Response["echo"] == "hello"
							ephemeral = ephemeral || part.Text == "request-only note"
						}
					}
					if ephemeral {
						t.Error("compaction estimated the request after the model callback")
					}
					if llm.calls.Load() == 2 && old {
						return 128, nil
					}
					return 24, nil
				},
				OnEvent: func(event CompactionEvent) {
					order = append(order, event.Status)
					notifications = append(notifications, event)
				},
				OnUsage: func(usage *genai.GenerateContentResponseUsageMetadata) {
					order = append(order, fmt.Sprintf("usage:%d", usage.TotalTokenCount))
				},
			}
			// Derive the trigger from a model snapshot before exercising both runner paths.
			base := opts.Config
			base.TokenThreshold = 90000
			bridge := &adkbridge.Bridge{DefaultModel: "worker-test", CompactionRatio: 0.8, ResolveLimits: func(context.Context, string) tukemodel.TokenLimits { return tukemodel.TokenLimits{Context: 150} }}
			ctx = opts.BindWorker(ctx, llmagent.Config{Model: bridge, GenerateContentConfig: &genai.GenerateContentConfig{MaxOutputTokens: 25}})
			if base.TokenThreshold != 90000 || opts.Config.TokenThreshold != 100 {
				t.Fatal("worker threshold not isolated")
			}
			r, err := NewWithOptions(llmagent.Config{
				Name: get.AppName, Model: llm, Tools: []tool.Tool{probe},
				BeforeModelCallbacks: []llmagent.BeforeModelCallback{func(_ agent.Context, req *model.LLMRequest) (*model.LLMResponse, error) {
					order = append(order, "model")
					if llm.calls.Load() == 2 {
						var summary, old, retained, task bool
						for _, content := range req.Contents {
							for _, part := range content.Parts {
								summary = summary || strings.Contains(part.Text, "compacted handoff")
								task = task || part.Text == "delegated task"
								if r := part.FunctionResponse; r != nil {
									old = old || r.Response["echo"] == "hello"
									retained = retained || r.Response["echo"] == "retained result"
								}
							}
						}
						if summary == tc.fail || old != tc.fail || !retained || !task {
							t.Errorf("model history: summary=%t old=%t retained=%t task=%t", summary, old, retained, task)
						}
					}
					req.Contents = append(req.Contents, genai.NewContentFromText("request-only note", genai.RoleUser))
					return nil, nil
				}},
			}, tc.executable, nil, sessions, nil, opts)
			if err != nil {
				t.Fatal(err)
			}
			var finished bool
			for event, err := range r.Run(ctx, get.UserID, get.SessionID, genai.NewContentFromText("delegated task", genai.RoleUser), agent.RunConfig{MaxLLMCalls: 4}) {
				if err != nil {
					t.Fatal(err)
				}
				if event.Content != nil {
					for _, part := range event.Content.Parts {
						finished = finished || part.Text == "finished"
					}
				}
			}
			if !finished || llm.calls.Load() != 3 {
				t.Fatal("worker did not complete the delegated task")
			}
			want := []string{"estimate", "model", "estimate", "model", "estimate", "compacting", "summarize:2", "usage:17"}
			if tc.fail {
				want = append(want, "failed", "model")
			} else {
				want = append(want, "append", "estimate", "completed", "model")
			}
			if !slices.Equal(order, want) {
				t.Fatalf("order = %v, want %v", order, want)
			}
			start, end := notifications[0], notifications[1]
			if start.AttemptID == "" || start.AttemptID != end.AttemptID || start.Status != contracts.CompactionStatusCompacting ||
				start.BudgetBefore != 128 || start.Threshold != 100 || start.EventCount != 2 {
				t.Fatalf("compaction notifications: %+v", notifications)
			}
			if tc.fail {
				if end.Status != contracts.CompactionStatusFailed || end.Err != "fixture summarizer unavailable" || end.EventID != "" {
					t.Fatalf("failure notification: %+v", end)
				}
			} else if end.Status != contracts.CompactionStatusCompleted || end.EventID == "" || end.SummaryText != "compacted handoff" || end.BudgetAfter != 24 {
				t.Fatalf("completion notification: %+v", end)
			}
			stored, err := sessions.Get(ctx, get)
			if err != nil {
				t.Fatal(err)
			}
			var persisted int
			for event := range stored.Session.Events().All() {
				if comp := event.Actions.Compaction; comp != nil {
					persisted++
					if event.ID != end.EventID || comp.StartTimestamp.IsZero() || comp.EndTimestamp.Before(comp.StartTimestamp) {
						t.Errorf("invalid persisted summary: %+v", event)
					}
				}
			}
			wantPersisted := 1
			if tc.fail {
				wantPersisted = 0
			}
			if persisted != wantPersisted {
				t.Fatalf("persisted %d compactions, want %d", persisted, wantPersisted)
			}
		})
	}
}
func TestWorkerRoundTripPersistsToolHistory(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	sessions := session.InMemoryService()
	_, err := sessions.Create(ctx, &session.CreateRequest{AppName: "worker_test", UserID: "u", SessionID: "s"})
	if err != nil {
		t.Fatal(err)
	}
	var called bool
	probe, err := functiontool.New(functiontool.Config{Name: "probe", Description: "probe"}, func(ctx agent.Context, args struct {
		Value string `json:"value"`
	}) (map[string]any, error) {
		called = true
		if ctx.AppName() != "worker_test" || ctx.SessionID() != "s" || ctx.UserID() != "u" || ctx.FunctionCallID() == "" {
			t.Errorf("wrong callback identity: %s %s %s %s", ctx.AppName(), ctx.SessionID(), ctx.UserID(), ctx.FunctionCallID())
		}
		return map[string]any{"echo": args.Value}, nil
	})
	if err != nil {
		t.Fatal(err)
	}
	exe, _ := os.Executable()
	var pid int
	r, err := New(llmagent.Config{Name: "worker_test", Instruction: "test", Model: &workerTestModel{}, Tools: []tool.Tool{probe}}, exe, nil, sessions, func(p int) { pid = p })
	if err != nil {
		t.Fatal(err)
	}
	var final string
	for event, err := range r.Run(ctx, "u", "s", genai.NewContentFromText("go", "user"), agent.RunConfig{MaxLLMCalls: 5}) {
		if err != nil {
			t.Fatal(err)
		}
		if event.Content != nil {
			for _, p := range event.Content.Parts {
				final += p.Text
			}
		}
	}
	if !called || pid == 0 || pid == os.Getpid() || final != "finished" {
		t.Fatalf("called=%v pid=%d final=%q", called, pid, final)
	}
	stored, err := sessions.Get(ctx, &session.GetRequest{AppName: "worker_test", UserID: "u", SessionID: "s"})
	if err != nil {
		t.Fatal(err)
	}
	var user, call, response bool
	for e := range stored.Session.Events().All() {
		if e.Content == nil {
			continue
		}
		user = user || e.Content.Role == "user"
		for _, p := range e.Content.Parts {
			call = call || p.FunctionCall != nil
			response = response || p.FunctionResponse != nil
		}
	}
	if !user || !call || !response {
		t.Fatalf("history missing: user=%v call=%v response=%v", user, call, response)
	}
}
func TestWorkerCancellationDuringModelCall(t *testing.T) {
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	sessions := session.InMemoryService()
	_, _ = sessions.Create(ctx, &session.CreateRequest{AppName: "worker_cancel", UserID: "u", SessionID: "s"})
	m := &workerTestModel{block: true, entered: make(chan struct{})}
	exe, _ := os.Executable()
	r, err := New(llmagent.Config{Name: "worker_cancel", Instruction: "test", Model: m}, exe, nil, sessions, nil)
	if err != nil {
		t.Fatal(err)
	}
	done := make(chan error, 1)
	go func() {
		for _, err := range r.Run(ctx, "u", "s", genai.NewContentFromText("go", "user"), agent.RunConfig{}) {
			if err != nil {
				done <- err
				return
			}
		}
		done <- nil
	}()
	select {
	case <-m.entered:
	case <-time.After(5 * time.Second):
		t.Fatal("worker did not request model")
	}
	cancel()
	select {
	case err := <-done:
		if err == nil {
			t.Fatal("expected cancellation")
		}
	case <-time.After(3 * time.Second):
		t.Fatal("worker did not exit")
	}
}

func TestWorkerCrashIsReported(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	sessions := session.InMemoryService()
	_, _ = sessions.Create(ctx, &session.CreateRequest{AppName: "worker_crash", UserID: "u", SessionID: "s"})
	exe, _ := os.Executable()
	r, err := New(llmagent.Config{Name: "worker_crash", Instruction: "test", Model: &workerTestModel{}}, exe, nil, sessions, func(pid int) { p, _ := os.FindProcess(pid); _ = p.Kill() })
	if err != nil {
		t.Fatal(err)
	}
	var failure error
	for _, err := range r.Run(ctx, "u", "s", genai.NewContentFromText("go", "user"), agent.RunConfig{}) {
		if err != nil {
			failure = err
		}
	}
	if failure == nil {
		t.Fatal("worker crash incorrectly reported as completed")
	}
}

type cacheKeyRecordingBackend struct {
	calls atomic.Int32
	keys  []string
}

func (*cacheKeyRecordingBackend) ID() string              { return "cache-fixture" }
func (*cacheKeyRecordingBackend) Kind() tukemodel.BackendKind { return tukemodel.BackendKind("fixture") }
func (*cacheKeyRecordingBackend) DiscoverModels(context.Context) ([]tukemodel.ModelDescriptor, error) {
	return nil, nil
}
func (*cacheKeyRecordingBackend) Capabilities(context.Context, string) (tukemodel.Capabilities, error) {
	return tukemodel.Capabilities{}, nil
}
func (b *cacheKeyRecordingBackend) Stream(_ context.Context, req tukemodel.Request) (tukemodel.EventStream, error) {
	b.keys = append(b.keys, req.PromptCacheKey)
	call := b.calls.Add(1)
	return func(yield func(tukemodel.StreamEvent, error) bool) {
		yield(tukemodel.StreamEvent{Type: tukemodel.EventResponseStart, ResponseID: fmt.Sprintf("resp-%d", call), Model: req.Model}, nil)
		if call == 1 {
			yield(tukemodel.StreamEvent{Type: tukemodel.EventToolCallEnd, ToolCall: &tukemodel.ToolCall{
				ID: "call-1", Name: "probe", Arguments: []byte(`{"value":"step1"}`),
			}}, nil)
			yield(tukemodel.StreamEvent{Type: tukemodel.EventResponseDone, Model: req.Model, Finish: &tukemodel.Finish{Reason: "tool_call"}}, nil)
			return
		}
		yield(tukemodel.StreamEvent{Type: tukemodel.EventTextStart}, nil)
		yield(tukemodel.StreamEvent{Type: tukemodel.EventTextDelta, Delta: "done"}, nil)
		yield(tukemodel.StreamEvent{Type: tukemodel.EventTextEnd}, nil)
		yield(tukemodel.StreamEvent{Type: tukemodel.EventResponseDone, Model: req.Model, Finish: &tukemodel.Finish{Reason: "stop"}}, nil)
	}, nil
}

func TestWorkerPreservesPromptCacheKeyAcrossSubprocessSteps(t *testing.T) {
	exe, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	runWithExecutable := func(executable string) []string {
		ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		sessions := session.InMemoryService()
		if _, err := sessions.Create(ctx, &session.CreateRequest{AppName: "worker_cache", UserID: "u", SessionID: "s"}); err != nil {
			t.Fatal(err)
		}
		probe, err := functiontool.New(functiontool.Config{Name: "probe", Description: "probe"}, func(_ agent.Context, args struct {
			Value string `json:"value"`
		}) (map[string]any, error) {
			return map[string]any{"echo": args.Value}, nil
		})
		if err != nil {
			t.Fatal(err)
		}
		backend := &cacheKeyRecordingBackend{}
		bridge := &adkbridge.Bridge{Backend: backend, DefaultModel: "gpt-6.2-sol"}
		r, err := New(llmagent.Config{Name: "worker_cache", Instruction: "stable", Model: bridge, Tools: []tool.Tool{probe}}, executable, nil, sessions, nil)
		if err != nil {
			t.Fatal(err)
		}
		for _, err := range r.Run(ctx, "u", "s", genai.NewContentFromText("go", genai.RoleUser), agent.RunConfig{MaxLLMCalls: 4}) {
			if err != nil {
				t.Fatal(err)
			}
		}
		return backend.keys
	}

	inProcessKeys := runWithExecutable("")
	subprocessKeys := runWithExecutable(exe)
	if len(inProcessKeys) != 2 || len(subprocessKeys) != 2 {
		t.Fatalf("keys len = %d / %d, want 2 each", len(inProcessKeys), len(subprocessKeys))
	}
	if subprocessKeys[0] == "" || subprocessKeys[0] != subprocessKeys[1] {
		t.Fatalf("subprocess worker lost or rotated PromptCacheKey: %v", subprocessKeys)
	}
	if subprocessKeys[0] != inProcessKeys[0] {
		t.Fatalf("subprocess key %q != in-process key %q", subprocessKeys[0], inProcessKeys[0])
	}
}
