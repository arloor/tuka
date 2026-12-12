package telemetry

import (
	"context"
	"fmt"

	"go.opentelemetry.io/otel/attribute"
	"go.opentelemetry.io/otel/metric"

	"github.com/arloor/tuka/daemon/internal/contracts"
)

// Metric names and histogram buckets mirror veadk-python's MeterUploader so
// APMPlus aggregations line up across stacks.
const (
	metricLLMChatCount          = "gen_ai.chat.count"
	metricLLMTokenUsage         = "gen_ai.client.token.usage"
	metricLLMOperationDuration  = "gen_ai.client.operation.duration"
	metricLLMChatExceptions     = "gen_ai.chat_completions.exceptions"
	metricLLMCacheAnomalies     = "gen_ai.client.prompt_cache.anomaly.count"
	metricLLMProtocolAnomalies  = "gen_ai.client.protocol.anomaly.count"
	metricAPMPlusSpanLatency    = "apmplus_span_latency"
	metricAPMPlusToolTokenUsage = "apmplus_tool_token_usage"
)

var (
	operationDurationBuckets = []float64{
		0.01, 0.02, 0.04, 0.08, 0.16, 0.32, 0.64, 1.28, 2.56, 5.12,
		10.24, 20.48, 40.96, 81.92,
	}
	tokenUsageBuckets = []float64{
		1, 4, 16, 64, 256, 1024, 4096, 16384, 65536, 262144,
		1048576, 4194304, 16777216, 67108864,
	}
)

// Metrics holds the APMPlus instruments. Recording on a nil Metrics is a
// no-op, so a disabled Telemetry can be wired unconditionally.
type Metrics struct {
	llmInvokeCounter  metric.Int64Counter
	tokenUsage        metric.Int64Histogram
	operationDuration metric.Float64Histogram
	chatExceptions    metric.Int64Counter
	protocolAnomalies metric.Int64Counter
	cacheAnomalies    metric.Int64Counter
	spanLatency       metric.Float64Histogram
	toolTokenUsage    metric.Float64Histogram
}

func newMetrics(meter metric.Meter) (*Metrics, error) {
	var err error
	m := &Metrics{}
	if m.llmInvokeCounter, err = meter.Int64Counter(
		metricLLMChatCount,
		metric.WithDescription("Number of LLM invocations"),
		metric.WithUnit("count"),
	); err != nil {
		return nil, fmt.Errorf("create %s: %w", metricLLMChatCount, err)
	}
	if m.tokenUsage, err = meter.Int64Histogram(
		metricLLMTokenUsage,
		metric.WithDescription("Token consumption of LLM invocations"),
		metric.WithUnit("count"),
		metric.WithExplicitBucketBoundaries(tokenUsageBuckets...),
	); err != nil {
		return nil, fmt.Errorf("create %s: %w", metricLLMTokenUsage, err)
	}
	if m.operationDuration, err = meter.Float64Histogram(
		metricLLMOperationDuration,
		metric.WithDescription("GenAI operation duration"),
		metric.WithUnit("s"),
		metric.WithExplicitBucketBoundaries(operationDurationBuckets...),
	); err != nil {
		return nil, fmt.Errorf("create %s: %w", metricLLMOperationDuration, err)
	}
	if m.chatExceptions, err = meter.Int64Counter(
		metricLLMChatExceptions,
		metric.WithDescription("Number of exceptions occurred during chat completions"),
		metric.WithUnit("time"),
	); err != nil {
		return nil, fmt.Errorf("create %s: %w", metricLLMChatExceptions, err)
	}
	if m.protocolAnomalies, err = meter.Int64Counter(
		metricLLMProtocolAnomalies,
		metric.WithDescription("Number of non-fatal LLM provider protocol anomalies"),
		metric.WithUnit("count"),
	); err != nil {
		return nil, fmt.Errorf("create %s: %w", metricLLMProtocolAnomalies, err)
	}
	if m.cacheAnomalies, err = meter.Int64Counter(
		metricLLMCacheAnomalies,
		metric.WithDescription("Number of non-fatal LLM prompt cache anomalies"),
		metric.WithUnit("count"),
	); err != nil {
		return nil, fmt.Errorf("create %s: %w", metricLLMCacheAnomalies, err)
	}
	if m.spanLatency, err = meter.Float64Histogram(
		metricAPMPlusSpanLatency,
		metric.WithDescription("Latency of span"),
		metric.WithUnit("s"),
		metric.WithExplicitBucketBoundaries(operationDurationBuckets...),
	); err != nil {
		return nil, fmt.Errorf("create %s: %w", metricAPMPlusSpanLatency, err)
	}
	if m.toolTokenUsage, err = meter.Float64Histogram(
		metricAPMPlusToolTokenUsage,
		metric.WithDescription("Token consumption of APMPlus tool token"),
		metric.WithUnit("count"),
		metric.WithExplicitBucketBoundaries(tokenUsageBuckets...),
	); err != nil {
		return nil, fmt.Errorf("create %s: %w", metricAPMPlusToolTokenUsage, err)
	}
	return m, nil
}

// RecordLLMCall mirrors veadk's MeterUploader.record_call_llm. Attribute
// keys (gen_ai_system, gen_ai_response_model, ...) keep veadk's
// underscore-style naming, which APMPlus requires. As in veadk, invocation
// count, token usage, and duration are only recorded when the provider
// returned usage metadata. Anomalies are recorded independently.
func (m *Metrics) RecordLLMCall(system, serverAddress, responseModel string, stream bool, usage contracts.TokenUsage, diagnostics contracts.LLMCallDiagnostics, durationSeconds float64, callErr error) {
	if m == nil {
		return
	}
	ctx := context.Background()
	attrs := metric.WithAttributes(
		attribute.String("gen_ai_system", system),
		attribute.String("gen_ai_response_model", responseModel),
		attribute.String("gen_ai_operation_name", "chat"),
		attribute.String("gen_ai_operation_type", "llm"),
		attribute.Bool("stream", stream),
		attribute.String("server_address", serverAddress),
	)
	if callErr != nil {
		m.chatExceptions.Add(ctx, 1, attrs,
			metric.WithAttributes(attribute.String("error_type", string(contracts.CodeOf(callErr)))))
	}
	for anomalyType, count := range diagnostics.ProtocolAnomalies {
		if count > 0 {
			m.protocolAnomalies.Add(ctx, count, attrs,
				metric.WithAttributes(attribute.String("gen_ai_protocol_anomaly_type", anomalyType)))
		}
	}
	for anomalyType, count := range diagnostics.CacheAnomalies {
		if count > 0 {
			m.cacheAnomalies.Add(ctx, count, attrs,
				metric.WithAttributes(attribute.String("gen_ai_cache_anomaly_type", anomalyType)))
		}
	}
	if usage.InputTokens <= 0 && usage.OutputTokens <= 0 && usage.TotalTokens <= 0 {
		return
	}
	m.llmInvokeCounter.Add(ctx, 1, attrs)
	if usage.InputTokens > 0 {
		m.tokenUsage.Record(ctx, usage.InputTokens, attrs,
			metric.WithAttributes(attribute.String("gen_ai_token_type", "input")))
	}
	if usage.OutputTokens > 0 {
		m.tokenUsage.Record(ctx, usage.OutputTokens, attrs,
			metric.WithAttributes(attribute.String("gen_ai_token_type", "output")))
	}
	if usage.InputUncachedTokens > 0 {
		m.tokenUsage.Record(ctx, usage.InputUncachedTokens, attrs,
			metric.WithAttributes(attribute.String("gen_ai_token_type", "uncached_input")))
	}
	if usage.CacheReadTokens > 0 {
		m.tokenUsage.Record(ctx, usage.CacheReadTokens, attrs,
			metric.WithAttributes(attribute.String("gen_ai_token_type", "cache_read_input")))
	}
	if usage.CacheWriteTokens > 0 {
		m.tokenUsage.Record(ctx, usage.CacheWriteTokens, attrs,
			metric.WithAttributes(attribute.String("gen_ai_token_type", "cache_write_input")))
	}
	m.operationDuration.Record(ctx, durationSeconds, attrs)
	m.spanLatency.Record(ctx, durationSeconds, attrs)
}

// RecordToolCall mirrors veadk's MeterUploader.record_tool_call. Token
// usage is estimated as text length / 4, as in veadk.
func (m *Metrics) RecordToolCall(toolName string, durationSeconds float64, inputBytes, outputBytes int) {
	if m == nil {
		return
	}
	ctx := context.Background()
	attrs := metric.WithAttributes(
		attribute.String("gen_ai_operation_name", toolName),
		attribute.String("gen_ai_operation_type", "tool"),
		attribute.String("gen_ai_operation_backend", ""),
	)
	m.spanLatency.Record(ctx, durationSeconds, attrs)
	if inputBytes > 0 {
		m.toolTokenUsage.Record(ctx, float64(inputBytes)/4, attrs,
			metric.WithAttributes(attribute.String("token_type", "input")))
	}
	if outputBytes > 0 {
		m.toolTokenUsage.Record(ctx, float64(outputBytes)/4, attrs,
			metric.WithAttributes(attribute.String("token_type", "output")))
	}
}
