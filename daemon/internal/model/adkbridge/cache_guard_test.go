package adkbridge

import (
	"bytes"
	"errors"
	"fmt"
	"log/slog"
	"slices"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/contracts"
	tukemodel "github.com/arloor/tuka/daemon/internal/model"
	adkmodel "google.golang.org/adk/v2/model"
	"google.golang.org/genai"
)

func cacheTestRequest() tukemodel.Request {
	return tukemodel.Request{Model: "fixture-model", Messages: []tukemodel.Message{
		{Role: "system", Content: strings.Repeat("s", 1024)},
		{Role: "system", Content: "system tail"},
		{Role: "user", Content: "question"},
		{Role: "assistant", Content: "answer"},
		{Role: "user", Content: "follow-up with ephemeral context"},
	}}
}

func TestCacheGuardHistoryAndSystem(t *testing.T) {
	now := time.Now()
	req := cacheTestRequest()
	var guard promptCacheGuard
	baseline := guard.checkBefore("key", req, "", false, now)
	guard.recordAfter("key", baseline, contracts.TokenUsage{}, false, nil, now)

	grown := cacheTestRequest()
	grown.Messages[4].Content = "persisted follow-up"
	grown.Messages = append(grown.Messages,
		tukemodel.Message{Role: "assistant", Content: "new answer"},
		tukemodel.Message{Role: "user", Content: "next question with ephemeral context"})
	for _, messages := range [][]tukemodel.Message{grown.Messages, grown.Messages[:4]} {
		grown.Messages = messages
		if check := guard.checkBefore("key", grown, "", false, now); !check.localPrefixStable || len(check.anomalies) != 0 {
			t.Fatalf("stable history flagged: %+v", check.anomalies)
		}
	}

	mutated := cacheTestRequest()
	mutated.Messages[1].Content += " changed"
	mutated.Messages[3].Content += " changed"
	check := guard.checkBefore("key", mutated, "", false, now)
	if len(check.anomalies) != 2 {
		t.Fatalf("anomalies = %+v", check.anomalies)
	}
	system, history := check.anomalies[0], check.anomalies[1]
	if system.Code != contracts.CacheAnomalySystemMutated || system.PrevSystemBytes != 1035 ||
		system.CurrSystemBytes != 1043 || system.SystemDiffOffset != 1024 || system.MutatedHistoryIndex != -1 {
		t.Fatalf("system anomaly = %+v", system)
	}
	if history.Code != contracts.CacheAnomalyHistoryPrefixMutated || history.MutatedHistoryIndex != 1 || history.SystemDiffOffset != -1 {
		t.Fatalf("history anomaly = %+v", history)
	}
	if check := guard.checkBefore("key", mutated, "", true, now); len(check.anomalies) != 0 {
		t.Fatalf("compaction flagged: %+v", check.anomalies)
	} else {
		guard.recordAfter("key", check, contracts.TokenUsage{}, false, nil, now)
	}
	if check := guard.checkBefore("key", mutated, "", false, now); !check.localPrefixStable || len(check.anomalies) != 0 {
		t.Fatalf("compaction failed to establish baseline: %+v", check.anomalies)
	}
	mutated.Model = "new-model"
	mutated.Messages[1].Content = "different system"
	if check := guard.checkBefore("key", mutated, "", false, now); check.modelStable || len(check.anomalies) != 0 {
		t.Fatalf("model switch flagged: %+v", check.anomalies)
	}
}

func TestCacheGuardMissingKey(t *testing.T) {
	var guard promptCacheGuard
	req := cacheTestRequest()
	now := time.Now()
	if got := guard.checkBefore("", req, "", false, now).anomalies; len(got) != 1 || got[0].Code != contracts.CacheAnomalyMissingKey {
		t.Fatalf("anomalies = %+v", got)
	}
	req.Messages = req.Messages[:3]
	if got := guard.checkBefore("", req, "", false, now).anomalies; len(got) != 0 {
		t.Fatalf("single turn flagged: %+v", got)
	}
	req.Messages = append(req.Messages, tukemodel.Message{Role: "user"}, tukemodel.Message{Role: "user"})
	if got := guard.checkBefore("", req, "", false, now).anomalies; len(got) != 0 {
		t.Fatalf("history without assistant flagged: %+v", got)
	}
}

func TestCacheGuardToolsAndScopes(t *testing.T) {
	now := time.Now()
	req := cacheTestRequest()
	req.HostedTools = []tukemodel.HostedToolDefinition{{Type: tukemodel.HostedToolWebSearch}}
	req.Tools = []tukemodel.ToolDefinition{
		{Name: "z-remove"}, {Name: "a-remove"}, {Name: "first"},
		{Name: "second", Parameters: []byte(`{"type":"object"}`)},
	}
	mutated := cacheTestRequest()
	mutated.HostedTools = []tukemodel.HostedToolDefinition{{Type: tukemodel.HostedToolWebSearch, EnableImageSearch: true}}
	mutated.Tools = []tukemodel.ToolDefinition{
		{Name: "second", Parameters: []byte(`{"type":"object","additionalProperties":false}`), Strict: true},
		{Name: "first"}, {Name: "z-add"}, {Name: "a-add"},
	}
	var guard promptCacheGuard
	base := guard.checkBefore("key", req, "", false, now)
	guard.recordAfter("key", base, contracts.TokenUsage{}, false, nil, now)
	got := guard.checkBefore("key", mutated, "", false, now).anomalies
	if len(got) != 1 || got[0].Code != contracts.CacheAnomalyToolsMutated || !got[0].ToolsReordered ||
		!slices.Equal(got[0].AddedTools, []string{"a-add", "z-add"}) ||
		!slices.Equal(got[0].RemovedTools, []string{"a-remove", "z-remove"}) ||
		!slices.Equal(got[0].SchemaChangedTools, []string{"second", "web_search"}) {
		t.Fatalf("tool anomaly = %+v", got)
	}
	for _, name := range []string{"plan", "keep", ""} {
		scope := promptCacheToolScope(WithPromptCacheToolScope(t.Context(), name))
		check := guard.checkBefore("key", mutated, scope, false, now)
		if check.toolScopeStable || len(check.anomalies) != 0 {
			t.Fatalf("tool transition to %q flagged: %+v", scope, check.anomalies)
		}
		guard.recordAfter("key", check, contracts.TokenUsage{}, false, nil, now)
		same := guard.checkBefore("key", req, scope, false, now)
		if len(same.anomalies) != 1 || same.anomalies[0].Code != contracts.CacheAnomalyToolsMutated ||
			same.anomalies[0].ToolScope != scope || same.anomalies[0].PrevToolScope != scope {
			t.Fatalf("tool change within %q: %+v", scope, same.anomalies)
		}
		req, mutated = mutated, req
	}
}

func TestCacheGuardUnexpectedMiss(t *testing.T) {
	for _, tc := range []struct {
		name                                                          string
		elapsed                                                       time.Duration
		prevInput, input, read                                        int64
		usageSeen, mutated, compacted, scopeChange, modelChange, want bool
	}{
		{name: "recent stable", elapsed: 2 * time.Minute, prevInput: 4096, input: 4096, usageSeen: true, want: true},
		{name: "expired", elapsed: 2*time.Minute + 1, prevInput: 4096, input: 4096, usageSeen: true},
		{name: "clock moved back", elapsed: -1, prevInput: 4096, input: 4096, usageSeen: true},
		{name: "previous input too small", prevInput: 4095, input: 4096, usageSeen: true},
		{name: "current input too small", prevInput: 4096, input: 4095, usageSeen: true},
		{name: "partial cache hit", prevInput: 4096, input: 4096, read: 1, usageSeen: true},
		{name: "usage missing", prevInput: 4096, input: 4096},
		{name: "local mutation", prevInput: 4096, input: 4096, usageSeen: true, mutated: true},
		{name: "compacted", prevInput: 4096, input: 4096, usageSeen: true, compacted: true},
		{name: "tool scope changed", prevInput: 4096, input: 4096, usageSeen: true, scopeChange: true},
		{name: "model changed", prevInput: 4096, input: 4096, usageSeen: true, modelChange: true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			var guard promptCacheGuard
			now := time.Now()
			req := cacheTestRequest()
			first := guard.checkBefore("key", req, "", false, now)
			if got := guard.recordAfter("key", first, contracts.TokenUsage{InputTokens: tc.prevInput}, true, nil, now); got != nil {
				t.Fatalf("first call flagged: %+v", got)
			}

			req.Messages[4].Content = "different ephemeral context"
			if tc.mutated {
				req.Messages[2].Content = "mutated history"
			}
			if tc.modelChange {
				req.Model = "new-model"
			}
			var scope string
			if tc.scopeChange {
				scope = "plan"
			}
			current := now.Add(tc.elapsed)
			check := guard.checkBefore("key", req, scope, tc.compacted, current)
			got := guard.recordAfter("key", check, contracts.TokenUsage{InputTokens: tc.input, CacheReadTokens: tc.read}, tc.usageSeen, nil, current)
			if (got != nil) != tc.want {
				t.Fatalf("unexpected miss = %+v, want detected %t", got, tc.want)
			}
			if got != nil && (got.Code != contracts.CacheAnomalyUnexpectedMiss || got.PrevInputTokens != tc.prevInput ||
				got.InputTokens != tc.input || got.CacheReadTokens != tc.read || got.Elapsed != tc.elapsed) {
				t.Fatalf("unexpected miss fields = %+v", got)
			}
		})
	}
}

func TestCacheGuardPreservesBaselineOnFailure(t *testing.T) {
	var guard promptCacheGuard
	now := time.Now()
	req := cacheTestRequest()
	check := guard.checkBefore("key", req, "", false, now)
	guard.recordAfter("key", check, contracts.TokenUsage{InputTokens: 5000}, true, nil, now)

	bad := cacheTestRequest()
	bad.Messages[2].Content = "failed request"
	checked := guard.checkBefore("key", bad, "", false, now)
	if got := guard.recordAfter("key", checked, contracts.TokenUsage{InputTokens: 100}, true, errors.New("failed"), now.Add(time.Minute)); got != nil {
		t.Fatalf("failed request flagged as a miss: %+v", got)
	}
	if got := guard.checkBefore("key", req, "", false, now); !got.localPrefixStable || got.prevInputTokens != 5000 || got.prevAt != now {
		t.Fatalf("baseline overwritten: %+v", got)
	}
}

func TestCacheGuardLRUConcurrent(t *testing.T) {
	var guard promptCacheGuard
	now := time.Now()
	req := cacheTestRequest()
	for i := range cacheGuardCapacity {
		key := fmt.Sprint(i)
		guard.recordAfter(key, guard.checkBefore(key, req, "", false, now), contracts.TokenUsage{}, false, nil, now)
	}
	if !guard.checkBefore("0", req, "", false, now).hasPrev {
		t.Fatal("key 0 missing before eviction")
	}
	guard.recordAfter("overflow", guard.checkBefore("overflow", req, "", false, now), contracts.TokenUsage{}, false, nil, now)
	if guard.checkBefore("1", req, "", false, now).hasPrev || !guard.checkBefore("0", req, "", false, now).hasPrev {
		t.Fatal("LRU did not evict the least recently accessed key")
	}
	var workers sync.WaitGroup
	for worker := range 8 {
		workers.Go(func() {
			for i := range cacheGuardCapacity {
				key := fmt.Sprint(worker + i)
				check := guard.checkBefore(key, req, "", false, now)
				guard.recordAfter(key, check, contracts.TokenUsage{}, false, nil, now)
			}
		})
	}
	workers.Wait()
	if len(guard.entries) != cacheGuardCapacity || guard.lru.Len() != cacheGuardCapacity {
		t.Fatalf("LRU size = %d, index size = %d", guard.lru.Len(), len(guard.entries))
	}
}

func TestBridgeCacheAnomaliesReachObserverAndProtectBaseline(t *testing.T) {
	const secret = "private-system-content"
	backend := &recordingBackend{}
	observer := &recordingObserver{}
	var anomalies []PromptCacheAnomaly
	var logs bytes.Buffer
	now := time.Now()
	bridge := &Bridge{
		Backend: backend, DefaultModel: "fixture-model", Observer: observer,
		Logger:         slog.New(slog.NewJSONHandler(&logs, nil)),
		Now:            func() time.Time { return now },
		OnCacheAnomaly: func(a PromptCacheAnomaly) { anomalies = append(anomalies, a) },
	}
	ctx := WithPromptCacheKey(t.Context(), "explicit-cache-key")
	for _, step := range []struct {
		system   string
		complete bool
	}{
		{"stable system", true},
		{secret, false},
		{"stable system", true},
	} {
		backend.events = []tukemodel.StreamEvent{
			{Type: tukemodel.EventResponseStart},
			{Type: tukemodel.EventUsage, Usage: &contracts.TokenUsage{InputTokens: 5000}},
		}
		if step.complete {
			backend.events = append(backend.events, tukemodel.StreamEvent{Type: tukemodel.EventResponseDone, Finish: &tukemodel.Finish{Reason: "stop"}})
		}
		request := &adkmodel.LLMRequest{
			Config:   &genai.GenerateContentConfig{SystemInstruction: genai.NewContentFromText(step.system, genai.RoleUser)},
			Contents: []*genai.Content{genai.NewContentFromText("question", genai.RoleUser)},
		}
		var lastResp *adkmodel.LLMResponse
		for resp, err := range bridge.GenerateContent(ctx, request, false) {
			if err != nil && step.complete {
				t.Fatal(err)
			}
			if resp != nil && !resp.Partial {
				lastResp = resp
			}
		}
		if step.complete && step.system == "stable system" && now.Sub(now) == 0 && len(anomalies) == 2 {
			records, ok := lastResp.CustomMetadata[contracts.PromptCacheAnomaliesMetadataKey].([]contracts.PromptCacheAnomalyRecord)
			if !ok || len(records) != 1 || records[0].Code != contracts.CacheAnomalyUnexpectedMiss || !strings.Contains(records[0].Summary, "缓存 0 命中") {
				t.Fatalf("expected unexpected_cache_miss metadata on final response, got %#v", lastResp.CustomMetadata)
			}
		}
		now = now.Add(time.Second)
	}
	if len(observer.calls) != 3 || observer.calls[1].err == nil ||
		observer.calls[1].diagnostics.CacheAnomalies[contracts.CacheAnomalySystemMutated] != 1 ||
		observer.calls[2].err != nil || observer.calls[2].diagnostics.CacheAnomalies[contracts.CacheAnomalyUnexpectedMiss] != 1 ||
		len(anomalies) != 2 || anomalies[0].Code != contracts.CacheAnomalySystemMutated ||
		anomalies[1].Code != contracts.CacheAnomalyUnexpectedMiss {
		t.Fatalf("observer calls = %+v, hook anomalies = %+v", observer.calls, anomalies)
	}
	if logged := logs.String(); !strings.Contains(logged, "prompt_cache_anomaly") || strings.Contains(logged, secret) ||
		strings.Contains(logged, "explicit-cache-key") || strings.Contains(fmt.Sprint(anomalies), secret) {
		t.Fatal("expected cache warnings and diagnostics with no prompt text or raw key in logs")
	}
}
