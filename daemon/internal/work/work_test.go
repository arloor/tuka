package work

import (
	"context"
	"encoding/json"
	"iter"
	"path/filepath"
	"strings"
	"testing"

	"github.com/arloor/tuka/daemon/internal/contracts"
	tukemodel "github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/model/adkbridge"
	"github.com/arloor/tuka/daemon/internal/runtime"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/agent/llmagent"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/runner"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tool/functiontool"
	"google.golang.org/genai"
)

func TestTodos(t *testing.T) {
	s := snapshot{}
	item := Todo{ID: "a", Content: "test", Status: "pending"}
	if err := s.update(List{Todos: []Todo{item}}); err != nil {
		t.Fatal(err)
	}
	for _, bad := range [][]Todo{nil, {item, item}, {{ID: "b", Content: "missing a", Status: "completed"}}, {{ID: "a", Content: "test", Status: "blocked"}}, {{ID: "a", Content: "test", Status: "unknown"}}} {
		if s.update(List{Todos: bad}) == nil {
			t.Errorf("accepted %v", bad)
		}
	}
	id := s.ID
	item.Status = "completed"
	if err := s.update(List{Todos: []Todo{item}}); err != nil || s.ID != id || s.TodoRev != 2 {
		t.Fatal(s, err)
	}
	if err := s.update(List{NewWork: true, Todos: []Todo{item}}); err != nil || s.ID == id || s.TodoRev != 1 {
		t.Fatal(s, err)
	}
}

const planExcerptLimit = 2400

type planModel struct{ calls int }

func (*planModel) Name() string { return "test" }
func (m *planModel) GenerateContent(_ context.Context, _ *model.LLMRequest, _ bool) iter.Seq2[*model.LLMResponse, error] {
	return func(yield func(*model.LLMResponse, error) bool) {
		m.calls++
		if m.calls == 2 {
			yield(&model.LLMResponse{Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{
				{FunctionCall: &genai.FunctionCall{ID: "read", Name: "read_artifact"}},
				{FunctionCall: &genai.FunctionCall{ID: "todos", Name: "update_todos", Args: map[string]any{"todos": []any{map[string]any{"id": "1", "status": "in_progress", "content": "verify"}}}}},
			}}}, nil)
			return
		}
		if m.calls == 3 {
			yield(&model.LLMResponse{Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{
				{FunctionCall: &genai.FunctionCall{ID: "read-again", Name: "read_artifact", Args: map[string]any{"type": "implementation_plan"}}},
				{FunctionCall: &genai.FunctionCall{ID: "revise", Name: "write_artifact", Args: map[string]any{"title": "revised", "type": "implementation_plan", "content": strings.Repeat("文", 5000)}}},
			}}}, nil)
			return
		}
		if m.calls > 3 {
			yield(&model.LLMResponse{Content: genai.NewContentFromText("done", genai.RoleModel), TurnComplete: true}, nil)
			return
		}
		yield(&model.LLMResponse{Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{
			{FunctionCall: &genai.FunctionCall{ID: "plan", Name: "write_artifact", Args: map[string]any{"title": "test", "type": "implementation_plan", "content": strings.Repeat("文", 5000)}}},
			{FunctionCall: &genai.FunctionCall{ID: "write", Name: "Write", Args: map[string]any{"content": "blocked", "title": "write", "type": "write"}}},
		}}}, nil)
	}
}

func TestPlanPermissions(t *testing.T) {
	ctx, _, err := Begin(t.Context(), nil, "/plan hello")
	if err != nil {
		t.Fatal(err)
	}
	for _, name := range []string{"shell", "Edit", "Write", "apply_patch", "browser_agent", "computer_agent", "memory_write", "web_search", "web_fetch", "mcp_unknown", "unknown"} {
		if current(ctx).allowed(name) {
			t.Error(name)
		}
	}
	for _, name := range []string{"Read", "Grep", "Glob", "write_artifact", "update_todos", "read_artifact"} {
		if !current(ctx).allowed(name) {
			t.Error(name)
		}
	}
	if _, _, err = Begin(t.Context(), nil, "/approve guessed"); err == nil {
		t.Fatal("accepted approval without plan")
	}
	if _, _, err = Begin(t.Context(), nil, "/keep"); err == nil {
		t.Fatal("accepted keep without review")
	}
}

type requestContext struct {
	agent.Context
	turn *turn
}

func (c requestContext) Value(key any) any {
	if _, ok := key.(turnKey); ok {
		return c.turn
	}
	return nil
}
func requestTailText(req *model.LLMRequest) string {
	if req == nil || len(req.Contents) == 0 {
		return ""
	}
	last := req.Contents[len(req.Contents)-1]
	if last == nil {
		return ""
	}
	var b strings.Builder
	for _, p := range last.Parts {
		if p != nil && !p.Thought && p.FunctionCall == nil && p.FunctionResponse == nil {
			b.WriteString(p.Text)
		}
	}
	return b.String()
}

func TestRestoreAfterCompaction(t *testing.T) {
	ctx := requestContext{turn: &turn{current: snapshot{ID: "a", Ticket: "secret-ticket", Plan: &Document{Content: strings.Repeat("文", 5000), Summary: "constraint"}, Todos: []Todo{{ID: "1", Status: "blocked", Reason: "not connected"}}}}}
	ctx.turn.readOnly = true
	ctx.turn.current.Review = true
	originalUser := genai.NewContentFromText("continue", genai.RoleUser)
	req := &model.LLMRequest{
		Contents: []*genai.Content{originalUser},
		Config: &genai.GenerateContentConfig{Tools: []*genai.Tool{{
			FunctionDeclarations: []*genai.FunctionDeclaration{{Name: "Write"}, {Name: "read_artifact"}},
		}}},
	}
	if _, err := BeforeModel(ctx, req); err != nil {
		t.Fatal(err)
	}
	if got := req.Config.SystemInstruction.Parts[0].Text; got != workPrompt {
		t.Fatalf("SystemInstruction must stay static workPrompt, got %q", got)
	}
	if len(originalUser.Parts) != 1 {
		t.Fatal("BeforeModel mutated caller's original Content slice in place")
	}
	tail := requestTailText(req)
	if !strings.Contains(tail, "constraint") || !strings.Contains(tail, "not connected") || !strings.Contains(tail, strings.Repeat("文", planExcerptLimit)+"…") ||
		!strings.Contains(tail, "请调用 read_artifact 读取全文") {
		t.Fatalf("missing or oversized work snapshot in request tail: %q", tail)
	}
	if strings.Contains(tail, "secret-ticket") {
		t.Fatalf("work snapshot leaked approval ticket: %q", tail)
	}
	declarations := req.Config.Tools[0].FunctionDeclarations
	if len(declarations) != 2 || declarations[0].Name != "Write" || declarations[1].Name != "read_artifact" {
		t.Fatal(declarations)
	}
	for _, req := range []ReadRequest{{}, {Type: " implementation_plan "}} {
		result, err := readArtifact(ctx, req)
		if err != nil || result.Type != "implementation_plan" || result.Content != ctx.turn.current.Plan.Content ||
			result.Summary != "constraint" || result.WorkID != "a" || !result.ReviewRequired || result.Approved {
			t.Fatal("missing or incomplete plan", err)
		}
	}
}

func TestReviewAcrossSQLiteRestart(t *testing.T) {
	ctx := t.Context()
	path := filepath.Join(t.TempDir(), "work.db")
	services, err := runtime.NewPersistentServices(ctx, path)
	if err != nil {
		t.Fatal(err)
	}
	tools, err := NewToolset()
	if err != nil {
		t.Fatal(err)
	}
	called := false
	write, err := functiontool.New(functiontool.Config{Name: "Write", Description: "write"}, func(agent.Context, Document) (receipt, error) { called = true; return receipt{}, nil })
	if err != nil {
		t.Fatal(err)
	}
	a, err := llmagent.New(llmagent.Config{Name: "main", Model: &planModel{}, Tools: []tool.Tool{write}, Toolsets: []tool.Toolset{tools}, BeforeToolCallbacks: []llmagent.BeforeToolCallback{BeforeTool}, BeforeModelCallbacks: []llmagent.BeforeModelCallback{BeforeModel}})
	if err != nil {
		t.Fatal(err)
	}
	r, err := runner.New(runner.Config{AppName: "main", Agent: a, SessionService: services.Sessions, AutoCreateSession: true})
	if err != nil {
		t.Fatal(err)
	}
	run, delta, err := Begin(ctx, nil, "/plan test")
	if err != nil {
		t.Fatal(err)
	}
	reads := 0
	for e, err := range r.Run(run, "u", "s", genai.NewContentFromText("/plan test", genai.RoleUser), agent.RunConfig{}, runner.WithStateDelta(delta)) {
		if err != nil {
			t.Fatal(err)
		}
		if e.Content != nil {
			for _, p := range e.Content.Parts {
				if f := p.FunctionResponse; f != nil {
					switch f.Name {
					case "write_artifact":
						if f.Response["approval"] == nil {
							t.Fatal(f.Response)
						}
					case "read_artifact":
						if f.Response["content"] != strings.Repeat("文", 5000) {
							t.Fatal("model did not receive the complete plan", f.Response["error"])
						}
						reads++
					}
				}
			}
		}
	}
	if reads != 2 {
		t.Fatalf("expected two successful reads during Plan mode, got %d", reads)
	}
	if called {
		t.Fatal("Write ran in Plan mode")
	}
	if err := services.Close(); err != nil {
		t.Fatal(err)
	}
	services, err = runtime.NewPersistentServices(ctx, path)
	if err != nil {
		t.Fatal(err)
	}
	res, err := services.Sessions.Get(ctx, &session.GetRequest{AppName: "main", UserID: "u", SessionID: "s"})
	if err != nil {
		t.Fatal(err)
	}
	files := NewFiles(t.TempDir(), "main", "u", true)
	legacy := files.Catalog(res.Session)
	if len(legacy) != 2 || legacy[1].Ticket == "" || legacy[1].File != files.Catalog(res.Session)[1].File {
		t.Fatal("legacy migration not idempotent", len(legacy))
	}
	resumed, _, err := Begin(ctx, res.Session, "continue")
	if err != nil {
		t.Fatal(err)
	}
	s := current(resumed).current
	if !s.Review || s.Plan == nil || s.PlanRev != 2 || s.Plan.Title != "revised" || s.Plan.Content != strings.Repeat("文", 5000) || s.Ticket == "" {
		t.Fatalf("snapshot lost %+v", s)
	}
	if result, err := readArtifact(requestContext{turn: current(resumed)}, ReadRequest{}); err != nil ||
		result.Content != s.Plan.Content || !result.ReviewRequired || result.Approved {
		t.Fatal("read after review restart", err)
	}
	if len(s.Todos) != 1 || s.Todos[0].Content != "verify" || s.TodoRev != 1 {
		t.Fatal("lost task list", s)
	}
	kept, _, err := Begin(ctx, res.Session, "/keep")
	if err != nil || current(kept).allowed("Write") || current(kept).current.ID != "" {
		t.Fatal("keep must archive without execution", err)
	}
	if _, _, err = Begin(ctx, res.Session, "/keep "+s.Ticket); err != nil {
		t.Fatalf("keep with ticket: %v", err)
	}
	approved, _, err := Begin(ctx, res.Session, "/approve "+s.Ticket+" 顺便补上单元测试")
	if err != nil || current(approved).readOnly || !current(approved).current.Approved {
		t.Fatal(err)
	}
	oldTicket := s.Ticket
	if _, err = s.write(Document{Type: "implementation_plan", Title: "changed", Content: s.Plan.Content + " revised"}); err != nil || s.Ticket == oldTicket {
		t.Fatal("revision did not invalidate ticket", err)
	}
	revised, err := json.Marshal(s)
	if err != nil {
		t.Fatal(err)
	}
	event := session.NewEvent(ctx, "revise")
	event.Author = "main"
	event.Actions.StateDelta = map[string]any{stateKey: string(revised)}
	if err = services.Sessions.AppendEvent(ctx, res.Session, event); err != nil {
		t.Fatal(err)
	}
	res, err = services.Sessions.Get(ctx, &session.GetRequest{AppName: "main", UserID: "u", SessionID: "s"})
	if err != nil {
		t.Fatal(err)
	}
	if _, _, err = Begin(ctx, res.Session, "/approve "+oldTicket+" 补充说明"); err == nil {
		t.Fatal("expired approval with a note was accepted")
	}
	_, approvalDelta, err := Begin(ctx, res.Session, "/approve "+s.Ticket)
	if err != nil {
		t.Fatal(err)
	}
	event = session.NewEvent(ctx, "approve")
	event.Author = "main"
	event.Actions.StateDelta = approvalDelta
	if err = services.Sessions.AppendEvent(ctx, res.Session, event); err != nil {
		t.Fatal(err)
	}
	if err = services.Close(); err != nil {
		t.Fatal(err)
	}
	restarted, err := runtime.NewPersistentServices(ctx, path)
	if err != nil {
		t.Fatal(err)
	}
	defer restarted.Close()
	res, err = restarted.Sessions.Get(ctx, &session.GetRequest{AppName: "main", UserID: "u", SessionID: "s"})
	if err != nil {
		t.Fatal(err)
	}
	resumed, _, err = Begin(ctx, res.Session, "continue execution")
	if err != nil {
		t.Fatal(err)
	}
	result, err := readArtifact(requestContext{turn: current(resumed)}, ReadRequest{Type: "implementation_plan"})
	if err != nil || result.Content != strings.Repeat("文", 5000)+" revised" || result.Revision != 3 || !result.Approved || result.ReviewRequired {
		t.Fatal("approved plan did not survive restart", result, err)
	}
}

func TestReviewPromptInvitesCardReview(t *testing.T) {
	ctx := requestContext{turn: &turn{current: snapshot{ID: "plan-work", Review: true, Ticket: "private-ticket"}}}
	req := &model.LLMRequest{Contents: []*genai.Content{genai.NewContentFromText("/plan check", genai.RoleUser)}}
	if _, err := BeforeModel(ctx, req); err != nil {
		t.Fatal(err)
	}
	sys := req.Config.SystemInstruction.Parts[0].Text
	if sys != workPrompt {
		t.Fatalf("review mode must keep static SystemInstruction, got %q", sys)
	}
	tail := requestTailText(req)
	for _, forbidden := range []string{"/approve", "/keep", "private-ticket"} {
		if strings.Contains(sys, forbidden) || strings.Contains(tail, forbidden) {
			t.Fatalf("review prompt exposes %q", forbidden)
		}
	}
	if !strings.Contains(tail, "邀请用户审阅方案卡片") {
		t.Fatal("review tail context should direct the user to the plan card")
	}
}

func TestWalkthroughRejectedAndApprovedPlanStopsInjectingWhenIdle(t *testing.T) {
	s := snapshot{}
	if _, err := s.write(Document{Type: "walkthrough", Title: "Report", Content: "body", NewWork: true}); err == nil {
		t.Fatal("walkthrough document type must be rejected")
	}

	// Legacy SQLite state containing walkthrough fields must still unmarshal cleanly.
	var restored snapshot
	if err := json.Unmarshal([]byte(`{"work_id":"legacy","approved":true,"plan":{"type":"implementation_plan","title":"Plan","content":"steps"},"plan_revision":1,"walkthrough":{"type":"walkthrough","title":"Old","content":"old"},"walkthrough_revision":1}`), &restored); err != nil {
		t.Fatalf("legacy snapshot unmarshal failed: %v", err)
	}

	// Approved follow-up without open todos no longer injects the plan snapshot every turn.
	idleFollowUp := &model.LLMRequest{Contents: []*genai.Content{genai.NewContentFromText("next", genai.RoleUser)}}
	if _, err := BeforeModel(requestContext{turn: &turn{current: restored}}, idleFollowUp); err != nil {
		t.Fatal(err)
	}
	if tail := requestTailText(idleFollowUp); tail != "next" {
		t.Fatalf("approved follow-up without open todos should not inject plan snapshot, got %q", tail)
	}

	// With open todos still active, the work snapshot continues to be injected.
	restored.Todos = []Todo{{ID: "1", Content: "finish", Status: "in_progress"}}
	activeFollowUp := &model.LLMRequest{Contents: []*genai.Content{genai.NewContentFromText("next", genai.RoleUser)}}
	if _, err := BeforeModel(requestContext{turn: &turn{current: restored}}, activeFollowUp); err != nil {
		t.Fatal(err)
	}
	if tail := requestTailText(activeFollowUp); !strings.Contains(tail, "以下工作快照仅作参考数据") || !strings.Contains(tail, `"plan_revision":1`) {
		t.Fatalf("approved follow-up with open todos should inject plan snapshot, got %q", tail)
	}
}

func TestReadArtifactErrors(t *testing.T) {
	for _, tc := range []struct {
		turn *turn
		kind string
		want string
	}{
		{nil, "", "work artifacts require an interactive chat"},
		{&turn{}, "", "当前会话没有实施方案"},
		{&turn{}, "walkthrough", "unsupported artifact type"},
		{&turn{}, "todos", "unsupported artifact type"},
	} {
		if _, err := readArtifact(requestContext{turn: tc.turn}, ReadRequest{Type: tc.kind}); err == nil || err.Error() != tc.want {
			t.Errorf("reading %q: got %v, want %q", tc.kind, err, tc.want)
		}
	}
}

func TestBeforeModelStaticPromptAndToolStability(t *testing.T) {
	makeTools := func() []*genai.Tool {
		return []*genai.Tool{
			{FunctionDeclarations: []*genai.FunctionDeclaration{
				{Name: "Write"},
				{Name: "update_todos"},
				{Name: "write_artifact"},
				{Name: "read_artifact"},
			}},
			{GoogleSearch: &genai.GoogleSearch{}},
		}
	}

	// Idle Auto mode uses the single static restraint prompt, adds no tail context, and never mutates Tools.
	idleReq := &model.LLMRequest{
		Contents: []*genai.Content{genai.NewContentFromText("hello", genai.RoleUser)},
		Config:   &genai.GenerateContentConfig{Tools: makeTools()},
	}
	if _, err := BeforeModel(requestContext{turn: &turn{}}, idleReq); err != nil {
		t.Fatal(err)
	}
	if got := idleReq.Config.SystemInstruction.Parts[0].Text; got != workPrompt {
		t.Fatalf("idle auto mode prompt = %q, want %q", got, workPrompt)
	}
	if got := requestTailText(idleReq); got != "hello" {
		t.Fatalf("idle auto mode should not append tail context, got %q", got)
	}
	if len(idleReq.Config.Tools) != 2 || len(idleReq.Config.Tools[0].FunctionDeclarations) != 4 || idleReq.Config.Tools[1].GoogleSearch == nil {
		t.Fatalf("auto mode should keep Tools stable for prompt caching: %+v", idleReq.Config.Tools)
	}

	// Active Auto mode with changing todos keeps SystemInstruction and Tools 100% static;
	// only the ephemeral tail carries the latest snapshot.
	toolTurn := &genai.Content{Role: genai.RoleUser, Parts: []*genai.Part{
		{FunctionResponse: &genai.FunctionResponse{ID: "c1", Name: "update_todos", Response: map[string]any{"revision": 1}}},
	}}
	activeCtx := requestContext{turn: &turn{current: snapshot{
		ID:    "active",
		Todos: []Todo{{ID: "1", Content: "step", Status: "in_progress"}},
	}}}
	activeReq := &model.LLMRequest{
		Contents: []*genai.Content{genai.NewContentFromText("earlier turn", genai.RoleUser), toolTurn},
		Config:   &genai.GenerateContentConfig{Tools: makeTools()},
	}
	if _, err := BeforeModel(activeCtx, activeReq); err != nil {
		t.Fatal(err)
	}
	if got := activeReq.Config.SystemInstruction.Parts[0].Text; got != workPrompt {
		t.Fatalf("active auto mode must keep SystemInstruction static, got %q", got)
	}
	if got := activeReq.Contents[0].Parts[0].Text; got != "earlier turn" {
		t.Fatalf("earlier turn mutated: %q", got)
	}
	if len(toolTurn.Parts) != 1 {
		t.Fatal("original tool response content mutated in place")
	}
	if tail := requestTailText(activeReq); !strings.Contains(tail, "以下工作快照仅作参考数据") || !strings.Contains(tail, `"id":"1"`) {
		t.Fatalf("active auto mode missing snapshot in tail: %q", tail)
	}
	if len(activeReq.Config.Tools) != 2 || len(activeReq.Config.Tools[0].FunctionDeclarations) != 4 {
		t.Fatalf("active auto mode should keep Tools stable: %+v", activeReq.Config.Tools)
	}

	// /approve (Turn N) and follow-up (Turn N+1) share the exact same static SystemInstruction and Tools.
	approvedTurnN := &model.LLMRequest{
		Contents: []*genai.Content{genai.NewContentFromText("/approve ticket", genai.RoleUser)},
		Config:   &genai.GenerateContentConfig{Tools: makeTools()},
	}
	if _, err := BeforeModel(requestContext{turn: &turn{justApproved: true, current: snapshot{ID: "work-1", Approved: true}}}, approvedTurnN); err != nil {
		t.Fatal(err)
	}
	approvedTurnNext := &model.LLMRequest{
		Contents: []*genai.Content{genai.NewContentFromText("run tests too", genai.RoleUser)},
		Config:   &genai.GenerateContentConfig{Tools: makeTools()},
	}
	if _, err := BeforeModel(requestContext{turn: &turn{current: snapshot{ID: "work-1", Approved: true}}}, approvedTurnNext); err != nil {
		t.Fatal(err)
	}
	if approvedTurnN.Config.SystemInstruction.Parts[0].Text != workPrompt || approvedTurnNext.Config.SystemInstruction.Parts[0].Text != workPrompt {
		t.Fatal("approve transition mutated SystemInstruction")
	}
	if !strings.Contains(requestTailText(approvedTurnN), "用户已批准当前方案") {
		t.Fatal("approve turn missing approval note in tail")
	}
	if strings.Contains(requestTailText(approvedTurnNext), "用户已批准当前方案") {
		t.Fatal("follow-up turn should not repeat one-shot approval note")
	}

	// Plan mode and /keep keep static SystemInstruction while moving mode instructions to tail without changing Tools.
	planCtx := requestContext{turn: &turn{readOnly: true, current: snapshot{ID: "plan", Review: true}}}
	planReq := &model.LLMRequest{
		Contents: []*genai.Content{genai.NewContentFromText("/plan design", genai.RoleUser)},
		Config:   &genai.GenerateContentConfig{Tools: makeTools()},
	}
	if _, err := BeforeModel(planCtx, planReq); err != nil {
		t.Fatal(err)
	}
	if got := planReq.Config.SystemInstruction.Parts[0].Text; got != workPrompt {
		t.Fatalf("plan mode mutated SystemInstruction: %q", got)
	}
	if !strings.Contains(requestTailText(planReq), "当前 Plan 模式") {
		t.Fatalf("plan mode missing tail instructions: %q", requestTailText(planReq))
	}
	if len(planReq.Config.Tools) != 2 || planReq.Config.Tools[1].GoogleSearch == nil {
		t.Fatalf("plan must preserve tool groups: %+v", planReq.Config.Tools)
	}
	var names []string
	for _, d := range planReq.Config.Tools[0].FunctionDeclarations {
		names = append(names, d.Name)
	}
	if strings.Join(names, ",") != "Write,update_todos,write_artifact,read_artifact" {
		t.Fatalf("unexpected plan declarations: %v", names)
	}

	keepReq := &model.LLMRequest{
		Contents: []*genai.Content{genai.NewContentFromText("/keep", genai.RoleUser)},
		Config:   &genai.GenerateContentConfig{Tools: makeTools()},
	}
	if _, err := BeforeModel(requestContext{turn: &turn{keep: true, readOnly: true}}, keepReq); err != nil {
		t.Fatal(err)
	}
	if got := keepReq.Config.SystemInstruction.Parts[0].Text; got != workPrompt {
		t.Fatalf("keep mode mutated SystemInstruction: %q", got)
	}
	if !strings.Contains(requestTailText(keepReq), "仅告知用户方案已保留") {
		t.Fatalf("keep mode missing tail instructions: %q", requestTailText(keepReq))
	}
	if len(keepReq.Config.Tools) != 2 || len(keepReq.Config.Tools[0].FunctionDeclarations) != 4 {
		t.Fatalf("keep mode must preserve declarations: %+v", keepReq.Config.Tools)
	}
}

type cacheScopeBackend struct{ tukemodel.LLMBackend }

func (cacheScopeBackend) Stream(context.Context, tukemodel.Request) (tukemodel.EventStream, error) {
	return func(yield func(tukemodel.StreamEvent, error) bool) {
		if yield(tukemodel.StreamEvent{Type: tukemodel.EventResponseStart}, nil) {
			yield(tukemodel.StreamEvent{Type: tukemodel.EventResponseDone, Finish: &tukemodel.Finish{Reason: "stop"}}, nil)
		}
	}, nil
}

func TestBeginPromptCacheToolScope(t *testing.T) {
	raw, err := json.Marshal(snapshot{ID: "work", Review: true, Ticket: "ticket", Plan: &Document{Content: "plan"}})
	if err != nil {
		t.Fatal(err)
	}
	created, err := session.InMemoryService().Create(t.Context(), &session.CreateRequest{
		AppName: "work", UserID: "user", SessionID: "session", State: map[string]any{stateKey: string(raw)},
	})
	if err != nil {
		t.Fatal(err)
	}
	for _, tc := range []struct {
		command string
		stored  session.Session
		scope   string
	}{
		{"/plan investigate", nil, ""},
		{"continue reviewing", created.Session, ""},
		{"", created.Session, ""},
		{"/approve ticket", created.Session, ""},
		{"/keep ticket", created.Session, ""},
	} {
		t.Run(tc.command, func(t *testing.T) {
			ctx, _, err := Begin(t.Context(), tc.stored, tc.command)
			if err != nil {
				t.Fatal(err)
			}
			var anomalies []adkbridge.PromptCacheAnomaly
			bridge := &adkbridge.Bridge{
				Backend: cacheScopeBackend{}, DefaultModel: "fixture-model",
				OnCacheAnomaly: func(a adkbridge.PromptCacheAnomaly) { anomalies = append(anomalies, a) },
			}
			request := &model.LLMRequest{Contents: []*genai.Content{
				genai.NewContentFromText("question", genai.RoleUser),
				genai.NewContentFromText("answer", genai.RoleModel),
				genai.NewContentFromText("follow up", genai.RoleUser),
			}}
			for _, err := range bridge.GenerateContent(ctx, request, false) {
				if err != nil {
					t.Fatal(err)
				}
			}
			if len(anomalies) != 1 || anomalies[0].Code != contracts.CacheAnomalyMissingKey || anomalies[0].ToolScope != tc.scope {
				t.Fatalf("expected cache scope %q, got %+v", tc.scope, anomalies)
			}
		})
	}
}
