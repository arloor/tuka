package work

import (
	"encoding/json"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/arloor/tuka/daemon/internal/runtime"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/agent/llmagent"
	"google.golang.org/adk/v2/runner"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/genai"
)

func TestFileBackedReview(t *testing.T) {
	root := filepath.Join(t.TempDir(), "测试 data")
	f := NewFiles(root, "main", "owner", true)
	ctx := t.Context()
	services, err := runtime.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "file.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer services.Close()
	tools, err := NewToolset()
	if err != nil {
		t.Fatal(err)
	}
	a, err := llmagent.New(llmagent.Config{Name: "main", Model: &planModel{}, Toolsets: []tool.Toolset{tools}, BeforeModelCallbacks: []llmagent.BeforeModelCallback{BeforeModel}, BeforeToolCallbacks: []llmagent.BeforeToolCallback{BeforeTool}})
	if err != nil {
		t.Fatal(err)
	}
	r, err := runner.New(runner.Config{AppName: "main", Agent: a, SessionService: services.Sessions, AutoCreateSession: true})
	if err != nil {
		t.Fatal(err)
	}
	run, delta, err := f.Begin(ctx, nil, "/plan test")
	if err != nil {
		t.Fatal(err)
	}
	for ev, err := range r.Run(run, "owner", "a", genai.NewContentFromText("/plan test", genai.RoleUser), agent.RunConfig{}, runner.WithStateDelta(delta)) {
		if err != nil {
			t.Fatal(err)
		}
		if err = f.Confirm(ev); err != nil {
			t.Fatal(err)
		}
	}
	get := func() session.Session {
		res, err := services.Sessions.Get(ctx, &session.GetRequest{AppName: "main", UserID: "owner", SessionID: "a"})
		if err != nil {
			t.Fatal(err)
		}
		return res.Session
	}
	stored := get()
	c := f.Catalog(stored)
	if len(c) != 2 || c[0].ID != c[1].ID || c[0].File == c[1].File || c[1].Revision != 2 {
		t.Fatalf("bad catalog: %d", len(c))
	}
	path := filepath.Join(f.root, c[0].ID, c[0].File)
	other := turn{files: f}
	ref, err := other.lookup(ReadRequest{Path: path})
	if err != nil || ref.Title != "test" || ref.Approved || ref.ReviewRequired || ref.Content != strings.Repeat("文", 5000) {
		t.Fatal("bad cross session read", err)
	}
	for _, forbidden := range []Files{NewFiles(root, "main", "owner", false), NewFiles(root, "main", "other", true)} {
		if _, err = forbidden.resolve(path); err == nil {
			t.Fatal("path exposed")
		}
	}
	d, err := f.ChangeMode(stored, "auto", c[1].Ticket)
	if err != nil {
		t.Fatal(err)
	}
	e := session.NewEvent(ctx, "mode")
	e.Author = "system"
	e.Actions.StateDelta = d
	if err = services.Sessions.AppendEvent(ctx, stored, e); err != nil {
		t.Fatal(err)
	}
	stored = get()
	next, _, err := f.Begin(ctx, stored, "hello")
	if err != nil || current(next).keep || current(next).current.Review || current(next).current.Approved {
		t.Fatal("exit", err)
	}
	if _, _, err = f.Begin(ctx, stored, "/approve "+c[0].Ticket); err == nil {
		t.Fatal("stale approval")
	}
	approved, _, err := f.Begin(ctx, stored, "/approve "+c[1].Ticket)
	if err != nil || !current(approved).current.Approved {
		t.Fatal("approve", err)
	}
	focus, delta, err := f.Begin(ctx, stored, "/plan @artifact:"+c[0].ID+":1 revise")
	if err != nil || current(focus).current.Plan.Title != "test" {
		t.Fatal("revision focus", err)
	}
	edit := session.NewEvent(ctx, "edit")
	edit.Author = "user"
	edit.Actions.StateDelta = delta
	edit.Content = genai.NewContentFromText("/plan @artifact:"+c[0].ID+":1 revise", genai.RoleUser)
	if err = services.Sessions.AppendEvent(ctx, stored, edit); err != nil {
		t.Fatal(err)
	}
	stored = get()
	approved, _, err = f.Begin(ctx, stored, "/approve "+c[1].Ticket)
	if err != nil || current(approved).current.Plan.Title != "revised" {
		t.Fatal("approval followed draft instead of ticket", err)
	}
	path2 := filepath.Join(f.root, c[1].ID, c[1].File)
	if err = os.WriteFile(path2, []byte("changed"), 0600); err != nil {
		t.Fatal(err)
	}
	if _, _, err = f.Begin(ctx, stored, "/approve "+c[1].Ticket); err == nil {
		t.Fatal("approved modified version")
	}
	if r, err := other.lookup(ReadRequest{Path: path2}); err != nil || !r.Modified {
		t.Fatal("modified file not marked", err)
	}
	if _, err = f.RestoreCopy(stored, c[1].ID, c[1].File, "forged"); err == nil {
		t.Fatal("forged recovery")
	}
	copyPath, err := f.RestoreCopy(stored, c[1].ID, c[1].File, strings.Repeat("文", 5000))
	if err != nil || copyPath == path2 {
		t.Fatal("restore", err)
	}
	if ref, err := other.lookup(ReadRequest{Path: copyPath}); err != nil || ref.Approved || ref.ReviewRequired || ref.Modified {
		t.Fatal("invalid reference", err)
	}
	if err = services.Sessions.Delete(ctx, &session.DeleteRequest{AppName: "main", UserID: "owner", SessionID: "a"}); err != nil {
		t.Fatal(err)
	}
	if _, err = other.lookup(ReadRequest{Path: path}); err != nil {
		t.Fatal(err)
	}
}
func TestPublication(t *testing.T) {
	f := NewFiles(t.TempDir(), "app", "u", true)
	v, err := f.stage("work", "", 1, Document{Type: "implementation_plan", Title: "title", Content: "# title\nbody"})
	if err != nil {
		t.Fatal(err)
	}
	path := filepath.Join(f.root, v.ID, v.File)
	if _, err = f.resolve(path); err == nil {
		t.Fatal("uncommitted")
	}
	if err = f.commit(v); err != nil {
		t.Fatal(err)
	}
	meta, _ := os.ReadFile(path + ".json")
	if !json.Valid(meta) || strings.Contains(string(meta), "ticket") {
		t.Fatal("bad metadata")
	}
	r, err := f.read(v, false)
	if err != nil || r.Content != "# title\nbody" {
		t.Fatal(err)
	}
	if err = os.Rename(path, path+".bak"); err != nil {
		t.Fatal(err)
	}
	if err = os.Symlink(path+".bak", path); err == nil {
		if _, err = f.read(v, false); err == nil {
			t.Fatal("symlink")
		}
	}
}
