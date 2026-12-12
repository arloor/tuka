package tools

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"net/netip"
	"reflect"
	"strings"
	"testing"

	tukemodel "github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/model/adkbridge"
	"github.com/arloor/tuka/daemon/internal/model/provider/grok"
)

func TestModelSearchResponsesRoundTrip(t *testing.T) {
	var requests []map[string]any
	mode := "success"
	server := httptest.NewTLSServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/responses" {
			t.Errorf("path = %s", r.URL.Path)
		}
		var request map[string]any
		if err := json.NewDecoder(r.Body).Decode(&request); err != nil {
			t.Error(err)
		}
		requests = append(requests, request)
		if mode == "failure" {
			w.WriteHeader(401)
			fmt.Fprint(w, `{"error":{"message":"private-secret"}}`)
			return
		}
		if mode == "broken" {
			fmt.Fprint(w, "data: {}\n\n")
			return
		}
		response := map[string]any{
			"id": "resp_1", "status": "completed", "model": "grok-4.6",
			"output": []any{
				map[string]any{"id": "rs_1", "type": "reasoning", "encrypted_content": "private-continuation", "summary": []any{}},
				map[string]any{"id": "ws_1", "type": "web_search_call", "status": "completed", "action": map[string]any{"type": "search", "query": "news", "sources": []any{map[string]any{"url": "http://public.example/article", "title": "Article"}, map[string]any{"url": "https://example.com"}, map[string]any{"url": "file:///invalid"}}}},
				map[string]any{"id": "msg_1", "type": "message", "role": "assistant", "status": "completed", "content": []any{
					map[string]any{"type": "output_text", "text": "News [[1]](https://example.com)", "annotations": []any{
						map[string]any{"type": "url_citation", "url": "https://example.com", "title": "1", "start_index": 5, "end_index": 30},
					}},
				}},
			},
			"usage": map[string]any{"input_tokens": 10, "output_tokens": 20, "total_tokens": 30},
		}
		if mode == "empty" {
			response["output"] = []any{}
		}
		w.Header().Set("Content-Type", "text/event-stream")
		if mode != "empty" {
			delta, _ := json.Marshal(map[string]any{"type": "response.output_text.delta", "item_id": "msg_1", "output_index": 2, "content_index": 0, "delta": "News [[1]](https://example.com)"})
			fmt.Fprintf(w, "event: response.output_text.delta\ndata: %s\n\n", delta)
		}
		data, _ := json.Marshal(map[string]any{"type": "response.completed", "response": response})
		fmt.Fprintf(w, "event: response.completed\ndata: %s\n\n", data)
	}))
	defer server.Close()
	backend, err := grok.New(grok.Config{BaseURL: server.URL, HTTPClient: server.Client(), APIKey: func(context.Context) (string, error) { return "fixture", nil }})
	if err != nil {
		t.Fatal(err)
	}
	bridge := &adkbridge.Bridge{Backend: backend, DefaultModel: grok.DefaultModel, Thinking: tukemodel.ThinkingRequest{Level: tukemodel.ThinkingLow}, HostedTools: []tukemodel.HostedToolDefinition{{Type: tukemodel.HostedToolWebSearch}}}
	service := &modelSearch{Model: bridge, slots: make(chan struct{}, 5)}
	for range 2 {
		out, err := service.Search(context.Background(), ModelSearchInput{Query: "news"})
		if err != nil {
			t.Fatal(err)
		}
		if out.Summary != "News [[1]](https://example.com)" || len(out.Sources) != 2 || out.Sources[1].Title != "Article" || out.Sources[0].URL != "https://example.com" {
			t.Fatalf("output = %+v", out)
		}
		page := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			if r.URL.Path != "/article" {
				http.NotFound(w, r)
				return
			}
			fmt.Fprint(w, "original page details")
		}))
		defer page.Close()
		dial := &dialRecorder{target: page.Listener.Addr().String()}
		fetch, err := NewFetchService(FetchServiceConfig{Resolver: &fakeDNSResolver{answers: map[string][]netip.Addr{"public.example": {testPublicIP}}}, DialContext: dial.DialContext, ProxyFunc: noProxyFunc})
		if err != nil {
			t.Fatal(err)
		}
		details, err := fetch.Fetch(context.Background(), WebFetchInput{URL: out.Sources[1].URL})
		if err != nil || !strings.Contains(details.Content, "original page details") {
			t.Fatalf("details=%v err=%v", details, err)
		}
		encoded, _ := json.Marshal(out)
		if strings.Contains(string(encoded), "private-") {
			t.Fatal("provider continuation leaked")
		}
	}
	if !reflect.DeepEqual(requests[0], requests[1]) {
		t.Fatal("independent identical searches changed request/cache prefix")
	}
	request := requests[0]
	if strings.Contains(fmt.Sprint(request["include"]), "web_search_call.action.sources") {
		t.Fatal("unexpected OpenAI include for Grok")
	}
	tools := request["tools"].([]any)
	if len(tools) != 1 || tools[0].(map[string]any)["type"] != "web_search" {
		t.Fatalf("tools = %v", tools)
	}
	if request["max_output_tokens"] != float64(8192) {
		t.Fatalf("output budget = %v", request["max_output_tokens"])
	}
	for _, failure := range []string{"failure", "broken", "empty"} {
		mode = failure
		_, err := service.Search(context.Background(), ModelSearchInput{Query: "news"})
		if err == nil || strings.Contains(err.Error(), "private-secret") {
			t.Fatalf("%s error = %v", mode, err)
		}
	}
	before := len(requests)
	for _, query := range []string{" ", strings.Repeat("中", 2001)} {
		if _, err := service.Search(context.Background(), ModelSearchInput{Query: query}); err == nil {
			t.Fatal("invalid query accepted")
		}
	}
	ctx, cancel := context.WithCancel(context.Background())
	cancel()
	if _, err := service.Search(ctx, ModelSearchInput{Query: "news"}); err == nil {
		t.Fatal("cancelled search succeeded")
	}
	if len(requests) != before {
		t.Fatal("invalid/cancelled request reached provider")
	}
}
