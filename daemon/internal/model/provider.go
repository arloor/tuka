// Package model defines the provider-neutral contract used by the ADK bridge.
package model

import (
	"context"
	"encoding/json"
	"iter"
	"time"

	"github.com/arloor/tuka/daemon/internal/contracts"
)

type BackendKind string

const BackendLLM BackendKind = "llm"

type Protocol string

const (
	ProtocolOpenAIChat      Protocol = "openai_chat"
	ProtocolOpenAIResponses Protocol = "openai_responses"
	ProtocolGeminiVertex    Protocol = "gemini_vertex"
	ProtocolGeminiDeveloper Protocol = "gemini_developer"
)

const (
	ProtocolAnomalyDuplicateFunctionCallID = "duplicate_function_call_id"
	ProtocolAnomalyInvalidCitation         = "invalid_citation"
)

type SupportLevel string

const (
	Unsupported SupportLevel = "unsupported"
	Supported   SupportLevel = "supported"
	Conditional SupportLevel = "conditional"
	Unknown     SupportLevel = "unknown"
)

type ThinkingLevel string

const (
	ThinkingAuto    ThinkingLevel = "auto" // Leave effort to the provider.
	ThinkingMinimal ThinkingLevel = "minimal"
	ThinkingOff     ThinkingLevel = "off"
	ThinkingLow     ThinkingLevel = "low"
	ThinkingMedium  ThinkingLevel = "medium"
	ThinkingHigh    ThinkingLevel = "high"
	ThinkingXHigh   ThinkingLevel = "xhigh"
	ThinkingMax     ThinkingLevel = "max"
)

type Capabilities struct {
	Protocol             Protocol        `json:"protocol"`
	Streaming            bool            `json:"streaming"`
	ToolCalls            bool            `json:"tool_calls"`
	ParallelToolCalls    bool            `json:"parallel_tool_calls"`
	StrictToolSchema     SupportLevel    `json:"strict_tool_schema"`
	Thinking             SupportLevel    `json:"thinking"`
	ThinkingLevels       []ThinkingLevel `json:"thinking_levels,omitempty"`
	ThinkingReplay       string          `json:"thinking_replay"`
	CacheReadUsage       bool            `json:"cache_read_usage"`
	CacheWriteUsage      bool            `json:"cache_write_usage"`
	ExplicitCacheControl bool            `json:"explicit_cache_control"`
	ModelDiscovery       string          `json:"model_discovery"`
	Continuation         string          `json:"continuation"`
	MaxContextTokens     int64           `json:"max_context_tokens,omitempty"`
	MaxOutputTokens      int64           `json:"max_output_tokens,omitempty"`
}

type ModelDescriptor struct {
	Aliases         []string      `json:"aliases,omitempty"`
	DefaultThinking ThinkingLevel `json:"default_thinking,omitempty"`
	InferredLevels  bool          `json:"inferred_levels,omitempty"`
	ID              string        `json:"id"`
	DisplayName     string        `json:"display_name,omitempty"`
	Capabilities    Capabilities  `json:"capabilities"`
	TokenLimits     TokenLimits   `json:"token_limits,omitzero"` // Advertised limits only, not local defaults.
}

type TokenLimits struct {
	Source  string `json:"-"`                       // Runtime provenance; never part of the provider contract.
	Context int64  `json:"contextWindow,omitempty"` // Shared input/output window.
	Input   int64  `json:"inputTokenLimit,omitempty"`
	Output  int64  `json:"outputTokenLimit,omitempty"`
}

func (l TokenLimits) HasInputBudget() bool { return l.Input > 0 || l.Context > 0 }

// InputBudget returns zero when the catalog does not establish an input limit.
// An independent input limit doesn't need an output reservation.
func (l TokenLimits) InputBudget(output int64) int64 {
	if l.Output > 0 {
		output = min(output, l.Output)
	}
	if l.Context > 0 {
		shared := max(0, l.Context-max(0, output))
		if l.Input > 0 {
			return min(shared, l.Input)
		}
		return shared
	}
	return max(0, l.Input)
}

// ModelBudget is the effective budget for one request, not a rolling total.
type ModelBudget struct {
	MaxInput  int64
	MaxOutput int64
	Threshold int
}

func (l TokenLimits) Budget(output, override int64, omitOutput bool, ratio float64, fallback int) ModelBudget {
	if omitOutput {
		output = 0
	} else if l.Output > 0 {
		output = min(output, l.Output)
	}
	input := l.InputBudget(output)
	if override > 0 {
		if !l.HasInputBudget() {
			input = override
		} else {
			input = min(input, override)
		}
	}
	threshold := fallback
	if (l.HasInputBudget() || override > 0) && ratio > 0 && fallback > 0 {
		threshold = max(1, int(float64(input)*ratio))
	}
	return ModelBudget{MaxInput: input, MaxOutput: output, Threshold: threshold}
}

type BackendDescriptor interface {
	ID() string
	Kind() BackendKind
	DiscoverModels(context.Context) ([]ModelDescriptor, error)
	Capabilities(context.Context, string) (Capabilities, error)
}

// LLMBackend is the sole provider-facing model abstraction. Provider wire
// formats terminate behind Stream.
type LLMBackend interface {
	BackendDescriptor
	Stream(context.Context, Request) (EventStream, error)
}

// PromptInputNormalizer projects the actual input for local token estimates.
// The projected request is not sent to the provider.
type PromptInputNormalizer interface {
	PromptInput(Request) (Request, error)
}

type Message struct {
	Role            string          `json:"role"`
	Content         string          `json:"content,omitempty"`
	Thinking        string          `json:"reasoning_content,omitempty"`
	ToolCalls       []ToolCall      `json:"tool_calls,omitempty"`
	ToolCallID      string          `json:"tool_call_id,omitempty"`
	Name            string          `json:"name,omitempty"`
	RawItems        json.RawMessage `json:"raw_items,omitempty"`
	SourceNote      string          `json:"-"` // also included in Content; needed when replaying signed Gemini parts
	ReplayText      []string        `json:"-"` // plaintext actually replayed by the provider
	OpaqueReplay    int             `json:"-"` // replay items that cannot be tokenized locally
	CacheBreakpoint bool            `json:"cache_breakpoint,omitempty"`
	Images          []ImageInput    `json:"images,omitempty"`
	Files           []FileInput     `json:"files,omitempty"`
}

type ImageInput struct {
	Data     []byte `json:"data"`
	URL      string `json:"url,omitempty"`
	MIMEType string `json:"mime_type,omitempty"`
}

type FileInput struct {
	Name     string `json:"name"`
	URL      string `json:"url"`
	MIMEType string `json:"mime_type,omitempty"`
}

type ToolDefinition struct {
	Name        string          `json:"name"`
	Description string          `json:"description,omitempty"`
	Parameters  json.RawMessage `json:"parameters"`
	Strict      bool            `json:"strict,omitempty"`
}

type HostedToolType string

const (
	HostedToolWebSearch HostedToolType = "web_search"
	HostedToolXSearch   HostedToolType = "x_search"
	HostedToolCode      HostedToolType = "code_interpreter"
)

// HostedToolDefinition describes a provider-executed tool. Unlike function
// tools, hosted tools never enter the ADK function-call execution loop.
type HostedToolDefinition struct {
	Type                     HostedToolType `json:"type"`
	EnableImageUnderstanding bool           `json:"enable_image_understanding,omitempty"`
	EnableImageSearch        bool           `json:"enable_image_search,omitempty"`
	EnableVideoUnderstanding bool           `json:"enable_video_understanding,omitempty"`
}

type ThinkingRequest struct {
	// AllowEnable permits auxiliary requests to use the lowest supported effort
	// when the provider explicitly rejects disabling reasoning.
	AllowEnable   bool          `json:"allow_enable,omitempty"`
	Level         ThinkingLevel `json:"level"`
	Summary       bool          `json:"summary,omitempty"`
	PreserveItems bool          `json:"preserve_items,omitempty"`
}

type Continuation struct {
	Mode               string            `json:"mode,omitempty"`
	ProviderResponseID string            `json:"provider_response_id,omitempty"`
	OpaqueItems        []json.RawMessage `json:"opaque_items,omitempty"`
	Epoch              uint64            `json:"epoch,omitempty"`
}

type Request struct {
	Model                           string                 `json:"model"`
	Messages                        []Message              `json:"messages"`
	Tools                           []ToolDefinition       `json:"tools,omitempty"`
	HostedTools                     []HostedToolDefinition `json:"hosted_tools,omitempty"`
	MaxOutputTokens                 int64                  `json:"max_output_tokens,omitempty"`
	Temperature                     *float32               `json:"temperature,omitempty"`
	Thinking                        ThinkingRequest        `json:"thinking,omitempty"`
	Continuation                    Continuation           `json:"continuation,omitempty"`
	AllowDowngrade                  bool                   `json:"allow_downgrade,omitempty"`
	Store                           bool                   `json:"store"`
	RequestID                       string                 `json:"request_id"`
	PromptCacheKey                  string                 `json:"prompt_cache_key,omitempty"`
	ResponseMIMEType                string                 `json:"response_mime_type,omitempty"`
	PromptCacheComparisonResponseID string                 `json:"prompt_cache_comparison_response_id,omitempty"`
	// RequestTimeout overrides the backend's default when positive.
	RequestTimeout time.Duration `json:"-"`
}

type EventType string

const (
	EventResponseStart    EventType = "response_start"
	EventThinkingStart    EventType = "thinking_start"
	EventThinkingDelta    EventType = "thinking_delta"
	EventThinkingEnd      EventType = "thinking_end"
	EventTextStart        EventType = "text_start"
	EventTextDelta        EventType = "text_delta"
	EventTextEnd          EventType = "text_end"
	EventToolCallStart    EventType = "tool_call_start"
	EventToolCallDelta    EventType = "tool_call_delta"
	EventToolCallEnd      EventType = "tool_call_end"
	EventHostedToolStatus EventType = "hosted_tool_status"
	EventUsage            EventType = "usage"
	EventProtocolAnomaly  EventType = "protocol_anomaly"
	EventResponseReset    EventType = "response_reset"
	EventResponseDone     EventType = "response_done"
	EventError            EventType = "error"
)

type ToolCall struct {
	ID        string          `json:"id"`
	Name      string          `json:"name"`
	Arguments json.RawMessage `json:"arguments"`
}

type HostedToolStatus struct {
	Name   string `json:"name"`
	CallID string `json:"call_id"`
	Status string `json:"status"`
}

type Finish struct {
	Reason string `json:"reason"`
}

// Citation identifies a web source and the character range occupied by its
// inline citation marker in the provider's visible response text. Indexes are
// normalized across all visible text segments before the event leaves the
// provider adapter.
type Citation struct {
	StartIndex int64  `json:"start_index"`
	EndIndex   int64  `json:"end_index"`
	Title      string `json:"title,omitempty"`
	URL        string `json:"url"`
}

type ProtocolAnomaly struct {
	Code string `json:"code"`
}

// PromptCacheDiagnostics carries provider-reported prompt cache comparison
// diagnostics returned alongside a completed response.
type PromptCacheDiagnostics struct {
	Type                     string `json:"type"`
	Reason                   string `json:"reason,omitempty"`
	CacheMissedTokens        int64  `json:"cache_missed_tokens,omitempty"`
	ComparisonReusableTokens int64  `json:"comparison_reusable_tokens,omitempty"`
}

type StreamEvent struct {
	Type          EventType             `json:"type"`
	ResponseID    string                `json:"response_id,omitempty"`
	Model         string                `json:"model,omitempty"`
	ItemID        string                `json:"item_id,omitempty"`
	Index         int                   `json:"index,omitempty"`
	Delta         string                `json:"delta,omitempty"`
	ToolCall      *ToolCall             `json:"tool_call,omitempty"`
	HostedTool    *HostedToolStatus     `json:"hosted_tool,omitempty"`
	SearchSources SearchSources         `json:"search_sources,omitempty"`
	Citations     []Citation            `json:"citations,omitempty"`
	Usage         *contracts.TokenUsage `json:"usage,omitempty"`
	// ModelVersion is the provider-reported model on response_done, without
	// the configured fallback that Model may use for display and telemetry.
	ModelVersion string `json:"model_version,omitempty"`
	// InitialInputTokens is only set when the provider usage can be matched to
	// the original client request, not to a hosted tool loop's aggregate.
	InitialInputTokens int64 `json:"initial_input_tokens,omitempty"`
	// ContextWindowTokens is the provider-reported final-step occupancy, if any.
	ContextWindowTokens    int64                   `json:"context_window_tokens,omitempty"`
	Anomaly                *ProtocolAnomaly        `json:"anomaly,omitempty"`
	PromptCacheDiagnostics *PromptCacheDiagnostics `json:"prompt_cache_diagnostics,omitempty"`
	Finish                 *Finish                 `json:"finish,omitempty"`
	Attempt                int                     `json:"attempt,omitempty"`
	// OpaqueItems contains provider-owned continuation items that must be
	// replayed verbatim on a later request. The ADK bridge persists them as an
	// opaque thought signature; providers other than the owner never inspect
	// them.
	OpaqueItems []json.RawMessage `json:"opaque_items,omitempty"`
	RawType     string            `json:"raw_type,omitempty"`
	Error       *contracts.Error  `json:"error,omitempty"`
}

type EventStream = iter.Seq2[StreamEvent, error]
