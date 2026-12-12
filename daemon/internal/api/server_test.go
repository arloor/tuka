package api

import (
	"bufio"
	"bytes"
	"context"
	"database/sql"
	"encoding/base64"
	"encoding/json"
	"errors"
	"fmt"
	"image"
	"image/png"
	"iter"
	"log/slog"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"reflect"
	"strings"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/contracts"
	"github.com/arloor/tuka/daemon/internal/hitl"
	"github.com/arloor/tuka/daemon/internal/localmedia"
	"github.com/arloor/tuka/daemon/internal/runtime"
	"github.com/arloor/tuka/daemon/internal/sessioncatalog"
	"github.com/arloor/tuka/daemon/internal/tools"
	"github.com/glebarez/sqlite"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/agent/llmagent"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/runner"
	"google.golang.org/adk/v2/session"
	adktool "google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tool/functiontool"
	"google.golang.org/genai"
	"gorm.io/gorm"
)

const testInternalAPIKey = "0123456789abcdef0123456789abcdef"

type sessionCatalogFunc func(context.Context, sessioncatalog.Query) (sessioncatalog.Page, error)

func (f sessionCatalogFunc) List(ctx context.Context, query sessioncatalog.Query) (sessioncatalog.Page, error) {
	return f(ctx, query)
}

func (sessionCatalogFunc) UpdateNavigation(context.Context, string, string, string, sessioncatalog.NavigationPatch) error {
	panic("unexpected navigation update")
}

type countingSessionService struct {
	session.Service
	getCalls int
}

func (s *countingSessionService) Get(ctx context.Context, request *session.GetRequest) (*session.GetResponse, error) {
	s.getCalls++
	return s.Service.Get(ctx, request)
}

func setTestIdentity(request *http.Request, userID string) {
	request.Header.Set("Authorization", "Bearer "+testInternalAPIKey)
	request.Header.Set(defaultUserHeader, userID)
}

func testServer(t *testing.T, configure ...func(*Config)) (*Server, session.Service) {
	t.Helper()
	service := session.InMemoryService()
	fake, err := agent.New(agent.Config{
		Name: "test_agent",
		Run: func(ctx agent.InvocationContext) iter.Seq2[*session.Event, error] {
			return func(yield func(*session.Event, error) bool) {
				thinking := session.NewEvent(ctx, ctx.InvocationID())
				thinking.Author = "test_agent"
				thinking.LLMResponse = model.LLMResponse{
					Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{Text: "private-reasoning-canary", Thought: true}}},
					Partial: true,
				}
				if !yield(thinking, nil) {
					return
				}
				final := session.NewEvent(ctx, ctx.InvocationID())
				final.Author = "test_agent"
				final.LLMResponse = model.LLMResponse{
					Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{
						{Text: "private-reasoning-canary", Thought: true}, {Text: "最终答案"},
					}},
					TurnComplete: true,
				}
				yield(final, nil)
			}
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	run, err := runner.New(runner.Config{
		AppName: "tuke", Agent: fake, SessionService: service, AutoCreateSession: true,
	})
	if err != nil {
		t.Fatal(err)
	}
	cfg := Config{AppName: "tuke", Runner: run, Sessions: service, InternalAPIKey: testInternalAPIKey}
	for _, apply := range configure {
		apply(&cfg)
	}
	server, err := NewServer(cfg)
	if err != nil {
		t.Fatal(err)
	}
	return server, service
}

func testPNG(t *testing.T, width, height int) []byte {
	t.Helper()
	var encoded bytes.Buffer
	if err := png.Encode(&encoded, image.NewRGBA(image.Rect(0, 0, width, height))); err != nil {
		t.Fatal(err)
	}
	return encoded.Bytes()
}

func imageMetadataHandler(t *testing.T, data []byte, width, height int) http.Handler {
	t.Helper()
	return http.HandlerFunc(func(writer http.ResponseWriter, request *http.Request) {
		if request.Method != http.MethodHead {
			t.Errorf("media metadata request method = %s, want HEAD", request.Method)
		}
		writer.Header().Set("Content-Type", "image/png")
		writer.Header().Set("Content-Length", fmt.Sprint(len(data)))
		if width > 0 && height > 0 {
			writer.Header().Set("X-Media-Width", fmt.Sprint(width))
			writer.Header().Set("X-Media-Height", fmt.Sprint(height))
		}
		writer.WriteHeader(http.StatusOK)
	})
}

func TestInternalAPIAuthentication(t *testing.T) {
	server, _ := testServer(t)

	for name, authorization := range map[string]string{
		"missing": "",
		"wrong":   "Bearer wrong-key",
	} {
		t.Run(name, func(t *testing.T) {
			request := httptest.NewRequest(http.MethodGet, "/api/chat/sessions", nil)
			request.Header.Set(defaultUserHeader, "test-user")
			if authorization != "" {
				request.Header.Set("Authorization", authorization)
			}
			recorder := httptest.NewRecorder()
			server.ServeHTTP(recorder, request)
			if recorder.Code != http.StatusUnauthorized {
				t.Fatalf("status = %d, body = %s", recorder.Code, recorder.Body.String())
			}
		})
	}

	authorized := httptest.NewRequest(http.MethodGet, "/api/chat/sessions", nil)
	setTestIdentity(authorized, "test-user")
	authorizedRecorder := httptest.NewRecorder()
	server.ServeHTTP(authorizedRecorder, authorized)
	if authorizedRecorder.Code != http.StatusOK {
		t.Fatalf("authorized status = %d, body = %s", authorizedRecorder.Code, authorizedRecorder.Body.String())
	}

	health := httptest.NewRequest(http.MethodGet, "/healthz", nil)
	healthRecorder := httptest.NewRecorder()
	server.ServeHTTP(healthRecorder, health)
	if healthRecorder.Code != http.StatusOK {
		t.Fatalf("health status = %d, body = %s", healthRecorder.Code, healthRecorder.Body.String())
	}
}

func TestListSessionsUsesCursorPaginationAndTitleSearch(t *testing.T) {
	updatedAt := time.Date(2026, 8, 9, 10, 30, 0, 0, time.UTC)
	callCount := 0
	server, _ := testServer(t, func(cfg *Config) {
		cfg.SessionCatalog = sessionCatalogFunc(func(_ context.Context, query sessioncatalog.Query) (sessioncatalog.Page, error) {
			callCount++
			if query.AppName != "tuke" || query.UserID != "test-user" || query.Title != "芯片" || query.Limit != 2 {
				t.Fatalf("query = %#v", query)
			}
			if callCount == 1 {
				if query.After != nil {
					t.Fatalf("first cursor = %#v", query.After)
				}
				return sessioncatalog.Page{Items: []sessioncatalog.Item{
					{ID: "session-2", Title: "芯片研究", UpdatedAt: updatedAt},
					{ID: "session-1", Title: "芯片复盘", UpdatedAt: updatedAt.Add(-time.Minute)},
				}, HasMore: true}, nil
			}
			if query.After == nil || query.After.ID != "session-1" || !query.After.UpdatedAt.Equal(updatedAt.Add(-time.Minute)) {
				t.Fatalf("decoded cursor = %#v", query.After)
			}
			return sessioncatalog.Page{}, nil
		})
	})

	first := httptest.NewRequest(http.MethodGet, "/api/chat/sessions?limit=2&q=%E8%8A%AF%E7%89%87", nil)
	setTestIdentity(first, "test-user")
	firstRecorder := httptest.NewRecorder()
	server.ServeHTTP(firstRecorder, first)
	if firstRecorder.Code != http.StatusOK {
		t.Fatalf("status = %d, body = %s", firstRecorder.Code, firstRecorder.Body.String())
	}
	var firstPage struct {
		Sessions   []map[string]any `json:"sessions"`
		NextCursor string           `json:"nextCursor"`
		HasMore    bool             `json:"hasMore"`
	}
	if err := json.Unmarshal(firstRecorder.Body.Bytes(), &firstPage); err != nil {
		t.Fatal(err)
	}
	if !firstPage.HasMore || firstPage.NextCursor == "" || len(firstPage.Sessions) != 2 {
		t.Fatalf("page = %#v", firstPage)
	}
	for _, item := range firstPage.Sessions {
		if len(item) != 3 || item["id"] == nil || item["title"] == nil || item["updatedAt"] == nil {
			t.Fatalf("list item must contain exactly id/title/updatedAt: %#v", item)
		}
	}

	second := httptest.NewRequest(http.MethodGet, "/api/chat/sessions?limit=2&q=%E8%8A%AF%E7%89%87&cursor="+firstPage.NextCursor, nil)
	setTestIdentity(second, "test-user")
	secondRecorder := httptest.NewRecorder()
	server.ServeHTTP(secondRecorder, second)
	if secondRecorder.Code != http.StatusOK || callCount != 2 {
		t.Fatalf("second status = %d, calls = %d, body = %s", secondRecorder.Code, callCount, secondRecorder.Body.String())
	}
}

func TestListSessionsPassesUnreadFilterToCatalog(t *testing.T) {
	callCount := 0
	server, _ := testServer(t, func(cfg *Config) {
		cfg.SessionCatalog = sessionCatalogFunc(func(_ context.Context, query sessioncatalog.Query) (sessioncatalog.Page, error) {
			callCount++
			if !query.Navigation.UnreadOnly || query.Title != "芯片" || query.Limit != 20 {
				t.Fatalf("query = %#v", query)
			}
			return sessioncatalog.Page{Items: []sessioncatalog.Item{
				{ID: "unread-1", Title: "芯片研究", Unread: true, UpdatedAt: time.Date(2026, 8, 29, 12, 0, 0, 0, time.UTC)},
			}, HasMore: false}, nil
		})
	})
	request := httptest.NewRequest(http.MethodGet, "/api/chat/sessions?limit=20&q=%E8%8A%AF%E7%89%87&unread=true", nil)
	setTestIdentity(request, "test-user")
	recorder := httptest.NewRecorder()
	server.ServeHTTP(recorder, request)
	if recorder.Code != http.StatusOK || callCount != 1 {
		t.Fatalf("status = %d, calls = %d, body = %s", recorder.Code, callCount, recorder.Body.String())
	}
	var page struct {
		Sessions []map[string]any `json:"sessions"`
	}
	if err := json.Unmarshal(recorder.Body.Bytes(), &page); err != nil {
		t.Fatal(err)
	}
	if len(page.Sessions) != 1 || page.Sessions[0]["id"] != "unread-1" || page.Sessions[0]["unread"] != true {
		t.Fatalf("sessions = %#v", page.Sessions)
	}
}

func TestSessionNavigationRoundTrip(t *testing.T) {
	ctx := context.Background()
	services, err := runtime.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "sessions.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer services.Close()
	server, _ := testServer(t, func(cfg *Config) { cfg.Sessions = services.Sessions; cfg.SessionCatalog = services.Catalog })
	_, err = services.Sessions.Create(ctx, &session.CreateRequest{AppName: "tuke", UserID: "owner", SessionID: "task"})
	if err != nil {
		t.Fatal(err)
	}
	request := func(method, path, body, user string, status int) []byte {
		t.Helper()
		req := httptest.NewRequest(method, "/api/chat/sessions"+path, strings.NewReader(body))
		setTestIdentity(req, user)
		rec := httptest.NewRecorder()
		server.ServeHTTP(rec, req)
		if rec.Code != status {
			t.Fatalf("%s %s: %d %s", method, path, rec.Code, rec.Body.String())
		}
		return rec.Body.Bytes()
	}
	list := func(path string) []SessionListItem {
		t.Helper()
		var page struct{ Sessions []SessionListItem }
		if err := json.Unmarshal(request("GET", path, "", "owner", 200), &page); err != nil {
			t.Fatal(err)
		}
		return page.Sessions
	}
	items := list("?limit=8")
	if len(items) != 1 || !items[0].Unread {
		t.Fatal(items)
	}
	updated := items[0].UpdatedAt
	request("PATCH", "/task/navigation", `{"archived":true}`, "stranger", 404)
	request("PATCH", "/task/navigation", `{"pinned":true,"archived":true}`, "owner", 204)
	if items := list("?limit=8"); len(items) != 0 {
		t.Fatal(items)
	}
	if items := list("?archived=true"); len(items) != 1 || !items[0].Pinned || !items[0].Archived || items[0].UpdatedAt != updated {
		t.Fatal(items)
	}
	request("PATCH", "/task/navigation", `{"readThrough":"`+updated+`","archived":false}`, "owner", 204)
	if items := list("?unread=true"); len(items) != 0 {
		t.Fatal(items)
	}
	if items := list("?limit=8"); len(items) != 1 || !items[0].Pinned || items[0].Archived || items[0].Unread {
		t.Fatal(items)
	}
	if items := list("?pinned=true"); len(items) != 1 || items[0].ID != "task" {
		t.Fatal(items)
	}
	if items := list("?pinned=false"); len(items) != 0 {
		t.Fatal(items)
	}
	request("PATCH", "/task/navigation", `{"unread":true}`, "owner", 204)
	if items := list("?unread=true"); len(items) != 1 || items[0].ID != "task" {
		t.Fatal(items)
	}
	request("PATCH", "/task/navigation", `{"unread":false}`, "owner", 204)
	if items := list("?unread=true"); len(items) != 0 {
		t.Fatal(items)
	}
	request("PATCH", "/task/navigation", `{"unread":true,"readThrough":"`+updated+`"}`, "owner", 400)
	request("GET", "?unread=invalid", "", "owner", 400)
	request("GET", "?pinned=invalid", "", "owner", 400)
}

func TestLegacySessionListDoesNotLoadSessionDetails(t *testing.T) {
	var counted *countingSessionService
	server, service := testServer(t, func(cfg *Config) {
		counted = &countingSessionService{Service: cfg.Sessions}
		cfg.Sessions = counted
	})
	if _, err := service.Create(context.Background(), &session.CreateRequest{
		AppName: "tuke", UserID: "test-user", SessionID: "session-1", State: map[string]any{"title": "只读标题"},
	}); err != nil {
		t.Fatal(err)
	}
	request := httptest.NewRequest(http.MethodGet, "/api/chat/sessions", nil)
	setTestIdentity(request, "test-user")
	recorder := httptest.NewRecorder()
	server.ServeHTTP(recorder, request)
	if recorder.Code != http.StatusOK || counted.getCalls != 0 {
		t.Fatalf("status = %d, get calls = %d, body = %s", recorder.Code, counted.getCalls, recorder.Body.String())
	}
	var response struct {
		Sessions []map[string]any `json:"sessions"`
	}
	if err := json.Unmarshal(recorder.Body.Bytes(), &response); err != nil {
		t.Fatal(err)
	}
	if len(response.Sessions) != 1 || len(response.Sessions[0]) != 3 {
		t.Fatalf("sessions = %#v", response.Sessions)
	}
}

func TestClassifyErrorDescribesUnavailableUpstream(t *testing.T) {
	view := classifyError(contracts.E(
		contracts.ErrUnavailable,
		"OpenAI stream error (upstream_error): Upstream request failed",
		nil,
	))
	if view.Code != "unavailable" || !view.Retryable ||
		view.Message != "模型上游服务暂时不可用或连接中断，请稍后重试。" {
		t.Fatalf("view = %#v", view)
	}
}

func TestClassifyErrorPreservesNonRetryableProviderProtocolError(t *testing.T) {
	view := classifyError(contracts.E(
		contracts.ErrProviderProtocol,
		"DeepSeek returned a malformed event stream",
		nil,
	))
	if view.Code != "provider_protocol_error" || view.Retryable ||
		view.Message != "模型上游返回了无法识别的响应。" {
		t.Fatalf("view = %#v", view)
	}
}

func TestClassifyErrorDescribesRetryableTruncatedStream(t *testing.T) {
	view := classifyError(&contracts.Error{
		Code:      contracts.ErrProviderProtocol,
		Message:   "OpenAI stream ended before a terminal response event",
		Retryable: true,
	})
	if view.Code != "provider_protocol_error" || !view.Retryable ||
		view.Message != "模型上游响应流意外中断，请稍后重试。" {
		t.Fatalf("view = %#v", view)
	}
}

func newTestLocalMedia(t *testing.T) *localmedia.Store {
	t.Helper()
	db, err := sql.Open(sqlite.DriverName, "file:"+filepath.ToSlash(filepath.Join(t.TempDir(), "media.db")))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = db.Close() })
	store, err := localmedia.New(context.Background(), filepath.Join(t.TempDir(), "blobs"), db)
	if err != nil {
		t.Fatal(err)
	}
	return store
}

func TestRunSSEProjectsLocalMediaURLForDisplay(t *testing.T) {
	mediaStore := newTestLocalMedia(t)
	saved, err := mediaStore.Save(context.Background(), testPNG(t, 1, 1), "image/png", "chart.png")
	if err != nil {
		t.Fatal(err)
	}
	server, _ := testServer(t, func(cfg *Config) {
		cfg.Media = mediaStore
	})

	payload := fmt.Sprintf(`{"message":"看看这张图","model":"deepseek","images":[{"name":"chart.png","mimeType":"image/png","url":%q}]}`, saved.URI)
	request := httptest.NewRequest(http.MethodPost, "/api/chat/run_sse", strings.NewReader(payload))
	setTestIdentity(request, "test-user")
	recorder := httptest.NewRecorder()
	server.ServeHTTP(recorder, request)
	if recorder.Code != http.StatusOK {
		t.Fatalf("status=%d body=%s", recorder.Code, recorder.Body.String())
	}
	events := parseSSE(t, recorder.Body.Bytes())
	var created struct {
		SessionID string `json:"sessionId"`
	}
	if err := json.Unmarshal(events[0].Data, &created); err != nil {
		t.Fatal(err)
	}

	detailRequest := httptest.NewRequest(http.MethodGet, "/api/chat/sessions/"+created.SessionID, nil)
	setTestIdentity(detailRequest, "test-user")
	detailRecorder := httptest.NewRecorder()
	server.ServeHTTP(detailRecorder, detailRequest)
	if detailRecorder.Code != http.StatusOK {
		t.Fatalf("detail status=%d body=%s", detailRecorder.Code, detailRecorder.Body.String())
	}
	var detail struct {
		Events []EventView `json:"events"`
	}
	if err := json.Unmarshal(detailRecorder.Body.Bytes(), &detail); err != nil {
		t.Fatal(err)
	}
	want := saved.URL
	found := false
	for _, event := range detail.Events {
		for _, part := range event.Parts {
			if part.Type == "image" {
				found = true
				if part.URL != want {
					t.Fatalf("projected image URL = %q, want %q", part.URL, want)
				}
			}
		}
	}
	if !found {
		t.Fatalf("image part missing from session replay: %#v", detail.Events)
	}
}

func TestDeepSeekAcceptsImageInputAndRejectsFiles(t *testing.T) {
	mediaStore := newTestLocalMedia(t)
	savedImg, err := mediaStore.Save(context.Background(), testPNG(t, 1, 1), "image/png", "chart.png")
	if err != nil {
		t.Fatal(err)
	}
	savedFile, err := mediaStore.Save(context.Background(), []byte("# notes\n"), "text/markdown", "notes.md")
	if err != nil {
		t.Fatal(err)
	}
	server, _ := testServer(t, func(cfg *Config) {
		cfg.Media = mediaStore
	})

	imagePayload := fmt.Sprintf(`{"message":"看看这张图","model":"deepseek","images":[{"name":"chart.png","mimeType":"image/png","url":%q}]}`, savedImg.URI)
	imageRequest := httptest.NewRequest(http.MethodPost, "/api/chat/run_sse", strings.NewReader(imagePayload))
	setTestIdentity(imageRequest, "test-user")
	imageRecorder := httptest.NewRecorder()
	server.ServeHTTP(imageRecorder, imageRequest)
	if imageRecorder.Code != http.StatusOK {
		t.Fatalf("deepseek image status=%d body=%s", imageRecorder.Code, imageRecorder.Body.String())
	}

	filePayload := fmt.Sprintf(`{"message":"看看这个文件","model":"deepseek","files":[{"name":"notes.md","mimeType":"text/markdown","url":%q}]}`, savedFile.URI)
	fileRequest := httptest.NewRequest(http.MethodPost, "/api/chat/run_sse", strings.NewReader(filePayload))
	setTestIdentity(fileRequest, "test-user")
	fileRecorder := httptest.NewRecorder()
	server.ServeHTTP(fileRecorder, fileRequest)
	if fileRecorder.Code != http.StatusBadRequest || !strings.Contains(fileRecorder.Body.String(), "unsupported_capability") {
		t.Fatalf("deepseek file status=%d body=%s", fileRecorder.Code, fileRecorder.Body.String())
	}
}

func TestRunSSERejectsDeepSeekOversizedImageDimensions(t *testing.T) {
	oversized := testPNG(t, deepSeekMaxImageDimension+1, 1)

	t.Run("LocalMedia", func(t *testing.T) {
		mediaStore := newTestLocalMedia(t)
		saved, err := mediaStore.Save(context.Background(), oversized, "image/png", "long.png")
		if err != nil {
			t.Fatal(err)
		}
		server, _ := testServer(t, func(cfg *Config) {
			cfg.Media = mediaStore
		})
		payload := fmt.Sprintf(
			`{"message":"看看这张图","model":"deepseek","images":[{"name":"long.png","mimeType":"image/png","url":%q}]}`,
			saved.URI,
		)
		request := httptest.NewRequest(http.MethodPost, "/api/chat/run_sse", strings.NewReader(payload))
		setTestIdentity(request, "test-user")
		recorder := httptest.NewRecorder()
		server.ServeHTTP(recorder, request)
		if recorder.Code != http.StatusBadRequest ||
			!strings.Contains(recorder.Body.String(), "long.png") ||
			!strings.Contains(recorder.Body.String(), "8192") {
			t.Fatalf("status=%d body=%s", recorder.Code, recorder.Body.String())
		}
	})

	t.Run("Base64", func(t *testing.T) {
		server, _ := testServer(t)
		payload := fmt.Sprintf(
			`{"message":"看看这张图","model":"deepseek","images":[{"name":"long.png","mimeType":"image/png","data":%q}]}`,
			base64.StdEncoding.EncodeToString(oversized),
		)
		request := httptest.NewRequest(http.MethodPost, "/api/chat/run_sse", strings.NewReader(payload))
		setTestIdentity(request, "test-user")
		recorder := httptest.NewRecorder()
		server.ServeHTTP(recorder, request)
		if recorder.Code != http.StatusBadRequest ||
			!strings.Contains(recorder.Body.String(), "long.png") ||
			!strings.Contains(recorder.Body.String(), "8192") {
			t.Fatalf("status=%d body=%s", recorder.Code, recorder.Body.String())
		}
	})
}

func TestProjectorPreservesStableImageURL(t *testing.T) {
	view := newProjector().project(&session.Event{
		ID: "image-event", Author: "user", Timestamp: time.Now(),
		LLMResponse: model.LLMResponse{Content: &genai.Content{Role: genai.RoleUser, Parts: []*genai.Part{{
			FileData: &genai.FileData{
				FileURI:  "https://ttl.arloor.com:9443/v1/media/token",
				MIMEType: "image/png", DisplayName: "chart.png",
			},
		}}}},
	})
	if len(view.Parts) != 1 || view.Parts[0].URL == "" || view.Parts[0].Data != "" {
		t.Fatalf("projected image = %#v", view.Parts)
	}
}

func TestProjectorPreservesStableFileURL(t *testing.T) {
	view := newProjector().project(&session.Event{
		ID: "file-event", Author: "user", Timestamp: time.Now(),
		LLMResponse: model.LLMResponse{Content: &genai.Content{Role: genai.RoleUser, Parts: []*genai.Part{{
			FileData: &genai.FileData{
				FileURI:  "https://ttl.arloor.com:9443/v1/media/token",
				MIMEType: "application/pdf", DisplayName: "report.pdf",
			},
		}}}},
	})
	if len(view.Parts) != 1 || view.Parts[0].Type != "file" || view.Parts[0].URL == "" || view.Parts[0].Name != "report.pdf" {
		t.Fatalf("projected file = %#v", view.Parts)
	}
}

func TestProjectorRewritesLocalMediaURIForDisplay(t *testing.T) {
	const hash = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
	view := newProjector().project(&session.Event{
		ID: "image-event", Author: "user", Timestamp: time.Now(),
		LLMResponse: model.LLMResponse{Content: &genai.Content{Role: genai.RoleUser, Parts: []*genai.Part{{
			FileData: &genai.FileData{
				FileURI:  "tuka-media://" + hash,
				MIMEType: "image/png", DisplayName: "chart.png",
			},
		}}}},
	})
	want := "/api/chat/media/" + hash
	if len(view.Parts) != 1 || view.Parts[0].URL != want {
		t.Fatalf("projected image = %#v, want %q", view.Parts, want)
	}
}

func TestSupportedDocumentUsesFilenameAndCanonicalMIME(t *testing.T) {
	for _, value := range []struct{ name, mime string }{
		{"report.pdf", "application/pdf"}, {"notes.md", "text/markdown"},
		{"data.csv", "text/csv"}, {"main.go", "text/plain"},
	} {
		if !supportedDocument(value.name, value.mime) {
			t.Errorf("rejected %s (%s)", value.name, value.mime)
		}
	}
	for _, value := range []struct{ name, mime string }{
		{"archive.zip", "application/zip"}, {"report.pdf", "text/plain"}, {"", "text/plain"},
	} {
		if supportedDocument(value.name, value.mime) {
			t.Errorf("accepted %s (%s)", value.name, value.mime)
		}
	}
}

func TestRunSSEAutoCreatesNamedSessionAndReplaysCanonicalEvents(t *testing.T) {
	server, _ := testServer(t)
	request := httptest.NewRequest(http.MethodPost, "/api/chat/run_sse", strings.NewReader(`{"message":"请比较两种数据库的优缺点"}`))
	setTestIdentity(request, "test-user")
	recorder := httptest.NewRecorder()
	server.ServeHTTP(recorder, request)
	if recorder.Code != http.StatusOK {
		t.Fatalf("status = %d, body = %s", recorder.Code, recorder.Body.String())
	}
	events := parseSSE(t, recorder.Body.Bytes())
	if len(events) < 4 || events[0].Name != "session" || events[len(events)-1].Name != "done" {
		t.Fatalf("unexpected SSE events: %#v", events)
	}
	if !strings.Contains(recorder.Body.String(), "private-reasoning-canary") {
		t.Fatal("thinking content missing from the live SSE projection")
	}
	var created struct {
		SessionID string `json:"sessionId"`
		Title     string `json:"title"`
		IsNew     bool   `json:"isNew"`
	}
	if err := json.Unmarshal(events[0].Data, &created); err != nil {
		t.Fatal(err)
	}
	if created.SessionID == "" || created.Title != "请比较两种数据库的优缺点" || !created.IsNew {
		t.Fatalf("created session = %#v", created)
	}

	detailRequest := httptest.NewRequest(http.MethodGet, "/api/chat/sessions/"+created.SessionID, nil)
	setTestIdentity(detailRequest, "test-user")
	detailRecorder := httptest.NewRecorder()
	server.ServeHTTP(detailRecorder, detailRequest)
	if detailRecorder.Code != http.StatusOK {
		t.Fatalf("detail status = %d, body = %s", detailRecorder.Code, detailRecorder.Body.String())
	}
	var detail struct {
		Session SessionSummary `json:"session"`
		Events  []EventView    `json:"events"`
	}
	if err := json.Unmarshal(detailRecorder.Body.Bytes(), &detail); err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(detailRecorder.Body.String(), "private-reasoning-canary") {
		t.Fatal("thinking content missing from session replay")
	}
	if detail.Session.Title != created.Title {
		t.Fatalf("title = %q", detail.Session.Title)
	}
	// Partial events are previews and are not persisted by the ADK runner.
	if len(detail.Events) != 2 || detail.Events[0].Author != "user" || detail.Events[1].Partial {
		t.Fatalf("replayed events = %#v", detail.Events)
	}
	if got := detail.Events[1].Parts; len(got) != 2 || got[0].Type != "thinking" || got[1].Type != "text" {
		t.Fatalf("final parts = %#v", got)
	}
	if got := detail.Events[1].Parts[0].Text; got != "private-reasoning-canary" {
		t.Fatalf("thinking text = %q", got)
	}
}

func TestListModelsReportsConfiguredProviders(t *testing.T) {
	server, _ := testServer(t, func(cfg *Config) {
		cfg.Runtimes = map[string]ModelRuntime{
			"deepseek": {Runner: cfg.Runner, ModelSystem: "deepseek"},
			"grok":     {Runner: cfg.Runner, ModelSystem: "grok"},
			"gemini":   {Runner: cfg.Runner, ModelSystem: "gemini"},
		}
		cfg.Models = []string{"deepseek", "grok", "gemini"}
		cfg.DefaultModel = "deepseek"
	})

	request := httptest.NewRequest(http.MethodGet, "/api/chat/models", nil)
	request.Header.Set("Authorization", "Bearer "+testInternalAPIKey)
	recorder := httptest.NewRecorder()
	server.ServeHTTP(recorder, request)
	if recorder.Code != http.StatusOK {
		t.Fatalf("status = %d, body = %s", recorder.Code, recorder.Body.String())
	}
	var body struct {
		DefaultModel string `json:"defaultModel"`
		Models       []struct {
			Name           string `json:"name"`
			SupportsImages bool   `json:"supportsImages"`
			SupportsFiles  bool   `json:"supportsFiles"`
		} `json:"models"`
	}
	if err := json.Unmarshal(recorder.Body.Bytes(), &body); err != nil {
		t.Fatal(err)
	}
	if body.DefaultModel != "deepseek" || len(body.Models) != 3 {
		t.Fatalf("body = %#v", body)
	}
	if body.Models[0].Name != "deepseek" || !body.Models[0].SupportsImages || body.Models[0].SupportsFiles {
		t.Fatalf("deepseek entry = %#v", body.Models[0])
	}
	if body.Models[1].Name != "grok" || !body.Models[1].SupportsImages || body.Models[1].SupportsFiles {
		t.Fatalf("grok entry = %#v", body.Models[1])
	}
	if body.Models[2].Name != "gemini" || !body.Models[2].SupportsImages || !body.Models[2].SupportsFiles {
		t.Fatalf("gemini entry = %#v", body.Models[2])
	}
}

func TestExplicitModelAndConversationModelLock(t *testing.T) {
	server, _ := testServer(t, func(cfg *Config) {
		cfg.Runtimes = map[string]ModelRuntime{
			"deepseek": {Runner: cfg.Runner, ModelSystem: "deepseek"},
			"openai":   {Runner: cfg.Runner, ModelSystem: "openai"},
		}
		cfg.DefaultModel = "deepseek"
	})

	create := httptest.NewRequest(http.MethodPost, "/api/chat/run_sse", strings.NewReader(`{"message":"hello","model":"openai"}`))
	setTestIdentity(create, "test-user")
	createRecorder := httptest.NewRecorder()
	server.ServeHTTP(createRecorder, create)
	events := parseSSE(t, createRecorder.Body.Bytes())
	var created struct {
		SessionID string `json:"sessionId"`
		Model     string `json:"model"`
	}
	if err := json.Unmarshal(events[0].Data, &created); err != nil {
		t.Fatal(err)
	}
	if created.SessionID == "" || created.Model != "openai" {
		t.Fatalf("created = %#v", created)
	}

	locked := httptest.NewRequest(http.MethodPost, "/api/chat/run_sse", strings.NewReader(fmt.Sprintf(
		`{"sessionId":%q,"message":"again","model":"deepseek"}`, created.SessionID,
	)))
	setTestIdentity(locked, "test-user")
	lockedRecorder := httptest.NewRecorder()
	server.ServeHTTP(lockedRecorder, locked)
	if lockedRecorder.Code != http.StatusConflict || !strings.Contains(lockedRecorder.Body.String(), "model_locked") {
		t.Fatalf("locked status=%d body=%s", lockedRecorder.Code, lockedRecorder.Body.String())
	}
}

func TestRunSSERejectsSessionLockedToRemovedProvider(t *testing.T) {
	server, service := testServer(t, func(cfg *Config) {
		cfg.Runtimes = map[string]ModelRuntime{
			"deepseek": {Runner: cfg.Runner, ModelSystem: "deepseek"},
		}
		cfg.Models = []string{"deepseek"}
		cfg.DefaultModel = "deepseek"
	})
	created, err := service.Create(context.Background(), &session.CreateRequest{
		AppName: "tuke", UserID: "test-user", SessionID: "openai-locked",
	})
	if err != nil {
		t.Fatal(err)
	}
	event := session.NewEvent(context.Background(), "metadata-lock")
	event.Author = "system"
	event.LLMResponse = model.LLMResponse{}
	event.Actions.StateDelta[sessionModelKey] = "openai"
	if err := service.AppendEvent(context.Background(), created.Session, event); err != nil {
		t.Fatal(err)
	}

	request := httptest.NewRequest(http.MethodPost, "/api/chat/run_sse", strings.NewReader(
		`{"sessionId":"openai-locked","message":"继续"}`,
	))
	setTestIdentity(request, "test-user")
	recorder := httptest.NewRecorder()
	server.ServeHTTP(recorder, request)
	if recorder.Code != http.StatusConflict || !strings.Contains(recorder.Body.String(), "model_unavailable") {
		t.Fatalf("status=%d body=%s", recorder.Code, recorder.Body.String())
	}

	// The recorded binding stays visible on read paths so clients can explain
	// which model the conversation belongs to.
	stored, err := server.storedSession(context.Background(), "test-user", "openai-locked")
	if err != nil {
		t.Fatal(err)
	}
	if got := server.sessionModel(stored); got != "openai" {
		t.Fatalf("session model = %q, want openai", got)
	}
}

func TestHistoricalSessionInfersProviderFromContinuationEnvelope(t *testing.T) {
	server, service := testServer(t, func(cfg *Config) {
		cfg.Runtimes = map[string]ModelRuntime{
			"deepseek": {Runner: cfg.Runner},
			"openai":   {Runner: cfg.Runner},
		}
		cfg.DefaultModel = "deepseek"
	})
	created, err := service.Create(context.Background(), &session.CreateRequest{
		AppName: "tuke", UserID: "test-user", SessionID: "historical-openai",
	})
	if err != nil {
		t.Fatal(err)
	}
	event := session.NewEvent(context.Background(), "historical-invocation")
	event.Author = "test_agent"
	event.LLMResponse = model.LLMResponse{Content: &genai.Content{
		Role: genai.RoleModel,
		Parts: []*genai.Part{{
			Text:             "old answer",
			ThoughtSignature: []byte(`tuke-provider-continuation-v1:{"version":1,"provider":"openai","items":[{"type":"reasoning","encrypted_content":"opaque"}]}`),
		}},
	}}
	if err := service.AppendEvent(context.Background(), created.Session, event); err != nil {
		t.Fatal(err)
	}
	stored, err := server.storedSession(context.Background(), "test-user", "historical-openai")
	if err != nil {
		t.Fatal(err)
	}
	if got := server.sessionModel(stored); got != "openai" {
		t.Fatalf("session model = %q, want openai", got)
	}
}

func TestProjectorExposesThinkingByDefault(t *testing.T) {
	event := session.NewEvent(context.Background(), "invocation-1")
	event.Author = "test_agent"
	event.LLMResponse = model.LLMResponse{Content: &genai.Content{
		Role: genai.RoleModel,
		Parts: []*genai.Part{{
			Text:    "默认展示的思考过程",
			Thought: true,
		}},
	}}

	view := newProjector().project(event)
	if len(view.Parts) != 1 || view.Parts[0].Type != "thinking" || view.Parts[0].Text != "默认展示的思考过程" {
		t.Fatalf("thinking projection = %#v", view.Parts)
	}
}

func TestProjectorPreservesToolTurnPartTypesAndOrder(t *testing.T) {
	event := session.NewEvent(context.Background(), "invocation-tool-turn")
	event.Author = "test_agent"
	event.LLMResponse = model.LLMResponse{Content: &genai.Content{
		Role: genai.RoleModel,
		Parts: []*genai.Part{
			{Text: "先核对官方来源。", Thought: true},
			{Text: "接下来读取原文。"},
			{FunctionCall: &genai.FunctionCall{ID: "call-1", Name: "web_fetch", Args: map[string]any{"url": "https://example.com"}}},
			{Text: "继续分析。", Thought: true},
			{Text: "然后汇总。"},
		},
	}}

	view := newProjector().project(event)
	if len(view.Parts) != 5 ||
		view.Parts[0].Type != "thinking" || view.Parts[0].Text != "先核对官方来源。" ||
		view.Parts[1].Type != "text" || view.Parts[1].Text != "接下来读取原文。" ||
		view.Parts[2].Type != "tool_call" || view.Parts[2].CallID != "call-1" ||
		view.Parts[3].Type != "thinking" || view.Parts[3].Text != "继续分析。" ||
		view.Parts[4].Type != "text" || view.Parts[4].Text != "然后汇总。" {
		t.Fatalf("tool turn projection = %#v", view.Parts)
	}
}

func TestProjectorKeepsAgentLoopResponseRoundsIndependent(t *testing.T) {
	projector := newProjector()
	first := session.NewEvent(context.Background(), "invocation-tool-loop")
	first.Author = "test_agent"
	first.LLMResponse = model.LLMResponse{Content: &genai.Content{
		Role: genai.RoleModel,
		Parts: []*genai.Part{
			{Text: "第一轮正文上半段。"},
			{FunctionCall: &genai.FunctionCall{ID: "call-1", Name: "current_time"}},
			{Text: "第一轮正文下半段。"},
		},
	}}
	first.CustomMetadata = map[string]any{contracts.ResponseIDMetadataKey: "provider-response-1"}
	second := session.NewEvent(context.Background(), "invocation-tool-loop")
	second.Author = "test_agent"
	second.LLMResponse = model.LLMResponse{Content: &genai.Content{
		Role: genai.RoleModel,
		Parts: []*genai.Part{
			{Text: "第二轮最终正文。"},
		},
	}}
	second.CustomMetadata = map[string]any{contracts.ResponseIDMetadataKey: "provider-response-2"}

	firstView := projector.project(first)
	secondView := projector.project(second)

	if firstView.ResponseID != "provider-response-1" || secondView.ResponseID != "provider-response-2" ||
		firstView.ResponseID == secondView.ResponseID {
		t.Fatalf("agent-loop response IDs = %q -> %q", firstView.ResponseID, secondView.ResponseID)
	}
	if len(firstView.Parts) != 3 || len(secondView.Parts) != 1 {
		t.Fatalf("agent-loop projected parts = %#v -> %#v", firstView.Parts, secondView.Parts)
	}
}

func TestProjectorKeepsFinalNarrationAsFormalText(t *testing.T) {
	event := session.NewEvent(context.Background(), "invocation-final-answer")
	event.Author = "test_agent"
	event.LLMResponse = model.LLMResponse{Content: &genai.Content{
		Role:  genai.RoleModel,
		Parts: []*genai.Part{{Text: "这是最终答案。"}},
	}}

	view := newProjector().project(event)
	if len(view.Parts) != 1 || view.Parts[0].Type != "text" || view.Parts[0].Text != "这是最终答案。" {
		t.Fatalf("final answer projection = %#v", view.Parts)
	}
}

func TestProjectorRendersCitationMetadataAsMarkdownLinks(t *testing.T) {
	prefix := "中文结论。"
	marker := "\uE200cite\uE202turn0view1\uE202turn6view0\uE201"
	start := int32(len([]rune(prefix)))
	end := start + int32(len([]rune(marker)))
	event := session.NewEvent(context.Background(), "invocation-citations")
	event.Author = "test_agent"
	event.LLMResponse = model.LLMResponse{
		Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{Text: prefix + marker}}},
		CitationMetadata: &genai.CitationMetadata{Citations: []*genai.Citation{
			{StartIndex: start, EndIndex: end, Title: "来源 A", URI: "https://example.com/a"},
			{StartIndex: start, EndIndex: end, Title: "来源 B", URI: "https://example.com/b"},
		}},
	}

	view := newProjector().project(event)
	want := prefix + `[来源 1](<https://example.com/a> "来源 A") [来源 2](<https://example.com/b> "来源 B")`
	if len(view.Parts) != 1 || view.Parts[0].Type != "text" || view.Parts[0].Text != want {
		t.Fatalf("citation projection = %#v, want %q", view.Parts, want)
	}
}

func TestProjectorDoesNotDuplicateModelMarkdownCitation(t *testing.T) {
	modelCitation := `([x.ai](https://x.ai/news/grok-4-6))`
	event := session.NewEvent(context.Background(), "invocation-model-markdown-citation")
	event.Author = "test_agent"
	event.LLMResponse = model.LLMResponse{
		Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{Text: "结论。" + modelCitation}}},
		CitationMetadata: &genai.CitationMetadata{Citations: []*genai.Citation{{
			StartIndex: 3, EndIndex: 3 + int32(len([]rune(modelCitation))),
			Title: "Introducing Grok 4.6 | SpaceXAI", URI: "https://x.ai/news/grok-4-6",
		}}},
	}

	view := newProjector().project(event)
	if len(view.Parts) != 1 || view.Parts[0].Text != "结论。"+modelCitation || strings.Contains(view.Parts[0].Text, "[来源 ") {
		t.Fatalf("model citation projection = %#v", view.Parts)
	}
}

func TestProjectorPreservesMarkdownLinksWithShiftedCitations(t *testing.T) {
	preamble := "“8+1”在这段里是在说酒，我先核对它在这个圈子里具体指什么。"
	answer := "**8+1 就是“酒”。**\n\n算法是 8+1=9，“9”和“酒”谐音，所以直播和短视频里用“8+1”代替“酒”。平台对饮酒、劝酒一类内容管得严，主播不好直接说“喝酒”，就改口说“喝8+1”。[[1]](https://baike.baidu.com/item/8%2B1/67501854)[[2]](https://www.toutiao.com/article/7582617929271788086/)"
	for _, split := range []bool{false, true} {
		t.Run(fmt.Sprintf("split=%t", split), func(t *testing.T) {
			parts := []*genai.Part{{Text: preamble + answer}}
			if split {
				parts = []*genai.Part{{Text: preamble}, {Text: answer}}
			}
			event := session.NewEvent(context.Background(), "shifted-citations")
			event.Author = "test_agent"
			event.LLMResponse = model.LLMResponse{
				Content: &genai.Content{Role: genai.RoleModel, Parts: parts},
				CitationMetadata: &genai.CitationMetadata{Citations: []*genai.Citation{
					{StartIndex: 96, EndIndex: 146, Title: "1", URI: "https://baike.baidu.com/item/8%2B1/67501854"},
					{StartIndex: 146, EndIndex: 205, Title: "2", URI: "https://www.toutiao.com/article/7582617929271788086/"},
				}},
			}
			view := newProjector().project(event)
			var got strings.Builder
			for _, part := range view.Parts {
				if part.Type == "text" {
					got.WriteString(part.Text)
				}
			}
			if got.String() != preamble+answer {
				t.Fatalf("shifted citations corrupted Markdown:\n%s", got.String())
			}
		})
	}
}

func TestProjectorPreservesLinkInAnotherVisiblePart(t *testing.T) {
	event := session.NewEvent(context.Background(), "cross-part-citation")
	event.Author = "test_agent"
	event.LLMResponse = model.LLMResponse{
		Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{
			{Text: "官方数据"},
			{Text: "\n[官方来源](https://example.com/source)"},
		}},
		CitationMetadata: &genai.CitationMetadata{Citations: []*genai.Citation{{
			StartIndex: 0, EndIndex: 4, URI: "https://example.com/source",
		}}},
	}
	view := newProjector().project(event)
	if len(view.Parts) != 2 || view.Parts[0].Text != "官方数据" ||
		view.Parts[1].Text != "\n[官方来源](https://example.com/source)" {
		t.Fatalf("cross-part citation projection = %#v", view.Parts)
	}
}

func TestProjectorStillRendersMarkerWhenSourceAlreadyLinked(t *testing.T) {
	prefix := "[原文](https://example.com/source)\n另一处结论。"
	marker := "\uE200cite\uE202turn0view1\uE201"
	event := session.NewEvent(context.Background(), "repeated-marker")
	event.Author = "test_agent"
	event.LLMResponse = model.LLMResponse{
		Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{Text: prefix + marker}}},
		CitationMetadata: &genai.CitationMetadata{Citations: []*genai.Citation{{
			StartIndex: int32(len([]rune(prefix))), EndIndex: int32(len([]rune(prefix + marker))),
			URI: "https://example.com/source",
		}}},
	}
	view := newProjector().project(event)
	want := prefix + `[来源 1](<https://example.com/source>)`
	if len(view.Parts) != 1 || view.Parts[0].Text != want {
		t.Fatalf("repeated marker projection = %#v, want %q", view.Parts, want)
	}
}

func TestProjectorStillAddsCitationForPlainAnnotatedText(t *testing.T) {
	annotated := "官方数据"
	event := session.NewEvent(context.Background(), "invocation-plain-citation")
	event.Author = "test_agent"
	event.LLMResponse = model.LLMResponse{
		Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{Text: annotated}}},
		CitationMetadata: &genai.CitationMetadata{Citations: []*genai.Citation{{
			StartIndex: 0, EndIndex: int32(len([]rune(annotated))),
			Title: "官方来源", URI: "https://example.com/source",
		}}},
	}

	view := newProjector().project(event)
	want := annotated + ` [来源 1](<https://example.com/source> "官方来源")`
	if len(view.Parts) != 1 || view.Parts[0].Text != want {
		t.Fatalf("plain citation projection = %#v, want %q", view.Parts, want)
	}
}

func TestProjectorHidesLegacyCitationMarkersWithoutMetadata(t *testing.T) {
	event := session.NewEvent(context.Background(), "invocation-legacy-citations")
	event.Author = "test_agent"
	event.LLMResponse = model.LLMResponse{Content: &genai.Content{
		Role:  genai.RoleModel,
		Parts: []*genai.Part{{Text: "中文结论。\uE200cite\uE202turn0view1\uE202turn6view0\uE201"}},
	}}

	view := newProjector().project(event)
	if len(view.Parts) != 1 || view.Parts[0].Text != "中文结论。" {
		t.Fatalf("legacy citation projection = %#v", view.Parts)
	}
}

func TestProjectorExposesPersistedCacheWriteUsage(t *testing.T) {
	event := session.NewEvent(context.Background(), "invocation-cache-usage")
	event.Author = "test_agent"
	event.UsageMetadata = &genai.GenerateContentResponseUsageMetadata{
		PromptTokenCount: 100, CachedContentTokenCount: 40, TotalTokenCount: 120,
	}
	// JSON-backed session stores decode numeric custom metadata as float64.
	event.CustomMetadata = map[string]any{
		contracts.UsageCacheWriteTokensMetadataKey: float64(12),
	}

	view := newProjector().project(event)
	if view.Usage == nil || view.Usage.CachedTokens != 40 || view.Usage.CacheWriteTokens != 12 {
		t.Fatalf("usage projection = %#v", view.Usage)
	}
}

func TestProjectorKeepsContextReadingsSeparateFromUsage(t *testing.T) {
	event := session.NewEvent(t.Context(), "context-usage")
	event.UsageMetadata = &genai.GenerateContentResponseUsageMetadata{PromptTokenCount: 664174, CandidatesTokenCount: 2591, TotalTokenCount: 68000}
	event.CustomMetadata = map[string]any{
		contracts.EstimatedInputTokensMetadataKey:      float64(60000),
		contracts.ContextWindowTokensMetadataKey:       float64(68000),
		contracts.ContextBudgetMarginTokensMetadataKey: float64(3000),
	}
	view := newProjector().project(event)
	wantUsage := UsageView{InputTokens: 664174, OutputTokens: 2591, TotalTokens: 68000, EstimatedInputTokens: 60000, ProviderWindowTokens: 68000}
	if got := view.Usage; got == nil || !reflect.DeepEqual(*got, wantUsage) {
		t.Fatalf("usage = %+v", got)
	}
	event.UsageMetadata = nil
	event.CustomMetadata = map[string]any{contracts.ContextBudgetMarginTokensMetadataKey: float64(3000)}
	if got := newProjector().project(event).Usage; got != nil {
		t.Fatalf("trace-only budget margin created API usage: %+v", got)
	}
}

func TestProjectorExposesPromptCacheAnomalies(t *testing.T) {
	live := session.NewEvent(t.Context(), "cache-anomaly-live")
	live.CustomMetadata = map[string]any{
		contracts.PromptCacheAnomaliesMetadataKey: []contracts.PromptCacheAnomalyRecord{
			{Code: contracts.CacheAnomalySystemMutated, Summary: "系统提示词发生变化（100B → 120B）"},
		},
	}
	liveView := newProjector().project(live)
	if liveView.Usage == nil || len(liveView.Usage.CacheAnomalies) != 1 ||
		liveView.Usage.CacheAnomalies[0].Code != contracts.CacheAnomalySystemMutated {
		t.Fatalf("live cache anomalies projection = %+v", liveView.Usage)
	}

	persisted := session.NewEvent(t.Context(), "cache-anomaly-persisted")
	persisted.UsageMetadata = &genai.GenerateContentResponseUsageMetadata{PromptTokenCount: 5000, TotalTokenCount: 5100}
	persisted.CustomMetadata = map[string]any{
		contracts.PromptCacheAnomaliesMetadataKey: []any{
			map[string]any{"code": contracts.CacheAnomalyUnexpectedMiss, "summary": "前缀未变但缓存 0 命中（输入 5000 tok，距上轮 5s）"},
		},
	}
	persistedView := newProjector().project(persisted)
	if persistedView.Usage == nil || len(persistedView.Usage.CacheAnomalies) != 1 ||
		persistedView.Usage.CacheAnomalies[0].Code != contracts.CacheAnomalyUnexpectedMiss {
		t.Fatalf("persisted cache anomalies projection = %+v", persistedView.Usage)
	}
}

func TestProjectorExposesStreamResetWithResponseIdentity(t *testing.T) {
	projector := newProjector()
	partial := session.NewEvent(context.Background(), "invocation-reset")
	partial.Author = "test_agent"
	partial.Partial = true
	partial.Content = genai.NewContentFromText("discarded", genai.RoleModel)
	partial.CustomMetadata = map[string]any{contracts.ResponseIDMetadataKey: "provider-response-1"}
	partialView := projector.project(partial)

	reset := session.NewEvent(context.Background(), "invocation-reset")
	reset.Author = "test_agent"
	reset.Partial = true
	reset.Content = &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{}}
	reset.CustomMetadata = map[string]any{
		contracts.StreamResetMetadataKey: true,
		contracts.ResponseIDMetadataKey:  "provider-response-1",
	}
	resetView := projector.project(reset)

	if !resetView.Reset || resetView.ResponseID != "provider-response-1" || resetView.ResponseID != partialView.ResponseID || len(resetView.Parts) != 0 {
		t.Fatalf("partial=%#v reset=%#v", partialView, resetView)
	}
}

func TestProjectorExposesHostedToolStatusWithResponseIdentity(t *testing.T) {
	event := session.NewEvent(context.Background(), "invocation-hosted-tool")
	event.Author = "test_agent"
	event.Partial = true
	event.Content = &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{}}
	event.CustomMetadata = map[string]any{
		contracts.HostedToolStatusMetadataKey: map[string]any{
			"name": "web_search", "call_id": "ws-1", "status": "searching",
		},
	}

	view := newProjector().project(event)
	if !view.Partial || view.ResponseID == "" || len(view.Parts) != 1 ||
		view.Parts[0].Type != "hosted_tool_status" || view.Parts[0].Name != "web_search" ||
		view.Parts[0].CallID != "ws-1" || view.Parts[0].Status != "searching" {
		t.Fatalf("hosted tool projection = %#v", view)
	}
}

func TestProjectorUpgradesStoredSearchStatusesInPlace(t *testing.T) {
	event := session.NewEvent(context.Background(), "invocation-search")
	event.Author = "test_agent"
	event.Content = &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{
		{Text: "Checking sources."},
		{
			Text: "Here are the results.",
			ThoughtSignature: []byte(`tuke-provider-continuation-v1:{"version":1,"provider":"grok","items":[
				{"type":"web_search_call","id":"ws-new","status":"completed"},
				{"type":"web_search_call","id":"ws-explicit","status":"completed"},
				{"type":"web_search_call","id":"ws-mid","status":"failed"},
				{"type":"web_search_call","id":"ws-tail","status":"searching"}
			]}`),
		},
	}}
	event.CustomMetadata = map[string]any{
		contracts.HostedToolStatusMetadataKey: map[string]any{
			"name": "web_search", "call_id": "ws-explicit", "status": "in_progress",
		},
		contracts.HostedToolStatusesMetadataKey: []map[string]any{
			{"name": "web_search", "call_id": "ws-mid", "status": "searching", "part_index": 1},
			{"name": "web_search", "call_id": "ws-tail", "status": "in_progress", "part_index": 2},
		},
	}
	projection := newProjector()
	projection.restoreHostedSearches = true
	parts := projection.project(event).Parts
	want := []EventPart{
		{Type: "hosted_tool_status", Name: "web_search", CallID: "ws-explicit", Status: "completed"},
		{Type: "hosted_tool_status", Name: "web_search", CallID: "ws-new", Status: "completed"},
		{Type: "text", Text: "Checking sources."},
		{Type: "hosted_tool_status", Name: "web_search", CallID: "ws-mid", Status: "failed"},
		{Type: "text", Text: "Here are the results."},
		{Type: "hosted_tool_status", Name: "web_search", CallID: "ws-tail", Status: "in_progress"},
	}
	if len(parts) != len(want) {
		t.Fatalf("projected parts = %#v", parts)
	}
	for i, part := range parts {
		if part != want[i] {
			t.Errorf("part %d = %#v, want %#v", i, part, want[i])
		}
	}
}

func TestSessionHistoryRestoresStoredWebSearches(t *testing.T) {
	server, sessions := testServer(t)
	ctx := context.Background()
	created, err := sessions.Create(ctx, &session.CreateRequest{
		AppName: "tuke", UserID: "test-user", SessionID: "stored-searches",
	})
	if err != nil {
		t.Fatal(err)
	}
	event := session.NewEvent(ctx, "invocation-search")
	event.Author = "test_agent"
	event.Content = &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{
		{Text: "Checking the sources."},
		{
			FunctionCall: &genai.FunctionCall{ID: "fetch-1", Name: "web_fetch"},
			ThoughtSignature: []byte(`tuke-provider-continuation-v1:{"version":1,"provider":"grok","items":[
				{"type":"reasoning","encrypted_content":"private-reasoning-canary"},
				{"type":"web_search_call","id":"ws-1","status":"completed","action":{"query":"private-search-payload-canary"}},
				{"type":"web_search_call","id":"ws-2","status":"completed"},
				{"type":"web_search_call","id":"ws-2","status":"completed"},
				{"type":"web_search_call","id":"ws-3","status":"completed"},
				{"type":"web_search_call","id":"ws-4","status":"completed"},
				{"type":"web_search_call","id":"ws-5","status":"completed"},
				{"type":"web_search_call","id":"ws-6","status":"completed"},
				{"type":"web_search_call","status":"completed"},
				{"type":"x_search_call","id":"x-1","status":"completed"}
			]}`),
		},
		{FunctionCall: &genai.FunctionCall{ID: "fetch-2", Name: "web_fetch"}, ThoughtSignature: []byte(`tuke-provider-continuation-v1:invalid`)},
	}}
	if err := sessions.AppendEvent(ctx, created.Session, event); err != nil {
		t.Fatal(err)
	}
	request := httptest.NewRequest(http.MethodGet, "/api/chat/sessions/stored-searches", nil)
	setTestIdentity(request, "test-user")
	response := httptest.NewRecorder()
	server.ServeHTTP(response, request)
	if response.Code != http.StatusOK {
		t.Fatalf("history status = %d, body = %s", response.Code, response.Body)
	}
	if strings.Contains(response.Body.String(), "canary") {
		t.Fatal("history leaked a provider continuation payload")
	}
	var history struct{ Events []EventView }
	if err := json.Unmarshal(response.Body.Bytes(), &history); err != nil {
		t.Fatal(err)
	}
	if len(history.Events) != 1 || history.Events[0].ResponseID == "" || len(history.Events[0].Parts) != 9 {
		t.Fatalf("history events = %#v", history.Events)
	}
	parts := history.Events[0].Parts
	for index, part := range parts[:6] {
		if part.Type != "hosted_tool_status" || part.Name != "web_search" || part.Status != "completed" || part.CallID != fmt.Sprintf("ws-%d", index+1) {
			t.Fatalf("search part %d = %#v", index, part)
		}
	}
	if parts[6].Type != "text" || parts[7].Name != "web_fetch" || parts[8].Name != "web_fetch" {
		t.Fatalf("original parts = %#v", parts[6:])
	}
}

func TestSessionHistoryPreservesOrderedHostedToolStatusesAcrossReload(t *testing.T) {
	server, sessions := testServer(t)
	ctx := context.Background()
	created, err := sessions.Create(ctx, &session.CreateRequest{
		AppName: "tuke", UserID: "test-user", SessionID: "ordered-hosted-searches",
	})
	if err != nil {
		t.Fatal(err)
	}
	event := session.NewEvent(ctx, "invocation-ordered-search")
	event.Author = "test_agent"
	event.Content = &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{
		{Text: "先核对来源。"},
		{
			Text: "核对完毕。",
			ThoughtSignature: []byte(`tuke-provider-continuation-v1:{"version":1,"provider":"grok","items":[
				{"type":"web_search_call","id":"ws-mid","status":"completed"}
			]}`),
		},
	}}
	event.CustomMetadata = map[string]any{
		contracts.ResponseIDMetadataKey: "resp-ordered-search",
		contracts.HostedToolStatusesMetadataKey: []map[string]any{
			{"name": "web_search", "call_id": "ws-mid", "status": "completed", "part_index": 1},
			{"name": "web_search", "call_id": "ws-tail", "status": "completed", "part_index": 2},
		},
	}
	if err := sessions.AppendEvent(ctx, created.Session, event); err != nil {
		t.Fatal(err)
	}
	request := httptest.NewRequest(http.MethodGet, "/api/chat/sessions/ordered-hosted-searches", nil)
	setTestIdentity(request, "test-user")
	response := httptest.NewRecorder()
	server.ServeHTTP(response, request)
	if response.Code != http.StatusOK {
		t.Fatalf("history status = %d, body = %s", response.Code, response.Body)
	}
	var history struct{ Events []EventView }
	if err := json.Unmarshal(response.Body.Bytes(), &history); err != nil {
		t.Fatal(err)
	}
	if len(history.Events) != 1 {
		t.Fatalf("history events = %#v", history.Events)
	}
	parts := history.Events[0].Parts
	if len(parts) != 4 ||
		parts[0].Type != "text" || parts[0].Text != "先核对来源。" ||
		parts[1].Type != "hosted_tool_status" || parts[1].CallID != "ws-mid" ||
		parts[2].Type != "text" || parts[2].Text != "核对完毕。" ||
		parts[3].Type != "hosted_tool_status" || parts[3].CallID != "ws-tail" {
		t.Fatalf("reloaded ordered parts = %#v", parts)
	}
}

func TestProjectorDropsWhitespaceOnlyTextOnCompletedEventsOnly(t *testing.T) {
	projector := newProjector()

	partial := session.NewEvent(context.Background(), "inv-ws")
	partial.Author = "test_agent"
	partial.Partial = true
	partial.Content = &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{
		{Text: "\n"},
	}}
	partialView := projector.project(partial)
	if len(partialView.Parts) != 1 || partialView.Parts[0].Type != "text" || partialView.Parts[0].Text != "\n" {
		t.Fatalf("partial whitespace delta should be preserved, got %#v", partialView.Parts)
	}

	completed := session.NewEvent(context.Background(), "inv-ws")
	completed.Author = "test_agent"
	completed.Partial = false
	completed.Content = &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{
		{Text: " \n\t ", Thought: true},
		{Text: "\n"},
		{FunctionCall: &genai.FunctionCall{ID: "call-1", Name: "web_fetch", Args: map[string]any{"url": "https://example.com"}}},
	}}
	completedView := projector.project(completed)
	if len(completedView.Parts) != 1 || completedView.Parts[0].Type != "tool_call" || completedView.Parts[0].Name != "web_fetch" {
		t.Fatalf("completed whitespace-only text/thinking should be omitted, got %#v", completedView.Parts)
	}
}

func TestSessionRenameDeleteAndUserIsolation(t *testing.T) {
	server, sessions := testServer(t)
	created, err := sessions.Create(context.Background(), &session.CreateRequest{
		AppName: "tuke", UserID: "owner", SessionID: "session-1", State: map[string]any{sessionTitleKey: "旧标题"},
	})
	if err != nil {
		t.Fatal(err)
	}
	_ = created

	rename := httptest.NewRequest(http.MethodPatch, "/api/chat/sessions/session-1", strings.NewReader(`{"title":"新标题"}`))
	setTestIdentity(rename, "owner")
	renameRecorder := httptest.NewRecorder()
	server.ServeHTTP(renameRecorder, rename)
	if renameRecorder.Code != http.StatusOK || !strings.Contains(renameRecorder.Body.String(), "新标题") {
		t.Fatalf("rename status = %d, body = %s", renameRecorder.Code, renameRecorder.Body.String())
	}

	other := httptest.NewRequest(http.MethodGet, "/api/chat/sessions/session-1", nil)
	setTestIdentity(other, "different-user")
	otherRecorder := httptest.NewRecorder()
	server.ServeHTTP(otherRecorder, other)
	if otherRecorder.Code != http.StatusNotFound {
		t.Fatalf("cross-user status = %d", otherRecorder.Code)
	}

	remove := httptest.NewRequest(http.MethodDelete, "/api/chat/sessions/session-1", nil)
	setTestIdentity(remove, "owner")
	removeRecorder := httptest.NewRecorder()
	server.ServeHTTP(removeRecorder, remove)
	if removeRecorder.Code != http.StatusNoContent {
		t.Fatalf("delete status = %d, body = %s", removeRecorder.Code, removeRecorder.Body.String())
	}
}

func TestSessionMutationsAreRejectedWhileTurnIsRunning(t *testing.T) {
	service := session.InMemoryService()
	if _, err := service.Create(context.Background(), &session.CreateRequest{
		AppName: "tuke", UserID: "owner", SessionID: "busy-session",
		State: map[string]any{sessionTitleKey: "忙碌会话"},
	}); err != nil {
		t.Fatal(err)
	}
	if _, err := service.Create(context.Background(), &session.CreateRequest{
		AppName: "tuke", UserID: "owner", SessionID: "other-session",
		State: map[string]any{sessionTitleKey: "另一会话"},
	}); err != nil {
		t.Fatal(err)
	}
	started := make(chan struct{}, 1)
	releaseAgent := make(chan struct{})
	fake, err := agent.New(agent.Config{
		Name: "blocking_agent",
		Run: func(ctx agent.InvocationContext) iter.Seq2[*session.Event, error] {
			return func(yield func(*session.Event, error) bool) {
				started <- struct{}{}
				select {
				case <-releaseAgent:
				case <-ctx.Done():
					yield(nil, ctx.Err())
					return
				}
				final := session.NewEvent(ctx, ctx.InvocationID())
				final.Author = "blocking_agent"
				final.LLMResponse = model.LLMResponse{
					Content:      genai.NewContentFromText("第一条消息已完成", genai.RoleModel),
					TurnComplete: true,
				}
				yield(final, nil)
			}
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	run, err := runner.New(runner.Config{
		AppName: "tuke", Agent: fake, SessionService: service, AutoCreateSession: true,
	})
	if err != nil {
		t.Fatal(err)
	}
	server, err := NewServer(Config{
		AppName: "tuke", Runner: run, Sessions: service, InternalAPIKey: testInternalAPIKey, MaxConcurrentRuns: 1,
	})
	if err != nil {
		t.Fatal(err)
	}

	firstRecorder := httptest.NewRecorder()
	firstDone := make(chan struct{})
	go func() {
		defer close(firstDone)
		request := httptest.NewRequest(http.MethodPost, "/api/chat/run_sse", strings.NewReader(`{"sessionId":"busy-session","message":"first"}`))
		setTestIdentity(request, "owner")
		server.ServeHTTP(firstRecorder, request)
	}()
	select {
	case <-started:
	case <-time.After(2 * time.Second):
		t.Fatal("first turn did not start")
	}

	runningRequest := httptest.NewRequest(http.MethodGet, "/api/chat/sessions/busy-session", nil)
	setTestIdentity(runningRequest, "owner")
	runningRecorder := httptest.NewRecorder()
	server.ServeHTTP(runningRecorder, runningRequest)
	if runningRecorder.Code != http.StatusOK || !strings.Contains(runningRecorder.Body.String(), `"running":true`) {
		t.Fatalf("active session detail status=%d body=%s", runningRecorder.Code, runningRecorder.Body.String())
	}

	assertBusy := func(method, target, body string) {
		t.Helper()
		request := httptest.NewRequest(method, target, strings.NewReader(body))
		setTestIdentity(request, "owner")
		recorder := httptest.NewRecorder()
		server.ServeHTTP(recorder, request)
		if recorder.Code != http.StatusConflict || !strings.Contains(recorder.Body.String(), `"code":"session_busy"`) {
			t.Fatalf("%s %s status=%d body=%s", method, target, recorder.Code, recorder.Body.String())
		}
	}
	assertBusy(http.MethodPost, "/api/chat/run_sse", `{"sessionId":"busy-session","message":"second"}`)
	assertBusy(http.MethodPatch, "/api/chat/sessions/busy-session", `{"title":"racing rename"}`)
	assertBusy(http.MethodDelete, "/api/chat/sessions/busy-session", "")

	overloaded := httptest.NewRequest(http.MethodPost, "/api/chat/run_sse", strings.NewReader(`{"sessionId":"other-session","message":"must-not-persist"}`))
	setTestIdentity(overloaded, "owner")
	overloadedRecorder := httptest.NewRecorder()
	server.ServeHTTP(overloadedRecorder, overloaded)
	if overloadedRecorder.Code != http.StatusTooManyRequests || overloadedRecorder.Header().Get("Retry-After") == "" {
		t.Fatalf("overload status=%d headers=%v body=%s", overloadedRecorder.Code, overloadedRecorder.Header(), overloadedRecorder.Body.String())
	}
	other, err := service.Get(context.Background(), &session.GetRequest{
		AppName: "tuke", UserID: "owner", SessionID: "other-session",
	})
	if err != nil || other.Session.Events().Len() != 0 {
		t.Fatalf("rejected run persisted events: session=%#v error=%v", other, err)
	}

	close(releaseAgent)
	select {
	case <-firstDone:
	case <-time.After(2 * time.Second):
		t.Fatal("first turn did not finish")
	}
	if firstRecorder.Code != http.StatusOK || !strings.Contains(firstRecorder.Body.String(), "event: done") {
		t.Fatalf("first turn status=%d body=%s", firstRecorder.Code, firstRecorder.Body.String())
	}

	detailRequest := httptest.NewRequest(http.MethodGet, "/api/chat/sessions/busy-session", nil)
	setTestIdentity(detailRequest, "owner")
	detailRecorder := httptest.NewRecorder()
	server.ServeHTTP(detailRecorder, detailRequest)
	if detailRecorder.Code != http.StatusOK || strings.Contains(detailRecorder.Body.String(), "second") ||
		!strings.Contains(detailRecorder.Body.String(), `"running":false`) {
		t.Fatalf("replay contains rejected turn: status=%d body=%s", detailRecorder.Code, detailRecorder.Body.String())
	}
}

func TestRunAdmissionBoundsConcurrencyAndStartRate(t *testing.T) {
	admission := newRunAdmission(1, 2)
	base := time.Date(2026, 8, 7, 0, 0, 0, 0, time.UTC)
	releaseFirst, _, ok := admission.tryAcquire(base)
	if !ok {
		t.Fatal("first run should be admitted")
	}
	if _, retry, admitted := admission.tryAcquire(base); admitted || retry <= 0 {
		t.Fatalf("concurrent run admitted=%v retry=%v", admitted, retry)
	}
	releaseFirst()
	releaseSecond, _, ok := admission.tryAcquire(base.Add(time.Second))
	if !ok {
		t.Fatal("second start should be admitted after the slot is released")
	}
	releaseSecond()
	if _, retry, admitted := admission.tryAcquire(base.Add(2 * time.Second)); admitted || retry <= 0 {
		t.Fatalf("rate-limited run admitted=%v retry=%v", admitted, retry)
	}
	releaseAfterWindow, _, ok := admission.tryAcquire(base.Add(time.Minute + time.Second))
	if !ok {
		t.Fatal("run should be admitted after the rate window expires")
	}
	releaseAfterWindow()
}

type failingGetService struct {
	session.Service
}

func (s failingGetService) Get(context.Context, *session.GetRequest) (*session.GetResponse, error) {
	return nil, errors.New("simulated database I/O failure")
}

func TestIsSessionNotFound(t *testing.T) {
	t.Parallel()
	wrappedNotFound := fmt.Errorf("%w: %q: %w", session.ErrNotFound, "missing-session", gorm.ErrRecordNotFound)
	cases := []struct {
		name string
		err  error
		want bool
	}{
		{name: "nil", err: nil},
		{name: "adk sentinel", err: session.ErrNotFound, want: true},
		{name: "adk wrapped with gorm", err: wrappedNotFound, want: true},
		{name: "gorm record", err: gorm.ErrRecordNotFound, want: true},
		{name: "invalid id", err: errInvalidSessionID, want: true},
		{name: "historical in-memory message", err: errors.New("session missing-session not found"), want: true},
		{name: "storage failure", err: errors.New("simulated database I/O failure")},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			if got := isSessionNotFound(tc.err); got != tc.want {
				t.Fatalf("isSessionNotFound(%v) = %v, want %v", tc.err, got, tc.want)
			}
		})
	}
}

func TestMissingSessionIsNotFound(t *testing.T) {
	assertMissing := func(t *testing.T, server *Server) {
		t.Helper()
		request := httptest.NewRequest(http.MethodGet, "/api/chat/sessions/missing-session", nil)
		setTestIdentity(request, "owner")
		recorder := httptest.NewRecorder()
		server.ServeHTTP(recorder, request)
		if recorder.Code != http.StatusNotFound || !strings.Contains(recorder.Body.String(), `"code":"not_found"`) {
			t.Fatalf("status=%d body=%s", recorder.Code, recorder.Body.String())
		}
	}

	t.Run("in-memory", func(t *testing.T) {
		server, _ := testServer(t)
		assertMissing(t, server)
	})

	t.Run("persistent", func(t *testing.T) {
		services, err := runtime.NewPersistentServices(context.Background(), filepath.Join(t.TempDir(), "missing-http.db"))
		if err != nil {
			t.Fatal(err)
		}
		t.Cleanup(func() { _ = services.Close() })
		server, _ := testServer(t)
		server.cfg.Sessions = services.Sessions
		assertMissing(t, server)
	})
}

func TestSessionDetailLogsSQLitePoolWait(t *testing.T) {
	ctx, cancel := context.WithTimeout(t.Context(), 5*time.Second)
	defer cancel()
	services, err := runtime.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "session-timing.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer services.Close()
	if _, err := services.Sessions.Create(ctx, &session.CreateRequest{
		AppName: "tuke", UserID: "owner", SessionID: "timed-session",
	}); err != nil {
		t.Fatal(err)
	}
	var logs bytes.Buffer
	server, _ := testServer(t, func(config *Config) {
		config.Sessions = services.Sessions
		config.Logger = slog.New(slog.NewJSONHandler(&logs, nil))
	})
	conn, err := services.DB().Conn(ctx)
	if err != nil {
		t.Fatal(err)
	}
	defer conn.Close()
	waitCount := services.DB().Stats().WaitCount
	request := httptest.NewRequestWithContext(ctx, http.MethodGet, "/api/chat/sessions/timed-session", nil)
	setTestIdentity(request, "owner")
	request.Header.Set(sessionLoadRequestIDHeader, "desktop-request")
	recorder := httptest.NewRecorder()
	done := make(chan struct{})
	go func() {
		defer close(done)
		server.ServeHTTP(recorder, request)
	}()
	ticker := time.NewTicker(time.Millisecond)
	defer ticker.Stop()
	for services.DB().Stats().WaitCount == waitCount {
		select {
		case <-ticker.C:
		case <-ctx.Done():
			t.Fatal("session request never waited for the held SQLite connection")
		}
	}
	time.Sleep(slowSessionLoad)
	if err := conn.Close(); err != nil {
		t.Fatal(err)
	}
	select {
	case <-done:
	case <-ctx.Done():
		t.Fatal("session request did not finish after releasing the SQLite connection")
	}
	if recorder.Code != http.StatusOK {
		t.Fatalf("status=%d body=%s", recorder.Code, recorder.Body.String())
	}
	var summary map[string]any
	if err := json.Unmarshal(logs.Bytes(), &summary); err != nil {
		t.Fatalf("expected one JSON log line: %v, logs=%s", err, logs.String())
	}
	for field, want := range map[string]any{
		"msg": "session_detail", "level": "WARN", "request_id": "desktop-request",
		"session_id": "timed-session", "outcome": "ok", "stored_events": float64(0),
		"sqlite_pool_in_use_at_get_start": float64(1), "sqlite_pool_wait_count_delta": float64(1),
	} {
		if summary[field] != want {
			t.Errorf("%s = %v, want %v", field, summary[field], want)
		}
	}
	if wait, _ := summary["sqlite_pool_wait_ms_delta"].(float64); wait < float64(slowSessionLoad.Milliseconds()) {
		t.Errorf("SQLite pool wait was not recorded: %s", logs.String())
	}
}

func TestSessionDatabaseFailuresAreNotReportedAsMissing(t *testing.T) {
	server, service := testServer(t)
	if _, err := service.Create(context.Background(), &session.CreateRequest{
		AppName: "tuke", UserID: "owner", SessionID: "database-error-session",
	}); err != nil {
		t.Fatal(err)
	}
	server.cfg.Sessions = failingGetService{Service: service}

	request := httptest.NewRequest(http.MethodGet, "/api/chat/sessions/database-error-session", nil)
	setTestIdentity(request, "owner")
	recorder := httptest.NewRecorder()
	server.ServeHTTP(recorder, request)
	if recorder.Code != http.StatusInternalServerError || strings.Contains(recorder.Body.String(), `"code":"not_found"`) {
		t.Fatalf("status=%d body=%s", recorder.Code, recorder.Body.String())
	}

	// Listing uses ADK's lightweight List response and must not call Get.
	listRequest := httptest.NewRequest(http.MethodGet, "/api/chat/sessions", nil)
	setTestIdentity(listRequest, "owner")
	listRecorder := httptest.NewRecorder()
	server.ServeHTTP(listRecorder, listRequest)
	if listRecorder.Code != http.StatusOK {
		t.Fatalf("list status=%d body=%s", listRecorder.Code, listRecorder.Body.String())
	}
}

type sseFrame struct {
	Name string
	Data []byte
}

func parseSSE(t *testing.T, payload []byte) []sseFrame {
	t.Helper()
	var frames []sseFrame
	var current sseFrame
	scanner := bufio.NewScanner(bytes.NewReader(payload))
	for scanner.Scan() {
		line := scanner.Text()
		if line == "" {
			if current.Name != "" {
				frames = append(frames, current)
			}
			current = sseFrame{}
			continue
		}
		if value, ok := strings.CutPrefix(line, "event: "); ok {
			current.Name = value
		}
		if value, ok := strings.CutPrefix(line, "data: "); ok {
			current.Data = append(current.Data, value...)
		}
	}
	if err := scanner.Err(); err != nil {
		t.Fatal(err)
	}
	return frames
}

// blockingAgent builds a fake agent that yields one partial event, signals
// started, then waits on the gate channel or the invocation context.
func blockingAgent(t *testing.T, name string, started chan<- struct{}, gate <-chan struct{}, onCtxDone func(yield func(*session.Event, error) bool, ctx agent.InvocationContext)) agent.Agent {
	t.Helper()
	fake, err := agent.New(agent.Config{
		Name: name,
		Run: func(ctx agent.InvocationContext) iter.Seq2[*session.Event, error] {
			return func(yield func(*session.Event, error) bool) {
				if deadline, ok := ctx.Deadline(); ok {
					t.Errorf("HTTP Agent run has unexpected deadline: %v", deadline)
				}
				partial := session.NewEvent(ctx, ctx.InvocationID())
				partial.Author = name
				partial.LLMResponse = model.LLMResponse{
					Content: genai.NewContentFromText("流式片段", genai.RoleModel),
					Partial: true,
				}
				if !yield(partial, nil) {
					return
				}
				close(started)
				select {
				case <-gate:
				case <-ctx.Done():
					onCtxDone(yield, ctx)
					return
				}
				final := session.NewEvent(ctx, ctx.InvocationID())
				final.Author = name
				final.LLMResponse = model.LLMResponse{
					Content:      genai.NewContentFromText("最终答案", genai.RoleModel),
					TurnComplete: true,
				}
				yield(final, nil)
			}
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	return fake
}

func serverWithAgent(t *testing.T, fake agent.Agent, service session.Service, configure ...func(*Config)) *Server {
	t.Helper()
	run, err := runner.New(runner.Config{
		AppName: "tuke", Agent: fake, SessionService: service, AutoCreateSession: true,
	})
	if err != nil {
		t.Fatal(err)
	}
	cfg := Config{
		AppName: "tuke", Runner: run, Sessions: service, InternalAPIKey: testInternalAPIKey,
	}
	for _, apply := range configure {
		apply(&cfg)
	}
	server, err := NewServer(cfg)
	if err != nil {
		t.Fatal(err)
	}
	return server
}

func TestRunSSEContinuesAfterClientDisconnect(t *testing.T) {
	service := session.InMemoryService()
	if _, err := service.Create(context.Background(), &session.CreateRequest{
		AppName: "tuke", UserID: "owner", SessionID: "sess-detach-1",
	}); err != nil {
		t.Fatal(err)
	}
	started := make(chan struct{})
	gate := make(chan struct{})
	// If the run context is cancelled by the client disconnect, the agent must
	// return without ever yielding the final event (old, broken behavior).
	fake := blockingAgent(t, "detach_agent", started, gate, func(func(*session.Event, error) bool, agent.InvocationContext) {})
	server := serverWithAgent(t, fake, service)

	reqCtx, cancelReqCtx := context.WithCancel(context.Background())
	request := httptest.NewRequest(http.MethodPost, "/api/chat/run_sse", strings.NewReader(`{"sessionId":"sess-detach-1","message":"请回答"}`))
	request = request.WithContext(reqCtx)
	setTestIdentity(request, "owner")
	recorder := httptest.NewRecorder()
	done := make(chan struct{})
	go func() {
		defer close(done)
		server.ServeHTTP(recorder, request)
	}()

	select {
	case <-started:
	case <-time.After(2 * time.Second):
		t.Fatal("run did not start")
	}
	// Simulate the app going background: the HTTP request context is cancelled
	// mid-run. The run itself must survive and finish.
	cancelReqCtx()
	close(gate)
	select {
	case <-done:
	case <-time.After(2 * time.Second):
		t.Fatal("run did not finish after client disconnect")
	}
	if recorder.Code != http.StatusOK || !strings.Contains(recorder.Body.String(), "event: done") {
		t.Fatalf("status=%d body=%s", recorder.Code, recorder.Body.String())
	}

	stored, err := service.Get(context.Background(), &session.GetRequest{
		AppName: "tuke", UserID: "owner", SessionID: "sess-detach-1",
	})
	if err != nil {
		t.Fatal(err)
	}
	finalPersisted := false
	for event := range stored.Session.Events().All() {
		if event.TurnComplete && event.Content != nil && strings.Contains(event.Content.Parts[0].Text, "最终答案") {
			finalPersisted = true
		}
	}
	if !finalPersisted {
		t.Fatalf("final event missing after client disconnect: %#v", stored.Session.Events())
	}
}

func TestRunEventsReturnsActivePartialStreamWithCursor(t *testing.T) {
	service := session.InMemoryService()
	if _, err := service.Create(context.Background(), &session.CreateRequest{
		AppName: "tuke", UserID: "owner", SessionID: "sess-events-1",
	}); err != nil {
		t.Fatal(err)
	}
	started := make(chan struct{})
	gate := make(chan struct{})
	fake := blockingAgent(t, "events_agent", started, gate, func(func(*session.Event, error) bool, agent.InvocationContext) {})
	server := serverWithAgent(t, fake, service)

	runRequest := httptest.NewRequest(http.MethodPost, "/api/chat/run_sse", strings.NewReader(`{"sessionId":"sess-events-1","message":"请回答"}`))
	setTestIdentity(runRequest, "owner")
	runRecorder := httptest.NewRecorder()
	done := make(chan struct{})
	go func() {
		defer close(done)
		server.ServeHTTP(runRecorder, runRequest)
	}()
	select {
	case <-started:
	case <-time.After(2 * time.Second):
		t.Fatal("run did not start")
	}

	type runEventsResponse struct {
		Events     []EventView `json:"events"`
		NextCursor uint64      `json:"nextCursor"`
		Running    bool        `json:"running"`
	}
	fetchRaw := func(path string) (runEventsResponse, string) {
		t.Helper()
		request := httptest.NewRequest(http.MethodGet, path, nil)
		setTestIdentity(request, "owner")
		recorder := httptest.NewRecorder()
		server.ServeHTTP(recorder, request)
		if recorder.Code != http.StatusOK {
			t.Fatalf("run events status=%d body=%s", recorder.Code, recorder.Body.String())
		}
		var response runEventsResponse
		if err := json.Unmarshal(recorder.Body.Bytes(), &response); err != nil {
			t.Fatal(err)
		}
		return response, recorder.Body.String()
	}
	fetch := func(path string) runEventsResponse {
		t.Helper()
		response, _ := fetchRaw(path)
		return response
	}

	first := fetch("/api/chat/sessions/sess-events-1/run_events")
	if !first.Running || first.NextCursor == 0 {
		t.Fatalf("active response = %#v", first)
	}
	foundPartial := false
	for _, event := range first.Events {
		if event.Partial && len(event.Parts) == 1 && event.Parts[0].Text == "流式片段" {
			foundPartial = true
		}
	}
	if !foundPartial {
		t.Fatalf("partial event missing from active stream: %#v", first.Events)
	}

	second, secondBody := fetchRaw(fmt.Sprintf("/api/chat/sessions/sess-events-1/run_events?cursor=%d", first.NextCursor))
	if !second.Running || second.NextCursor != first.NextCursor || len(second.Events) != 0 {
		t.Fatalf("cursor response = %#v", second)
	}
	if !strings.Contains(secondBody, `"events":[]`) {
		t.Fatalf("empty run_events must serialize as [] instead of null, got %s", secondBody)
	}

	close(gate)
	select {
	case <-done:
	case <-time.After(2 * time.Second):
		t.Fatal("run did not finish")
	}
	settled := fetch("/api/chat/sessions/sess-events-1/run_events")
	if settled.Running || len(settled.Events) != 0 {
		t.Fatalf("settled response = %#v", settled)
	}
}

func TestObserveExternalRunFeedsRunEvents(t *testing.T) {
	service := session.InMemoryService()
	if _, err := service.Create(context.Background(), &session.CreateRequest{
		AppName: "tuke", UserID: "owner", SessionID: "feishu-live",
	}); err != nil {
		t.Fatal(err)
	}
	server := serverWithAgent(t, blockingAgent(t, "events_agent", nil, nil, func(func(*session.Event, error) bool, agent.InvocationContext) {}), service)
	canceled := false
	appendEvent, release := server.ObserveExternalRun("owner", "feishu-live", func() { canceled = true })
	partial := session.NewEvent(context.Background(), "feishu-invocation")
	partial.Author = "events_agent"
	partial.LLMResponse = model.LLMResponse{
		Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{Text: "飞书实时进度"}}},
		Partial: true,
	}
	appendEvent(partial)
	appendEvent(nil)

	request := httptest.NewRequest(http.MethodGet, "/api/chat/sessions/feishu-live/run_events", nil)
	setTestIdentity(request, "owner")
	recorder := httptest.NewRecorder()
	server.ServeHTTP(recorder, request)
	if recorder.Code != http.StatusOK {
		t.Fatalf("run events status=%d body=%s", recorder.Code, recorder.Body.String())
	}
	var response struct {
		Events     []EventView `json:"events"`
		NextCursor uint64      `json:"nextCursor"`
		Running    bool        `json:"running"`
	}
	if err := json.Unmarshal(recorder.Body.Bytes(), &response); err != nil {
		t.Fatal(err)
	}
	if !response.Running || response.NextCursor != 1 || len(response.Events) != 1 ||
		!response.Events[0].Partial || len(response.Events[0].Parts) != 1 ||
		response.Events[0].Parts[0].Text != "飞书实时进度" {
		t.Fatalf("external run snapshot = %#v", response)
	}
	if !server.runs.cancel("owner", "feishu-live") || !canceled {
		t.Fatal("external run cancel was not installed")
	}
	release()
	settled := httptest.NewRequest(http.MethodGet, "/api/chat/sessions/feishu-live/run_events", nil)
	setTestIdentity(settled, "owner")
	settledRecorder := httptest.NewRecorder()
	server.ServeHTTP(settledRecorder, settled)
	if settledRecorder.Code != http.StatusOK {
		t.Fatalf("settled status=%d body=%s", settledRecorder.Code, settledRecorder.Body.String())
	}
	if err := json.Unmarshal(settledRecorder.Body.Bytes(), &response); err != nil {
		t.Fatal(err)
	}
	if response.Running || len(response.Events) != 0 {
		t.Fatalf("settled external run = %#v", response)
	}

	// A stale appendEvent from the released run must never leak into a new run.
	_, releaseNext := server.ObserveExternalRun("owner", "feishu-live", func() {})
	defer releaseNext()
	appendEvent(partial)
	nextReq := httptest.NewRequest(http.MethodGet, "/api/chat/sessions/feishu-live/run_events", nil)
	setTestIdentity(nextReq, "owner")
	nextRecorder := httptest.NewRecorder()
	server.ServeHTTP(nextRecorder, nextReq)
	if nextRecorder.Code != http.StatusOK {
		t.Fatalf("next run status=%d body=%s", nextRecorder.Code, nextRecorder.Body.String())
	}
	if err := json.Unmarshal(nextRecorder.Body.Bytes(), &response); err != nil {
		t.Fatal(err)
	}
	if !response.Running || len(response.Events) != 0 {
		t.Fatalf("stale append leaked into next run = %#v", response)
	}
}

func TestRunRegistryKeepsPartialAndNonPartialEvents(t *testing.T) {
	var registry runRegistry
	unregister := registry.register("owner", "session", func() {})
	registry.appendEvent("owner", "session", EventView{ID: "partial", Partial: true})
	registry.appendEvent("owner", "session", EventView{ID: "final", Partial: false})

	events, cursor, running := registry.eventsAfter("owner", "session", 0)
	if !running || cursor != 2 || len(events) != 2 || !events[0].Partial || events[1].Partial {
		t.Fatalf("snapshot events=%#v cursor=%d running=%v", events, cursor, running)
	}
	events, cursor, running = registry.eventsAfter("owner", "session", 1)
	if !running || cursor != 2 || len(events) != 1 || events[0].ID != "final" {
		t.Fatalf("cursor snapshot events=%#v cursor=%d running=%v", events, cursor, running)
	}
	events, cursor, running = registry.eventsAfter("owner", "session", 2)
	if !running || cursor != 2 || events == nil || len(events) != 0 {
		t.Fatalf("empty cursor snapshot should be non-nil empty slice: events=%#v cursor=%d running=%v", events, cursor, running)
	}
	unregister()
	if _, _, running := registry.eventsAfter("owner", "session", 0); running {
		t.Fatal("unregistered run still reported as running")
	}
}

func TestCancelRunStopsActiveRun(t *testing.T) {
	service := session.InMemoryService()
	if _, err := service.Create(context.Background(), &session.CreateRequest{
		AppName: "tuke", UserID: "owner", SessionID: "sess-cancel-1",
	}); err != nil {
		t.Fatal(err)
	}
	started := make(chan struct{})
	gate := make(chan struct{}) // never closed; only the cancel endpoint can stop the run
	fake := blockingAgent(t, "cancellable_agent", started, gate, func(yield func(*session.Event, error) bool, ctx agent.InvocationContext) {
		yield(nil, ctx.Err())
	})
	server := serverWithAgent(t, fake, service)

	request := httptest.NewRequest(http.MethodPost, "/api/chat/run_sse", strings.NewReader(`{"sessionId":"sess-cancel-1","message":"请回答"}`))
	setTestIdentity(request, "owner")
	recorder := httptest.NewRecorder()
	done := make(chan struct{})
	go func() {
		defer close(done)
		server.ServeHTTP(recorder, request)
	}()
	select {
	case <-started:
	case <-time.After(2 * time.Second):
		t.Fatal("run did not start")
	}

	cancelRequest := httptest.NewRequest(http.MethodPost, "/api/chat/sessions/sess-cancel-1/cancel", nil)
	setTestIdentity(cancelRequest, "owner")
	cancelRecorder := httptest.NewRecorder()
	server.ServeHTTP(cancelRecorder, cancelRequest)
	if cancelRecorder.Code != http.StatusNoContent {
		t.Fatalf("cancel status=%d body=%s", cancelRecorder.Code, cancelRecorder.Body.String())
	}

	select {
	case <-done:
	case <-time.After(2 * time.Second):
		t.Fatal("run did not stop after cancel")
	}
	if !strings.Contains(recorder.Body.String(), `"cancelled"`) {
		t.Fatalf("run body missing cancelled error frame: %s", recorder.Body.String())
	}

	stored, err := service.Get(context.Background(), &session.GetRequest{
		AppName: "tuke", UserID: "owner", SessionID: "sess-cancel-1",
	})
	if err != nil {
		t.Fatal(err)
	}
	for event := range stored.Session.Events().All() {
		if event.TurnComplete {
			t.Fatalf("cancelled run persisted a final event: %#v", event)
		}
	}

	// The turn lock must be released once the cancelled run unwinds.
	release, acquired := server.turns.tryAcquire("owner", "sess-cancel-1")
	if !acquired {
		t.Fatal("turn lock still held after cancelled run finished")
	}
	release()
}

func TestCancelWithoutActiveRunReturns204(t *testing.T) {
	server, _ := testServer(t)
	request := httptest.NewRequest(http.MethodPost, "/api/chat/sessions/idle-session/cancel", nil)
	setTestIdentity(request, "owner")
	recorder := httptest.NewRecorder()
	server.ServeHTTP(recorder, request)
	if recorder.Code != http.StatusNoContent {
		t.Fatalf("cancel status=%d body=%s", recorder.Code, recorder.Body.String())
	}

	invalid := httptest.NewRequest(http.MethodPost, "/api/chat/sessions/bad%20id/cancel", nil)
	setTestIdentity(invalid, "owner")
	invalidRecorder := httptest.NewRecorder()
	server.ServeHTTP(invalidRecorder, invalid)
	if invalidRecorder.Code != http.StatusNotFound {
		t.Fatalf("invalid id status=%d body=%s", invalidRecorder.Code, invalidRecorder.Body.String())
	}
}

func TestSharedChannelRunStatusAndCancellation(t *testing.T) {
	services, err := runtime.NewPersistentServices(context.Background(), filepath.Join(t.TempDir(), "sessions.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer services.Close()
	server, _ := testServer(t)
	server.cfg.Sessions = services.Sessions
	_, err = services.Sessions.Create(context.Background(), &session.CreateRequest{
		AppName: "tuke", UserID: "owner", SessionID: "shared-session",
	})
	if err != nil {
		t.Fatal(err)
	}
	guard := services.Sessions.(interface {
		AcquireRun(string, string, string, context.CancelFunc) (func(), bool)
	})
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	release, ok := guard.AcquireRun("tuke", "owner", "shared-session", cancel)
	if !ok {
		t.Fatal("could not acquire channel run")
	}
	for _, path := range []string{"/api/chat/sessions/shared-session", "/api/chat/sessions/shared-session/run_events"} {
		req := httptest.NewRequest(http.MethodGet, path, nil)
		setTestIdentity(req, "owner")
		rec := httptest.NewRecorder()
		server.ServeHTTP(rec, req)
		if rec.Code != http.StatusOK || !strings.Contains(rec.Body.String(), `"running":true`) {
			t.Fatalf("active %s: %d %s", path, rec.Code, rec.Body.String())
		}
	}
	req := httptest.NewRequest(http.MethodPost, "/api/chat/run_sse", strings.NewReader(`{"sessionId":"shared-session","message":"overlapping message"}`))
	setTestIdentity(req, "owner")
	rec := httptest.NewRecorder()
	server.ServeHTTP(rec, req)
	if rec.Code != http.StatusConflict {
		t.Fatalf("overlap: %d %s", rec.Code, rec.Body.String())
	}
	for _, user := range []string{"other", "owner"} {
		req = httptest.NewRequest(http.MethodPost, "/api/chat/sessions/shared-session/cancel", nil)
		setTestIdentity(req, user)
		rec = httptest.NewRecorder()
		server.ServeHTTP(rec, req)
		if rec.Code != http.StatusNoContent {
			t.Fatalf("cancel: %d", rec.Code)
		}
		if (ctx.Err() != nil) != (user == "owner") {
			t.Fatalf("cancellation identity: %s", user)
		}
	}
	if !server.sessionRunning("owner", "shared-session") {
		t.Fatal("cancel released reservation before cleanup")
	}
	release()
	if server.sessionRunning("owner", "shared-session") {
		t.Fatal("run still active after cleanup")
	}
}

func TestRunSSEEmitsKeepalivePingDuringSlowStep(t *testing.T) {
	service := session.InMemoryService()
	slowAgent, err := agent.New(agent.Config{
		Name: "slow_agent",
		Run: func(ctx agent.InvocationContext) iter.Seq2[*session.Event, error] {
			return func(yield func(*session.Event, error) bool) {
				time.Sleep(80 * time.Millisecond)
				final := session.NewEvent(ctx, ctx.InvocationID())
				final.Author = "slow_agent"
				final.LLMResponse = model.LLMResponse{
					Content:      &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{Text: "done after wait"}}},
					TurnComplete: true,
				}
				yield(final, nil)
			}
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	run, err := runner.New(runner.Config{
		AppName: "tuke", Agent: slowAgent, SessionService: service, AutoCreateSession: true,
	})
	if err != nil {
		t.Fatal(err)
	}
	server, err := NewServer(Config{
		AppName:              "tuke",
		Runner:               run,
		Sessions:             service,
		InternalAPIKey:       testInternalAPIKey,
		SSEKeepaliveInterval: 15 * time.Millisecond,
	})
	if err != nil {
		t.Fatal(err)
	}
	req := httptest.NewRequest(http.MethodPost, "/api/chat/run_sse", strings.NewReader(`{"message":"slow tool"}`))
	setTestIdentity(req, "alice")
	rec := httptest.NewRecorder()
	server.ServeHTTP(rec, req)
	if rec.Code != http.StatusOK {
		t.Fatalf("status=%d body=%s", rec.Code, rec.Body.String())
	}
	body := rec.Body.String()
	if !strings.Contains(body, ": ping\n\n") {
		t.Fatalf("expected SSE keepalive ping in body:\n%s", body)
	}
	if !strings.Contains(body, "done after wait") || !strings.Contains(body, "event: done\n") {
		t.Fatalf("expected final event and done frame in body:\n%s", body)
	}
}

func TestSteerEndpointValidationAndFollowUpContinuation(t *testing.T) {
	service := session.InMemoryService()
	steerBroker := hitl.NewSteerBroker()
	hub := NewEventHub()
	subID, sub := hub.subscribe()
	defer hub.unsubscribe(subID)

	turnStarted := make(chan struct{}, 1)
	releaseTurn := make(chan struct{})
	var seenInputs []string

	steerableAgent, err := agent.New(agent.Config{
		Name: "steerable_agent",
		Run: func(ctx agent.InvocationContext) iter.Seq2[*session.Event, error] {
			return func(yield func(*session.Event, error) bool) {
				inputText := ""
				if uc := ctx.UserContent(); uc != nil {
					for _, p := range uc.Parts {
						if p != nil {
							inputText += p.Text
						}
					}
				}
				seenInputs = append(seenInputs, inputText)
				if len(seenInputs) == 1 {
					select {
					case turnStarted <- struct{}{}:
					default:
					}
					<-releaseTurn
				}
				final := session.NewEvent(ctx, ctx.InvocationID())
				final.Author = "steerable_agent"
				final.LLMResponse = model.LLMResponse{
					Content:      genai.NewContentFromText("reply:"+inputText, genai.RoleModel),
					TurnComplete: true,
				}
				yield(final, nil)
			}
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	run, err := runner.New(runner.Config{
		AppName: "tuke", Agent: steerableAgent, SessionService: service, AutoCreateSession: true,
	})
	if err != nil {
		t.Fatal(err)
	}
	server, err := NewServer(Config{
		AppName:        "tuke",
		Runner:         run,
		Sessions:       service,
		InternalAPIKey: testInternalAPIKey,
		Steer:          steerBroker,
		Events:         hub,
	})
	if err != nil {
		t.Fatal(err)
	}
	if _, err := service.Create(context.Background(), &session.CreateRequest{
		AppName: "tuke", UserID: "alice", SessionID: "sess-steer-1",
	}); err != nil {
		t.Fatal(err)
	}

	// Steering an idle session returns 409 not_running so the client can fall back.
	idleReq := httptest.NewRequest(http.MethodPost, "/api/chat/sessions/sess-steer-1/steer", strings.NewReader(`{"message":"hello"}`))
	setTestIdentity(idleReq, "alice")
	idleRec := httptest.NewRecorder()
	server.ServeHTTP(idleRec, idleReq)
	if idleRec.Code != http.StatusConflict || !strings.Contains(idleRec.Body.String(), `"not_running"`) {
		t.Fatalf("idle steer: status=%d body=%s", idleRec.Code, idleRec.Body.String())
	}

	runRec := httptest.NewRecorder()
	runDone := make(chan struct{})
	go func() {
		defer close(runDone)
		req := httptest.NewRequest(http.MethodPost, "/api/chat/run_sse", strings.NewReader(`{"sessionId":"sess-steer-1","message":"first task"}`))
		setTestIdentity(req, "alice")
		server.ServeHTTP(runRec, req)
	}()

	select {
	case <-turnStarted:
	case <-time.After(2 * time.Second):
		t.Fatal("timed out waiting for turn to start")
	}

	steerReq := httptest.NewRequest(http.MethodPost, "/api/chat/sessions/sess-steer-1/steer", strings.NewReader(`{"message":"change direction"}`))
	setTestIdentity(steerReq, "alice")
	steerRec := httptest.NewRecorder()
	server.ServeHTTP(steerRec, steerReq)
	if steerRec.Code != http.StatusAccepted {
		t.Fatalf("active steer: status=%d body=%s", steerRec.Code, steerRec.Body.String())
	}

	close(releaseTurn)
	select {
	case <-runDone:
	case <-time.After(2 * time.Second):
		t.Fatal("timed out waiting for steered run to complete")
	}

	if len(seenInputs) != 2 || seenInputs[0] != "first task" || seenInputs[1] != "change direction" {
		t.Fatalf("unexpected seen inputs: %#v", seenInputs)
	}
	body := runRec.Body.String()
	if !strings.Contains(body, "reply:first task") || !strings.Contains(body, "reply:change direction") || !strings.Contains(body, "event: done\n") {
		t.Fatalf("expected both turns in SSE body:\n%s", body)
	}

	var eventTypes []string
	for {
		select {
		case evt := <-sub:
			eventTypes = append(eventTypes, evt.Type)
		default:
			goto doneDrain
		}
	}
doneDrain:
	if !strings.Contains(strings.Join(eventTypes, ","), "run_started") || !strings.Contains(strings.Join(eventTypes, ","), "run_finished") {
		t.Fatalf("expected run_started and run_finished hub events, got %v", eventTypes)
	}
}

func TestDeleteSessionPublishesDeletedEvent(t *testing.T) {
	hub := NewEventHub()
	subID, sub := hub.subscribe()
	defer hub.unsubscribe(subID)

	server, sessions := testServer(t, func(cfg *Config) {
		cfg.Events = hub
	})
	if _, err := sessions.Create(context.Background(), &session.CreateRequest{
		AppName: "tuke", UserID: "alice", SessionID: "sess-del-1",
	}); err != nil {
		t.Fatal(err)
	}

	req := httptest.NewRequest(http.MethodDelete, "/api/chat/sessions/sess-del-1", nil)
	setTestIdentity(req, "alice")
	rec := httptest.NewRecorder()
	server.ServeHTTP(rec, req)
	if rec.Code != http.StatusNoContent {
		t.Fatalf("delete status = %d, want 204, body = %s", rec.Code, rec.Body.String())
	}

	select {
	case evt := <-sub:
		if evt.Type != "session_deleted" {
			t.Fatalf("event type = %q, want session_deleted", evt.Type)
		}
		if evt.Payload["sessionId"] != "sess-del-1" {
			t.Fatalf("event payload = %#v, want sessionId=sess-del-1", evt.Payload)
		}
	case <-time.After(time.Second):
		t.Fatal("expected session_deleted event on hub")
	}

	secondReq := httptest.NewRequest(http.MethodDelete, "/api/chat/sessions/sess-del-1", nil)
	setTestIdentity(secondReq, "alice")
	secondRec := httptest.NewRecorder()
	server.ServeHTTP(secondRec, secondReq)
	if secondRec.Code != http.StatusNotFound {
		t.Fatalf("second delete status = %d, want 404, body = %s", secondRec.Code, secondRec.Body.String())
	}
}

type steerToolInterruptModel struct {
	calls int
}

func (m *steerToolInterruptModel) Name() string { return "steer-tool-interrupt-model" }

func (m *steerToolInterruptModel) GenerateContent(ctx context.Context, req *model.LLMRequest, _ bool) iter.Seq2[*model.LLMResponse, error] {
	return func(yield func(*model.LLMResponse, error) bool) {
		if err := ctx.Err(); err != nil {
			yield(nil, contracts.ContextError("model request", err))
			return
		}
		m.calls++
		if m.calls == 1 {
			yield(&model.LLMResponse{
				Content: &genai.Content{
					Role: genai.RoleModel,
					Parts: []*genai.Part{{
						FunctionCall: &genai.FunctionCall{
							ID:   "call-slow-1",
							Name: "slow_tool",
							Args: map[string]any{"label": "long-job"},
						},
					}},
				},
				TurnComplete: true,
			}, nil)
			return
		}
		var sawSteer bool
		var sawInterruptedTool bool
		for _, c := range req.Contents {
			if c == nil {
				continue
			}
			for _, p := range c.Parts {
				if p == nil {
					continue
				}
				if strings.Contains(p.Text, "别等了，直接改用新方案") {
					sawSteer = true
				}
				if p.FunctionResponse != nil && p.FunctionResponse.ID == "call-slow-1" {
					if errStr, _ := p.FunctionResponse.Response["error"].(string); strings.Contains(errStr, "interrupted:") {
						sawInterruptedTool = true
					}
				}
			}
		}
		reply := fmt.Sprintf("steered-reply sawSteer=%v sawInterruptedTool=%v", sawSteer, sawInterruptedTool)
		yield(&model.LLMResponse{
			Content:      genai.NewContentFromText(reply, genai.RoleModel),
			TurnComplete: true,
		}, nil)
	}
}

func TestSteerImmediatelyInterruptsRunningToolAndPersistsVisibleUserMessage(t *testing.T) {
	persistent, err := runtime.NewPersistentServices(context.Background(), filepath.Join(t.TempDir(), "sessions.db"))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = persistent.Close() })

	toolStarted := make(chan struct{}, 1)
	toolCancelled := make(chan struct{}, 1)
	type slowInput struct {
		Label string `json:"label"`
	}
	type slowOutput struct {
		Status string `json:"status"`
	}
	slowTool, err := functiontool.New(functiontool.Config{
		Name:        "slow_tool",
		Description: "Blocks until cancelled.",
	}, func(ctx agent.Context, _ slowInput) (slowOutput, error) {
		select {
		case toolStarted <- struct{}{}:
		default:
		}
		select {
		case <-ctx.Done():
			select {
			case toolCancelled <- struct{}{}:
			default:
			}
			return slowOutput{}, ctx.Err()
		case <-time.After(15 * time.Second):
			return slowOutput{Status: "completed-without-interrupt"}, nil
		}
	})
	if err != nil {
		t.Fatal(err)
	}

	rootAgent, err := llmagent.New(llmagent.Config{
		Name:                 "tuke_agent",
		Model:                &steerToolInterruptModel{},
		Tools:                []adktool.Tool{slowTool},
		OnToolErrorCallbacks: []llmagent.OnToolErrorCallback{tools.RecoverToolError},
	})
	if err != nil {
		t.Fatal(err)
	}
	adkRunner, err := runner.New(runner.Config{
		AppName:           "tuke",
		Agent:             rootAgent,
		SessionService:    persistent.Sessions,
		AutoCreateSession: true,
	})
	if err != nil {
		t.Fatal(err)
	}
	steerBroker := hitl.NewSteerBroker()
	server, err := NewServer(Config{
		AppName:        "tuke",
		Runner:         adkRunner,
		Sessions:       persistent.Sessions,
		InternalAPIKey: testInternalAPIKey,
		Steer:          steerBroker,
	})
	if err != nil {
		t.Fatal(err)
	}
	if _, err := persistent.Sessions.Create(context.Background(), &session.CreateRequest{
		AppName: "tuke", UserID: "alice", SessionID: "sess-steer-tool",
	}); err != nil {
		t.Fatal(err)
	}

	runRec := httptest.NewRecorder()
	runDone := make(chan struct{})
	go func() {
		defer close(runDone)
		req := httptest.NewRequest(http.MethodPost, "/api/chat/run_sse", strings.NewReader(`{"sessionId":"sess-steer-tool","message":"run slow tool"}`))
		setTestIdentity(req, "alice")
		server.ServeHTTP(runRec, req)
	}()

	select {
	case <-toolStarted:
	case <-time.After(3 * time.Second):
		t.Fatal("timed out waiting for slow_tool to start")
	}

	const steerText = "别等了，直接改用新方案"
	steerReq := httptest.NewRequest(http.MethodPost, "/api/chat/sessions/sess-steer-tool/steer", strings.NewReader(`{"message":"`+steerText+`"}`))
	setTestIdentity(steerReq, "alice")
	steerRec := httptest.NewRecorder()
	server.ServeHTTP(steerRec, steerReq)
	if steerRec.Code != http.StatusAccepted {
		t.Fatalf("steer status=%d body=%s", steerRec.Code, steerRec.Body.String())
	}

	select {
	case <-toolCancelled:
	case <-time.After(2 * time.Second):
		t.Fatal("steer did not immediately interrupt the running slow_tool")
	}

	select {
	case <-runDone:
	case <-time.After(3 * time.Second):
		t.Fatal("timed out waiting for steered run to finish")
	}

	sseBody := runRec.Body.String()
	if strings.Contains(sseBody, "event: error\n") {
		t.Fatalf("unexpected error event in SSE body:\n%s", sseBody)
	}
	if !strings.Contains(sseBody, `"interrupted_by":"steer"`) {
		t.Fatalf("expected interrupted tool_result in SSE body:\n%s", sseBody)
	}
	if !strings.Contains(sseBody, steerText) {
		t.Fatalf("expected steer user message to be emitted on SSE stream:\n%s", sseBody)
	}
	if !strings.Contains(sseBody, "steered-reply sawSteer=true sawInterruptedTool=true") {
		t.Fatalf("expected follow-up model reply with steer and interrupted tool result:\n%s", sseBody)
	}
	if !strings.Contains(sseBody, "event: done\n") {
		t.Fatalf("expected done event in SSE body:\n%s", sseBody)
	}

	// Reload persisted session history via GET /api/chat/sessions/{id} and verify
	// both the interrupted tool result and the visible user steer message survived.
	getReq := httptest.NewRequest(http.MethodGet, "/api/chat/sessions/sess-steer-tool", nil)
	setTestIdentity(getReq, "alice")
	getRec := httptest.NewRecorder()
	server.ServeHTTP(getRec, getReq)
	if getRec.Code != http.StatusOK {
		t.Fatalf("get session status=%d body=%s", getRec.Code, getRec.Body.String())
	}
	var detail struct {
		Events []EventView `json:"events"`
	}
	if err := json.Unmarshal(getRec.Body.Bytes(), &detail); err != nil {
		t.Fatalf("decode session detail: %v", err)
	}
	var sawPersistedSteerUser bool
	var sawPersistedInterruptedTool bool
	for _, ev := range detail.Events {
		if ev.Author == "user" {
			for _, p := range ev.Parts {
				if p.Type == "text" && p.Text == steerText {
					sawPersistedSteerUser = true
				}
			}
		}
		for _, p := range ev.Parts {
			if p.Type == "tool_result" && p.CallID == "call-slow-1" {
				if m, ok := p.Result.(map[string]any); ok {
					if m["error_code"] == "cancelled" && m["interrupted_by"] == "steer" {
						sawPersistedInterruptedTool = true
					}
				}
			}
		}
	}
	if !sawPersistedSteerUser {
		t.Fatalf("persisted session events missing visible user steer message: %+v", detail.Events)
	}
	if !sawPersistedInterruptedTool {
		t.Fatalf("persisted session events missing interrupted tool result: %+v", detail.Events)
	}
}

type steerStreamingModel struct {
	calls       int
	partialSent chan struct{}
	interrupted chan struct{}
	finalPrompt []*genai.Content
}

func (m *steerStreamingModel) Name() string { return "steer-streaming-model" }

func (m *steerStreamingModel) GenerateContent(ctx context.Context, req *model.LLMRequest, _ bool) iter.Seq2[*model.LLMResponse, error] {
	return func(yield func(*model.LLMResponse, error) bool) {
		m.calls++
		if m.calls == 1 {
			if !yield(&model.LLMResponse{
				Content: genai.NewContentFromText("partial wrong draft...", genai.RoleModel),
				Partial: true,
			}, nil) {
				return
			}
			select {
			case m.partialSent <- struct{}{}:
			default:
			}
			select {
			case <-ctx.Done():
				select {
				case m.interrupted <- struct{}{}:
				default:
				}
				yield(nil, contracts.ContextError("model request", ctx.Err()))
				return
			case <-time.After(15 * time.Second):
				yield(&model.LLMResponse{
					Content:      genai.NewContentFromText("partial wrong draft... finished", genai.RoleModel),
					TurnComplete: true,
				}, nil)
				return
			}
		}
		m.finalPrompt = req.Contents
		yield(&model.LLMResponse{
			Content:      genai.NewContentFromText("clean steered answer", genai.RoleModel),
			TurnComplete: true,
		}, nil)
	}
}

func TestSteerInterruptsStreamingModelAndResetsUnfinalizedPartial(t *testing.T) {
	persistent, err := runtime.NewPersistentServices(context.Background(), filepath.Join(t.TempDir(), "sessions.db"))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = persistent.Close() })

	streamModel := &steerStreamingModel{
		partialSent: make(chan struct{}, 1),
		interrupted: make(chan struct{}, 1),
	}
	rootAgent, err := llmagent.New(llmagent.Config{
		Name:  "tuke_agent",
		Model: streamModel,
	})
	if err != nil {
		t.Fatal(err)
	}
	adkRunner, err := runner.New(runner.Config{
		AppName:           "tuke",
		Agent:             rootAgent,
		SessionService:    persistent.Sessions,
		AutoCreateSession: true,
	})
	if err != nil {
		t.Fatal(err)
	}
	server, err := NewServer(Config{
		AppName:        "tuke",
		Runner:         adkRunner,
		Sessions:       persistent.Sessions,
		InternalAPIKey: testInternalAPIKey,
		Steer:          hitl.NewSteerBroker(),
	})
	if err != nil {
		t.Fatal(err)
	}
	if _, err := persistent.Sessions.Create(context.Background(), &session.CreateRequest{
		AppName: "tuke", UserID: "alice", SessionID: "sess-steer-stream",
	}); err != nil {
		t.Fatal(err)
	}

	runRec := httptest.NewRecorder()
	runDone := make(chan struct{})
	go func() {
		defer close(runDone)
		req := httptest.NewRequest(http.MethodPost, "/api/chat/run_sse", strings.NewReader(`{"sessionId":"sess-steer-stream","message":"initial prompt"}`))
		setTestIdentity(req, "alice")
		server.ServeHTTP(runRec, req)
	}()

	select {
	case <-streamModel.partialSent:
	case <-time.After(3 * time.Second):
		t.Fatal("timed out waiting for streaming partial")
	}

	// ADK can buffer a yielded response. Interrupt only after the SSE loop
	// has actually observed a partial; otherwise there is no draft to reset.
	deadline := time.Now().Add(3 * time.Second)
	for {
		events, _, running := server.runs.eventsAfter("alice", "sess-steer-stream", 0)
		if len(events) > 0 && events[len(events)-1].Partial {
			break
		}
		if !running || time.Now().After(deadline) {
			t.Fatal("streaming partial not published before steering")
		}
		time.Sleep(time.Millisecond)
	}
	const steerText = "改一下方向"
	steerReq := httptest.NewRequest(http.MethodPost, "/api/chat/sessions/sess-steer-stream/steer", strings.NewReader(`{"message":"`+steerText+`"}`))
	setTestIdentity(steerReq, "alice")
	steerRec := httptest.NewRecorder()
	server.ServeHTTP(steerRec, steerReq)
	if steerRec.Code != http.StatusAccepted {
		t.Fatalf("steer status=%d body=%s", steerRec.Code, steerRec.Body.String())
	}

	select {
	case <-streamModel.interrupted:
	case <-time.After(2 * time.Second):
		t.Fatal("steer did not immediately interrupt the streaming model call")
	}
	select {
	case <-runDone:
	case <-time.After(3 * time.Second):
		t.Fatal("timed out waiting for steered stream run to finish")
	}

	body := runRec.Body.String()
	if !strings.Contains(body, `"partial":true,"reset":true`) {
		t.Fatalf("expected partial reset event to drop aborted draft:\n%s", body)
	}
	if !strings.Contains(body, steerText) || !strings.Contains(body, "clean steered answer") {
		t.Fatalf("expected steer user message and new answer in SSE:\n%s", body)
	}
	if strings.Contains(body, "event: error\n") {
		t.Fatalf("unexpected error event in SSE:\n%s", body)
	}

	getReq := httptest.NewRequest(http.MethodGet, "/api/chat/sessions/sess-steer-stream", nil)
	setTestIdentity(getReq, "alice")
	getRec := httptest.NewRecorder()
	server.ServeHTTP(getRec, getReq)
	if getRec.Code != http.StatusOK {
		t.Fatalf("get session status=%d body=%s", getRec.Code, getRec.Body.String())
	}
	if strings.Contains(getRec.Body.String(), "partial wrong draft") {
		t.Fatalf("aborted partial draft should not be persisted: %s", getRec.Body.String())
	}
	if !strings.Contains(getRec.Body.String(), steerText) {
		t.Fatalf("expected persisted steer message in session detail: %s", getRec.Body.String())
	}
}

type steerBeforeUserAppendService struct {
	session.Service
	blockedText   string
	appendStarted chan struct{}
}

func (s *steerBeforeUserAppendService) AppendEvent(ctx context.Context, sess session.Session, event *session.Event) error {
	if event.Author == "user" && event.Content != nil && len(event.Content.Parts) == 1 &&
		event.Content.Parts[0].Text == s.blockedText {
		close(s.appendStarted)
		select {
		case <-ctx.Done():
			return ctx.Err()
		case <-time.After(5 * time.Second):
			return errors.New("timed out waiting for second steer before user append")
		}
	}
	return s.Service.AppendEvent(ctx, sess, event)
}

func TestConsecutiveSteersPreserveUnpersistedFollowup(t *testing.T) {
	const (
		sessionID   = "sess-consecutive-steer"
		firstSteer  = "first steering message"
		secondSteer = "second steering message"
	)
	service := &steerBeforeUserAppendService{
		Service:       session.InMemoryService(),
		blockedText:   firstSteer,
		appendStarted: make(chan struct{}),
	}
	if _, err := service.Create(context.Background(), &session.CreateRequest{
		AppName: "tuke", UserID: "alice", SessionID: sessionID,
	}); err != nil {
		t.Fatal(err)
	}
	streamModel := &steerStreamingModel{
		partialSent: make(chan struct{}, 1),
		interrupted: make(chan struct{}, 1),
	}
	rootAgent, err := llmagent.New(llmagent.Config{Name: "tuke_agent", Model: streamModel})
	if err != nil {
		t.Fatal(err)
	}
	server := serverWithAgent(t, rootAgent, service, func(cfg *Config) {
		cfg.Steer = hitl.NewSteerBroker()
	})

	runRec := httptest.NewRecorder()
	runDone := make(chan struct{})
	go func() {
		defer close(runDone)
		req := httptest.NewRequest(http.MethodPost, "/api/chat/run_sse", strings.NewReader(`{"sessionId":"`+sessionID+`","message":"initial prompt"}`))
		setTestIdentity(req, "alice")
		server.ServeHTTP(runRec, req)
	}()
	for _, step := range []struct {
		ready   <-chan struct{}
		message string
	}{
		{streamModel.partialSent, firstSteer},
		{service.appendStarted, secondSteer},
	} {
		select {
		case <-step.ready:
		case <-time.After(3 * time.Second):
			t.Fatalf("timed out waiting to send %q", step.message)
		}
		req := httptest.NewRequest(http.MethodPost, "/api/chat/sessions/"+sessionID+"/steer", strings.NewReader(`{"message":"`+step.message+`"}`))
		setTestIdentity(req, "alice")
		rec := httptest.NewRecorder()
		server.ServeHTTP(rec, req)
		if rec.Code != http.StatusAccepted {
			t.Fatalf("steer status=%d body=%s", rec.Code, rec.Body.String())
		}
	}
	select {
	case <-runDone:
	case <-time.After(3 * time.Second):
		t.Fatal("timed out waiting for consecutive steers to finish")
	}
	if streamModel.calls != 2 || len(streamModel.finalPrompt) == 0 {
		t.Fatalf("expected initial and final model calls, got %d:\n%s", streamModel.calls, runRec.Body.String())
	}
	last := streamModel.finalPrompt[len(streamModel.finalPrompt)-1]
	if last.Role != genai.RoleUser || len(last.Parts) != 2 ||
		last.Parts[0].Text != firstSteer || last.Parts[1].Text != secondSteer {
		t.Fatalf("expected both steers in order in the final model request, got %+v:\n%s", last, runRec.Body.String())
	}
}

type steerShellInterruptModel struct {
	calls int
}

func (m *steerShellInterruptModel) Name() string { return "steer-shell-interrupt-model" }

func (m *steerShellInterruptModel) GenerateContent(ctx context.Context, req *model.LLMRequest, _ bool) iter.Seq2[*model.LLMResponse, error] {
	return func(yield func(*model.LLMResponse, error) bool) {
		if err := ctx.Err(); err != nil {
			yield(nil, contracts.ContextError("model request", err))
			return
		}
		m.calls++
		if m.calls == 1 {
			yield(&model.LLMResponse{
				Content: &genai.Content{
					Role: genai.RoleModel,
					Parts: []*genai.Part{{
						FunctionCall: &genai.FunctionCall{
							ID:   "call-shell-1",
							Name: "shell",
							Args: map[string]any{"command": "echo partial-before-steer; echo stderr-before-steer >&2; sleep 30"},
						},
					}},
				},
				TurnComplete: true,
			}, nil)
			return
		}
		var sawPartialStdout bool
		var sawPartialStderr bool
		var sawSteer bool
		for _, c := range req.Contents {
			if c == nil {
				continue
			}
			for _, p := range c.Parts {
				if p == nil {
					continue
				}
				if strings.Contains(p.Text, "停掉命令，直接总结") {
					sawSteer = true
				}
				if p.FunctionResponse != nil && p.FunctionResponse.ID == "call-shell-1" {
					if out, _ := p.FunctionResponse.Response["stdout"].(string); strings.Contains(out, "partial-before-steer") {
						sawPartialStdout = true
					}
					if out, _ := p.FunctionResponse.Response["stderr"].(string); strings.Contains(out, "stderr-before-steer") {
						sawPartialStderr = true
					}
				}
			}
		}
		yield(&model.LLMResponse{
			Content:      genai.NewContentFromText(fmt.Sprintf("shell-steered sawSteer=%v sawPartialStdout=%v sawPartialStderr=%v", sawSteer, sawPartialStdout, sawPartialStderr), genai.RoleModel),
			TurnComplete: true,
		}, nil)
	}
}

func TestSteerImmediatelyKillsRealShellProcessAndPreservesPartialOutput(t *testing.T) {
	persistent, err := runtime.NewPersistentServices(context.Background(), filepath.Join(t.TempDir(), "sessions.db"))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = persistent.Close() })

	shellTool, err := tools.NewShellTool(tools.ShellServiceConfig{
		WorkingDirectory: t.TempDir(),
		LocalEnvironment: true,
	})
	if err != nil {
		t.Fatal(err)
	}
	shellStarted := make(chan struct{}, 1)
	rootAgent, err := llmagent.New(llmagent.Config{
		Name:  "tuke_agent",
		Model: &steerShellInterruptModel{},
		Tools: []adktool.Tool{shellTool},
		BeforeToolCallbacks: []llmagent.BeforeToolCallback{
			func(_ agent.Context, _ adktool.Tool, _ map[string]any) (map[string]any, error) {
				select {
				case shellStarted <- struct{}{}:
				default:
				}
				return nil, nil
			},
		},
		OnToolErrorCallbacks: []llmagent.OnToolErrorCallback{tools.RecoverToolError},
		AfterToolCallbacks: []llmagent.AfterToolCallback{
			func(ctx agent.Context, _ adktool.Tool, _ map[string]any, result map[string]any, toolErr error) (map[string]any, error) {
				if callID := ctx.FunctionCallID(); callID != "" && toolErr == nil && len(result) > 0 {
					hitl.RecordTurnToolResult(ctx, callID, result)
				}
				return nil, nil
			},
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	adkRunner, err := runner.New(runner.Config{
		AppName:           "tuke",
		Agent:             rootAgent,
		SessionService:    persistent.Sessions,
		AutoCreateSession: true,
	})
	if err != nil {
		t.Fatal(err)
	}
	server, err := NewServer(Config{
		AppName:        "tuke",
		Runner:         adkRunner,
		Sessions:       persistent.Sessions,
		InternalAPIKey: testInternalAPIKey,
		Steer:          hitl.NewSteerBroker(),
	})
	if err != nil {
		t.Fatal(err)
	}
	if _, err := persistent.Sessions.Create(context.Background(), &session.CreateRequest{
		AppName: "tuke", UserID: "alice", SessionID: "sess-steer-shell",
	}); err != nil {
		t.Fatal(err)
	}

	startedAt := time.Now()
	runRec := httptest.NewRecorder()
	runDone := make(chan struct{})
	go func() {
		defer close(runDone)
		req := httptest.NewRequest(http.MethodPost, "/api/chat/run_sse", strings.NewReader(`{"sessionId":"sess-steer-shell","message":"run shell"}`))
		setTestIdentity(req, "alice")
		server.ServeHTTP(runRec, req)
	}()

	select {
	case <-shellStarted:
	case <-time.After(3 * time.Second):
		t.Fatal("timed out waiting for shell tool to start")
	}
	// Give the shell child process a brief moment to emit stdout before entering sleep 30.
	time.Sleep(150 * time.Millisecond)

	steerReq := httptest.NewRequest(http.MethodPost, "/api/chat/sessions/sess-steer-shell/steer", strings.NewReader(`{"message":"停掉命令，直接总结"}`))
	setTestIdentity(steerReq, "alice")
	steerRec := httptest.NewRecorder()
	server.ServeHTTP(steerRec, steerReq)
	if steerRec.Code != http.StatusAccepted {
		t.Fatalf("steer status=%d body=%s", steerRec.Code, steerRec.Body.String())
	}

	select {
	case <-runDone:
	case <-time.After(4 * time.Second):
		t.Fatal("steer failed to interrupt running shell process promptly")
	}
	if elapsed := time.Since(startedAt); elapsed > 4*time.Second {
		t.Fatalf("expected steer to kill 30s shell promptly, took %v", elapsed)
	}

	body := runRec.Body.String()
	if !strings.Contains(body, "shell-steered sawSteer=true sawPartialStdout=true sawPartialStderr=true") {
		t.Fatalf("expected follow-up turn to see steer and partial shell stdout/stderr:\n%s", body)
	}
	if !strings.Contains(body, "停掉命令，直接总结") {
		t.Fatalf("expected steer message on SSE stream:\n%s", body)
	}
}
