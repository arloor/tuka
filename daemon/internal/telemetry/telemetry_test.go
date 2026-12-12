package telemetry

import (
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/contracts"
	sdkmetric "go.opentelemetry.io/otel/sdk/metric"
	"go.opentelemetry.io/otel/sdk/metric/metricdata"
)

func TestConfigFromEnvDefaults(t *testing.T) {
	t.Setenv(envEndpoint, "")
	t.Setenv(envAPIKey, "")
	t.Setenv(envServiceName, "")
	cfg := ConfigFromEnv()
	if cfg.Endpoint != defaultEndpoint {
		t.Fatalf("endpoint = %q, want %q", cfg.Endpoint, defaultEndpoint)
	}
	if cfg.ServiceName != defaultServiceName {
		t.Fatalf("service name = %q, want %q", cfg.ServiceName, defaultServiceName)
	}
	if cfg.Enabled() {
		t.Fatal("config without API key must be disabled")
	}
}

func TestConfigFromEnvOverrides(t *testing.T) {
	t.Setenv(envEndpoint, "http://apmplus-cn-shanghai.volces.com:4317")
	t.Setenv(envAPIKey, "appkey")
	t.Setenv(envServiceName, "tuke-prod")
	cfg := ConfigFromEnv()
	if cfg.Endpoint != "http://apmplus-cn-shanghai.volces.com:4317" || cfg.ServiceName != "tuke-prod" {
		t.Fatalf("unexpected config: %+v", cfg)
	}
	if !cfg.Enabled() {
		t.Fatal("config with API key must be enabled")
	}
}

func TestGRPCTarget(t *testing.T) {
	tests := []struct {
		name     string
		endpoint string
		want     string
		wantErr  bool
	}{
		{name: "http url", endpoint: "http://apmplus-cn-shanghai.volces.com:4317", want: "apmplus-cn-shanghai.volces.com:4317"},
		{name: "https url", endpoint: "https://apmplus-cn-shanghai.volces.com:4317", want: "apmplus-cn-shanghai.volces.com:4317"},
		{name: "bare host port", endpoint: "apmplus-cn-shanghai.volces.com:4317", want: "apmplus-cn-shanghai.volces.com:4317"},
		{name: "empty", endpoint: "  ", wantErr: true},
		{name: "missing host", endpoint: "http://", wantErr: true},
	}
	for _, tt := range tests {
		t.Run(tt.name, func(t *testing.T) {
			got, creds, err := grpcTarget(tt.endpoint)
			if tt.wantErr {
				if err == nil {
					t.Fatalf("grpcTarget(%q) succeeded, want error", tt.endpoint)
				}
				return
			}
			if err != nil {
				t.Fatalf("grpcTarget(%q): %v", tt.endpoint, err)
			}
			if got != tt.want {
				t.Fatalf("grpcTarget(%q) = %q, want %q", tt.endpoint, got, tt.want)
			}
			if creds == nil {
				t.Fatal("transport credentials must not be nil")
			}
		})
	}
}

func TestNilMetricsRecordingIsNoOp(t *testing.T) {
	var m *Metrics
	// Must not panic.
	m.RecordLLMCall("deepseek", "https://api.deepseek.com", "deepseek-v4-flash", true,
		contracts.TokenUsage{InputTokens: 10, OutputTokens: 5, TotalTokens: 15}, contracts.LLMCallDiagnostics{}, 1.5, nil)
	m.RecordLLMCall("deepseek", "https://api.deepseek.com", "deepseek-v4-flash", true,
		contracts.TokenUsage{}, contracts.LLMCallDiagnostics{}, 0.5, contracts.E(contracts.ErrTimeout, "boom", nil))
	m.RecordToolCall("web_search", 0.25, 100, 200)

	observer := NewLLMObserver(nil, "deepseek", "https://api.deepseek.com", nil)
	observer.ObserveLLMCall("deepseek-v4-flash", true, contracts.TokenUsage{TotalTokens: 1}, contracts.LLMCallDiagnostics{}, time.Second, nil)
}

func TestCacheAnomalyMetricWithoutUsage(t *testing.T) {
	reader := sdkmetric.NewManualReader()
	provider := sdkmetric.NewMeterProvider(sdkmetric.WithReader(reader))
	t.Cleanup(func() { _ = provider.Shutdown(t.Context()) })
	metrics, err := newMetrics(provider.Meter("test"))
	if err != nil {
		t.Fatal(err)
	}

	var diagnostics contracts.LLMCallDiagnostics
	diagnostics.AddCacheAnomaly(contracts.CacheAnomalyMissingKey)
	diagnostics.AddCacheAnomaly(contracts.CacheAnomalyMissingKey)
	metrics.RecordLLMCall("fixture", "", "fixture-model", false, contracts.TokenUsage{}, diagnostics, 0, nil)

	var collected metricdata.ResourceMetrics
	if err := reader.Collect(t.Context(), &collected); err != nil {
		t.Fatal(err)
	}
	for _, scope := range collected.ScopeMetrics {
		for _, instrument := range scope.Metrics {
			if instrument.Name != metricLLMCacheAnomalies {
				continue
			}
			sum, ok := instrument.Data.(metricdata.Sum[int64])
			if !ok || len(sum.DataPoints) != 1 {
				t.Fatalf("cache anomaly metric = %#v", instrument.Data)
			}
			point := sum.DataPoints[0]
			code, ok := point.Attributes.Value("gen_ai_cache_anomaly_type")
			if !ok || code.AsString() != contracts.CacheAnomalyMissingKey || point.Value != 2 {
				t.Fatalf("cache anomaly data point = %#v", point)
			}
			return
		}
	}
	t.Fatal("cache anomaly counter missing")
}
