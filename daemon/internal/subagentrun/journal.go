package subagentrun

import (
	"context"
	"crypto/sha256"
	"encoding/json"
	"fmt"
	"iter"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"time"
	"unicode/utf8"

	"github.com/arloor/tuka/daemon/internal/agentworker"
	"github.com/arloor/tuka/daemon/internal/contracts"
	"github.com/google/uuid"
	"google.golang.org/adk/v2/agent"
	adkmodel "google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/session"
	adktool "google.golang.org/adk/v2/tool"
	"google.golang.org/genai"
)

// UsageSummary aggregates completed LLM call token usage for one subagent run,
// matching the main-agent desktop usage metrics and hosted-tool cache-rate estimation.
type UsageSummary struct {
	InputTokens          int64 `json:"inputTokens"`
	OutputTokens         int64 `json:"outputTokens"`
	ThinkingTokens       int64 `json:"thinkingTokens,omitempty"`
	CachedTokens         int64 `json:"cachedTokens,omitempty"`
	TotalTokens          int64 `json:"totalTokens"`
	CacheHitInputTokens  int64 `json:"cacheHitInputTokens,omitempty"`
	CacheHitCachedTokens int64 `json:"cacheHitCachedTokens,omitempty"`
	CacheHitEstimated    bool  `json:"cacheHitEstimated,omitempty"`
}

type CompactionSummary struct {
	Count        int    `json:"count"`
	Status       string `json:"status,omitempty"`
	BudgetBefore int    `json:"budgetBefore,omitempty"`
	BudgetAfter  int    `json:"budgetAfter,omitempty"`
	Threshold    int    `json:"threshold,omitempty"`
	EventCount   int    `json:"eventCount,omitempty"`
	Error        string `json:"error,omitempty"`
}

// ContextKey carries run-local artifacts through ADK contexts without
// mutating the reusable ManagedSession or changing the browser connection.
type ContextKey struct{}

// StepRecord captures one executed subagent CLI step so desktop/web clients can
// render both live and historical step timelines, including step screenshots.
type StepRecord struct {
	Step           int    `json:"step"`
	Action         string `json:"action"`
	ScreenshotPath string `json:"screenshot_path,omitempty"`
}

type Event struct {
	Version   int            `json:"version"`
	Sequence  int            `json:"sequence"`
	Timestamp time.Time      `json:"timestamp"`
	RunID     string         `json:"run_id"`
	Type      string         `json:"type"`
	Data      map[string]any `json:"data"`
}

type pendingRunTool struct {
	step    int
	started time.Time
}

// Run is an append-only journal, separate from the model's conversation.
// Each line is synced before returning, so completed operations survive process
// termination. A start without a matching end identifies an interrupted action.
type Run struct {
	sessions                session.Service
	appName, userID         string
	link                    map[string]any
	sessionStarted          bool
	ID, Path, ScreenshotDir string
	mu                      sync.Mutex
	file                    *os.File
	err                     error
	sequence, commands      int
	toolCalls, modelCalls   int
	usage                   UsageSummary
	usageCount              int
	onUsage                 func(UsageSummary)
	compactions             int
	compaction              *CompactionSummary
	pending                 map[string]pendingRunTool
}

// Count actual model invocations, not BeforeModel callbacks: ADK checks its
// call budget after callbacks, so counting callbacks overstates cutoff runs.
type Model struct {
	adkmodel.LLM
	Run   *Run
	Phase string
}

func (m *Model) GenerateContent(ctx context.Context, req *adkmodel.LLMRequest, stream bool) iter.Seq2[*adkmodel.LLMResponse, error] {
	return func(yield func(*adkmodel.LLMResponse, error) bool) {
		started := time.Now()
		m.Run.mu.Lock()
		m.Run.modelCalls++
		call := m.Run.modelCalls
		m.Run.mu.Unlock()
		m.Run.Record("model_start", map[string]any{"model_call": call, "phase": m.Phase, "model": m.Name()})
		status, errText := "completed", ""
		defer func() {
			if ctx.Err() != nil {
				status = "cancelled"
			}
			m.Run.Record("model_end", map[string]any{"model_call": call, "phase": m.Phase, "status": status, "error": truncateUTF8(errText, 4096), "duration_ms": time.Since(started).Milliseconds()})
		}()
		for response, err := range m.LLM.GenerateContent(ctx, req, stream) {
			if err != nil {
				status, errText = "error", err.Error()
			}
			if response != nil && !response.Partial && response.UsageMetadata != nil {
				m.Run.Record("model_usage", map[string]any{"model_call": call, "phase": m.Phase, "usage": response.UsageMetadata})
				m.Run.RecordUsage(response.UsageMetadata, response.CustomMetadata)
			}
			if !yield(response, err) {
				if status == "completed" {
					status = "interrupted"
				}
				return
			}
		}
	}
}

func New(root, userID, sessionID string) (*Run, error) {
	id := uuid.NewString()
	// IDs originate outside the filesystem; never interpret them as paths.
	key := sha256.Sum256([]byte(userID + "\x00" + sessionID))
	dir, err := filepath.Abs(filepath.Join(root, fmt.Sprintf("%x", key[:16]), id))
	if err != nil {
		return nil, err
	}
	shots := filepath.Join(dir, "screenshots")
	if err := os.MkdirAll(shots, 0o700); err != nil {
		return nil, err
	}
	path := filepath.Join(dir, "events.jsonl")
	f, err := os.OpenFile(path, os.O_CREATE|os.O_EXCL|os.O_WRONLY, 0o600)
	if err != nil {
		return nil, err
	}
	return &Run{ID: id, Path: path, ScreenshotDir: shots, file: f, pending: make(map[string]pendingRunTool)}, nil
}

func (r *Run) Record(kind string, data map[string]any) {
	r.mu.Lock()
	defer r.mu.Unlock()
	r.recordLocked(kind, data)
}

func (r *Run) recordLocked(kind string, data map[string]any) {
	if r.err != nil {
		return
	}
	r.sequence++
	event := Event{RunID: r.ID, Version: 1, Sequence: r.sequence, Timestamp: time.Now().UTC(), Type: kind, Data: data}
	if err := json.NewEncoder(r.file).Encode(event); err != nil {
		r.err = err
		return
	}
	r.err = r.file.Sync()
}

func (r *Run) RecordCompaction(evt agentworker.CompactionEvent) CompactionSummary {
	r.mu.Lock()
	defer r.mu.Unlock()
	kind := "compaction_end"
	switch evt.Status {
	case contracts.CompactionStatusCompacting:
		kind = "compaction_start"
	case contracts.CompactionStatusCompleted:
		r.compactions++
	}
	errText := truncateUTF8(evt.Err, 512)
	summary := CompactionSummary{
		Count: r.compactions, Status: evt.Status, BudgetBefore: evt.BudgetBefore,
		BudgetAfter: evt.BudgetAfter, Threshold: evt.Threshold, EventCount: evt.EventCount, Error: errText,
	}
	r.compaction = &summary
	r.recordLocked(kind, map[string]any{
		"attempt_id": evt.AttemptID, "status": evt.Status, "event_id": evt.EventID,
		"budget_before_tokens": evt.BudgetBefore, "budget_after_tokens": evt.BudgetAfter,
		"threshold_tokens": evt.Threshold, "event_count": evt.EventCount, "error": errText,
	})
	return summary
}

func (r *Run) Compaction() *CompactionSummary {
	r.mu.Lock()
	defer r.mu.Unlock()
	if r.compaction == nil {
		return nil
	}
	summary := *r.compaction
	return &summary
}

func (r *Run) Close() error {
	r.mu.Lock()
	defer r.mu.Unlock()
	closeErr := r.file.Close()
	if r.err != nil {
		return r.err
	}
	return closeErr
}

func (r *Run) BeforeTool(ctx agent.Context, tool adktool.Tool, args map[string]any) (map[string]any, error) {
	r.mu.Lock()
	r.toolCalls++
	pending := pendingRunTool{step: r.toolCalls, started: time.Now()}
	r.pending[ctx.FunctionCallID()] = pending
	r.mu.Unlock()
	r.Record("tool_start", map[string]any{
		"step": pending.step, "call_id": ctx.FunctionCallID(), "tool": tool.Name(),
		"arguments": ToolArguments(tool.Name(), args),
	})
	return nil, nil
}

func (r *Run) AfterTool(ctx agent.Context, tool adktool.Tool, args, result map[string]any, err error) (map[string]any, error) {
	r.mu.Lock()
	pending, found := r.pending[ctx.FunctionCallID()]
	delete(r.pending, ctx.FunctionCallID())
	r.mu.Unlock()
	data := map[string]any{"call_id": ctx.FunctionCallID(), "tool": tool.Name(), "result": ToolResult(tool.Name(), args, result)}
	if found {
		data["step"] = pending.step
		data["duration_ms"] = time.Since(pending.started).Milliseconds()
	}
	if err != nil {
		data["error"] = truncateUTF8(err.Error(), 4096)
	}
	r.Record("tool_end", data)
	return nil, nil
}

func (r *Run) OnToolError(ctx agent.Context, tool adktool.Tool, args map[string]any, err error) (map[string]any, error) {
	// ADK runs error recovery before AfterTool; retain the original failure too.
	data := ToolResult(tool.Name(), args, map[string]any{"error": err.Error()})
	r.Record("tool_error", map[string]any{"call_id": ctx.FunctionCallID(), "tool": tool.Name(), "failure": data})
	return nil, nil
}

func ToolArguments(name string, args map[string]any) map[string]any {
	if name != "agent_browser" && name != "computer_ctl" {
		return BoundedData(args).(map[string]any)
	}
	var input struct {
		Args           []string `json:"args"`
		Stdin          string   `json:"stdin"`
		TimeoutSeconds *int     `json:"timeout_seconds"`
	}
	raw, _ := json.Marshal(args)
	_ = json.Unmarshal(raw, &input)
	data := map[string]any{"args": CLIArgs(input.Args), "timeout_seconds": input.TimeoutSeconds}
	if input.Stdin != "" {
		data["stdin_bytes"] = len(input.Stdin)
		data["stdin"] = "<redacted>"
		data["stdin_sha256"] = fmt.Sprintf("%x", sha256.Sum256([]byte(input.Stdin)))
	}
	return data
}

func ToolResult(name string, args, result map[string]any) any {
	if name == "agent_browser" || name == "computer_ctl" {
		var input struct {
			Args           []string `json:"args"`
			Stdin          string   `json:"stdin"`
			TimeoutSeconds *int     `json:"timeout_seconds"`
		}
		raw, _ := json.Marshal(args)
		_ = json.Unmarshal(raw, &input)
		if PrivateCLIOutput(input.Args) {
			copy := make(map[string]any, len(result))
			for k, v := range result {
				if k == "stdout" || k == "stderr" || k == "error" {
					copy[k] = "<redacted>"
				} else {
					copy[k] = v
				}
			}
			return BoundedData(copy)
		}
	}
	return BoundedData(result)
}

func CLIArgs(args []string) []string {
	out := append([]string(nil), args...)
	if len(out) > 0 && (strings.EqualFold(out[0], "agent-browser") || strings.EqualFold(strings.TrimSpace(out[0]), "mac-ctl")) {
		out = out[1:]
	}
	if len(out) == 0 {
		return out
	}
	switch strings.ToLower(strings.TrimSpace(out[0])) {
	case "type":
		for i := 1; i < len(out); i++ {
			out[i] = "<redacted>"
		}
	case "fill", "select":
		for i := 2; i < len(out); i++ {
			out[i] = "<redacted>"
		}
	case "eval", "batch", "cookies", "storage", "auth", "set", "upload":
		// Retain a script fingerprint to identify repeated blind attempts without
		// persisting embedded credentials or arbitrary stdin/script contents.
		digest := sha256.Sum256([]byte(strings.Join(out[1:], "\x00")))
		out = []string{out[0], fmt.Sprintf("<redacted sha256:%x>", digest[:])}
	case "keyboard":
		if len(out) > 1 && (out[1] == "type" || out[1] == "inserttext") {
			out = []string{out[0], out[1], "<redacted>"}
		}
	}
	for i := range out {
		out[i] = truncateUTF8(out[i], 4096)
	}
	return out
}

func PrivateCLIOutput(args []string) bool {
	if len(args) > 0 && (strings.EqualFold(args[0], "agent-browser") || strings.EqualFold(strings.TrimSpace(args[0]), "mac-ctl")) {
		args = args[1:]
	}
	if len(args) == 0 {
		return false
	}
	switch strings.ToLower(strings.TrimSpace(args[0])) {
	case "fill", "type", "select", "eval", "batch", "cookies", "storage", "auth", "set", "upload", "keyboard":
		return true
	}
	return false
}

// Bound page text without losing structured statuses or screenshot metadata.
// No model reasoning, image bytes, connection URL, or process environment is logged.
func BoundedData(value any) any {
	switch v := value.(type) {
	case string:
		if len(v) > 16<<10 {
			return truncateUTF8(v, 16<<10) + "\n<truncated>"
		}
		return v
	case map[string]any:
		out := make(map[string]any, len(v))
		for k, item := range v {
			switch strings.ToLower(k) {
			case "password", "token", "access_token", "refresh_token", "authorization", "cookie", "cookies", "secret", "app_secret", "api_key":
				out[k] = "<redacted>"
			default:
				out[k] = BoundedData(item)
			}
		}
		return out
	case []any:
		out := make([]any, len(v))
		for i, item := range v {
			out[i] = BoundedData(item)
		}
		return out
	default:
		return value
	}
}

func (r *Run) NextCommand() int {
	r.mu.Lock()
	defer r.mu.Unlock()
	r.commands++
	return r.commands
}

func (r *Run) SetOnUsage(fn func(UsageSummary)) {
	r.mu.Lock()
	r.onUsage = fn
	r.mu.Unlock()
}

func (r *Run) RecordUsage(meta *genai.GenerateContentResponseUsageMetadata, customMetadata map[string]any) {
	if meta == nil {
		return
	}
	input := max(int64(meta.PromptTokenCount), 0)
	output := max(int64(meta.CandidatesTokenCount), 0)
	thinking := max(int64(meta.ThoughtsTokenCount), 0)
	cached := max(int64(meta.CachedContentTokenCount), 0)
	total := max(int64(meta.TotalTokenCount), 0)
	if total == 0 {
		total = input + output
	}
	if total == 0 && input == 0 && output == 0 && thinking == 0 && cached == 0 {
		return
	}
	estimatedInput, _ := contracts.MetadataTokenCount(customMetadata, contracts.EstimatedInputTokensMetadataKey)
	hasHostedTool := hasHostedToolStatuses(customMetadata)
	estimated := hasHostedTool && estimatedInput > 0
	cacheInput := input
	cacheCached := cached
	if estimated {
		cacheInput = estimatedInput
		if cacheCached > estimatedInput {
			cacheCached = estimatedInput
		}
	}

	r.mu.Lock()
	r.usage.InputTokens += input
	r.usage.OutputTokens += output
	r.usage.ThinkingTokens += thinking
	r.usage.CachedTokens += cached
	r.usage.TotalTokens += total
	r.usage.CacheHitInputTokens += cacheInput
	r.usage.CacheHitCachedTokens += cacheCached
	r.usage.CacheHitEstimated = r.usage.CacheHitEstimated || estimated
	r.usageCount++
	snapshot := r.usage
	cb := r.onUsage
	r.mu.Unlock()

	if cb != nil {
		cb(snapshot)
	}
}

func (r *Run) Usage() *UsageSummary {
	r.mu.Lock()
	defer r.mu.Unlock()
	if r.usageCount == 0 {
		return nil
	}
	snapshot := r.usage
	return &snapshot
}

func hasHostedToolStatuses(metadata map[string]any) bool {
	if metadata == nil {
		return false
	}
	switch v := metadata[contracts.HostedToolStatusesMetadataKey].(type) {
	case []map[string]any:
		return len(v) > 0
	case []any:
		return len(v) > 0
	default:
		return false
	}
}

func (r *Run) Counts() map[string]any {
	r.mu.Lock()
	defer r.mu.Unlock()
	return map[string]any{"tool_calls": r.toolCalls, "command_attempts": r.commands, "model_calls": r.modelCalls, "compactions": r.compactions}
}

func truncateUTF8(s string, maxBytes int) string {
	if len(s) <= maxBytes {
		return s
	}
	s = s[:maxBytes]
	for len(s) > 0 && !utf8.ValidString(s) {
		s = s[:len(s)-1]
	}
	return s
}
