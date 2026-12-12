package grok

import (
	"context"
	"encoding/json"
	"fmt"
	"maps"
	"net/http"
	"net/http/httptest"
	"os"
	"strings"
	"sync/atomic"
	"testing"

	tukemodel "github.com/arloor/tuka/daemon/internal/model"
)

func TestDefaultsAndCapabilities(t *testing.T) {
	backend, err := New(Config{APIKey: func(context.Context) (string, error) { return "fixture", nil }})
	if err != nil {
		t.Fatal(err)
	}
	capabilities, err := backend.Capabilities(context.Background(), DefaultModel)
	if err != nil {
		t.Fatal(err)
	}
	if DefaultModel != "grok-4.6" || capabilities.Protocol != tukemodel.ProtocolOpenAIResponses ||
		!capabilities.Streaming || !capabilities.ToolCalls || capabilities.Thinking != tukemodel.Supported ||
		capabilities.MaxContextTokens != DefaultMaxContextTokens || capabilities.MaxOutputTokens != DefaultMaxOutputTokens ||
		capabilities.Continuation != "client_items" || capabilities.ThinkingReplay != "encrypted_items" ||
		capabilities.CacheWriteUsage {
		t.Fatalf("default=%q capabilities=%#v", DefaultModel, capabilities)
	}
}

func TestResponsesManualReplayHostedSearchesAndVision(t *testing.T) {
	var calls atomic.Int32
	server := httptest.NewTLSServer(http.HandlerFunc(func(writer http.ResponseWriter, request *http.Request) {
		call := calls.Add(1)
		if request.URL.Path != "/responses" {
			t.Errorf("path = %q, want /responses", request.URL.Path)
		}
		var wire map[string]any
		if err := json.NewDecoder(request.Body).Decode(&wire); err != nil {
			t.Errorf("decode request: %v", err)
			return
		}
		for _, unsupported := range []string{"store", "context_management", "previous_response_id"} {
			if _, exists := wire[unsupported]; exists {
				t.Errorf("Grok request unexpectedly contains %s: %#v", unsupported, wire[unsupported])
			}
		}
		include, _ := wire["include"].([]any)
		if len(include) != 1 || include[0] != "reasoning.encrypted_content" {
			t.Errorf("Grok encrypted reasoning include = %#v", include)
		}
		if got := wire["prompt_cache_key"]; got != "stable-session-cache-key" {
			t.Errorf("prompt_cache_key = %#v, want stable session cache key", got)
		}
		reasoning, _ := wire["reasoning"].(map[string]any)
		if reasoning["effort"] != "high" || reasoning["summary"] != "concise" {
			t.Errorf("reasoning = %#v", reasoning)
		}
		tools, _ := wire["tools"].([]any)
		if len(tools) != 3 || tools[0].(map[string]any)["type"] != "web_search" ||
			tools[1].(map[string]any)["type"] != "x_search" ||
			tools[2].(map[string]any)["type"] != "code_interpreter" {
			t.Errorf("hosted tools = %#v", tools)
		}
		webTool := tools[0].(map[string]any)
		xTool := tools[1].(map[string]any)
		if webTool["enable_image_understanding"] != true || webTool["enable_image_search"] != true ||
			xTool["enable_image_understanding"] != true || xTool["enable_video_understanding"] != true {
			t.Errorf("hosted visual capabilities = %#v", tools)
		}
		input, _ := wire["input"].([]any)
		if call == 1 {
			encoded, _ := json.Marshal(input)
			if !strings.Contains(string(encoded), `"type":"input_image"`) || !strings.Contains(string(encoded), `"detail":"high"`) ||
				!strings.Contains(string(encoded), `"type":"input_file"`) || !strings.Contains(string(encoded), `"filename":"notes.md"`) {
				t.Errorf("attachment input missing: %s", encoded)
			}
		} else {
			var reasoningReplay, webSearchReplay, xSearchReplay, imageSearchReplay, imageViewReplay, videoViewReplay, codeReplay bool
			for _, raw := range input {
				item, _ := raw.(map[string]any)
				switch item["type"] {
				case "reasoning":
					_, hasSummary := item["summary"].([]any)
					_, hasStatus := item["status"]
					reasoningReplay = hasSummary && !hasStatus && item["encrypted_content"] == "encrypted-reasoning-1"
				case "web_search_call":
					webSearchReplay = item["id"] == "ws_1"
				case "custom_tool_call":
					switch item["name"] {
					case "x_keyword_search":
						xSearchReplay = item["id"] == "xs_1"
					case "search_images":
						imageSearchReplay = item["id"] == "img_search_1"
					case "view_image":
						imageViewReplay = item["id"] == "view_image_1"
					case "view_x_video":
						videoViewReplay = item["id"] == "view_video_1"
					}
				case "code_interpreter_call":
					codeReplay = item["id"] == "ci_1"
				}
			}
			if !reasoningReplay || !webSearchReplay || !xSearchReplay || !imageSearchReplay ||
				!imageViewReplay || !videoViewReplay || !codeReplay {
				t.Errorf("missing Grok manual replay items: %#v", input)
			}
		}

		writer.Header().Set("Content-Type", "text/event-stream")
		emitGrokSSE(t, writer, "response.created", map[string]any{
			"response": map[string]any{"id": fmt.Sprintf("resp_%d", call), "model": "grok-4.6-build", "status": "in_progress"},
		})
		emitGrokSSE(t, writer, "response.reasoning_summary_text.delta", map[string]any{
			"item_id": "rs_1", "output_index": 0, "delta": "需要搜索并查看图片。",
		})
		emitGrokSSE(t, writer, "response.web_search_call.searching", map[string]any{
			"item_id": "ws_1", "output_index": 1,
		})
		xSearchAddedItem := map[string]any{
			"id": "xs_1", "call_id": "xs_call-1", "name": "x_keyword_search",
			"type": "custom_tool_call", "status": "in_progress", "input": "",
		}
		emitGrokSSE(t, writer, "response.output_item.added", map[string]any{
			"output_index": 2, "item": xSearchAddedItem,
		})
		emitGrokSSE(t, writer, "response.custom_tool_call_input.delta", map[string]any{
			"item_id": "xs_1", "output_index": 2, "delta": `{"query":"latest posts"}`,
		})
		emitGrokSSE(t, writer, "response.custom_tool_call_input.done", map[string]any{
			"item_id": "xs_1", "output_index": 2, "input": `{"query":"latest posts"}`,
		})
		visualItems := []map[string]any{
			{"id": "img_search_1", "call_id": "img_search_call-1", "name": "search_images", "type": "custom_tool_call", "status": "completed", "input": `{"query":"starship"}`},
			{"id": "view_image_1", "call_id": "view_image_call-1", "name": "view_image", "type": "custom_tool_call", "status": "completed", "input": `{"url":"https://example.com/image.png"}`},
			{"id": "view_video_1", "call_id": "view_video_call-1", "name": "view_x_video", "type": "custom_tool_call", "status": "completed", "input": `{"url":"https://x.com/i/status/1"}`},
		}
		for offset, item := range visualItems {
			index := offset + 3
			added := maps.Clone(item)
			added["status"] = "in_progress"
			added["input"] = ""
			emitGrokSSE(t, writer, "response.output_item.added", map[string]any{"output_index": index, "item": added})
			emitGrokSSE(t, writer, "response.custom_tool_call_input.done", map[string]any{
				"item_id": item["id"], "output_index": index, "input": item["input"],
			})
		}
		emitGrokSSE(t, writer, "response.code_interpreter_call.in_progress", map[string]any{
			"item_id": "ci_1", "output_index": 6,
		})
		emitGrokSSE(t, writer, "response.code_interpreter_call_code.delta", map[string]any{
			"item_id": "ci_1", "output_index": 6, "delta": "print(42)",
		})
		emitGrokSSE(t, writer, "response.code_interpreter_call_code.done", map[string]any{
			"item_id": "ci_1", "output_index": 6, "code": "print(42)",
		})
		emitGrokSSE(t, writer, "response.code_interpreter_call.interpreting", map[string]any{
			"item_id": "ci_1", "output_index": 6,
		})
		emitGrokSSE(t, writer, "response.code_interpreter_call.completed", map[string]any{
			"item_id": "ci_1", "output_index": 6,
		})
		emitGrokSSE(t, writer, "response.output_text.delta", map[string]any{
			"item_id": "msg_1", "output_index": 7, "delta": "搜索完成。",
		})
		reasoningItem := map[string]any{
			"id": "rs_1", "type": "reasoning", "status": "completed",
			"summary":           []any{map[string]any{"type": "summary_text", "text": "需要搜索并查看图片。"}},
			"encrypted_content": "encrypted-reasoning-1",
		}
		searchItem := map[string]any{
			"id": "ws_1", "type": "web_search_call", "status": "completed",
			"action": map[string]any{"type": "search", "query": "latest information"},
		}
		xSearchItem := map[string]any{
			"results": []any{map[string]any{"url": "https://x.com/i/status/42"}},
			"id":      "xs_1", "call_id": "xs_call-1", "name": "x_keyword_search",
			"type": "custom_tool_call", "status": "completed", "input": `{"query":"latest posts"}`,
		}
		codeItem := map[string]any{
			"id": "ci_1", "type": "code_interpreter_call", "status": "completed",
			"container_id": "container_1", "code": "print(42)",
			"outputs": []any{map[string]any{"type": "logs", "logs": "42\n"}},
		}
		emitGrokSSE(t, writer, "response.output_item.done", map[string]any{"output_index": 0, "item": reasoningItem})
		emitGrokSSE(t, writer, "response.output_item.done", map[string]any{"output_index": 1, "item": searchItem})
		emitGrokSSE(t, writer, "response.output_item.done", map[string]any{"output_index": 2, "item": xSearchItem})
		for offset, item := range visualItems {
			emitGrokSSE(t, writer, "response.output_item.done", map[string]any{"output_index": offset + 3, "item": item})
		}
		emitGrokSSE(t, writer, "response.output_item.done", map[string]any{"output_index": 6, "item": codeItem})
		emitGrokSSE(t, writer, "response.completed", map[string]any{
			"response": map[string]any{
				"id": fmt.Sprintf("resp_%d", call), "model": "grok-4.6-build", "status": "completed",
				"citations": []string{"https://example.org/extra"},
				"output": []any{
					reasoningItem, searchItem, xSearchItem, visualItems[0], visualItems[1], visualItems[2], codeItem,
					map[string]any{"id": "msg_1", "type": "message", "role": "assistant", "status": "completed", "content": []any{map[string]any{"type": "output_text", "text": "搜索完成。", "annotations": []any{}}}},
				},
				"usage": map[string]any{
					"input_tokens": 30, "output_tokens": 10, "total_tokens": 40,
					"input_tokens_details":  map[string]any{"cached_tokens": 5},
					"output_tokens_details": map[string]any{"reasoning_tokens": 4},
				},
			},
		})
	}))
	defer server.Close()

	backend, err := New(Config{
		BaseURL: server.URL, Model: DefaultModel, HTTPClient: server.Client(),
		APIKey: func(context.Context) (string, error) { return "fixture", nil },
	})
	if err != nil {
		t.Fatal(err)
	}
	request := tukemodel.Request{
		Model: DefaultModel, PromptCacheKey: "stable-session-cache-key",
		Messages: []tukemodel.Message{{
			Role: "user", Content: "请搜索并分析图片",
			Images: []tukemodel.ImageInput{{Data: []byte("png"), MIMEType: "image/png"}},
			Files:  []tukemodel.FileInput{{Name: "notes.md", URL: "https://media.example/v1/media/file-token", MIMEType: "text/markdown"}},
		}},
		HostedTools: []tukemodel.HostedToolDefinition{
			{Type: tukemodel.HostedToolWebSearch, EnableImageUnderstanding: true, EnableImageSearch: true},
			{Type: tukemodel.HostedToolXSearch, EnableImageUnderstanding: true, EnableVideoUnderstanding: true},
			{Type: tukemodel.HostedToolCode},
		},
		Thinking: tukemodel.ThinkingRequest{Level: tukemodel.ThinkingHigh, Summary: true, PreserveItems: true},
	}
	var replay json.RawMessage
	for attempt := 1; attempt <= 2; attempt++ {
		if len(replay) > 0 {
			request.Messages = []tukemodel.Message{{Role: "assistant", RawItems: replay}, {Role: "user", Content: "继续"}}
		}
		stream, streamErr := backend.Stream(context.Background(), request)
		if streamErr != nil {
			t.Fatal(streamErr)
		}
		var thinking, text strings.Builder
		hostedStatuses := make(map[string]bool)
		for event, eventErr := range stream {
			if eventErr != nil {
				t.Fatal(eventErr)
			}
			switch event.Type {
			case tukemodel.EventThinkingDelta:
				thinking.WriteString(event.Delta)
			case tukemodel.EventTextDelta:
				text.WriteString(event.Delta)
			case tukemodel.EventHostedToolStatus:
				if event.HostedTool != nil {
					hostedStatuses[event.HostedTool.Name] = true
				}
			case tukemodel.EventResponseDone:
				if len(event.SearchSources) != 2 || event.SearchSources[0].URL != "https://x.com/i/status/42" || event.SearchSources[1].URL != "https://example.org/extra" {
					t.Fatalf("sources=%v", event.SearchSources)
				}
				replay, _ = json.Marshal(event.OpaqueItems)
			}
		}
		if thinking.String() != "需要搜索并查看图片。" || text.String() != "搜索完成。" ||
			!hostedStatuses["web_search"] || !hostedStatuses["x_search"] || !hostedStatuses["search_images"] ||
			!hostedStatuses["view_image"] || !hostedStatuses["view_x_video"] || !hostedStatuses["code_interpreter"] {
			t.Fatalf("thinking=%q text=%q hosted=%v", thinking.String(), text.String(), hostedStatuses)
		}
		var replayItems []json.RawMessage
		if json.Unmarshal(replay, &replayItems) != nil || len(replayItems) != 7 {
			t.Fatalf("replay = %s", replay)
		}
	}
}

func TestEncryptedOnlyReasoningReplayOmitsOutputStatus(t *testing.T) {
	var calls atomic.Int32
	server := httptest.NewTLSServer(http.HandlerFunc(func(writer http.ResponseWriter, request *http.Request) {
		call := calls.Add(1)
		var wire map[string]any
		if err := json.NewDecoder(request.Body).Decode(&wire); err != nil {
			t.Errorf("decode request: %v", err)
			return
		}
		include, _ := wire["include"].([]any)
		if len(include) != 1 || include[0] != "reasoning.encrypted_content" {
			t.Errorf("Grok encrypted reasoning include = %#v", include)
		}
		if call == 2 {
			input, _ := wire["input"].([]any)
			var replayed map[string]any
			for _, raw := range input {
				item, _ := raw.(map[string]any)
				if item["type"] == "reasoning" {
					replayed = item
					break
				}
			}
			if replayed == nil || replayed["id"] != "rs_hidden" || replayed["encrypted_content"] != "encrypted-only" {
				t.Errorf("encrypted-only reasoning replay = %#v", replayed)
			} else {
				if summary, ok := replayed["summary"].([]any); !ok || len(summary) != 0 {
					t.Errorf("encrypted-only reasoning summary = %#v", replayed["summary"])
				}
				if _, exists := replayed["status"]; exists {
					t.Errorf("output-only reasoning status was replayed: %#v", replayed)
				}
				if replayed["x_grok_extension"] != "preserved" {
					t.Errorf("Grok reasoning extension field was lost: %#v", replayed)
				}
			}
		}

		writer.Header().Set("Content-Type", "text/event-stream")
		responseID := fmt.Sprintf("resp_hidden_%d", call)
		emitGrokSSE(t, writer, "response.created", map[string]any{
			"response": map[string]any{"id": responseID, "model": DefaultModel, "status": "in_progress"},
		})
		text := "第一轮"
		output := []any{
			map[string]any{
				"id": "rs_hidden", "type": "reasoning", "status": "completed",
				"summary": []any{}, "encrypted_content": "encrypted-only", "x_grok_extension": "preserved",
			},
		}
		if call == 2 {
			text = "第二轮"
			output = nil
		}
		emitGrokSSE(t, writer, "response.output_text.delta", map[string]any{
			"item_id": fmt.Sprintf("msg_hidden_%d", call), "output_index": len(output), "delta": text,
		})
		output = append(output, map[string]any{
			"id": fmt.Sprintf("msg_hidden_%d", call), "type": "message", "role": "assistant", "status": "completed",
			"content": []any{map[string]any{"type": "output_text", "text": text, "annotations": []any{}}},
		})
		emitGrokSSE(t, writer, "response.completed", map[string]any{
			"response": map[string]any{
				"id": responseID, "model": DefaultModel, "status": "completed", "output": output,
			},
		})
	}))
	defer server.Close()

	backend, err := New(Config{
		BaseURL: server.URL, Model: DefaultModel, HTTPClient: server.Client(),
		APIKey: func(context.Context) (string, error) { return "fixture", nil },
	})
	if err != nil {
		t.Fatal(err)
	}
	request := tukemodel.Request{
		Model: DefaultModel, Messages: []tukemodel.Message{{Role: "user", Content: "保留隐藏推理"}},
		Thinking: tukemodel.ThinkingRequest{Level: tukemodel.ThinkingHigh, Summary: true, PreserveItems: true},
	}
	var firstText strings.Builder
	var replay []json.RawMessage
	stream, err := backend.Stream(t.Context(), request)
	if err != nil {
		t.Fatal(err)
	}
	for event, eventErr := range stream {
		if eventErr != nil {
			t.Fatal(eventErr)
		}
		switch event.Type {
		case tukemodel.EventTextDelta:
			firstText.WriteString(event.Delta)
		case tukemodel.EventResponseDone:
			replay = append([]json.RawMessage(nil), event.OpaqueItems...)
		}
	}
	if firstText.String() != "第一轮" || len(replay) != 1 {
		t.Fatalf("first response text=%q replay=%s", firstText.String(), replay)
	}
	rawReplay, err := json.Marshal(replay)
	if err != nil {
		t.Fatal(err)
	}
	request.Messages = []tukemodel.Message{
		{Role: "assistant", Content: firstText.String(), RawItems: rawReplay},
		{Role: "user", Content: "继续"},
	}
	stream, err = backend.Stream(t.Context(), request)
	if err != nil {
		t.Fatal(err)
	}
	for _, eventErr := range stream {
		if eventErr != nil {
			t.Fatal(eventErr)
		}
	}
	if calls.Load() != 2 {
		t.Fatalf("provider calls = %d, want 2", calls.Load())
	}
}

func TestThinkingOffOmitsUnsupportedReasoningParameter(t *testing.T) {
	server := httptest.NewTLSServer(http.HandlerFunc(func(writer http.ResponseWriter, request *http.Request) {
		var wire map[string]any
		if err := json.NewDecoder(request.Body).Decode(&wire); err != nil {
			t.Fatal(err)
		}
		if _, exists := wire["reasoning"]; exists {
			t.Errorf("Grok auxiliary request unexpectedly contains reasoning: %#v", wire["reasoning"])
		}
		writer.Header().Set("Content-Type", "text/event-stream")
		emitGrokSSE(t, writer, "response.created", map[string]any{"response": map[string]any{"id": "resp_aux", "model": "grok-4.6-build"}})
		emitGrokSSE(t, writer, "response.output_text.delta", map[string]any{"item_id": "msg_aux", "output_index": 0, "delta": "标题"})
		emitGrokSSE(t, writer, "response.completed", map[string]any{"response": map[string]any{
			"id": "resp_aux", "model": "grok-4.6-build", "status": "completed",
			"output": []any{
				map[string]any{
					"id": "msg_aux", "type": "message", "role": "assistant", "status": "completed",
					"content": []any{map[string]any{"type": "output_text", "text": "标题", "annotations": []any{}}},
				},
			},
		}})
	}))
	defer server.Close()

	backend, err := New(Config{BaseURL: server.URL, HTTPClient: server.Client(), APIKey: func(context.Context) (string, error) { return "fixture", nil }})
	if err != nil {
		t.Fatal(err)
	}
	stream, err := backend.Stream(context.Background(), tukemodel.Request{
		Model: DefaultModel, Messages: []tukemodel.Message{{Role: "user", Content: "生成标题"}},
		Thinking: tukemodel.ThinkingRequest{Level: tukemodel.ThinkingOff},
	})
	if err != nil {
		t.Fatal(err)
	}
	for _, eventErr := range stream {
		if eventErr != nil {
			t.Fatal(eventErr)
		}
	}
}

func TestLiveManualContextWebSearchAndVision(t *testing.T) {
	if os.Getenv("TUKE_RUN_GROK_INTEGRATION") != "1" {
		t.Skip("set TUKE_RUN_GROK_INTEGRATION=1 to run the paid Grok release gate")
	}
	key := strings.TrimSpace(os.Getenv("GROK_API_KEY"))
	if key == "" {
		t.Fatal("GROK_API_KEY is required for the Grok release gate")
	}
	backend, err := New(Config{APIKey: func(context.Context) (string, error) { return key, nil }})
	if err != nil {
		t.Fatal(err)
	}
	original := tukemodel.Message{
		Role: "user", Content: "请记住暗号“蓝鲸17”，使用网页搜索确认今天日期，并用一句话描述图片。",
		Images: []tukemodel.ImageInput{{
			URL: "https://science.nasa.gov/wp-content/uploads/2023/09/web-first-images-release.png", MIMEType: "image/png",
		}},
	}
	request := tukemodel.Request{
		Model: DefaultModel, Messages: []tukemodel.Message{original},
		HostedTools:     []tukemodel.HostedToolDefinition{{Type: tukemodel.HostedToolWebSearch}},
		Thinking:        tukemodel.ThinkingRequest{Level: tukemodel.ThinkingHigh, Summary: true, PreserveItems: true},
		MaxOutputTokens: 2_000,
	}
	firstText, replay, webStatuses := collectLiveResponse(t, backend, request)
	if firstText == "" || strings.Contains(firstText, "<|eos|>") || webStatuses == 0 || len(replay) == 0 {
		t.Fatalf("first response text=%q web_statuses=%d replay_items=%d", firstText, webStatuses, len(replay))
	}
	rawReplay, err := json.Marshal(replay)
	if err != nil {
		t.Fatal(err)
	}
	request.Messages = []tukemodel.Message{
		original,
		{Role: "assistant", Content: firstText, RawItems: rawReplay},
		{Role: "user", Content: "刚才的暗号是什么？只回复暗号。"},
	}
	secondText, _, _ := collectLiveResponse(t, backend, request)
	if !strings.Contains(secondText, "蓝鲸17") || strings.Contains(secondText, "<|eos|>") {
		t.Fatalf("manual context response = %q", secondText)
	}
}

func TestLiveXSearchAndReplay(t *testing.T) {
	if os.Getenv("TUKE_RUN_GROK_INTEGRATION") != "1" {
		t.Skip("set TUKE_RUN_GROK_INTEGRATION=1 to run the paid Grok release gate")
	}
	key := strings.TrimSpace(os.Getenv("GROK_API_KEY"))
	if key == "" {
		t.Fatal("GROK_API_KEY is required for the Grok release gate")
	}
	backend, err := New(Config{APIKey: func(context.Context) (string, error) { return key, nil }})
	if err != nil {
		t.Fatal(err)
	}
	original := tukemodel.Message{
		Role: "user", Content: "记住暗号“星舰29”，使用 X 搜索查找 xAI 账号的一条近期公开帖子，并简短回答。",
	}
	request := tukemodel.Request{
		Model: DefaultModel, Messages: []tukemodel.Message{original},
		HostedTools:     []tukemodel.HostedToolDefinition{{Type: tukemodel.HostedToolXSearch}},
		Thinking:        tukemodel.ThinkingRequest{Level: tukemodel.ThinkingHigh, Summary: true, PreserveItems: true},
		MaxOutputTokens: 2_000,
	}
	firstText, replay, xStatuses := collectLiveHostedResponse(t, backend, request, "x_search")
	if firstText == "" || xStatuses == 0 || len(replay) == 0 {
		t.Fatalf("first response text=%q x_statuses=%d replay_items=%d", firstText, xStatuses, len(replay))
	}
	foundXCall := false
	for _, raw := range replay {
		var item struct {
			Type   string `json:"type"`
			Name   string `json:"name"`
			CallID string `json:"call_id"`
		}
		if json.Unmarshal(raw, &item) == nil && item.Type == "custom_tool_call" &&
			(strings.HasPrefix(item.Name, "x_") || strings.HasPrefix(item.CallID, "xs_call-")) {
			foundXCall = true
		}
	}
	if !foundXCall {
		t.Fatalf("X search call missing from replay: %s", replay)
	}
	rawReplay, err := json.Marshal(replay)
	if err != nil {
		t.Fatal(err)
	}
	request.Messages = []tukemodel.Message{
		original,
		{Role: "assistant", Content: firstText, RawItems: rawReplay},
		{Role: "user", Content: "刚才的暗号是什么？只回复暗号。"},
	}
	secondText, _, _ := collectLiveHostedResponse(t, backend, request, "x_search")
	if !strings.Contains(secondText, "星舰29") {
		t.Fatalf("manual X-search context response = %q", secondText)
	}
}

func TestLiveCodeInterpreterAndReplay(t *testing.T) {
	if os.Getenv("TUKE_RUN_GROK_INTEGRATION") != "1" {
		t.Skip("set TUKE_RUN_GROK_INTEGRATION=1 to run the paid Grok release gate")
	}
	key := strings.TrimSpace(os.Getenv("GROK_API_KEY"))
	if key == "" {
		t.Fatal("GROK_API_KEY is required for the Grok release gate")
	}
	backend, err := New(Config{APIKey: func(context.Context) (string, error) { return key, nil }})
	if err != nil {
		t.Fatal(err)
	}
	original := tukemodel.Message{
		Role: "user", Content: "记住暗号“矩阵31”，使用代码解释器精确计算第 100 个斐波那契数，并简短回答。",
	}
	request := tukemodel.Request{
		Model: DefaultModel, Messages: []tukemodel.Message{original},
		HostedTools:     []tukemodel.HostedToolDefinition{{Type: tukemodel.HostedToolCode}},
		Thinking:        tukemodel.ThinkingRequest{Level: tukemodel.ThinkingHigh, Summary: true, PreserveItems: true},
		MaxOutputTokens: 2_000,
	}
	firstText, replay, codeStatuses := collectLiveHostedResponse(t, backend, request, "code_interpreter")
	if firstText == "" || codeStatuses == 0 || len(replay) == 0 {
		t.Fatalf("first response text=%q code_statuses=%d replay_items=%d", firstText, codeStatuses, len(replay))
	}
	foundCodeCall := false
	for _, raw := range replay {
		var item struct {
			Type string `json:"type"`
		}
		if json.Unmarshal(raw, &item) == nil && item.Type == "code_interpreter_call" {
			foundCodeCall = true
		}
	}
	if !foundCodeCall {
		t.Fatalf("code interpreter call missing from replay: %s", replay)
	}
	rawReplay, err := json.Marshal(replay)
	if err != nil {
		t.Fatal(err)
	}
	request.Messages = []tukemodel.Message{
		original,
		{Role: "assistant", Content: firstText, RawItems: rawReplay},
		{Role: "user", Content: "刚才的暗号是什么？只回复暗号。"},
	}
	secondText, _, _ := collectLiveHostedResponse(t, backend, request, "code_interpreter")
	if !strings.Contains(secondText, "矩阵31") {
		t.Fatalf("manual code-interpreter context response = %q", secondText)
	}
}

func collectLiveHostedResponse(t *testing.T, backend tukemodel.LLMBackend, request tukemodel.Request, hostedName string) (string, []json.RawMessage, int) {
	t.Helper()
	stream, err := backend.Stream(t.Context(), request)
	if err != nil {
		t.Fatal(err)
	}
	var text strings.Builder
	var replay []json.RawMessage
	hostedStatuses := 0
	for event, eventErr := range stream {
		if eventErr != nil {
			t.Fatal(eventErr)
		}
		switch event.Type {
		case tukemodel.EventTextDelta:
			text.WriteString(event.Delta)
		case tukemodel.EventHostedToolStatus:
			if event.HostedTool != nil && event.HostedTool.Name == hostedName {
				hostedStatuses++
			}
		case tukemodel.EventResponseDone:
			replay = append([]json.RawMessage(nil), event.OpaqueItems...)
		}
	}
	return text.String(), replay, hostedStatuses
}

func collectLiveResponse(t *testing.T, backend tukemodel.LLMBackend, request tukemodel.Request) (string, []json.RawMessage, int) {
	t.Helper()
	stream, err := backend.Stream(t.Context(), request)
	if err != nil {
		t.Fatal(err)
	}
	var text strings.Builder
	var replay []json.RawMessage
	webStatuses := 0
	for event, eventErr := range stream {
		if eventErr != nil {
			t.Fatal(eventErr)
		}
		switch event.Type {
		case tukemodel.EventTextDelta:
			text.WriteString(event.Delta)
		case tukemodel.EventHostedToolStatus:
			webStatuses++
		case tukemodel.EventResponseDone:
			replay = append([]json.RawMessage(nil), event.OpaqueItems...)
		}
	}
	return text.String(), replay, webStatuses
}

func emitGrokSSE(t *testing.T, writer http.ResponseWriter, eventType string, fields map[string]any) {
	t.Helper()
	fields["type"] = eventType
	payload, err := json.Marshal(fields)
	if err != nil {
		t.Fatal(err)
	}
	_, _ = fmt.Fprintf(writer, "event: %s\ndata: %s\n\n", eventType, payload)
}

func TestRejectsInsecureBaseURL(t *testing.T) {
	_, err := New(Config{BaseURL: "http://grok.invalid", APIKey: func(context.Context) (string, error) { return "fixture", nil }})
	if err == nil {
		t.Fatal("expected insecure Grok base URL to be rejected")
	}
}
