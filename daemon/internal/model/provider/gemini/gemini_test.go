package gemini

import (
	"context"
	"encoding/base64"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"sync/atomic"
	"testing"

	"cloud.google.com/go/auth"
	"github.com/arloor/tuka/daemon/internal/contracts"
	tukemodel "github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/model/adkbridge"
	"github.com/arloor/tuka/daemon/internal/model/contextusage"
	adkmodel "google.golang.org/adk/v2/model"
	"google.golang.org/genai"
)

type staticTokenProvider struct {
	token string
}

func (p staticTokenProvider) Token(context.Context) (*auth.Token, error) {
	return &auth.Token{Value: p.token, Type: "Bearer"}, nil
}

func writeSSEChunks(w http.ResponseWriter, chunks ...string) {
	w.Header().Set("Content-Type", "text/event-stream")
	flusher, _ := w.(http.Flusher)
	for _, chunk := range chunks {
		_, _ = fmt.Fprintf(w, "data: %s\n\n", chunk)
		if flusher != nil {
			flusher.Flush()
		}
	}
}

func TestDefaultBaseURLForLocation(t *testing.T) {
	cases := map[string]string{
		"":            "https://aiplatform.googleapis.com/",
		"global":      "https://aiplatform.googleapis.com/",
		"GLOBAL":      "https://aiplatform.googleapis.com/",
		"us":          "https://aiplatform.us.rep.googleapis.com/",
		"eu":          "https://aiplatform.eu.rep.googleapis.com/",
		"us-central1": "https://us-central1-aiplatform.googleapis.com/",
	}
	for loc, want := range cases {
		if got := DefaultBaseURLForLocation(loc); got != want {
			t.Errorf("DefaultBaseURLForLocation(%q) = %q, want %q", loc, got, want)
		}
	}
}

func TestStreamExpressModeAPIKeyAndThinking(t *testing.T) {
	var capturedPath string
	var capturedKey string
	var capturedBody map[string]any

	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		capturedPath = r.URL.Path
		capturedKey = r.Header.Get("x-goog-api-key")
		raw, err := io.ReadAll(r.Body)
		if err != nil {
			t.Errorf("read request body: %v", err)
		}
		if err := json.Unmarshal(raw, &capturedBody); err != nil {
			t.Errorf("unmarshal request body: %v", err)
		}
		writeSSEChunks(w,
			`{"responseId":"resp-1","modelVersion":"gemini-4-hydrogen","candidates":[{"content":{"role":"model","parts":[{"text":"Checking workspace...","thought":true}]}}]}`,
			`{"responseId":"resp-1","modelVersion":"gemini-4-hydrogen","candidates":[{"content":{"role":"model","parts":[{"text":"Hello "}]}}]}`,
			`{"responseId":"resp-1","modelVersion":"gemini-4-hydrogen","candidates":[{"content":{"role":"model","parts":[{"text":"world!"}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":120,"cachedContentTokenCount":40,"candidatesTokenCount":15,"thoughtsTokenCount":25,"totalTokenCount":160}}`,
		)
	}))
	defer server.Close()

	backend, err := New(Config{
		BaseURL:    server.URL,
		APIKey:     func(context.Context) (string, error) { return "vertex-express-key", nil },
		HTTPClient: server.Client(),
	})
	if err != nil {
		t.Fatalf("New: %v", err)
	}

	stream, err := backend.Stream(context.Background(), tukemodel.Request{
		Model: DefaultModel,
		Messages: []tukemodel.Message{
			{Role: "system", Content: "You are Tuka."},
			{Role: "user", Content: "Say hi"},
		},
		Thinking: tukemodel.ThinkingRequest{Level: tukemodel.ThinkingHigh, Summary: true, PreserveItems: true},
	})
	if err != nil {
		t.Fatalf("Stream: %v", err)
	}

	var thinking, text strings.Builder
	var usage *contracts.TokenUsage
	var doneEvent *tukemodel.StreamEvent
	for ev, err := range stream {
		if err != nil {
			t.Fatalf("stream error: %v", err)
		}
		switch ev.Type {
		case tukemodel.EventThinkingDelta:
			thinking.WriteString(ev.Delta)
		case tukemodel.EventTextDelta:
			text.WriteString(ev.Delta)
		case tukemodel.EventUsage:
			usage = ev.Usage
		case tukemodel.EventResponseDone:
			cp := ev
			doneEvent = &cp
		}
	}

	if capturedKey != "vertex-express-key" {
		t.Fatalf("x-goog-api-key = %q, want vertex-express-key", capturedKey)
	}
	if !strings.HasSuffix(capturedPath, "/publishers/google/models/gemini-4-hydrogen:streamGenerateContent") {
		t.Fatalf("unexpected request path %q", capturedPath)
	}
	genCfg, _ := capturedBody["generationConfig"].(map[string]any)
	thinkingCfg, _ := genCfg["thinkingConfig"].(map[string]any)
	if thinkingCfg["thinkingLevel"] != "HIGH" {
		t.Fatalf("thinkingLevel = %#v, want HIGH", thinkingCfg["thinkingLevel"])
	}
	if _, hasBudget := thinkingCfg["thinkingBudget"]; hasBudget {
		t.Fatalf("gemini-4-hydrogen must not send thinkingBudget, got %#v", thinkingCfg)
	}
	if thinking.String() != "Checking workspace..." {
		t.Fatalf("thinking = %q", thinking.String())
	}
	if text.String() != "Hello world!" {
		t.Fatalf("text = %q", text.String())
	}
	if usage == nil || usage.InputTokens != 120 || usage.CacheReadTokens != 40 || usage.OutputTokens != 15 || usage.ReasoningTokens != 25 {
		t.Fatalf("unexpected usage: %+v", usage)
	}
	if doneEvent == nil || doneEvent.Finish == nil || doneEvent.Finish.Reason != "stop" {
		t.Fatalf("unexpected done event: %+v", doneEvent)
	}
}

func TestStreamGoogleAIStudio(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if got := r.URL.Path; got != "/v1beta/models/gemini-4-hydrogen:streamGenerateContent" {
			t.Errorf("unexpected request path %q", got)
		}
		if r.Header.Get("x-goog-api-key") != "studio-test-key" {
			t.Error("expected the AI Studio key in x-goog-api-key")
		}
		writeSSEChunks(w, `{"candidates":[{"content":{"role":"model","parts":[{"text":"Studio OK"}]},"finishReason":"STOP"}]}`)
	}))
	defer server.Close()

	backend, err := New(Config{
		UseDeveloperAPI: true,
		BaseURL:         server.URL,
		HTTPClient:      server.Client(),
		APIKey:          func(context.Context) (string, error) { return "studio-test-key", nil },
	})
	if err != nil {
		t.Fatal(err)
	}
	ctx := context.Background()
	stream, err := backend.Stream(ctx, tukemodel.Request{
		Messages: []tukemodel.Message{{Role: "user", Content: "Say hi"}},
	})
	if err != nil {
		t.Fatal(err)
	}
	var reply strings.Builder
	for event, err := range stream {
		if err != nil {
			t.Fatal(err)
		}
		if event.Type == tukemodel.EventTextDelta {
			reply.WriteString(event.Delta)
		}
	}
	if reply.String() != "Studio OK" {
		t.Fatalf("reply = %q, want Studio OK", reply.String())
	}
}

func TestStreamProjectLocationOAuthAndToolReplayWithThoughtSignature(t *testing.T) {
	sigBytes := []byte("opaque-gemini4-thought-signature")
	sigB64 := base64.StdEncoding.EncodeToString(sigBytes)

	var callCount int
	var secondTurnReq map[string]any
	var capturedAuth string
	var capturedQuotaProject string
	var capturedPath string

	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		callCount++
		capturedAuth = r.Header.Get("Authorization")
		capturedQuotaProject = r.Header.Get("X-Goog-User-Project")
		capturedPath = r.URL.Path
		raw, _ := io.ReadAll(r.Body)

		if callCount == 1 {
			writeSSEChunks(w,
				fmt.Sprintf(`{"responseId":"resp-tool-1","modelVersion":"gemini-4-hydrogen","candidates":[{"content":{"role":"model","parts":[{"text":"Need two files.","thought":true},{"functionCall":{"id":"fc_1","name":"read_file","args":{"path":"a.go"}},"thoughtSignature":%q},{"functionCall":{"id":"fc_2","name":"read_file","args":{"path":"b.go"}}}]},"finishReason":"STOP"}]}`, sigB64),
			)
			return
		}
		if err := json.Unmarshal(raw, &secondTurnReq); err != nil {
			t.Errorf("unmarshal second turn: %v", err)
		}
		writeSSEChunks(w,
			`{"responseId":"resp-tool-2","modelVersion":"gemini-4-hydrogen","candidates":[{"content":{"role":"model","parts":[{"text":"Done reading both files."}]},"finishReason":"STOP"}]}`,
		)
	}))
	defer server.Close()

	creds := auth.NewCredentials(&auth.CredentialsOptions{
		TokenProvider: staticTokenProvider{token: "test-gcp-oauth-token"},
		QuotaProjectIDProvider: auth.CredentialsPropertyFunc(func(context.Context) (string, error) {
			return "my-quota-proj", nil
		}),
	})

	backend, err := New(Config{
		BaseURL:     server.URL,
		Project:     "my-gcp-proj",
		Location:    "global",
		Credentials: creds,
		HTTPClient:  server.Client(),
	})
	if err != nil {
		t.Fatalf("New: %v", err)
	}

	bridge := &adkbridge.Bridge{
		Backend:      backend,
		DefaultModel: DefaultModel,
		Thinking:     tukemodel.ThinkingRequest{Level: tukemodel.ThinkingHigh, PreserveItems: true, Summary: true},
	}

	// Turn 1: model responds with parallel function calls and a ThoughtSignature.
	var turn1Final *adkmodel.LLMResponse
	for resp, err := range bridge.GenerateContent(context.Background(), &adkmodel.LLMRequest{
		Model: DefaultModel,
		Contents: []*genai.Content{
			{Role: genai.RoleUser, Parts: []*genai.Part{{Text: "Read a.go and b.go"}}},
		},
		Config: &genai.GenerateContentConfig{
			Tools: []*genai.Tool{{
				FunctionDeclarations: []*genai.FunctionDeclaration{{
					Name:        "read_file",
					Description: "Read a file",
					ParametersJsonSchema: map[string]any{
						"type": "object",
						"properties": map[string]any{
							"path": map[string]any{"type": "string"},
						},
						"required": []string{"path"},
					},
				}},
			}},
		},
	}, true) {
		if err != nil {
			t.Fatalf("turn 1 error: %v", err)
		}
		if !resp.Partial {
			turn1Final = resp
		}
	}
	if turn1Final == nil || turn1Final.Content == nil {
		t.Fatal("missing turn 1 final response")
	}
	if capturedAuth != "Bearer test-gcp-oauth-token" {
		t.Fatalf("Authorization = %q, want Bearer test-gcp-oauth-token", capturedAuth)
	}
	if capturedQuotaProject != "my-quota-proj" {
		t.Fatalf("X-Goog-User-Project = %q, want my-quota-proj", capturedQuotaProject)
	}
	if !strings.Contains(capturedPath, "/projects/my-gcp-proj/locations/global/publishers/google/models/gemini-4-hydrogen:streamGenerateContent") {
		t.Fatalf("unexpected Vertex AI path %q", capturedPath)
	}

	// Turn 2: feed turn1Final back with both FunctionResponses; verify ThoughtSignature
	// replay and that parallel FunctionResponses are merged into one user Content.
	var turn2Text string
	for resp, err := range bridge.GenerateContent(context.Background(), &adkmodel.LLMRequest{
		Model: DefaultModel,
		Contents: []*genai.Content{
			{Role: genai.RoleUser, Parts: []*genai.Part{{Text: "Read a.go and b.go"}}},
			turn1Final.Content,
			{Role: genai.RoleUser, Parts: []*genai.Part{
				{FunctionResponse: &genai.FunctionResponse{ID: "fc_1", Name: "read_file", Response: map[string]any{"content": "package a"}}},
				{FunctionResponse: &genai.FunctionResponse{ID: "fc_2", Name: "read_file", Response: map[string]any{"content": "package b"}}},
			}},
		},
	}, true) {
		if err != nil {
			t.Fatalf("turn 2 error: %v", err)
		}
		if !resp.Partial && resp.Content != nil {
			for _, p := range resp.Content.Parts {
				if !p.Thought {
					turn2Text += p.Text
				}
			}
		}
	}
	if turn2Text != "Done reading both files." {
		t.Fatalf("turn 2 text = %q", turn2Text)
	}

	contents, _ := secondTurnReq["contents"].([]any)
	if len(contents) != 3 {
		t.Fatalf("expected 3 contents (user, model, merged user tool responses), got %d: %#v", len(contents), contents)
	}
	modelContent, _ := contents[1].(map[string]any)
	modelParts, _ := modelContent["parts"].([]any)
	foundSignature := false
	for _, rawPart := range modelParts {
		pm, _ := rawPart.(map[string]any)
		if fc, ok := pm["functionCall"].(map[string]any); ok && fc["id"] == "fc_1" {
			if pm["thoughtSignature"] == sigB64 {
				foundSignature = true
			}
		}
	}
	if !foundSignature {
		t.Fatalf("second turn did not replay thoughtSignature on fc_1: %#v", modelParts)
	}
	toolContent, _ := contents[2].(map[string]any)
	toolParts, _ := toolContent["parts"].([]any)
	if len(toolParts) != 2 {
		t.Fatalf("expected 2 merged functionResponse parts in single user turn, got %d: %#v", len(toolParts), toolParts)
	}
}

func TestThinkingConfigLevelsAndGemini4Restrictions(t *testing.T) {
	// Gemini 4 Hydrogen: ThinkingOff + AllowEnable must use LOW with IncludeThoughts=false (never MINIMAL or ThinkingBudget).
	cfg, err := buildThinkingConfig("gemini-4-hydrogen", tukemodel.ThinkingRequest{
		Level:       tukemodel.ThinkingOff,
		AllowEnable: true,
	}, false)
	if err != nil {
		t.Fatalf("buildThinkingConfig off: %v", err)
	}
	if cfg.ThinkingLevel != genai.ThinkingLevelLow || cfg.IncludeThoughts || cfg.ThinkingBudget != nil {
		t.Fatalf("unexpected gemini-4 off config: %+v", cfg)
	}

	cfg, err = buildThinkingConfig("gemini-4-hydrogen", tukemodel.ThinkingRequest{
		Level: tukemodel.ThinkingXHigh,
	}, false)
	if err != nil {
		t.Fatalf("buildThinkingConfig xhigh: %v", err)
	}
	if cfg.ThinkingLevel != genai.ThinkingLevel("XHIGH") || !cfg.IncludeThoughts || cfg.ThinkingBudget != nil {
		t.Fatalf("unexpected gemini-4 xhigh config: %+v", cfg)
	}

	cfg, err = buildThinkingConfig("gemini-4-hydrogen", tukemodel.ThinkingRequest{
		Level: tukemodel.ThinkingMax,
	}, true)
	if err != nil {
		t.Fatalf("buildThinkingConfig max downgrade: %v", err)
	}
	if cfg.ThinkingLevel != genai.ThinkingLevel("XHIGH") {
		t.Fatalf("ThinkingMax downgrade = %q, want XHIGH", cfg.ThinkingLevel)
	}

	// Gemini 2.5 Flash allows disabling via ThinkingBudget = 0.
	cfg25, err := buildThinkingConfig("gemini-2.5-flash", tukemodel.ThinkingRequest{
		Level: tukemodel.ThinkingOff,
	}, false)
	if err != nil {
		t.Fatalf("buildThinkingConfig 2.5 flash: %v", err)
	}
	if cfg25.ThinkingBudget == nil || *cfg25.ThinkingBudget != 0 || cfg25.ThinkingLevel != "" {
		t.Fatalf("unexpected gemini-2.5-flash off config: %+v", cfg25)
	}
}

func TestHostedWebSearchGroundingCitations(t *testing.T) {
	var capturedBody map[string]any
	visible := "北京今天晴。"
	// "北京今天" is 12 UTF-8 bytes (4 runes), "北京今天晴。" is 18 UTF-8 bytes (6 runes).
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		raw, _ := io.ReadAll(r.Body)
		_ = json.Unmarshal(raw, &capturedBody)
		chunk := map[string]any{
			"responseId":   "resp-search-1",
			"modelVersion": "gemini-4-hydrogen",
			"candidates": []any{map[string]any{
				"content": map[string]any{
					"role":  "model",
					"parts": []any{map[string]any{"text": visible}},
				},
				"finishReason": "STOP",
				"groundingMetadata": map[string]any{
					"webSearchQueries": []string{"北京天气"},
					"groundingChunks": []any{map[string]any{
						"web": map[string]any{
							"uri":   "https://weather.example/beijing",
							"title": "北京天气预报",
						},
					}, map[string]any{"web": map[string]any{"uri": "https://weather.example/extra", "title": "Extra"}}},
					"groundingSupports": []any{map[string]any{
						"segment": map[string]any{
							"startIndex": 0,
							"endIndex":   len(visible),
							"text":       visible,
						},
						"groundingChunkIndices": []int{0},
					}},
				},
			}},
		}
		encoded, _ := json.Marshal(chunk)
		writeSSEChunks(w, string(encoded))
	}))
	defer server.Close()

	backend, err := New(Config{
		BaseURL:    server.URL,
		APIKey:     func(context.Context) (string, error) { return "key", nil },
		HTTPClient: server.Client(),
	})
	if err != nil {
		t.Fatal(err)
	}

	stream, err := backend.Stream(context.Background(), tukemodel.Request{
		Model:       DefaultModel,
		Messages:    []tukemodel.Message{{Role: "user", Content: "北京天气"}},
		HostedTools: []tukemodel.HostedToolDefinition{{Type: tukemodel.HostedToolWebSearch}},
	})
	if err != nil {
		t.Fatal(err)
	}

	var hostedSeen bool
	var citations []tukemodel.Citation
	for ev, err := range stream {
		if err != nil {
			t.Fatal(err)
		}
		if ev.Type == tukemodel.EventHostedToolStatus && ev.HostedTool != nil && ev.HostedTool.Name == "web_search" {
			hostedSeen = true
		}
		if ev.Type == tukemodel.EventResponseDone {
			if len(ev.SearchSources) != 2 || ev.SearchSources[1].Title != "Extra" {
				t.Fatalf("sources=%v", ev.SearchSources)
			}
			citations = ev.Citations
		}
	}

	toolsRaw, _ := capturedBody["tools"].([]any)
	if len(toolsRaw) != 1 {
		t.Fatalf("expected googleSearch tool in request, got %#v", capturedBody["tools"])
	}
	if !hostedSeen {
		t.Fatal("expected hosted_tool_status event for web_search")
	}
	if len(citations) != 1 {
		t.Fatalf("citations = %#v, want 1", citations)
	}
	if citations[0].StartIndex != 0 || citations[0].EndIndex != 6 || citations[0].URL != "https://weather.example/beijing" {
		t.Fatalf("unexpected citation rune indices/url: %+v", citations[0])
	}
}

func TestMultimodalImageAndFileInputs(t *testing.T) {
	var capturedBody map[string]any
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		raw, _ := io.ReadAll(r.Body)
		_ = json.Unmarshal(raw, &capturedBody)
		writeSSEChunks(w,
			`{"responseId":"resp-mm","modelVersion":"gemini-4-hydrogen","candidates":[{"content":{"role":"model","parts":[{"text":"Analyzed."}]},"finishReason":"STOP"}]}`,
		)
	}))
	defer server.Close()

	imgBytes := []byte{0x89, 'P', 'N', 'G'}
	pdfBytes := []byte("%PDF-1.7 sample")

	backend, err := New(Config{
		BaseURL:    server.URL,
		APIKey:     func(context.Context) (string, error) { return "key", nil },
		HTTPClient: server.Client(),
		MediaReader: func(_ context.Context, uri string) ([]byte, string, error) {
			switch uri {
			case "tuka-media://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa":
				return imgBytes, "image/png", nil
			case "tuka-media://bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb":
				return pdfBytes, "application/pdf", nil
			default:
				return nil, "", fmt.Errorf("unexpected uri %s", uri)
			}
		},
	})
	if err != nil {
		t.Fatal(err)
	}

	stream, err := backend.Stream(context.Background(), tukemodel.Request{
		Model: DefaultModel,
		Messages: []tukemodel.Message{{
			Role:    "user",
			Content: "Inspect attachments",
			Images: []tukemodel.ImageInput{
				{URL: "tuka-media://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", MIMEType: "image/png"},
			},
			Files: []tukemodel.FileInput{
				{Name: "doc.pdf", URL: "tuka-media://bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb", MIMEType: "application/pdf"},
				{Name: "bucket.pdf", URL: "gs://my-bucket/bucket.pdf", MIMEType: "application/pdf"},
			},
		}},
	})
	if err != nil {
		t.Fatal(err)
	}
	for _, err := range stream {
		if err != nil {
			t.Fatal(err)
		}
	}

	contents, _ := capturedBody["contents"].([]any)
	userContent, _ := contents[0].(map[string]any)
	parts, _ := userContent["parts"].([]any)
	if len(parts) != 4 {
		t.Fatalf("expected 4 parts (text, png inlineData, pdf inlineData, gs fileData), got %d: %#v", len(parts), parts)
	}
	pngInline, _ := parts[1].(map[string]any)["inlineData"].(map[string]any)
	if pngInline["mimeType"] != "image/png" {
		t.Fatalf("unexpected png part: %#v", parts[1])
	}
	pdfInline, _ := parts[2].(map[string]any)["inlineData"].(map[string]any)
	if pdfInline["mimeType"] != "application/pdf" {
		t.Fatalf("unexpected pdf part: %#v", parts[2])
	}
	gsFile, _ := parts[3].(map[string]any)["fileData"].(map[string]any)
	if gsFile["fileUri"] != "gs://my-bucket/bucket.pdf" {
		t.Fatalf("unexpected gs file part: %#v", parts[3])
	}
}

func TestErrorClassification(t *testing.T) {
	cases := []struct {
		code      int
		wantCode  contracts.ErrorCode
		retryable bool
	}{
		{http.StatusBadRequest, contracts.ErrInvalidArgument, false},
		{http.StatusUnauthorized, contracts.ErrAuthRequired, false},
		{http.StatusForbidden, contracts.ErrPermissionDenied, false},
		{http.StatusNotFound, contracts.ErrInvalidArgument, false},
		{http.StatusTooManyRequests, contracts.ErrRateLimited, true},
		{http.StatusServiceUnavailable, contracts.ErrUnavailable, true},
	}
	for _, tc := range cases {
		got := classifyError(genai.APIError{Code: tc.code, Status: "ERR", Message: "boom"})
		if got.Code != tc.wantCode || got.Retryable != tc.retryable {
			t.Errorf("status %d: got (%s, retryable=%v), want (%s, retryable=%v)",
				tc.code, got.Code, got.Retryable, tc.wantCode, tc.retryable)
		}
	}
}

func TestCredentialsFileRejectsUnsupportedType(t *testing.T) {
	dir := t.TempDir()
	badPath := filepath.Join(dir, "bad.json")
	if err := os.WriteFile(badPath, []byte(`{"type":"unknown_custom_type","project_id":"p1"}`), 0o600); err != nil {
		t.Fatal(err)
	}
	backend, err := New(Config{
		Project:         "p1",
		CredentialsFile: badPath,
	})
	if err != nil {
		t.Fatal(err)
	}
	_, err = backend.Stream(context.Background(), tukemodel.Request{
		Model:    DefaultModel,
		Messages: []tukemodel.Message{{Role: "user", Content: "hi"}},
	})
	if contracts.CodeOf(err) != contracts.ErrInvalidArgument {
		t.Fatalf("expected ErrInvalidArgument for unsupported credential type, got %v", err)
	}
}

func TestGeminiInitialUsageRequiresCleanTerminalResponse(t *testing.T) {
	for _, tc := range []struct {
		name, finish, extra string
		firstToolUse        int
		want                int64
	}{
		{name: "complete", finish: `"finishReason":"STOP",`, want: 100},
		{name: "unconfirmed EOF"},
		{name: "earlier tool use", finish: `"finishReason":"STOP",`, firstToolUse: 30},
		{name: "grounding", finish: `"finishReason":"STOP",`, extra: `"groundingMetadata":{"webSearchQueries":["q"]},`},
	} {
		t.Run(tc.name, func(t *testing.T) {
			server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				writeSSEChunks(w,
					fmt.Sprintf(`{"modelVersion":"gemini-fixture-v1","usageMetadata":{"promptTokenCount":100,"toolUsePromptTokenCount":%d}}`, tc.firstToolUse),
					fmt.Sprintf(`{"modelVersion":"gemini-fixture-v1","candidates":[{%s%s"content":{"role":"model","parts":[{"text":"ok"}]}}],"usageMetadata":{"promptTokenCount":100,"candidatesTokenCount":5,"totalTokenCount":105}}`, tc.finish, tc.extra))
			}))
			defer server.Close()
			b, err := New(Config{BaseURL: server.URL, HTTPClient: server.Client()})
			if err != nil {
				t.Fatal(err)
			}
			stream, err := b.Stream(t.Context(), tukemodel.Request{Messages: []tukemodel.Message{{Role: "user", Content: "hello"}}})
			if err != nil {
				t.Fatal(err)
			}
			var seen bool
			for ev, err := range stream {
				if err != nil {
					t.Fatal(err)
				}
				if ev.Type == tukemodel.EventUsage {
					seen = true
					if ev.InitialInputTokens != tc.want || ev.Usage.InputTokens != 100 {
						t.Fatalf("initial=%d usage=%+v", ev.InitialInputTokens, ev.Usage)
					}
				}
			}
			if !seen {
				t.Fatal("missing usage")
			}
		})
	}
}

func TestGeminiCalibrationSurvivesMissingModelVersion(t *testing.T) {
	const alias = "gemini-fixture"
	const reportedInput = 55
	versions := []string{"gemini-fixture-v1", "gemini-fixture-v1", "gemini-fixture-v1", "", "gemini-fixture-v1", "gemini-fixture-v2", "gemini-fixture-v2"}
	var calls atomic.Int32
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		i := int(calls.Add(1)) - 1
		if i >= len(versions) {
			t.Errorf("unexpected request %d", i+1)
			w.WriteHeader(http.StatusInternalServerError)
			return
		}
		version := ""
		if versions[i] != "" {
			version = fmt.Sprintf(`"modelVersion":%q,`, versions[i])
		}
		writeSSEChunks(w, fmt.Sprintf(`{%s"candidates":[{"finishReason":"STOP","content":{"role":"model","parts":[{"text":"ok"}]}}],"usageMetadata":{"promptTokenCount":%d,"candidatesTokenCount":5,"totalTokenCount":%d}}`, version, reportedInput, reportedInput+5))
	}))
	defer server.Close()
	backend, err := New(Config{Model: alias, BaseURL: server.URL, HTTPClient: server.Client()})
	if err != nil {
		t.Fatal(err)
	}
	bridge := &adkbridge.Bridge{Backend: backend, DefaultModel: alias, ContextEstimator: &contextusage.Estimator{}}
	req := &adkmodel.LLMRequest{Contents: []*genai.Content{genai.NewContentFromText("hello", genai.RoleUser)}}
	var baseline int64
	for i, version := range versions {
		var response *adkmodel.LLMResponse
		for ev, err := range bridge.GenerateContent(t.Context(), req, false) {
			if err != nil {
				t.Fatal(err)
			}
			response = ev
		}
		if response == nil || response.UsageMetadata == nil || response.UsageMetadata.PromptTokenCount != reportedInput {
			t.Fatalf("request %d did not preserve reported usage: %+v", i+1, response)
		}
		wantDisplay := version
		if wantDisplay == "" {
			wantDisplay = alias
		}
		if response.ModelVersion != wantDisplay {
			t.Fatalf("request %d display model = %q, want %q", i+1, response.ModelVersion, wantDisplay)
		}
		estimate, ok := contracts.MetadataTokenCount(response.CustomMetadata, contracts.EstimatedInputTokensMetadataKey)
		if !ok || estimate <= 0 {
			t.Fatalf("request %d missing estimate: %+v", i+1, response.CustomMetadata)
		}
		if i == 0 {
			baseline = estimate
			if baseline == reportedInput {
				t.Fatal("test needs different local and reported counts")
			}
		}
		want := baseline
		if i >= 3 && i <= 5 {
			want = reportedInput // the missing version doesn't evict trained samples
		}
		if estimate != want {
			t.Fatalf("request %d (%q): estimate = %d, want %d", i+1, version, estimate, want)
		}
	}
}

func TestPromptInputCountsTextAndToolCallsWithoutTokenizingSignature(t *testing.T) {
	text := strings.Repeat(" replayed plaintext", 1500)
	msg := tukemodel.Message{Role: "assistant", Content: "display copy", ToolCalls: []tukemodel.ToolCall{
		{ID: "tool-1", Name: "lookup", Arguments: json.RawMessage(`{"query":"question"}`)},
	}}
	part := &genai.Part{Text: text, ThoughtSignature: []byte(strings.Repeat("signature", 5000))}
	items := []opaquePartEnvelope{
		{Kind: opaquePartKind, Part: part},
		{Kind: opaquePartKind, Part: &genai.Part{FunctionCall: &genai.FunctionCall{ID: "tool-1", Name: "lookup", Args: map[string]any{"query": "question"}}}},
	}
	var estimator contextusage.Estimator
	var previous contextusage.Estimate
	for _, signature := range [][]byte{part.ThoughtSignature, []byte("short")} {
		part.ThoughtSignature = signature
		var err error
		msg.RawItems, err = json.Marshal(items)
		if err != nil {
			t.Fatal(err)
		}
		req := tukemodel.Request{Messages: []tukemodel.Message{msg}}
		projected, err := (&Backend{}).PromptInput(req)
		if err != nil {
			t.Fatal(err)
		}
		got := projected.Messages[0]
		if len(got.ReplayText) != 1 || got.ReplayText[0] != text || got.Content != "" || len(got.ToolCalls) != 1 || got.ToolCalls[0].ID != "tool-1" || got.OpaqueReplay != 1 || len(got.RawItems) != 0 {
			t.Fatal("the signed text and function call should each be counted exactly once")
		}
		est := estimator.Measure(t.Context(), projected)
		if est.Local < 3000 || est.Reserve != 128 || previous.Local != 0 && est != previous {
			t.Fatalf("signature length affected the estimate or replay was missed: %+v", est)
		}
		previous = est
	}
}

func TestGenerateConfigPassesResponseMIMEType(t *testing.T) {
	b := &Backend{}
	for _, tc := range []struct{ input, want string }{{" application/json ", "application/json"}, {" ", ""}} {
		cfg, err := b.buildGenerateConfig(tukemodel.Request{ResponseMIMEType: tc.input}, "gemini-2.5-flash", nil)
		if err != nil || cfg.ResponseMIMEType != tc.want {
			t.Fatalf("input=%q config=%+v err=%v", tc.input, cfg, err)
		}
	}
}

func TestDiscoveryUsesSelectedGeminiAPI(t *testing.T) {
	for _, studio := range []bool{false, true} {
		server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			w.Header().Set("Content-Type", "application/json")
			if studio {
				if r.URL.Path != "/v1beta/models" {
					t.Errorf("studio path %q", r.URL.Path)
				}
				if r.URL.Query().Get("pageToken") == "" {
					fmt.Fprint(w, `{"models":[{"name":"models/gemini-embedding-001"}],"nextPageToken":"more"}`)
					return
				}
				fmt.Fprint(w, `{"models":[{"name":"models/gemini-4-hydrogen","supportedGenerationMethods":["generateContent"],"thinking":true,"inputTokenLimit":1048576,"outputTokenLimit":65536}]}`)
			} else {
				if !strings.HasSuffix(r.URL.Path, "/publishers/google/models") {
					t.Errorf("vertex path %q", r.URL.Path)
				}
				fmt.Fprint(w, `{"publisherModels":[{"name":"publishers/google/models/gemini-4-hydrogen"}]}`)
			}
		}))
		b, err := New(Config{UseDeveloperAPI: studio, BaseURL: server.URL, HTTPClient: server.Client(), APIKey: func(context.Context) (string, error) { return "fixture", nil }})
		if err != nil {
			t.Fatal(err)
		}
		models, err := b.DiscoverModels(t.Context())
		server.Close()
		if err != nil || len(models) != 1 || models[0].ID != "gemini-4-hydrogen" || len(models[0].Capabilities.ThinkingLevels) != 4 {
			t.Fatalf("studio=%v models=%+v err=%v", studio, models, err)
		}
		want := tukemodel.TokenLimits{}
		if studio {
			want = tukemodel.TokenLimits{Input: 1048576, Output: 65536}
		}
		if models[0].TokenLimits != want {
			t.Fatalf("studio=%v catalog limits=%+v, want %+v", studio, models[0].TokenLimits, want)
		}
	}
	for level, want := range map[tukemodel.ThinkingLevel]int32{"low": 1024, "medium": 4096, "high": 16384} {
		cfg, err := buildThinkingConfig("gemini-2.5-flash", tukemodel.ThinkingRequest{Level: level}, false)
		if err != nil || cfg.ThinkingBudget == nil || *cfg.ThinkingBudget != want {
			t.Fatalf("%s: %v %v", level, cfg, err)
		}
	}
}
