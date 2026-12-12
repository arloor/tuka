package api

import (
	"google.golang.org/adk/v2/session"
	"net/http/httptest"
	"strings"
	"testing"
)

func TestWorkModeWithoutModel(t *testing.T) {
	svc := session.InMemoryService()
	server, _ := testServer(t, func(cfg *Config) { cfg.Sessions = svc })
	if _, err := svc.Create(t.Context(), &session.CreateRequest{AppName: "tuke", UserID: "owner", SessionID: "task"}); err != nil {
		t.Fatal(err)
	}
	for _, mode := range []string{"plan", "auto", "plan"} {
		req := httptest.NewRequest("PATCH", "/api/chat/sessions/task/work-mode", strings.NewReader(`{"mode":"`+mode+`"}`))
		setTestIdentity(req, "owner")
		rec := httptest.NewRecorder()
		server.ServeHTTP(rec, req)
		if rec.Code != 200 || !strings.Contains(rec.Body.String(), `"status":"`+mode+`"`) {
			t.Fatal(rec.Code, rec.Body.String())
		}
	}
	req := httptest.NewRequest("POST", "/api/chat/run_sse", strings.NewReader(`{"sessionId":"task","message":"/keep"}`))
	setTestIdentity(req, "owner")
	rec := httptest.NewRecorder()
	server.ServeHTTP(rec, req)
	if rec.Code != 200 || !strings.Contains(rec.Body.String(), `"status":"auto"`) {
		t.Fatal(rec.Code, rec.Body.String())
	}
	result, err := svc.Get(t.Context(), &session.GetRequest{AppName: "tuke", UserID: "owner", SessionID: "task"})
	if err != nil {
		t.Fatal(err)
	}
	for ev := range result.Session.Events().All() {
		if ev.Author != "system" || ev.Content != nil {
			t.Fatal("unexpected model/user turn")
		}
	}
}
