package api

import (
	"cmp"
	"context"
	"crypto/sha256"
	"database/sql"
	"encoding/base64"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"maps"
	"net/http"
	"path/filepath"
	"regexp"
	"slices"
	"sort"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/arloor/tuka/daemon/internal/browseragent"
	"github.com/arloor/tuka/daemon/internal/computeragent"
	"github.com/arloor/tuka/daemon/internal/contracts"
	"github.com/arloor/tuka/daemon/internal/controlrun"
	"github.com/arloor/tuka/daemon/internal/feishubind"
	"github.com/arloor/tuka/daemon/internal/hitl"
	"github.com/arloor/tuka/daemon/internal/localmedia"
	"github.com/arloor/tuka/daemon/internal/localsettings"
	"github.com/arloor/tuka/daemon/internal/model/adkbridge"
	"github.com/arloor/tuka/daemon/internal/model/resilience"
	tukeruntime "github.com/arloor/tuka/daemon/internal/runtime"
	"github.com/arloor/tuka/daemon/internal/scheduletask"
	"github.com/arloor/tuka/daemon/internal/sessioncatalog"
	"github.com/arloor/tuka/daemon/internal/telemetry"
	"github.com/arloor/tuka/daemon/internal/usermemory"
	"github.com/arloor/tuka/daemon/internal/workspace"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/platform"
	"google.golang.org/adk/v2/runner"
	"google.golang.org/adk/v2/session"
	"google.golang.org/genai"
	"gorm.io/gorm"
)

const (
	defaultUserHeader          = "X-Tuke-User-ID"
	sessionLoadRequestIDHeader = "X-Tuka-Session-Load-ID"
	slowSessionLoad            = 200 * time.Millisecond
	sessionTitleKey            = "title"
	sessionModelKey            = "modelProvider"
	sessionSourceKey           = "source"
	sessionSourceSchedule      = "schedule"
	sessionSourceFeishu        = "feishu"
	defaultModel               = "deepseek"
	maxMessageBytes            = 64 << 10
	maxRunRequestBytes         = 30 << 20
	maxImageBytes              = 10 << 20
	maxImageTotalBytes         = 20 << 20
	maxImagesPerTurn           = 4
	maxFilesPerTurn            = 4
	maxAttachmentsTurn         = 4
	defaultMainTurnMaxLLMCalls = 300
)

var safeIdentity = regexp.MustCompile(`^[A-Za-z0-9@._:+-]{1,160}$`)

var errInvalidSessionID = errors.New("invalid session id")

const MinimumInternalAPIKeyBytes = 32

type Config struct {
	BrowserTasks           map[string]*browseragent.TaskRunner
	ComputerTasks          map[string]*computeragent.TaskRunner
	ControlRuns            *controlrun.Registry
	BrowserBridgeConnected func() bool
	AppName                string
	// Runner is retained for simple embedders and tests. Production supplies
	// Runtimes so each conversation can be permanently bound to one provider.
	Runner   *runner.Runner
	Runtimes map[string]ModelRuntime
	// Models lists the runtime IDs in presentation order for GET
	// /api/chat/models. Empty falls back to sorted Runtimes keys.
	Models         []string
	DefaultModel   string
	WorkDataDir    string
	Sessions       session.Service
	SessionCatalog interface {
		List(context.Context, sessioncatalog.Query) (sessioncatalog.Page, error)
		UpdateNavigation(context.Context, string, string, string, sessioncatalog.NavigationPatch) error
	}
	Logger               *slog.Logger
	UserHeader           string
	DefaultUserID        string
	InternalAPIKey       string
	SSEWriteTimeout      time.Duration
	SSEKeepaliveInterval time.Duration
	MaxConcurrentRuns    int
	RunStartsPerMinute   int
	AllowedOrigins       []string
	WorkspaceDir         string
	Projects             *workspace.Store
	WorkspaceLoader      workspace.Loader
	// SubagentRunDirs lists durable automation run directories (browser-runs,
	// computer-runs) whose <session>/<run>/screenshots/{shot-,crop-}* images may
	// be read via /api/chat/workspace/file using os.OpenInRoot.
	SubagentRunDirs []string
	// Media stores locally uploaded images and documents content-addressed on disk.
	Media *localmedia.Store
	// Settings manages local config.json and dynamic preferences (default_model).
	Settings      *localsettings.Store
	ModelCatalogs *ModelCatalogs
	// Events fans out real-time SSE notifications to connected desktop clients.
	Events *EventHub
	// DaemonContext cancels work that intentionally survives a client disconnect.
	DaemonContext context.Context
	// Questions coordinates in-turn Human-in-the-Loop user questions.
	Questions *hitl.Broker
	// Steer coordinates live mid-run user guidance for active runs and subagents.
	Steer *hitl.SteerBroker
	// FeishuStatus reports the live Feishu WebSocket state ("disabled", "connected", ...).
	FeishuStatus func() (state, lastError string)
	// AgentName and ModelSystem identify the agent and model provider on
	// APMPlus run spans.
	AgentName       string
	ModelSystem     string
	TitleGenerator  *TitleGenerator
	Memories        *usermemory.Service
	BrowserSessions interface {
		CloseSession(userID, sessionID string)
	}
	FeishuBind        *feishubind.Service
	Schedules         scheduleAPI
	Images            ImageFetcher
	Version           string
	Headless          bool
	Remote            RemoteController
	IdleCompaction    IdleCompactionController
	OpenAIOAuth       OpenAIOAuthController
	OpenAIOAuthActive bool
}

// IdleCompactionController applies live idle context compaction configuration
// updates without restarting the daemon.
type IdleCompactionController interface {
	Apply(enabled bool, idleAfter time.Duration, minTokens int)
}

type scheduleAPI interface {
	List(context.Context, string) ([]scheduletask.Task, error)
	Get(context.Context, string, int64) (scheduletask.Task, error)
	Create(context.Context, string, scheduletask.Draft) (scheduletask.Task, error)
	Update(context.Context, string, int64, scheduletask.Draft) (scheduletask.Task, error)
	Delete(context.Context, string, int64) error
	RunNow(context.Context, string, int64) (scheduletask.Task, error)
}

type ModelRuntime struct {
	Runner         *runner.Runner
	MainLLM        *adkbridge.Bridge
	TitleGenerator *TitleGenerator
	ModelSystem    string
	CatalogProfile func() CatalogProfile
}

type Server struct {
	memorySettingsMu     sync.Mutex
	cfg                  Config
	defaultModelMu       sync.RWMutex
	internalAPIKeyHash   [sha256.Size]byte
	ticketSalt           [32]byte
	staticAllowedOrigins map[string]struct{}
	remoteMu             sync.RWMutex
	remoteAPIKeyHash     [sha256.Size]byte
	hasRemoteAPIKey      bool
	remoteAllowedOrigins map[string]struct{}
	handler              http.Handler
	remoteHandler        http.Handler
	turns                sessionTurnLocks
	runs                 runRegistry
	admit                *runAdmission
}

type runAdmission struct {
	mu              sync.Mutex
	slots           chan struct{}
	starts          []time.Time
	startsPerMinute int
}

func newRunAdmission(maxConcurrent, startsPerMinute int) *runAdmission {
	return &runAdmission{
		slots: make(chan struct{}, maxConcurrent), startsPerMinute: startsPerMinute,
	}
}

func (a *runAdmission) tryAcquire(now time.Time) (release func(), retryAfter time.Duration, ok bool) {
	a.mu.Lock()
	defer a.mu.Unlock()
	windowStart := now.Add(-time.Minute)
	firstCurrent := 0
	for firstCurrent < len(a.starts) && !a.starts[firstCurrent].After(windowStart) {
		firstCurrent++
	}
	if firstCurrent > 0 {
		copy(a.starts, a.starts[firstCurrent:])
		a.starts = a.starts[:len(a.starts)-firstCurrent]
	}
	if len(a.starts) >= a.startsPerMinute {
		retry := a.starts[0].Add(time.Minute).Sub(now)
		if retry < time.Second {
			retry = time.Second
		}
		return nil, retry, false
	}
	select {
	case a.slots <- struct{}{}:
		a.starts = append(a.starts, now)
		return func() { <-a.slots }, 0, true
	default:
		return nil, 2 * time.Second, false
	}
}

// sessionTurnLocks rejects overlapping mutations for one conversation before
// an SSE response is committed. ADK Session values are optimistic snapshots;
// concurrent runs against the same snapshot can otherwise leave an orphaned
// user event when one AppendEvent loses the race.
type sessionTurnLocks struct {
	mu   sync.Mutex
	held map[string]struct{}
}

func (l *sessionTurnLocks) tryAcquire(userID, sessionID string) (func(), bool) {
	key := userID + "\x00" + sessionID
	l.mu.Lock()
	defer l.mu.Unlock()
	if l.held == nil {
		l.held = make(map[string]struct{})
	}
	if _, exists := l.held[key]; exists {
		return nil, false
	}
	l.held[key] = struct{}{}
	return func() {
		l.mu.Lock()
		delete(l.held, key)
		l.mu.Unlock()
	}, true
}

// runRegistry tracks each active run's cancel function and temporary projected
// event stream. Keys match sessionTurnLocks; the turn lock already guarantees
// at most one run per session at a time, so register never fights over a live
// entry.
type runRegistry struct {
	mu   sync.Mutex
	runs map[string]*activeRun
}

type EarlyToolResult struct {
	InvocationID string `json:"invocationId,omitempty"`
	CallID       string `json:"callId"`
	Name         string `json:"name,omitempty"`
	Result       any    `json:"result,omitempty"`
}

type activeRun struct {
	earlyToolResults []EarlyToolResult
	cancel           context.CancelFunc
	turnCancel       context.CancelCauseFunc
	events           []EventView
}

func (r *runRegistry) register(userID, sessionID string, cancel context.CancelFunc) (unregister func()) {
	unregister, _ = r.registerStream(userID, sessionID, cancel)
	return unregister
}

func (r *runRegistry) registerStream(userID, sessionID string, cancel context.CancelFunc) (unregister func(), appendEvent func(EventView)) {
	key := userID + "\x00" + sessionID
	run := &activeRun{cancel: cancel}
	r.mu.Lock()
	if r.runs == nil {
		r.runs = make(map[string]*activeRun)
	}
	r.runs[key] = run
	r.mu.Unlock()
	unregister = func() {
		r.mu.Lock()
		if r.runs[key] == run {
			delete(r.runs, key)
		}
		r.mu.Unlock()
	}
	appendEvent = func(event EventView) {
		r.mu.Lock()
		if r.runs[key] == run {
			run.appendEvent(event)
		}
		r.mu.Unlock()
	}
	return unregister, appendEvent
}

func (r *runRegistry) cancel(userID, sessionID string) bool {
	key := userID + "\x00" + sessionID
	r.mu.Lock()
	run, exists := r.runs[key]
	r.mu.Unlock()
	if !exists {
		return false
	}
	run.cancel()
	return true
}

func (r *runRegistry) setTurnCancel(userID, sessionID string, cancel context.CancelCauseFunc) {
	key := userID + "\x00" + sessionID
	r.mu.Lock()
	if run := r.runs[key]; run != nil {
		run.turnCancel = cancel
	}
	r.mu.Unlock()
}

func (r *runRegistry) interruptTurn(userID, sessionID string, cause error) bool {
	key := userID + "\x00" + sessionID
	r.mu.Lock()
	var cancel context.CancelCauseFunc
	if run := r.runs[key]; run != nil {
		cancel = run.turnCancel
	}
	r.mu.Unlock()
	if cancel == nil {
		return false
	}
	cancel(cause)
	return true
}

func (r *runRegistry) running(userID, sessionID string) bool {
	key := userID + "\x00" + sessionID
	r.mu.Lock()
	_, exists := r.runs[key]
	r.mu.Unlock()
	return exists
}

// appendEvent keeps the exact projected event stream for the lifetime of an
// active run. Unlike SessionService this intentionally includes partial
// events, allowing a re-entering client to reconstruct the live preview. The
// buffer has no independent item/byte cap and is released when the run ends.
// Long runs can accumulate events across model calls; any future compaction
// must preserve non-partial events and the replay cursor contract.
func (r *runRegistry) appendEvent(userID, sessionID string, event EventView) {
	key := userID + "\x00" + sessionID
	r.mu.Lock()
	defer r.mu.Unlock()
	if run := r.runs[key]; run != nil {
		run.appendEvent(event)
	}
}

// appendEvent is called with the registry lock held.
func (run *activeRun) appendEvent(event EventView) {
	run.events = append(run.events, event)
	for _, part := range event.Parts {
		if part.Type == "tool_result" && part.CallID != "" {
			run.earlyToolResults = slices.DeleteFunc(run.earlyToolResults, func(item EarlyToolResult) bool {
				return item.CallID == part.CallID && (item.InvocationID == "" || event.InvocationID == "" || item.InvocationID == event.InvocationID)
			})
		}
	}
}

func (r *runRegistry) recordEarlyToolResult(userID, sessionID string, item EarlyToolResult) {
	item.CallID = strings.TrimSpace(item.CallID)
	item.InvocationID = strings.TrimSpace(item.InvocationID)
	if item.CallID == "" {
		return
	}
	r.mu.Lock()
	defer r.mu.Unlock()
	run := r.runs[userID+"\x00"+sessionID]
	if run == nil {
		return
	}
	for i, existing := range run.earlyToolResults {
		if existing.InvocationID == item.InvocationID && existing.CallID == item.CallID {
			run.earlyToolResults[i] = item
			return
		}
	}
	run.earlyToolResults = append(run.earlyToolResults, item)
}

func (r *runRegistry) earlyToolResultsSnapshot(userID, sessionID string) []EarlyToolResult {
	r.mu.Lock()
	defer r.mu.Unlock()
	if run := r.runs[userID+"\x00"+sessionID]; run != nil && len(run.earlyToolResults) > 0 {
		return slices.Clone(run.earlyToolResults)
	}
	return nil
}

func (s *Server) RecordEarlyToolResult(userID, sessionID, invocationID, callID, name string, result any) {
	s.runs.recordEarlyToolResult(userID, sessionID, EarlyToolResult{
		InvocationID: invocationID, CallID: callID, Name: name, Result: result,
	})
}

func (r *runRegistry) eventsAfter(userID, sessionID string, cursor uint64) ([]EventView, uint64, bool) {
	key := userID + "\x00" + sessionID
	r.mu.Lock()
	defer r.mu.Unlock()
	run := r.runs[key]
	if run == nil {
		return []EventView{}, 0, false
	}
	if cursor > uint64(len(run.events)) {
		cursor = 0
	}
	remaining := run.events[cursor:]
	events := make([]EventView, len(remaining))
	copy(events, remaining)
	return events, uint64(len(run.events)), true
}

type ErrorView struct {
	PreviousThinkingLevel string `json:"previousThinkingLevel,omitempty"`
	PreviousModel         string `json:"previousModel,omitempty"`
	TargetModel           string `json:"targetModel,omitempty"`
	EstimatedInputTokens  int    `json:"estimatedInputTokens,omitempty"`
	MaxInputTokens        int64  `json:"maxInputTokens,omitempty"`
	Code                  string `json:"code"`
	Message               string `json:"message"`
	Retryable             bool   `json:"retryable,omitempty"`
}

func NewServer(cfg Config) (*Server, error) {
	if cfg.AppName == "" || cfg.Sessions == nil {
		return nil, fmt.Errorf("app name and session service are required")
	}
	if len(cfg.Runtimes) == 0 && cfg.Runner != nil {
		if cfg.DefaultModel == "" {
			cfg.DefaultModel = defaultModel
		}
		cfg.Runtimes = map[string]ModelRuntime{
			cfg.DefaultModel: {Runner: cfg.Runner, TitleGenerator: cfg.TitleGenerator, ModelSystem: cfg.ModelSystem},
		}
	}
	if len(cfg.Runtimes) > 0 {
		if cfg.DefaultModel == "" {
			cfg.DefaultModel = defaultModel
		}
		if _, ok := cfg.Runtimes[cfg.DefaultModel]; !ok {
			for k := range cfg.Runtimes {
				cfg.DefaultModel = k
				break
			}
		}
		for name, runtime := range cfg.Runtimes {
			if strings.TrimSpace(name) == "" || runtime.Runner == nil {
				return nil, fmt.Errorf("model runtime %q is incomplete", name)
			}
		}
	}
	internalAPIKey := strings.TrimSpace(cfg.InternalAPIKey)
	if len(internalAPIKey) < MinimumInternalAPIKeyBytes {
		return nil, fmt.Errorf("internal API key must contain at least %d bytes", MinimumInternalAPIKeyBytes)
	}
	if cfg.Logger == nil {
		cfg.Logger = slog.Default()
	}
	if cfg.DaemonContext == nil {
		cfg.DaemonContext = context.Background()
	}
	if cfg.ModelCatalogs == nil {
		var path string
		if cfg.Settings != nil {
			path = cfg.Settings.ConfigPath()
		}
		cfg.ModelCatalogs = NewModelCatalogs(path)
	}
	if cfg.UserHeader == "" {
		cfg.UserHeader = defaultUserHeader
	}
	if cfg.SSEWriteTimeout <= 0 {
		cfg.SSEWriteTimeout = 30 * time.Second
	}
	if cfg.SSEKeepaliveInterval == 0 {
		cfg.SSEKeepaliveInterval = 20 * time.Second
	}
	if cfg.MaxConcurrentRuns <= 0 {
		cfg.MaxConcurrentRuns = 8
	}
	if cfg.MaxConcurrentRuns > 64 {
		return nil, fmt.Errorf("max concurrent runs cannot exceed 64")
	}
	if cfg.RunStartsPerMinute <= 0 {
		cfg.RunStartsPerMinute = 30
	}
	if cfg.RunStartsPerMinute > 600 {
		return nil, fmt.Errorf("run starts per minute cannot exceed 600")
	}
	internalAPIKeyHash := sha256.Sum256([]byte(internalAPIKey))
	cfg.InternalAPIKey = ""
	staticOrigins := make(map[string]struct{}, len(cfg.AllowedOrigins))
	for _, origin := range cfg.AllowedOrigins {
		if cleaned := strings.TrimRight(strings.TrimSpace(origin), "/"); cleaned != "" {
			staticOrigins[cleaned] = struct{}{}
		}
	}
	server := &Server{
		cfg:                  cfg,
		internalAPIKeyHash:   internalAPIKeyHash,
		ticketSalt:           newTicketSalt(),
		staticAllowedOrigins: staticOrigins,
		remoteAllowedOrigins: make(map[string]struct{}),
		admit:                newRunAdmission(cfg.MaxConcurrentRuns, cfg.RunStartsPerMinute),
	}
	mux := http.NewServeMux()
	mux.HandleFunc("GET /api/chat/capabilities", server.getCapabilities)
	mux.HandleFunc("GET /api/chat/remote/status", server.getRemoteStatus)
	mux.HandleFunc("POST /api/chat/remote/token/reveal", server.revealRemoteToken)
	mux.HandleFunc("POST /api/chat/remote/token/rotate", server.rotateRemoteToken)
	mux.HandleFunc("POST /api/chat/media-ticket", server.issueMediaTicket)
	mux.HandleFunc("GET /api/chat/events", server.streamGlobalEvents)
	mux.HandleFunc("GET /api/chat/models", server.listModels)
	mux.HandleFunc("GET /api/chat/projects", server.projects)
	mux.HandleFunc("POST /api/chat/projects", server.projects)
	mux.HandleFunc("PUT /api/chat/projects/{projectID}", server.projects)
	mux.HandleFunc("DELETE /api/chat/projects/{projectID}", server.projects)
	mux.HandleFunc("GET /api/chat/workspace", server.workspaceContext)
	mux.HandleFunc("GET /api/chat/workspace/file", server.serveWorkspaceFile)
	mux.HandleFunc("HEAD /api/chat/workspace/file", server.serveWorkspaceFile)
	mux.HandleFunc("GET /api/chat/workspace/git", server.workspaceGitStatus)
	mux.HandleFunc("GET /api/chat/workspace/diff", server.workspaceGitDiff)
	mux.HandleFunc("GET /api/chat/settings", server.getSettings)
	mux.HandleFunc("POST /api/chat/settings/models", server.discoverModels)
	mux.HandleFunc("PUT /api/chat/settings", server.updateSettings)
	mux.HandleFunc("GET /api/chat/auth/openai/status", server.getOpenAIOAuthStatus)
	mux.HandleFunc("POST /api/chat/auth/openai/start", server.startOpenAIOAuth)
	mux.HandleFunc("POST /api/chat/auth/openai/switch", server.switchOpenAIOAuth)
	mux.HandleFunc("POST /api/chat/auth/openai/cancel", server.cancelOpenAIOAuth)
	mux.HandleFunc("POST /api/chat/auth/openai/logout", server.logoutOpenAIOAuth)
	mux.HandleFunc("POST /api/chat/media", server.uploadMedia)
	mux.HandleFunc("GET /api/chat/media/{id}", server.serveMedia)
	mux.HandleFunc("HEAD /api/chat/media/{id}", server.serveMedia)
	mux.HandleFunc("GET /api/chat/memories", server.memories)
	mux.HandleFunc("GET /api/chat/memories/search", server.memories)
	mux.HandleFunc("GET /api/chat/memories/files/{path...}", server.memories)
	mux.HandleFunc("PUT /api/chat/memories/files/{path...}", server.memories)
	mux.HandleFunc("DELETE /api/chat/memories/files/{path...}", server.memories)
	mux.HandleFunc("GET /api/chat/sessions", server.listSessions)
	mux.HandleFunc("GET /api/chat/questions", server.listPendingQuestions)
	mux.HandleFunc("GET /api/chat/sessions/{sessionID}", server.getSession)
	mux.HandleFunc("GET /api/chat/sessions/{sessionID}/run_events", server.getRunEvents)
	mux.HandleFunc("POST /api/chat/sessions/{sessionID}/questions/{requestID}/answer", server.answerQuestion)
	mux.HandleFunc("GET /api/chat/sessions/{sessionID}/export", server.exportSession)
	mux.HandleFunc("PATCH /api/chat/sessions/{sessionID}/navigation", server.patchSessionNavigation)
	mux.HandleFunc("PATCH /api/chat/sessions/{sessionID}", server.renameSession)
	mux.HandleFunc("DELETE /api/chat/sessions/{sessionID}", server.deleteSession)
	mux.HandleFunc("POST /api/chat/run_sse", server.runSSE)
	mux.HandleFunc("POST /api/chat/sessions/{sessionID}/steer", server.steerRun)
	mux.HandleFunc("POST /api/chat/sessions/{sessionID}/cancel", server.cancelRun)
	mux.HandleFunc("POST /api/computer/tasks", server.computerTask)
	mux.HandleFunc("POST /api/browser/tasks", server.browserTask)
	mux.HandleFunc("GET /api/chat/control-runs", server.controlRuns)
	mux.HandleFunc("POST /api/chat/sessions/{sessionID}/artifacts/restore", server.restoreArtifact)
	mux.HandleFunc("PATCH /api/chat/sessions/{sessionID}/work-mode", server.changeWorkMode)
	mux.HandleFunc("POST /api/chat/sessions/{sessionID}/rollback", server.rollbackSession)
	mux.HandleFunc("GET /api/chat/image_proxy", server.proxyImage)
	mux.HandleFunc("GET /api/chat/feishu/status", server.getFeishuStatus)
	mux.HandleFunc("GET /api/chat/feishu/bind", server.getFeishuBind)
	mux.HandleFunc("POST /api/chat/feishu/bind", server.confirmFeishuBind)
	mux.HandleFunc("DELETE /api/chat/feishu/bind", server.deleteFeishuBind)
	mux.HandleFunc("GET /api/chat/schedules", server.listSchedules)
	mux.HandleFunc("POST /api/chat/schedules", server.createSchedule)
	mux.HandleFunc("GET /api/chat/schedules/{id}", server.getSchedule)
	mux.HandleFunc("PUT /api/chat/schedules/{id}", server.updateSchedule)
	mux.HandleFunc("DELETE /api/chat/schedules/{id}", server.deleteSchedule)
	mux.HandleFunc("POST /api/chat/schedules/{id}/run", server.runSchedule)
	mux.HandleFunc("GET /healthz", func(w http.ResponseWriter, _ *http.Request) {
		writeJSON(w, http.StatusOK, map[string]any{"ok": true, "app": cfg.AppName})
	})
	server.handler = server.withHeaders(server.withGzipCompression(server.withInternalAuthentication(mux)))
	server.remoteHandler = server.withHeaders(server.withGzipCompression(server.withRemoteAuthentication(mux)))
	return server, nil
}

// SetRemoteController attaches a live RemoteController after server construction.
func (s *Server) SetRemoteController(ctrl RemoteController) {
	s.cfg.Remote = ctrl
}

func (s *Server) defaultModel() string {
	s.defaultModelMu.RLock()
	defer s.defaultModelMu.RUnlock()
	return s.cfg.DefaultModel
}

func (s *Server) setDefaultModel(model string) {
	s.defaultModelMu.Lock()
	s.cfg.DefaultModel = model
	s.defaultModelMu.Unlock()
}

func (s *Server) withInternalAuthentication(next http.Handler) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path == "/healthz" || r.Method == http.MethodOptions {
			next.ServeHTTP(w, r)
			return
		}
		if !s.authenticateRequest(r, s.internalAPIKeyHash) {
			writeError(w, http.StatusUnauthorized, "unauthorized", "缺少有效的内部凭据")
			return
		}
		scope := ScopeLocalAdmin
		if s.cfg.Headless {
			scope = ScopeRemoteClient
		}
		next.ServeHTTP(w, r.WithContext(WithAuthScope(r.Context(), scope)))
	})
}

func (s *Server) ServeHTTP(w http.ResponseWriter, request *http.Request) {
	s.handler.ServeHTTP(w, request)
}

func (s *Server) withHeaders(next http.Handler) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("X-Content-Type-Options", "nosniff")
		w.Header().Set("Referrer-Policy", "no-referrer")
		if origin := r.Header.Get("Origin"); origin != "" {
			if s.isOriginAllowed(origin) {
				w.Header().Set("Access-Control-Allow-Origin", origin)
				w.Header().Set("Vary", "Origin")
				w.Header().Set("Access-Control-Allow-Headers", "Authorization, Content-Type, If-None-Match, "+s.cfg.UserHeader)
				w.Header().Set("Access-Control-Allow-Methods", "GET, HEAD, POST, PUT, PATCH, DELETE, OPTIONS")
				w.Header().Set("Access-Control-Expose-Headers", "Content-Disposition, ETag")
				if strings.EqualFold(r.Header.Get("Access-Control-Request-Private-Network"), "true") {
					w.Header().Set("Access-Control-Allow-Private-Network", "true")
				}
			}
		}
		if r.Method == http.MethodOptions {
			w.WriteHeader(http.StatusNoContent)
			return
		}
		next.ServeHTTP(w, r)
	})
}

func (s *Server) userID(w http.ResponseWriter, request *http.Request) (string, bool) {
	value := strings.TrimSpace(request.Header.Get(s.cfg.UserHeader))
	if value == "" && strings.TrimSpace(s.cfg.DefaultUserID) != "" {
		value = strings.TrimSpace(s.cfg.DefaultUserID)
	}
	if !safeIdentity.MatchString(value) {
		writeError(w, http.StatusUnauthorized, "unauthorized", "缺少有效的用户身份")
		return "", false
	}
	return value, true
}

func (s *Server) listSessions(w http.ResponseWriter, request *http.Request) {
	userID, ok := s.userID(w, request)
	if !ok {
		return
	}
	limitText := strings.TrimSpace(request.URL.Query().Get("limit"))
	queryText := strings.TrimSpace(request.URL.Query().Get("q"))
	cursorText := strings.TrimSpace(request.URL.Query().Get("cursor"))
	nav := sessioncatalog.NavigationFilter{}
	for key, target := range map[string]*bool{"unread": &nav.UnreadOnly, "archived": &nav.Archived} {
		if request.URL.Query().Has(key) {
			value, err := strconv.ParseBool(request.URL.Query().Get(key))
			if err != nil {
				writeError(w, http.StatusBadRequest, "invalid_argument", key+" 必须是 true 或 false")
				return
			}
			*target = value
		}
	}
	if request.URL.Query().Has("pinned") {
		value, err := strconv.ParseBool(request.URL.Query().Get("pinned"))
		if err != nil {
			writeError(w, http.StatusBadRequest, "invalid_argument", "pinned 必须是 true 或 false")
			return
		}
		nav.Pinned = &value
	}
	// Preserve the unpaginated response for parameter-free legacy clients.
	if len(request.URL.Query()) == 0 {
		s.listAllSessions(w, request, userID)
		return
	}

	limit := 20
	if limitText != "" {
		parsed, err := strconv.Atoi(limitText)
		if err != nil || parsed < 1 || parsed > 100 {
			writeError(w, http.StatusBadRequest, "invalid_argument", "limit 必须是 1 到 100 之间的整数")
			return
		}
		limit = parsed
	}
	if len([]rune(queryText)) > 100 {
		writeError(w, http.StatusBadRequest, "invalid_argument", "搜索标题不能超过 100 个字符")
		return
	}
	var after *sessioncatalog.Cursor
	if cursorText != "" {
		decoded, err := decodeSessionCursor(cursorText)
		if err != nil {
			writeError(w, http.StatusBadRequest, "invalid_argument", "cursor 无效")
			return
		}
		after = &decoded
	}
	if s.cfg.SessionCatalog == nil {
		writeError(w, http.StatusServiceUnavailable, "unavailable", "会话分页服务暂不可用")
		return
	}
	page, err := s.cfg.SessionCatalog.List(request.Context(), sessioncatalog.Query{
		AppName:       s.cfg.AppName,
		UserID:        userID,
		Title:         queryText,
		Limit:         limit,
		After:         after,
		Navigation:    &nav,
		ProjectID:     request.URL.Query().Get("projectId"),
		FilterProject: request.URL.Query().Has("projectId"),
	})
	if err != nil {
		s.internalError(w, "list session page", err)
		return
	}
	items := make([]SessionListItem, 0, len(page.Items))
	for _, item := range page.Items {
		source := strings.TrimSpace(item.Source)
		if source != sessionSourceSchedule && source != sessionSourceFeishu {
			source = ""
		}
		items = append(items, SessionListItem{
			ID:        item.ID,
			ProjectID: item.ProjectID,
			Title:     item.Title,
			Source:    source,
			Model:     item.Model,
			UpdatedAt: formatSessionActivityTime(item.UpdatedAt),
			Pinned:    item.Pinned, Archived: item.Archived, Unread: item.Unread,
		})
	}
	nextCursor := ""
	if page.HasMore && len(page.Items) > 0 {
		last := page.Items[len(page.Items)-1]
		nextCursor = encodeSessionCursor(sessioncatalog.Cursor{UpdatedAt: last.UpdatedAt, ID: last.ID, Pinned: last.Pinned})
	}
	writeJSON(w, http.StatusOK, map[string]any{
		"sessions":   items,
		"hasMore":    page.HasMore,
		"nextCursor": nextCursor,
	})
}

func (s *Server) listAllSessions(w http.ResponseWriter, request *http.Request, userID string) {
	response, err := s.cfg.Sessions.List(request.Context(), &session.ListRequest{AppName: s.cfg.AppName, UserID: userID})
	if err != nil {
		s.internalError(w, "list sessions", err)
		return
	}
	items := make([]SessionListItem, 0, len(response.Sessions))
	for _, value := range response.Sessions {
		items = append(items, sessionListItem(value))
	}
	sort.SliceStable(items, func(i, j int) bool {
		if items[i].UpdatedAt == items[j].UpdatedAt {
			return items[i].ID > items[j].ID
		}
		return items[i].UpdatedAt > items[j].UpdatedAt
	})
	writeJSON(w, http.StatusOK, map[string]any{"sessions": items})
}

type sessionCursorPayload struct {
	Pinned    bool      `json:"pinned,omitempty"`
	UpdatedAt time.Time `json:"updatedAt"`
	ID        string    `json:"id"`
}

func encodeSessionCursor(cursor sessioncatalog.Cursor) string {
	payload, _ := json.Marshal(sessionCursorPayload{UpdatedAt: cursor.UpdatedAt, ID: cursor.ID, Pinned: cursor.Pinned})
	return base64.RawURLEncoding.EncodeToString(payload)
}

func decodeSessionCursor(value string) (sessioncatalog.Cursor, error) {
	payload, err := base64.RawURLEncoding.DecodeString(value)
	if err != nil {
		return sessioncatalog.Cursor{}, err
	}
	var decoded sessionCursorPayload
	if err := json.Unmarshal(payload, &decoded); err != nil {
		return sessioncatalog.Cursor{}, err
	}
	if decoded.UpdatedAt.IsZero() || !safeIdentity.MatchString(decoded.ID) {
		return sessioncatalog.Cursor{}, errors.New("invalid session cursor")
	}
	return sessioncatalog.Cursor{UpdatedAt: decoded.UpdatedAt, ID: decoded.ID, Pinned: decoded.Pinned}, nil
}

func (s *Server) patchSessionNavigation(w http.ResponseWriter, request *http.Request) {
	user, ok := s.userID(w, request)
	if !ok {
		return
	}
	id := request.PathValue("sessionID")
	if !safeIdentity.MatchString(id) {
		writeError(w, http.StatusNotFound, "not_found", "会话不存在")
		return
	}
	var patch sessioncatalog.NavigationPatch
	if err := decodeJSON(request.Body, 4<<10, &patch); err != nil ||
		(patch.Pinned == nil && patch.Archived == nil && patch.ReadThrough == nil && patch.Unread == nil) {
		writeError(w, http.StatusBadRequest, "invalid_argument", "请提供 pinned、archived、unread 或 readThrough")
		return
	}
	if patch.Unread != nil && patch.ReadThrough != nil {
		writeError(w, http.StatusBadRequest, "invalid_argument", "unread 与 readThrough 不能同时提供")
		return
	}
	if s.cfg.SessionCatalog == nil {
		writeError(w, http.StatusServiceUnavailable, "unavailable", "任务目录不可用")
		return
	}
	err := s.cfg.SessionCatalog.UpdateNavigation(request.Context(), s.cfg.AppName, user, id, patch)
	if errors.Is(err, sql.ErrNoRows) {
		writeError(w, http.StatusNotFound, "not_found", "会话不存在")
		return
	}
	if err != nil {
		s.internalError(w, "update session navigation", err)
		return
	}
	w.WriteHeader(http.StatusNoContent)
}

func (s *Server) storedSession(ctx context.Context, userID, sessionID string) (session.Session, error) {
	if !safeIdentity.MatchString(sessionID) {
		return nil, errInvalidSessionID
	}
	response, err := s.cfg.Sessions.Get(ctx, &session.GetRequest{
		AppName: s.cfg.AppName, UserID: userID, SessionID: sessionID,
	})
	if err != nil {
		return nil, err
	}
	return response.Session, nil
}

// SessionProvider returns the immutable provider selected when the conversation
// started. Sessions created before modelProvider was introduced are upgraded
// lazily by inspecting their provider-owned continuation envelope; histories
// without such an envelope are provider-neutral and safely use the default.
//
// The recorded provider is returned even when it is no longer configured:
// read paths keep displaying the original binding, and runSSE rejects the
// continuation explicitly instead of silently replaying provider-owned
// history on a different backend.
func SessionProvider(value session.Session, defaultProvider string) string {
	if stateModel, err := value.State().Get(sessionModelKey); err == nil {
		if model, ok := stateModel.(string); ok {
			if model = strings.TrimSpace(model); model != "" {
				return model
			}
		}
	}
	for index := value.Events().Len() - 1; index >= 0; index-- {
		event := value.Events().At(index)
		if event == nil || event.Content == nil {
			continue
		}
		for _, part := range event.Content.Parts {
			if part == nil {
				continue
			}
			if provider, ok := adkbridge.ContinuationProvider(part.ThoughtSignature); ok {
				return provider
			}
		}
	}
	return defaultProvider
}

func (s *Server) sessionModel(value session.Session) string {
	return SessionProvider(value, s.defaultModel())
}

func (s *Server) getSession(w http.ResponseWriter, request *http.Request) {
	startedAt := time.Now()
	sessionID := request.PathValue("sessionID")
	requestID := request.Header.Get(sessionLoadRequestIDHeader)
	ctx := request.Context()
	var storedSessionTime, projectionTime, payloadTime, responseTime time.Duration
	var storedEvents, projectedEvents int
	outcome := "invalid_user"
	if safeIdentity.MatchString(requestID) {
		var timing tukeruntime.SessionGetTiming
		ctx = context.WithValue(ctx, tukeruntime.SessionGetTimingKey{}, &timing)
		defer func() {
			total := time.Since(startedAt)
			level := slog.LevelInfo
			if total > slowSessionLoad {
				level = slog.LevelWarn
			}
			attrs := []slog.Attr{
				slog.String("request_id", requestID),
				slog.String("session_id", sessionID),
				slog.String("outcome", outcome),
				slog.Time("handler_started_at", startedAt),
				slog.Int64("total_ms", total.Milliseconds()),
				slog.Int64("stored_session_ms", storedSessionTime.Milliseconds()),
				slog.Int("stored_events", storedEvents),
				slog.Int64("projection_ms", projectionTime.Milliseconds()),
				slog.Int("projected_events", projectedEvents),
				slog.Int64("payload_ms", payloadTime.Milliseconds()),
				slog.Int64("response_write_ms", responseTime.Milliseconds()),
			}
			if timing.PoolBefore.MaxOpenConnections > 0 {
				attrs = append(attrs,
					slog.Int64("session_lock_wait_ms", timing.LockWait.Milliseconds()),
					slog.Int("sqlite_pool_in_use_at_get_start", timing.PoolBefore.InUse),
					slog.Int64("sqlite_pool_wait_count_delta", timing.PoolAfter.WaitCount-timing.PoolBefore.WaitCount),
					slog.Int64("sqlite_pool_wait_ms_delta", (timing.PoolAfter.WaitDuration-timing.PoolBefore.WaitDuration).Milliseconds()),
				)
			}
			s.cfg.Logger.LogAttrs(ctx, level, "session_detail", attrs...)
		}()
	}
	writeStarted := time.Now()
	userID, ok := s.userID(w, request)
	if !ok {
		responseTime = time.Since(writeStarted)
		return
	}
	lookupStarted := time.Now()
	stored, err := s.storedSession(ctx, userID, sessionID)
	storedSessionTime = time.Since(lookupStarted)
	if err != nil {
		outcome = "lookup_error"
		writeStarted = time.Now()
		s.writeSessionLookupError(w, "get session", err)
		responseTime = time.Since(writeStarted)
		return
	}
	projectionStarted := time.Now()
	projection := s.projector()
	projection.restoreHostedSearches = true
	files := s.workFiles(request.Context(), userID)
	catalog := files.Catalog(stored)
	storedEvents = stored.Events().Len()
	events := make([]EventView, 0, storedEvents)
	for event := range stored.Events().All() {
		if isInternalEvent(event) {
			continue
		}
		view := projection.project(event)
		projectWork(files, event, &view)
		for j, p := range view.Parts {
			if raw, ok := p.Result.(map[string]any); ok && p.Type == "tool_result" && p.Name == "write_artifact" {
				view.Parts[j].Result = catalog.ProjectLegacy(files, event.ID, p.CallID, raw)
			}
		}
		if len(view.Parts) > 0 || view.Error != nil || view.Usage != nil {
			events = append(events, view)
		}
	}
	projectionTime = time.Since(projectionStarted)
	window, windowErr := sliceSessionEvents(events, request.URL.Query())
	if windowErr != nil {
		outcome = "invalid_argument"
		writeStarted = time.Now()
		writeError(w, http.StatusBadRequest, "invalid_argument", windowErr.Error())
		responseTime = time.Since(writeStarted)
		return
	}
	projectedEvents = len(window.Events)
	payloadStarted := time.Now()
	summary := sessionSummary(stored)
	summary.Model = s.sessionModel(stored)
	payload := map[string]any{
		"session": summary,
		"events":  window.Events,
		"running": s.sessionRunning(userID, stored.ID()),
	}
	if llm := s.cfg.Runtimes[summary.Model].MainLLM; llm != nil && AuthScopeFromContext(ctx) == ScopeLocalAdmin {
		if choice := SessionChatModel(stored); choice.ID != "" {
			payload["chatModel"] = s.chatModelView(ctx, llm, choice)
		}
	}
	if window.Windowed {
		payload["totalEvents"] = window.Total
		payload["eventsOffset"] = window.Offset
		payload["hasMoreEvents"] = window.Offset > 0
	}
	if lookup, ok := s.cfg.Images.(ImageDimensionLookup); ok {
		if urls := extractMarkdownRemoteImageURLs(window.Events); len(urls) > 0 {
			if dims := lookup.LookupDimensions(ctx, urls); len(dims) > 0 {
				payload["imageDimensions"] = dims
			}
		}
	}
	if early := s.runs.earlyToolResultsSnapshot(userID, sessionID); len(early) > 0 {
		payload["earlyToolResults"] = early
	}
	if s.cfg.Questions != nil {
		if pending := s.cfg.Questions.PendingForSession(userID, stored.ID()); pending != nil {
			payload["pendingQuestion"] = pending
		}
	}
	if s.cfg.Steer != nil {
		if pendingSteers := s.cfg.Steer.Pending(userID, stored.ID()); len(pendingSteers) > 0 {
			payload["pendingSteers"] = pendingSteers
		}
	}
	bodyBytes, marshalErr := json.Marshal(payload)
	if marshalErr != nil {
		outcome = "marshal_error"
		writeStarted = time.Now()
		writeError(w, http.StatusInternalServerError, "internal", "序列化会话失败")
		responseTime = time.Since(writeStarted)
		return
	}
	etag := formatWeakETag(bodyBytes)
	w.Header().Set("ETag", etag)
	w.Header().Set("Cache-Control", "no-store")
	writeStarted = time.Now()
	payloadTime = writeStarted.Sub(payloadStarted)
	if etagMatches(request.Header.Get("If-None-Match"), etag) {
		w.WriteHeader(http.StatusNotModified)
		responseTime = time.Since(writeStarted)
		outcome = "not_modified"
		return
	}
	w.Header().Set("Content-Type", "application/json; charset=utf-8")
	w.WriteHeader(http.StatusOK)
	_, _ = w.Write(bodyBytes)
	responseTime = time.Since(writeStarted)
	outcome = "ok"
}

// getRunEvents exposes a cursor-based snapshot of the active Runner stream.
// It is deliberately separate from durable session replay: partial events
// live only here, while a running=false response tells clients to perform one
// final getSession reconciliation against SessionService.
func (s *Server) getRunEvents(w http.ResponseWriter, request *http.Request) {
	userID, ok := s.userID(w, request)
	if !ok {
		return
	}
	sessionID := request.PathValue("sessionID")
	if !safeIdentity.MatchString(sessionID) {
		writeError(w, http.StatusNotFound, "not_found", "会话不存在")
		return
	}
	var cursor uint64
	if raw := strings.TrimSpace(request.URL.Query().Get("cursor")); raw != "" {
		parsed, err := strconv.ParseUint(raw, 10, 64)
		if err != nil {
			writeError(w, http.StatusBadRequest, "invalid_argument", "cursor 格式无效")
			return
		}
		cursor = parsed
	}
	events, nextCursor, running := s.runs.eventsAfter(userID, sessionID, cursor)
	if AuthScopeFromContext(request.Context()) == ScopeRemoteClient {
		for i, v := range events {
			events[i].Parts = slices.Clone(v.Parts)
			for j, p := range v.Parts {
				if raw, ok := p.Result.(map[string]any); ok && p.Name == "write_artifact" {
					copy := maps.Clone(raw)
					delete(copy, "file_path")
					events[i].Parts[j].Result = copy
				}
			}
		}
	}
	running = running || s.sessionRunning(userID, sessionID)
	if !running {
		if _, err := s.storedSession(request.Context(), userID, sessionID); err != nil {
			s.writeSessionLookupError(w, "get run events", err)
			return
		}
	}
	payload := map[string]any{
		"events": events, "nextCursor": nextCursor, "running": running,
	}
	if early := s.runs.earlyToolResultsSnapshot(userID, sessionID); len(early) > 0 {
		payload["earlyToolResults"] = early
	}
	if s.cfg.Questions != nil {
		if pending := s.cfg.Questions.PendingForSession(userID, sessionID); pending != nil {
			payload["pendingQuestion"] = pending
		}
	}
	if s.cfg.Steer != nil {
		if pendingSteers := s.cfg.Steer.Pending(userID, sessionID); len(pendingSteers) > 0 {
			payload["pendingSteers"] = pendingSteers
		}
	}
	writeJSON(w, http.StatusOK, payload)
}

func (s *Server) renameSession(w http.ResponseWriter, request *http.Request) {
	userID, ok := s.userID(w, request)
	if !ok {
		return
	}
	var input struct {
		Title string `json:"title"`
	}
	if err := decodeJSON(request.Body, 4<<10, &input); err != nil {
		writeError(w, http.StatusBadRequest, "invalid_argument", "格式无效")
		return
	}
	title := compactText(input.Title, 100)
	if title == "" {
		writeError(w, http.StatusBadRequest, "invalid_argument", "标题不可为空")
		return
	}
	sessionID := request.PathValue("sessionID")
	if !safeIdentity.MatchString(sessionID) {
		writeError(w, http.StatusNotFound, "not_found", "会话不存在")
		return
	}
	publishedRunStart := false
	defer func() {
		if publishedRunStart && s.cfg.Events != nil {
			s.cfg.Events.Publish("run_finished", map[string]any{"sessionId": sessionID, "source": "desktop"})
		}
	}()
	defer func() {
		if s.cfg.Steer != nil {
			s.cfg.Steer.ClearSession(userID, sessionID)
		}
	}()
	release, acquired := s.turns.tryAcquire(userID, sessionID)
	if !acquired {
		writeError(w, http.StatusConflict, "session_busy", "会话正在处理另一项请求")
		return
	}
	defer release()
	stored, err := s.storedSession(request.Context(), userID, sessionID)
	if err != nil {
		s.writeSessionLookupError(w, "rename session lookup", err)
		return
	}
	event := session.NewEvent(request.Context(), "metadata-"+platform.NewUUID(request.Context()))
	event.Author = "system"
	event.LLMResponse = model.LLMResponse{}
	event.Actions.StateDelta[sessionTitleKey] = title
	if err := s.cfg.Sessions.AppendEvent(request.Context(), stored, event); err != nil {
		s.internalError(w, "rename session", err)
		return
	}
	updated, err := s.storedSession(request.Context(), userID, stored.ID())
	if err != nil {
		s.internalError(w, "reload renamed session", err)
		return
	}
	if s.cfg.Events != nil {
		s.cfg.Events.Publish("session_title_updated", map[string]any{"sessionId": sessionID, "title": title})
	}
	writeJSON(w, http.StatusOK, map[string]any{"session": sessionSummary(updated)})
}

func (s *Server) deleteSession(w http.ResponseWriter, request *http.Request) {
	userID, ok := s.userID(w, request)
	if !ok {
		return
	}
	sessionID := request.PathValue("sessionID")
	if !safeIdentity.MatchString(sessionID) {
		writeError(w, http.StatusNotFound, "not_found", "会话不存在")
		return
	}
	publishedRunStart := false
	defer func() {
		if publishedRunStart && s.cfg.Events != nil {
			s.cfg.Events.Publish("run_finished", map[string]any{"sessionId": sessionID, "source": "desktop"})
		}
	}()
	defer func() {
		if s.cfg.Steer != nil {
			s.cfg.Steer.ClearSession(userID, sessionID)
		}
	}()
	release, acquired := s.turns.tryAcquire(userID, sessionID)
	if !acquired {
		writeError(w, http.StatusConflict, "session_busy", "会话正在处理另一项请求")
		return
	}
	defer release()
	stored, lookupErr := s.storedSession(request.Context(), userID, sessionID)
	if lookupErr != nil {
		s.writeSessionLookupError(w, "delete session lookup", lookupErr)
		return
	}
	files := s.workFiles(request.Context(), userID)
	_ = files.Catalog(stored)
	for event := range stored.Events().All() {
		if err := files.Confirm(event); err != nil {
			s.cfg.Logger.Warn("artifact unavailable before chat deletion", "event", event.ID)
		}
	}
	var err error
	if s.cfg.Memories != nil && usermemory.Eligible(userID) {
		err = s.cfg.Memories.DeleteSession(request.Context(), userID, sessionID)
	} else {
		err = s.cfg.Sessions.Delete(request.Context(), &session.DeleteRequest{AppName: s.cfg.AppName, UserID: userID, SessionID: sessionID})
	}
	if err != nil {
		s.internalError(w, "delete session", err)
		return
	}
	if s.cfg.BrowserSessions != nil {
		s.cfg.BrowserSessions.CloseSession(userID, sessionID)
	}
	if s.cfg.Events != nil {
		s.cfg.Events.Publish("session_deleted", map[string]any{"sessionId": sessionID})
	}
	w.WriteHeader(http.StatusNoContent)
}

// sessionRunning includes runs started by Feishu and scheduled tasks.
func (s *Server) sessionRunning(userID, sessionID string) bool {
	if guard, ok := s.cfg.Sessions.(interface {
		RunActive(string, string, string) bool
	}); ok {
		return guard.RunActive(s.cfg.AppName, userID, sessionID)
	}
	return s.runs.running(userID, sessionID)
}

// ObserveExternalRun records a channel-owned run (Feishu or a scheduled task)
// into the same cursor buffer that GET /run_events serves. HTTP runs already
// append through runSSE; channel runs otherwise only reserve the session lock,
// leaving /run_events with running=true and an empty event list.
// ADK's Agent runner path persists the user message before invoking the agent
// without yielding it; ObserveExternalRun backfills that real persisted user
// event (matching InvocationID, preserving its durable ID for client dedup) on
// the first model event so clients already viewing the session see the prompt.
// release drops the buffer when the run ends; subsequent append calls become
// no-ops and cannot pollute a later run on the same session.
func (s *Server) ObserveExternalRun(userID, sessionID string, cancel context.CancelFunc) (func(*session.Event), func()) {
	if s == nil {
		return func(*session.Event) {}, func() {}
	}
	if cancel == nil {
		cancel = func() {}
	}
	unregister, appendView := s.runs.registerStream(userID, sessionID, cancel)
	projection := s.projector()
	var projectMu sync.Mutex
	seenUserInvocations := make(map[string]struct{})
	appendProjected := func(event *session.Event) {
		if event == nil || isInternalEvent(event) {
			return
		}
		view := projection.project(event)
		projectWork(s.workFiles(WithAuthScope(context.Background(), ScopeRemoteClient), userID), event, &view)
		if len(view.Parts) == 0 && view.Error == nil && view.Usage == nil && !view.Reset {
			return
		}
		appendView(view)
	}
	appendEvent := func(event *session.Event) {
		if event == nil || isInternalEvent(event) {
			return
		}
		projectMu.Lock()
		defer projectMu.Unlock()
		if invID := event.InvocationID; invID != "" {
			if event.Author == "user" {
				seenUserInvocations[invID] = struct{}{}
			} else if _, seen := seenUserInvocations[invID]; !seen {
				seenUserInvocations[invID] = struct{}{}
				if userEvent := s.findInvocationUserEvent(userID, sessionID, invID); userEvent != nil {
					appendProjected(userEvent)
				}
			}
		}
		appendProjected(event)
	}
	return appendEvent, unregister
}

func (s *Server) findInvocationUserEvent(userID, sessionID, invocationID string) *session.Event {
	if s == nil || s.cfg.Sessions == nil || invocationID == "" {
		return nil
	}
	ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
	defer cancel()
	resp, err := s.cfg.Sessions.Get(ctx, &session.GetRequest{
		AppName:         s.cfg.AppName,
		UserID:          userID,
		SessionID:       sessionID,
		NumRecentEvents: 4,
	})
	if err != nil || resp == nil || resp.Session == nil {
		return nil
	}
	events := resp.Session.Events()
	for i := events.Len() - 1; i >= 0; i-- {
		ev := events.At(i)
		if ev != nil && ev.Author == "user" && !isCompactionEvent(ev) && ev.InvocationID == invocationID {
			return ev
		}
	}
	return nil
}

// steerRun queues a live mid-run guidance message for an active session and
// immediately interrupts the in-flight turn (running tools or model stream)
// so the steering message is persisted visibly into the conversation and
// processed right away.
func (s *Server) steerRun(w http.ResponseWriter, request *http.Request) {
	userID, ok := s.userID(w, request)
	if !ok {
		return
	}
	sessionID := request.PathValue("sessionID")
	if !safeIdentity.MatchString(sessionID) {
		writeError(w, http.StatusNotFound, "not_found", "会话不存在")
		return
	}
	if s.cfg.Steer == nil {
		writeError(w, http.StatusServiceUnavailable, "unavailable", "当前服务不支持实时引导")
		return
	}
	var input struct {
		Message string `json:"message"`
	}
	if err := decodeJSON(request.Body, maxMessageBytes+1024, &input); err != nil {
		writeError(w, http.StatusBadRequest, "invalid_argument", "请求格式无效")
		return
	}
	message := strings.TrimSpace(input.Message)
	if message == "" || len(message) > maxMessageBytes {
		writeError(w, http.StatusBadRequest, "invalid_argument", "引导内容不能为空且不能超过 64 KiB")
		return
	}
	switch strings.Fields(message)[0] {
	case "/plan", "/approve", "/keep":
		writeError(w, 400, "invalid_work_command", "方案命令不能作为实时引导，请单独发送")
		return
	}
	if !s.sessionRunning(userID, sessionID) {
		writeError(w, http.StatusConflict, "not_running", "当前会话未在运行")
		return
	}
	msg, err := s.cfg.Steer.Enqueue(userID, sessionID, message)
	if err != nil {
		switch {
		case errors.Is(err, hitl.ErrSteerFull):
			writeError(w, http.StatusTooManyRequests, "too_many_requests", "待注入引导指令过多，请稍候")
		default:
			writeError(w, http.StatusBadRequest, "invalid_argument", err.Error())
		}
		return
	}
	s.runs.interruptTurn(userID, sessionID, hitl.ErrSteerInterrupted)
	writeJSON(w, http.StatusAccepted, map[string]any{"steer": msg})
}

// cancelRun stops the active run of one session, if any. It is idempotent:
// the client's stop button may arrive after the run already finished, so a
// missing run is still a 204.
func (s *Server) cancelRun(w http.ResponseWriter, request *http.Request) {
	userID, ok := s.userID(w, request)
	if !ok {
		return
	}
	sessionID := request.PathValue("sessionID")
	if !safeIdentity.MatchString(sessionID) {
		writeError(w, http.StatusNotFound, "not_found", "会话不存在")
		return
	}
	if s.cfg.Steer != nil {
		s.cfg.Steer.ClearSession(userID, sessionID)
	}
	if guard, ok := s.cfg.Sessions.(interface {
		CancelRun(string, string, string) bool
	}); ok {
		guard.CancelRun(s.cfg.AppName, userID, sessionID)
	} else {
		s.runs.cancel(userID, sessionID)
	}
	w.WriteHeader(http.StatusNoContent)
}

// closeInterruptedToolCalls must run while this request holds the session's run
// reservation. Failure only leaves ADK to drop the open calls per prompt.
func (s *Server) closeInterruptedToolCalls(ctx context.Context, userID, sessionID string) {
	ctx, cancel := context.WithTimeout(context.WithoutCancel(ctx), 10*time.Second)
	defer cancel()
	closed, err := tukeruntime.CloseInterruptedToolCalls(ctx, s.cfg.Sessions, s.cfg.AppName, userID, sessionID)
	if err != nil {
		s.cfg.Logger.WarnContext(ctx, "close interrupted tool calls", "session_id", sessionID, "error", err)
		return
	}
	if closed > 0 {
		s.cfg.Logger.InfoContext(ctx, "closed interrupted tool calls", "session_id", sessionID, "calls", closed)
	}
}

func (s *Server) closeSteerInterruptedToolCalls(ctx context.Context, userID, sessionID string, overrides map[string]map[string]any) *session.Event {
	ctx, cancel := context.WithTimeout(context.WithoutCancel(ctx), 10*time.Second)
	defer cancel()
	ev, closed, err := tukeruntime.CloseInterruptedToolCallsEvent(
		ctx,
		s.cfg.Sessions,
		s.cfg.AppName,
		userID,
		sessionID,
		tukeruntime.SteerInterruptedToolCallMessage,
		map[string]any{"error_code": "cancelled", "interrupted_by": "steer"},
		overrides,
	)
	if err != nil {
		s.cfg.Logger.WarnContext(ctx, "close steer-interrupted tool calls", "session_id", sessionID, "error", err)
		return nil
	}
	if closed > 0 {
		s.cfg.Logger.InfoContext(ctx, "closed steer-interrupted tool calls", "session_id", sessionID, "calls", closed)
	}
	return ev
}

func (s *Server) runSSE(w http.ResponseWriter, request *http.Request) {
	userID, ok := s.userID(w, request)
	if !ok {
		return
	}
	var input struct {
		SessionID string     `json:"sessionId"`
		ProjectID string     `json:"projectId"`
		Message   string     `json:"message"`
		Model     string     `json:"model,omitempty"`
		ChatModel *ChatModel `json:"chatModel,omitempty"`
		Images    []struct {
			Name     string `json:"name"`
			MIMEType string `json:"mimeType"`
			Data     string `json:"data"`
			URL      string `json:"url"`
		} `json:"images,omitempty"`
		Files []struct {
			Name     string `json:"name"`
			MIMEType string `json:"mimeType"`
			URL      string `json:"url"`
		} `json:"files,omitempty"`
	}
	if err := decodeJSON(request.Body, maxRunRequestBytes, &input); err != nil {
		writeError(w, http.StatusBadRequest, "invalid_argument", "请求格式无效")
		return
	}
	message := strings.TrimSpace(input.Message)
	if (message == "" && len(input.Images) == 0 && len(input.Files) == 0) || len(message) > maxMessageBytes ||
		len(input.Images) > maxImagesPerTurn || len(input.Files) > maxFilesPerTurn || len(input.Images)+len(input.Files) > maxAttachmentsTurn {
		writeError(w, http.StatusBadRequest, "invalid_argument", "消息不能为空且不能超过 64 KiB")
		return
	}
	isNew := strings.TrimSpace(input.SessionID) == ""
	sessionID := strings.TrimSpace(input.SessionID)
	if isNew {
		sessionID = platform.NewUUID(request.Context())
	} else if !safeIdentity.MatchString(sessionID) {
		writeError(w, http.StatusNotFound, "not_found", "会话不存在")
		return
	}
	publishedRunStart := false
	defer func() {
		if publishedRunStart && s.cfg.Events != nil {
			s.cfg.Events.Publish("run_finished", map[string]any{"sessionId": sessionID, "source": "desktop"})
		}
	}()
	defer func() {
		if s.cfg.Steer != nil {
			s.cfg.Steer.ClearSession(userID, sessionID)
		}
	}()
	release, acquired := s.turns.tryAcquire(userID, sessionID)
	if !acquired {
		writeError(w, http.StatusConflict, "session_busy", "会话正在处理另一条消息")
		return
	}
	defer release()
	runContext, cancel := context.WithCancel(context.WithoutCancel(request.Context()))
	defer cancel()
	stopDaemonCancel := context.AfterFunc(s.cfg.DaemonContext, cancel)
	defer stopDaemonCancel()
	runContext = hitl.WithMode(runContext, hitl.ModeInteractive)
	if guard, ok := s.cfg.Sessions.(interface {
		AcquireRun(string, string, string, context.CancelFunc) (func(), bool)
	}); ok {
		releaseRun, acquired := guard.AcquireRun(s.cfg.AppName, userID, sessionID, cancel)
		if !acquired {
			writeError(w, http.StatusConflict, "session_busy", "会话正在处理另一条消息")
			return
		}
		defer releaseRun()
	}
	if !isNew {
		s.closeInterruptedToolCalls(request.Context(), userID, sessionID)
	}
	defer func() {
		if runContext.Err() != nil {
			s.closeInterruptedToolCalls(runContext, userID, sessionID)
		}
	}()
	var existingSession session.Session
	if !isNew {
		stored, lookupErr := s.storedSession(request.Context(), userID, sessionID)
		if lookupErr != nil {
			s.writeSessionLookupError(w, "run session lookup", lookupErr)
			return
		}
		existingSession = stored
	}
	if fields := strings.Fields(message); len(fields) > 0 && fields[0] == "/keep" {
		if isNew || len(fields) > 2 || len(input.Images)+len(input.Files) > 0 {
			writeError(w, 400, "invalid_work_command", "无效的退出请求")
			return
		}
		ticket := ""
		if len(fields) == 2 {
			ticket = fields[1]
		}
		delta, err := s.workFiles(request.Context(), userID).ChangeMode(existingSession, "auto", ticket)
		if err != nil {
			writeError(w, 409, "invalid_work_command", err.Error())
			return
		}
		flusher, ok := w.(http.Flusher)
		if !ok {
			writeError(w, 500, "stream_error", "无法发送事件")
			return
		}
		view, err := s.persistMode(request.Context(), existingSession, "auto", delta)
		if err != nil {
			s.internalError(w, "exit plan", err)
			return
		}
		w.Header().Set("Content-Type", "text/event-stream; charset=utf-8")
		stream := &sseStreamWriter{w: w, flusher: flusher, timeout: s.cfg.SSEWriteTimeout}
		defer stream.close()
		_ = stream.writeEvent("session", map[string]any{"sessionId": sessionID})
		_ = stream.writeEvent("event", view)
		_ = stream.writeFinalEvent("done", map[string]any{"sessionId": sessionID, "status": "completed"})
		return
	}
	projectID := strings.TrimSpace(input.ProjectID)
	roots := []string{s.cfg.WorkspaceDir}
	if isNew && projectID != "" {
		if s.cfg.Projects == nil {
			writeError(w, 503, "unavailable", "Project 服务未启用")
			return
		}
		p, err := s.cfg.Projects.Get(request.Context(), userID, projectID)
		if err != nil {
			writeError(w, 404, "not_found", "Project 不存在")
			return
		}
		roots = p.Roots
		if _, err := workspace.NormalizeRoots(roots, s.cfg.WorkspaceLoader.Denied); err != nil {
			writeError(w, 400, "invalid_workspace", err.Error())
			return
		}
	} else if existingSession != nil {
		bound := workspace.SessionProject(existingSession.State())
		if projectID != "" && projectID != bound {
			writeError(w, 409, "project_locked", "任务开始后不能切换 Project")
			return
		}
	}
	requestedModel := strings.TrimSpace(input.Model)
	selectedModel := ""
	if isNew {
		selectedModel = requestedModel
		if selectedModel == "" {
			selectedModel = s.defaultModel()
		}
		if _, supported := s.cfg.Runtimes[selectedModel]; !supported {
			writeError(w, http.StatusBadRequest, "invalid_argument", "不支持的模型")
			return
		}
	} else {
		selectedModel = s.sessionModel(existingSession)
		if requestedModel != "" && requestedModel != selectedModel {
			writeError(w, http.StatusConflict, "model_locked", "对话开始后不能修改模型提供商")
			return
		}
		if _, supported := s.cfg.Runtimes[selectedModel]; !supported {
			writeError(w, http.StatusConflict, "model_unavailable", "该会话使用的模型已下线，无法继续对话，请新建会话")
			return
		}
	}
	if len(s.cfg.Runtimes) == 0 {
		writeError(w, http.StatusBadRequest, "no_models_configured", "尚未配置模型凭据，请先在设置中配置 DeepSeek、OpenAI、Grok 或 GCP Gemini")
		return
	}
	modelRuntime := s.cfg.Runtimes[selectedModel]
	previous := SessionChatModel(existingSession)
	choice := previous
	if input.ChatModel != nil {
		if AuthScopeFromContext(request.Context()) != ScopeLocalAdmin {
			writeError(w, http.StatusForbidden, "forbidden", "仅允许在本机桌面端切换对话模型")
			return
		}
		choice = *input.ChatModel
	}
	if !choice.valid(runContext, modelRuntime.MainLLM) {
		writeError(w, http.StatusBadRequest, "invalid_argument", "当前提供商不支持该模型或思考强度，请重新选择或恢复默认")
		return
	}
	if choice.ID != "" {
		runContext = modelRuntime.MainLLM.WithTurnModel(runContext, choice.ID, choice.ThinkingLevel)
	}
	if (len(input.Images) > 0 && !modelSupportsImages(selectedModel)) || (len(input.Files) > 0 && !modelSupportsFiles(selectedModel)) {
		writeError(w, http.StatusBadRequest, "unsupported_capability", "当前模型不支持附件输入")
		return
	}
	imageParts := make([]*genai.Part, 0, len(input.Images))
	if len(input.Images) > 0 {
		var totalBytes int64
		for _, image := range input.Images {
			mimeType := strings.TrimSpace(image.MIMEType)
			switch mimeType {
			case "image/jpeg", "image/png", "image/webp", "image/gif":
			default:
				writeError(w, http.StatusBadRequest, "invalid_argument", "仅支持 JPEG、PNG、WebP 或 GIF 图片")
				return
			}
			name := strings.TrimSpace(image.Name)
			if name == "" || len(name) > 200 {
				name = "image"
			}
			imageURL := strings.TrimSpace(image.URL)
			var imageData []byte
			var imageSize int64
			var storedURI string
			if imageURL != "" {
				if image.Data != "" || s.cfg.Media == nil {
					writeError(w, http.StatusBadRequest, "invalid_argument", "图片 URL 无效")
					return
				}
				mediaID, ok := localmedia.ParseReference(imageURL)
				if !ok {
					writeError(w, http.StatusBadRequest, "invalid_argument", "图片引用无效，请先通过本地媒体接口上传")
					return
				}
				obj, statErr := s.cfg.Media.Stat(request.Context(), mediaID)
				if statErr != nil {
					writeError(w, http.StatusBadRequest, "invalid_argument", fmt.Sprintf("图片 %s：本地媒体不存在", name))
					return
				}
				metadata := imageMetadata{MIMEType: obj.MIMEType, Size: obj.Size, Width: obj.Width, Height: obj.Height}
				if validationErr := validateImageMetadata(metadata, mimeType, maxImageDimension(selectedModel)); validationErr != nil {
					writeError(w, http.StatusBadRequest, "invalid_argument", fmt.Sprintf("图片 %s：%s", name, validationErr))
					return
				}
				imageSize = obj.Size
				storedURI = obj.URI
			} else {
				decoded, decodeErr := base64.StdEncoding.DecodeString(image.Data)
				if decodeErr != nil || len(decoded) == 0 || len(decoded) > maxImageBytes {
					writeError(w, http.StatusBadRequest, "invalid_argument", "图片 Base64 无效或超过 10 MiB")
					return
				}
				imageData = decoded
				if _, validationErr := validateImageBytes(imageData, mimeType, maxImageDimension(selectedModel)); validationErr != nil {
					writeError(w, http.StatusBadRequest, "invalid_argument", fmt.Sprintf("图片 %s：%s", name, validationErr))
					return
				}
				imageSize = int64(len(imageData))
				if s.cfg.Media != nil {
					if saved, saveErr := s.cfg.Media.Save(request.Context(), imageData, mimeType, name); saveErr == nil {
						storedURI = saved.URI
					}
				}
			}
			totalBytes += imageSize
			if totalBytes > maxImageTotalBytes {
				writeError(w, http.StatusBadRequest, "invalid_argument", "图片内容无效或总大小超过 20 MiB")
				return
			}
			if storedURI != "" {
				imageParts = append(imageParts, &genai.Part{FileData: &genai.FileData{
					FileURI: storedURI, MIMEType: mimeType, DisplayName: name,
				}})
			} else {
				imageParts = append(imageParts, &genai.Part{InlineData: &genai.Blob{
					Data: imageData, MIMEType: mimeType, DisplayName: name,
				}})
			}
		}
	}
	fileParts := make([]*genai.Part, 0, len(input.Files))
	for _, file := range input.Files {
		name := strings.TrimSpace(file.Name)
		mimeType := strings.TrimSpace(file.MIMEType)
		if !supportedDocument(name, mimeType) {
			writeError(w, http.StatusBadRequest, "invalid_argument", "仅支持 PDF、TXT/Markdown、JSON、CSV/TSV、HTML/XML/YAML 和常见代码文件")
			return
		}
		fileURL := strings.TrimSpace(file.URL)
		if s.cfg.Media == nil {
			writeError(w, http.StatusBadRequest, "invalid_argument", "本地媒体存储未启用")
			return
		}
		mediaID, ok := localmedia.ParseReference(fileURL)
		if !ok {
			writeError(w, http.StatusBadRequest, "invalid_argument", "文件引用无效，请先通过本地媒体接口上传")
			return
		}
		obj, statErr := s.cfg.Media.Stat(request.Context(), mediaID)
		if statErr != nil {
			writeError(w, http.StatusBadRequest, "invalid_argument", "本地文件不存在")
			return
		}
		fileParts = append(fileParts, &genai.Part{FileData: &genai.FileData{
			FileURI: obj.URI, MIMEType: mimeType, DisplayName: name,
		}})
	}
	releaseRun, retryAfter, admitted := s.admit.tryAcquire(time.Now())
	if !admitted {
		seconds := int64((retryAfter + time.Second - 1) / time.Second)
		w.Header().Set("Retry-After", strconv.FormatInt(seconds, 10))
		writeJSON(w, http.StatusTooManyRequests, ErrorView{
			Code: "rate_limited", Message: "Agent 当前请求过多，请稍后重试", Retryable: true,
		})
		return
	}
	defer releaseRun()

	flusher, ok := w.(http.Flusher)
	if !ok {
		writeError(w, http.StatusInternalServerError, "unavailable", "当前服务器不支持流式响应")
		return
	}
	title := deriveTitle(message)
	if message == "" {
		if len(input.Files) > 0 {
			title = "文件分析"
		} else {
			title = "图片分析"
		}
	}
	if existingSession != nil {
		title = sessionSummary(existingSession).Title
	}
	runContext, workDelta, workErr := s.workFiles(request.Context(), userID).Begin(runContext, existingSession, message)
	if workErr != nil {
		writeError(w, 400, "invalid_work_command", workErr.Error())
		return
	}
	initialState := map[string]any{
		sessionTitleKey: title, sessionModelKey: selectedModel,
		workspace.ProjectKey: projectID, workspace.RootsKey: roots,
		"createdAt": time.Now().UTC().Format(time.RFC3339Nano),
	}
	if modelRuntime.MainLLM != nil {
		initialState["lastChatModel"] = cmp.Or(choice.ID, modelRuntime.MainLLM.DefaultModel)
	}
	if isNew && choice.ID != "" {
		maps.Copy(initialState, choice.stateDelta())
	}
	precreated := false
	if isNew && s.cfg.Sessions != nil {
		// Persist the new session before exposing sessionId over SSE so immediate
		// follow-up calls (workspace context, git status, session list) never race
		// with Runner.Run's lazy AutoCreateSession.
		if _, createErr := s.cfg.Sessions.Create(runContext, &session.CreateRequest{
			AppName: s.cfg.AppName, UserID: userID, SessionID: sessionID, State: initialState,
		}); createErr != nil {
			s.internalError(w, "create session", createErr)
			return
		}
		precreated = true
	}
	w.Header().Set("Content-Type", "text/event-stream; charset=utf-8")
	w.Header().Set("Cache-Control", "no-cache, no-transform")
	w.Header().Set("Connection", "keep-alive")
	w.WriteHeader(http.StatusOK)
	stream := &sseStreamWriter{w: w, flusher: flusher, timeout: s.cfg.SSEWriteTimeout}
	defer stream.close()

	// The run is detached from the request context: a client that backgrounds
	// the app or loses connectivity must not kill the in-flight answer. The ADK
	// session service persists every event, so the client can realign through
	// getSession later. Runs last until completion, error, or explicit cancellation
	// through the cancel endpoint. Register before exposing the
	// session ID so an immediate reconnect cannot briefly observe running=false.

	unregister := s.runs.register(userID, sessionID, cancel)
	defer unregister()
	if s.cfg.Events != nil {
		publishedRunStart = true
		s.cfg.Events.Publish("run_started", map[string]any{"sessionId": sessionID, "source": "desktop"})
	}
	if err := stream.writeEvent("session", map[string]any{
		"sessionId": sessionID, "title": title, "isNew": isNew, "model": selectedModel,
	}); err != nil {
		return
	}
	var titleDone <-chan struct{}
	if isNew && modelRuntime.TitleGenerator != nil && len([]rune(compactText(message, maxMessageBytes))) >= titleGenerationMinRunes {
		titleDone = s.startAsyncTitleRewrite(userID, sessionID, title, modelRuntime.TitleGenerator, message, stream)
	}
	runInfo := telemetry.RunInfo{
		AppName: s.cfg.AppName, AgentName: s.cfg.AgentName,
		UserID: userID, SessionID: sessionID, System: modelRuntime.ModelSystem,
	}
	runContext, runSpans := telemetry.StartRunSpans(telemetry.ContextWithRunInfo(runContext, runInfo), runInfo, message)
	var runTokens int64
	var runOutput string
	var runErr error
	defer func() { runSpans.End(runTokens, runOutput, runErr) }()
	options := []runner.RunOption{runner.WithYieldUserMessage()}
	llm := modelRuntime.MainLLM
	projection := s.projector()
	var rejection adkbridge.SwitchRejection
	if len(workDelta) > 0 {
		options = append(options, runner.WithStateDelta(workDelta))
	}
	if isNew && !precreated {
		maps.Copy(initialState, workDelta)
		options = append(options, runner.WithStateDelta(initialState))
	}
	if llm != nil && llm.ContextEstimator != nil {
		target := cmp.Or(choice.ID, llm.DefaultModel)
		last := ""
		if existingSession != nil {
			v, _ := existingSession.State().Get("lastChatModel")
			last, _ = v.(string)
		}
		old := cmp.Or(previous.ID, last, llm.DefaultModel)
		catalog := s.cfg.ModelCatalogs.runtimeCatalog(runContext, modelRuntime)
		budget := adkbridge.TurnBudget{Limits: catalog.limitsFor(modelRuntime, target), PreviousModel: old, PreviousLimits: catalog.limitsFor(modelRuntime, old), Rejection: &rejection}
		if !isNew && (choice != previous || last != target) {
			delta := choice.stateDelta()
			maps.Copy(delta, workDelta)
			delta[sessionModelKey] = selectedModel
			delta["lastChatModel"] = target
			if budget.Limits.HasInputBudget() && old != target {
				var pending *tukeruntime.PendingInput
				runContext, pending = tukeruntime.StageInput(runContext, sessionID)
				options = nil // Publish the user event only after its atomic write with the selection.
				budget.AcceptSwitch = func(ic agent.InvocationContext) error {
					ev, err := pending.Commit(ic, s.cfg.Sessions, delta)
					if err != nil {
						return err
					}
					view := projection.project(ev)
					s.runs.appendEvent(userID, sessionID, view)
					if !stream.isGone() {
						_ = stream.writeEvent("event", view)
					}
					return nil
				}
			} else {
				options = append(options, runner.WithStateDelta(delta))
			}
		}
		runContext = llm.WithTurnBudget(runContext, budget)
	} else if !isNew && choice != previous {
		delta := choice.stateDelta()
		maps.Copy(delta, workDelta)
		options = append(options, runner.WithStateDelta(delta))
	}
	content := genai.NewContentFromText(message, genai.RoleUser)
	content.Parts = append(content.Parts, imageParts...)
	content.Parts = append(content.Parts, fileParts...)
	// clientGone flips when the SSE connection breaks. The loop keeps draining
	// the runner's event iterator regardless: abandoning it would strand the
	// runner goroutine, drop persisted events, and hold the turn lock.
	stopKeepalive := stream.startKeepalive(s.cfg.SSEKeepaliveInterval)
	defer stopKeepalive()

	currentContent := content
	currentOptions := options
	turnIdx := 0
	for {
		turnCtx, turnCancel := context.WithCancelCause(hitl.WithTurnInterruptSteer(runContext))
		s.runs.setTurnCancel(userID, sessionID, turnCancel)
		if turnIdx > 0 && s.cfg.Steer != nil {
			if extra := s.cfg.Steer.Drain(userID, sessionID, "main"); len(extra) > 0 {
				var merged []string
				for _, p := range currentContent.Parts {
					if p != nil && p.Text != "" {
						merged = append(merged, p.Text)
					}
				}
				for _, item := range extra {
					merged = append(merged, item.Text)
				}
				currentContent = genai.NewContentFromText(strings.Join(merged, "\n\n"), genai.RoleUser)
			}
		}
		events := modelRuntime.Runner.Run(turnCtx, userID, sessionID, currentContent, agent.RunConfig{
			StreamingMode: agent.StreamingModeSSE, MaxLLMCalls: defaultMainTurnMaxLLMCalls,
		}, currentOptions...)
		openPartials := make(map[string]EventView)
		turnInterruptedBySteer := false
		sawAnyEvent := false
		for event, err := range events {
			if err != nil {
				if runContext.Err() == nil && errors.Is(context.Cause(turnCtx), hitl.ErrSteerInterrupted) {
					turnInterruptedBySteer = true
					break
				}
				s.runs.setTurnCancel(userID, sessionID, nil)
				turnCancel(nil)
				runErr = err
				view := classifyError(err)
				if view.Code == string(contracts.ErrModelSwitchContext) {
					view.PreviousThinkingLevel = string(cmp.Or(previous.ThinkingLevel, llm.Thinking.Level))
					view.PreviousModel = rejection.Previous
					view.TargetModel = rejection.Target
					view.EstimatedInputTokens = rejection.Estimated
					view.MaxInputTokens = rejection.Limit
				}
				s.cfg.Logger.ErrorContext(runContext, "Agent run failed",
					"session_id", sessionID,
					"error_code", view.Code,
					"retryable", view.Retryable,
					"error", err,
				)
				stopKeepalive()
				if stream.isGone() {
					return
				}
				_ = stream.writeFinalEvent("error", view)
				return
			}
			if event != nil {
				sawAnyEvent = true
				if usage := event.UsageMetadata; usage != nil {
					runTokens += int64(usage.TotalTokenCount)
				}
				if !event.Partial && event.Content != nil && event.Content.Role == genai.RoleModel {
					runOutput = finalAnswerText(event.Content)
				}
			}
			if event == nil || isInternalEvent(event) {
				continue
			}
			view := projection.project(event)
			projectWork(s.workFiles(request.Context(), userID), event, &view)
			if len(view.Parts) == 0 && view.Error == nil && view.Usage == nil && !view.Reset {
				continue
			}
			respKey := view.ResponseID
			if respKey == "" {
				respKey = view.InvocationID + "|" + view.Author
			}
			if view.Partial {
				if view.Reset {
					delete(openPartials, respKey)
				} else {
					openPartials[respKey] = view
				}
			} else {
				delete(openPartials, respKey)
			}
			s.runs.appendEvent(userID, sessionID, view)
			if !stream.isGone() {
				_ = stream.writeEvent("event", view)
			}
			if event.Author == "user" && !event.Partial && s.cfg.Steer != nil && len(s.cfg.Steer.Pending(userID, sessionID)) > 0 {
				turnCancel(hitl.ErrSteerInterrupted)
			}
		}
		s.runs.setTurnCancel(userID, sessionID, nil)
		if !turnInterruptedBySteer && runContext.Err() == nil && errors.Is(context.Cause(turnCtx), hitl.ErrSteerInterrupted) {
			turnInterruptedBySteer = true
		}
		turnCancel(nil)
		if runContext.Err() != nil || s.cfg.Steer == nil {
			break
		}
		if turnInterruptedBySteer {
			for _, partialView := range openPartials {
				resetView := EventView{
					ID:           "reset-" + platform.NewUUID(runContext),
					ResponseID:   partialView.ResponseID,
					InvocationID: partialView.InvocationID,
					Author:       partialView.Author,
					Partial:      true,
					Reset:        true,
					Timestamp:    time.Now().UTC().Format(time.RFC3339Nano),
					Parts:        []EventPart{},
				}
				s.runs.appendEvent(userID, sessionID, resetView)
				if !stream.isGone() {
					_ = stream.writeEvent("event", resetView)
				}
			}
			if closedEvent := s.closeSteerInterruptedToolCalls(runContext, userID, sessionID, hitl.TakeTurnToolResults(turnCtx)); closedEvent != nil {
				closedView := projection.project(closedEvent)
				if len(closedView.Parts) > 0 {
					s.runs.appendEvent(userID, sessionID, closedView)
					if !stream.isGone() {
						_ = stream.writeEvent("event", closedView)
					}
				}
			}
		}
		followups := s.cfg.Steer.Drain(userID, sessionID, "main")
		if len(followups) == 0 {
			break
		}
		parts := make([]string, 0, len(followups))
		for _, item := range followups {
			parts = append(parts, item.Text)
		}
		currentOptions = []runner.RunOption{runner.WithYieldUserMessage()}
		if turnInterruptedBySteer && !sawAnyEvent {
			// Keep user parts when steer interrupts the turn before it can persist them.
			cloned := &genai.Content{Role: genai.RoleUser, Parts: append([]*genai.Part(nil), currentContent.Parts...)}
			cloned.Parts = append(cloned.Parts, genai.NewPartFromText(strings.Join(parts, "\n\n")))
			currentContent = cloned
			if turnIdx == 0 {
				currentOptions = options
			}
		} else {
			currentContent = genai.NewContentFromText(strings.Join(parts, "\n\n"), genai.RoleUser)
		}
		turnIdx++
	}
	stopKeepalive()
	s.waitForAsyncTitle(titleDone, titleApplyWait)
	if !stream.isGone() {
		_ = stream.writeFinalEvent("done", map[string]any{"sessionId": sessionID, "status": "completed"})
	}
}

// listModels reports the conversation providers this process serves, in
// presentation order, so downstream BFFs and clients never hardcode the
// catalog. It is not user-specific: internal authentication still applies,
// but no user header is required.
func (s *Server) listModels(w http.ResponseWriter, r *http.Request) {
	names := s.cfg.Models
	if len(names) == 0 {
		names = make([]string, 0, len(s.cfg.Runtimes))
		for name := range s.cfg.Runtimes {
			names = append(names, name)
		}
		sort.Strings(names)
	}
	models := make([]map[string]any, 0, len(names))
	for _, name := range names {
		entry := map[string]any{
			"name":           name,
			"supportsImages": modelSupportsImages(name),
			"supportsFiles":  modelSupportsFiles(name),
		}
		if llm := s.cfg.Runtimes[name].MainLLM; llm != nil && AuthScopeFromContext(r.Context()) == ScopeLocalAdmin {
			entry["chatModel"] = s.chatModelView(r.Context(), llm, ChatModel{llm.DefaultModel, llm.Thinking.Level})
		}
		models = append(models, entry)
	}
	writeJSON(w, http.StatusOK, map[string]any{
		"defaultModel": s.defaultModel(),
		"models":       models,
	})
}

func modelSupportsImages(model string) bool {
	switch model {
	case "openai", "grok", "deepseek", "gemini":
		return true
	default:
		return false
	}
}

func modelSupportsFiles(model string) bool {
	return model == "openai" || model == "gemini"
}

func supportedDocument(name, mimeType string) bool {
	if name == "" || len(name) > 200 {
		return false
	}
	extension := strings.ToLower(filepath.Ext(name))
	expected, ok := documentContentTypes[extension]
	return ok && expected == mimeType
}

var documentContentTypes = map[string]string{
	".pdf": "application/pdf", ".md": "text/markdown", ".markdown": "text/markdown",
	".csv": "text/csv", ".tsv": "text/tsv", ".json": "application/json",
	".xml": "text/xml", ".html": "text/html", ".htm": "text/html",
	".yaml": "application/yaml", ".yml": "application/yaml",
	".txt": "text/plain", ".text": "text/plain", ".log": "text/plain", ".conf": "text/plain",
	".ini": "text/plain", ".toml": "text/plain", ".c": "text/plain", ".cc": "text/plain",
	".cpp": "text/plain", ".cxx": "text/plain", ".h": "text/plain", ".hpp": "text/plain",
	".java": "text/plain", ".kt": "text/plain", ".kts": "text/plain", ".go": "text/plain",
	".rs": "text/plain", ".py": "text/plain", ".rb": "text/plain", ".php": "text/plain",
	".swift": "text/plain", ".dart": "text/plain", ".lua": "text/plain", ".r": "text/plain",
	".js": "text/plain", ".mjs": "text/plain", ".jsx": "text/plain", ".ts": "text/plain",
	".tsx": "text/plain", ".css": "text/plain", ".sql": "text/plain", ".sh": "text/plain",
	".bash": "text/plain", ".zsh": "text/plain", ".ps1": "text/plain", ".tex": "text/plain",
}

// titleApplyWait bounds how long a fast finished run waits for an in-flight
// async title rewrite before emitting the done frame and letting the worker
// finish in the background. Long-running tasks normally finish title rewriting
// mid-run and experience zero wait here.
var titleApplyWait = 5 * time.Second

const titlePersistMaxAttempts = 5

// startAsyncTitleRewrite runs title generation, persistence, SSE streaming, and
// global event notification concurrently with the active agent run so long
// tasks (such as browser/computer subagent runs) get their rewritten title as
// soon as the title model responds instead of waiting for the full run to end.
// The daemon context keeps generation and persistence alive after an SSE client
// disconnect or a fast run completion.
func (s *Server) startAsyncTitleRewrite(
	userID, sessionID, initialTitle string,
	generator *TitleGenerator,
	message string,
	stream *sseStreamWriter,
) <-chan struct{} {
	done := make(chan struct{})
	go func() {
		defer close(done)
		title, err := s.generateTitleWithRetry(generator, message)
		if err != nil {
			if !errors.Is(err, context.Canceled) {
				s.cfg.Logger.Warn("session title generation failed", "session", sessionID, "error", err)
			}
			return
		}
		persistCtx, cancel := context.WithTimeout(s.cfg.DaemonContext, 10*time.Second)
		defer cancel()
		persisted, err := s.persistGeneratedTitle(persistCtx, userID, sessionID, initialTitle, title)
		if err != nil {
			s.cfg.Logger.Warn("persist generated session title", "session", sessionID, "error", err)
			return
		}
		if !persisted {
			return
		}
		if stream != nil {
			_ = stream.writeEvent("session", map[string]any{
				"sessionId": sessionID, "title": title, "isNew": false,
			})
		}
		if s.cfg.Events != nil {
			s.cfg.Events.Publish("session_title_updated", map[string]any{
				"sessionId": sessionID, "title": title,
			})
		}
	}()
	return done
}

func (s *Server) generateTitleWithRetry(generator *TitleGenerator, message string) (string, error) {
	if generator == nil {
		return "", fmt.Errorf("title generator is required")
	}
	title, err := generator.Generate(s.cfg.DaemonContext, message)
	if err == nil || !shouldRetryTitle(err) || s.cfg.DaemonContext.Err() != nil {
		return title, err
	}
	s.cfg.Logger.Info("retrying session title generation", "error", err)
	return generator.Generate(s.cfg.DaemonContext, message)
}

func (s *Server) waitForAsyncTitle(done <-chan struct{}, wait time.Duration) {
	if done == nil {
		return
	}
	select {
	case <-done:
		return
	default:
	}
	if wait <= 0 {
		return
	}
	timer := time.NewTimer(wait)
	defer timer.Stop()
	select {
	case <-done:
	case <-s.cfg.DaemonContext.Done():
	case <-timer.C:
	}
}

// persistGeneratedTitle appends the rewritten title state delta out-of-band so
// it can land safely while the main agent run is still in progress. Anchoring
// event.Timestamp to stored.LastUpdateTime() keeps storage UpdateTime unchanged
// so the live runner's session handle never fails ADK's optimistic freshness
// check; if the live runner advances UpdateTime between our Get and AppendEvent
// we simply reload and retry. If the session was deleted or manually renamed
// away from expectedInitialTitle, persistence is skipped without error.
func (s *Server) persistGeneratedTitle(ctx context.Context, userID, sessionID, expectedInitialTitle, title string) (bool, error) {
	for attempt := 0; attempt < titlePersistMaxAttempts; attempt++ {
		stored, err := s.storedSession(ctx, userID, sessionID)
		if err != nil {
			if isSessionNotFound(err) {
				return false, nil
			}
			return false, err
		}
		if expectedInitialTitle != "" && sessionSummary(stored).Title != expectedInitialTitle {
			return false, nil
		}
		event := session.NewEvent(ctx, "metadata-"+platform.NewUUID(ctx))
		event.Author = "system"
		event.LLMResponse = model.LLMResponse{}
		event.Actions.StateDelta[sessionTitleKey] = title
		if ts := stored.LastUpdateTime(); !ts.IsZero() {
			event.Timestamp = ts
		}
		err = s.cfg.Sessions.AppendEvent(ctx, stored, event)
		if err == nil {
			return true, nil
		}
		if isSessionNotFound(err) {
			return false, nil
		}
		if !isStaleSessionError(err) || attempt+1 == titlePersistMaxAttempts {
			return false, err
		}
		backoff := time.NewTimer(time.Duration(attempt+1) * 15 * time.Millisecond)
		select {
		case <-ctx.Done():
			backoff.Stop()
			return false, ctx.Err()
		case <-backoff.C:
		}
	}
	return false, nil
}

func isStaleSessionError(err error) bool {
	return err != nil && strings.Contains(strings.ToLower(err.Error()), "stale session")
}

// finalAnswerText concatenates the non-thought text parts of a completed
// model response; it feeds the gen_ai.output attribute of the run span.
func finalAnswerText(content *genai.Content) string {
	var text strings.Builder
	for _, part := range content.Parts {
		if part != nil && !part.Thought && part.Text != "" {
			text.WriteString(part.Text)
		}
	}
	return text.String()
}

func classifyError(err error) ErrorView {
	view := ErrorView{Code: "internal", Message: "Agent 运行失败"}
	if errors.Is(err, context.DeadlineExceeded) {
		view.Code, view.Message, view.Retryable = "timeout", "模型响应超时，请稍后重试。", true
	} else if errors.Is(err, context.Canceled) {
		view.Code, view.Message = "cancelled", "请求已取消。"
	} else if isMaxLLMCallsError(err) {
		view.Code, view.Message = string(contracts.ErrBudgetExceeded), fmt.Sprintf("本轮对话已达到单轮最多 %d 次模型调用上限，请继续发送消息以接着执行。", defaultMainTurnMaxLLMCalls)
	} else if err != nil {
		code := contracts.CodeOf(err)
		if code != contracts.ErrInternal {
			view.Code = string(code)
		}
		var providerError *contracts.Error
		if errors.As(err, &providerError) {
			view.Retryable = providerError.Retryable
		}
		switch code {
		case contracts.ErrUnavailable:
			view.Message = "模型上游服务暂时不可用或连接中断，请稍后重试。"
			view.Retryable = true
		case contracts.ErrRateLimited:
			view.Message = "模型上游请求过多，请稍后重试。"
			view.Retryable = true
		case contracts.ErrTimeout:
			view.Message = "模型上游响应超时，请稍后重试。"
			view.Retryable = true
		case contracts.ErrAuthRequired:
			view.Message = "模型服务鉴权失败，请联系管理员检查上游凭据。"
		case contracts.ErrPermissionDenied:
			view.Message = "模型服务拒绝了当前请求，请联系管理员检查上游权限。"
		case contracts.ErrInvalidArgument:
			view.Message = "模型服务未接受当前请求，请调整内容后重试。"
		case contracts.ErrOutputLimit:
			view.Message = "回答达到模型输出上限，请缩小问题范围后重试。"
		case contracts.ErrProviderProtocol:
			if resilience.IsRepetitionLoopError(err) {
				view.Message = "模型输出陷入重复循环，已自动中止，请重试或换个表述继续。"
				view.Retryable = true
			} else if view.Retryable {
				view.Message = "模型上游响应流意外中断，请稍后重试。"
			} else {
				view.Message = "模型上游返回了无法识别的响应。"
			}
		case contracts.ErrUnsupportedCapability:
			view.Message = "当前模型不支持这项请求能力。"
		case contracts.ErrBudgetExceeded:
			view.Message = "本次请求超出模型资源预算，请缩小问题范围后重试。"
		case contracts.ErrModelSwitchContext:
			if providerError != nil {
				view.Message = providerError.Message
			}
		case contracts.ErrCancelled:
			view.Message = "请求已取消。"
		}
	}
	return view
}

func isMaxLLMCallsError(err error) bool {
	if err == nil {
		return false
	}
	lower := strings.ToLower(err.Error())
	return strings.Contains(lower, "max number of llm calls exceeded") ||
		strings.Contains(lower, "max llm calls")
}

func (s *Server) internalError(w http.ResponseWriter, operation string, err error) {
	s.cfg.Logger.Error(operation, "error", err)
	writeError(w, http.StatusInternalServerError, "internal", "服务暂时不可用")
}

func isSessionNotFound(err error) bool {
	if err == nil {
		return false
	}
	if errors.Is(err, session.ErrNotFound) || errors.Is(err, gorm.ErrRecordNotFound) || errors.Is(err, errInvalidSessionID) {
		return true
	}
	// ADK v2.5.0 wraps Get/AppendEvent with session.ErrNotFound. Keep the
	// historical in-memory message shape as a fallback for older embeddings
	// and tests that construct the error by hand.
	message := err.Error()
	return strings.HasPrefix(message, "session ") && strings.HasSuffix(message, " not found")
}

func (s *Server) writeSessionLookupError(w http.ResponseWriter, operation string, err error) {
	if isSessionNotFound(err) {
		writeError(w, http.StatusNotFound, "not_found", "会话不存在")
		return
	}
	s.internalError(w, operation, err)
}

func decodeJSON(body io.Reader, limit int64, destination any) error {
	decoder := json.NewDecoder(io.LimitReader(body, limit+1))
	decoder.DisallowUnknownFields()
	if err := decoder.Decode(destination); err != nil {
		return err
	}
	if err := decoder.Decode(&struct{}{}); err != io.EOF {
		return fmt.Errorf("request must contain one JSON value")
	}
	return nil
}

func writeJSON(w http.ResponseWriter, status int, value any) {
	w.Header().Set("Content-Type", "application/json; charset=utf-8")
	w.WriteHeader(status)
	_ = json.NewEncoder(w).Encode(value)
}

func writeError(w http.ResponseWriter, status int, code, message string) {
	writeJSON(w, status, ErrorView{Code: code, Message: message})
}

func writeSSE(w http.ResponseWriter, flusher http.Flusher, timeout time.Duration, event string, value any) error {
	payload, err := json.Marshal(value)
	if err != nil {
		return err
	}
	return writeSSEFrame(w, flusher, timeout, fmt.Sprintf("event: %s\ndata: %s\n\n", event, payload))
}

func writeSSEComment(w http.ResponseWriter, flusher http.Flusher, timeout time.Duration, comment string) error {
	return writeSSEFrame(w, flusher, timeout, fmt.Sprintf(": %s\n\n", comment))
}

func writeSSEFrame(w http.ResponseWriter, flusher http.Flusher, timeout time.Duration, frame string) error {
	controller := http.NewResponseController(w)
	deadlineSupported := false
	if timeout > 0 {
		err := controller.SetWriteDeadline(time.Now().Add(timeout))
		if err != nil && !errors.Is(err, http.ErrNotSupported) {
			return err
		}
		deadlineSupported = err == nil
	}
	if deadlineSupported {
		defer func() { _ = controller.SetWriteDeadline(time.Time{}) }()
	}
	if _, err := io.WriteString(w, frame); err != nil {
		return err
	}
	if err := controller.Flush(); err != nil {
		if !errors.Is(err, http.ErrNotSupported) {
			return err
		}
		flusher.Flush()
	}
	return nil
}

type sseStreamWriter struct {
	mu               sync.Mutex
	w                http.ResponseWriter
	flusher          http.Flusher
	timeout          time.Duration
	gone             bool
	keepaliveStopped bool
	closed           bool
}

func (s *sseStreamWriter) isGone() bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.gone || s.closed
}

func (s *sseStreamWriter) close() {
	s.mu.Lock()
	s.keepaliveStopped = true
	s.closed = true
	s.gone = true
	s.mu.Unlock()
}

func (s *sseStreamWriter) writeEvent(event string, value any) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.gone || s.closed {
		return io.ErrClosedPipe
	}
	err := writeSSE(s.w, s.flusher, s.timeout, event, value)
	if err != nil {
		s.gone = true
	}
	return err
}

// writeFinalEvent writes the terminal SSE frame (done/error) and seals the
// writer atomically so concurrent emitters (such as async title rewriting) can
// never emit a frame after the terminal frame or after the HTTP handler returns.
func (s *sseStreamWriter) writeFinalEvent(event string, value any) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.gone || s.closed {
		s.closed = true
		s.gone = true
		return io.ErrClosedPipe
	}
	err := writeSSE(s.w, s.flusher, s.timeout, event, value)
	s.closed = true
	s.gone = true
	return err
}

func (s *sseStreamWriter) writePing() bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.gone || s.keepaliveStopped || s.closed {
		return false
	}
	if err := writeSSEComment(s.w, s.flusher, s.timeout, "ping"); err != nil {
		s.gone = true
		return false
	}
	return true
}

func (s *sseStreamWriter) startKeepalive(interval time.Duration) func() {
	if interval <= 0 {
		return func() {}
	}
	stopCh := make(chan struct{})
	doneCh := make(chan struct{})
	var stopOnce sync.Once
	go func() {
		defer close(doneCh)
		ticker := time.NewTicker(interval)
		defer ticker.Stop()
		for {
			select {
			case <-stopCh:
				return
			case <-ticker.C:
				if !s.writePing() {
					return
				}
			}
		}
	}()
	return func() {
		stopOnce.Do(func() {
			s.mu.Lock()
			s.keepaliveStopped = true
			s.mu.Unlock()
			close(stopCh)
			<-doneCh
		})
	}
}
