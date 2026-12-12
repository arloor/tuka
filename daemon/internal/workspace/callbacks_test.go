package workspace_test

import (
	"context"
	"fmt"
	"iter"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"testing"

	"github.com/arloor/tuka/daemon/internal/agentapp"
	webtools "github.com/arloor/tuka/daemon/internal/tools"
	"github.com/arloor/tuka/daemon/internal/workspace"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/agent/llmagent"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/plugin"
	"google.golang.org/adk/v2/runner"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tool/skilltoolset"
	"google.golang.org/genai"
)

// Drive actual ADK callbacks and shared file/shell services in concurrent runs.
type workspaceModel struct{}

func (*workspaceModel) Name() string { return "workspace-test" }
func (*workspaceModel) GenerateContent(_ context.Context, req *model.LLMRequest, _ bool) iter.Seq2[*model.LLMResponse, error] {
	return func(yield func(*model.LLMResponse, error) bool) {
		root := ""
		for _, content := range req.Contents {
			if content.Role == genai.RoleUser {
				for _, p := range content.Parts {
					if p.Text != "" {
						root = p.Text
						break
					}
				}
			}
		}
		prompt := ""
		for _, p := range req.Config.SystemInstruction.Parts {
			prompt += p.Text
		}
		if !strings.Contains(prompt, "rule:"+root) {
			yield(nil, fmt.Errorf("missing session instructions for %s", root))
			return
		}
		if !strings.Contains(prompt, "Default working directory (cwd): "+root+"\n") ||
			strings.Contains(prompt, "Additional project directories") {
			yield(nil, fmt.Errorf("wrong single-workspace prompt for %s", root))
			return
		}
		results := map[string]string{}
		for _, content := range req.Contents {
			for _, p := range content.Parts {
				if p.FunctionResponse != nil {
					results[p.FunctionResponse.Name] = fmt.Sprint(p.FunctionResponse.Response)
				}
			}
		}
		if len(results) == 0 {
			yield(&model.LLMResponse{Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{
				{FunctionCall: &genai.FunctionCall{ID: "read", Name: "Read", Args: map[string]any{"path": "marker.txt"}}},
				{FunctionCall: &genai.FunctionCall{ID: "shell", Name: "shell", Args: map[string]any{"command": "pwd"}}},
			}}}, nil)
			return
		}
		for _, name := range []string{"Read", "shell"} {
			if !strings.Contains(results[name], root) {
				yield(nil, fmt.Errorf("%s used wrong workspace: %s, expected %s", name, results[name], root))
				return
			}
		}
		yield(&model.LLMResponse{Content: genai.NewContentFromText("verified", genai.RoleModel), TurnComplete: true}, nil)
	}
}

func TestConcurrentTasksUseOwnWorkspaceForPromptFilesAndShell(t *testing.T) {
	fallback := t.TempDir()
	files, err := webtools.NewFileTools(webtools.FileServiceConfig{WorkingDirectory: fallback})
	if err != nil {
		t.Fatal(err)
	}
	shellTool, err := webtools.NewShellTool(webtools.ShellServiceConfig{WorkingDirectory: fallback})
	if err != nil {
		t.Fatal(err)
	}
	loader := workspace.Loader{Fallback: fallback}
	a, err := agentapp.New(agentapp.Config{Model: &workspaceModel{}, Tools: append(files, []tool.Tool{shellTool}...), BeforeModelCallbacks: []llmagent.BeforeModelCallback{loader.BeforeModel}, BeforeToolCallbacks: []llmagent.BeforeToolCallback{loader.BeforeTool}})
	if err != nil {
		t.Fatal(err)
	}
	r, err := runner.New(runner.Config{AppName: "workspace", Agent: a, SessionService: session.InMemoryService(), AutoCreateSession: true})
	if err != nil {
		t.Fatal(err)
	}
	var wg sync.WaitGroup
	for i := 0; i < 2; i++ {
		root, err := filepath.EvalSymlinks(t.TempDir())
		if err != nil {
			t.Fatal(err)
		}
		for name, data := range map[string]string{"marker.txt": root, "AGENTS.md": "rule:" + root} {
			if err := os.WriteFile(filepath.Join(root, name), []byte(data), 0600); err != nil {
				t.Fatal(err)
			}
		}
		wg.Add(1)
		go func(i int, root string) {
			defer wg.Done()
			for _, err := range r.Run(context.Background(), "user", fmt.Sprint(i), genai.NewContentFromText(root, genai.RoleUser), agent.RunConfig{}, runner.WithStateDelta(map[string]any{workspace.RootsKey: []string{root}})) {
				if err != nil {
					t.Error(err)
				}
			}
		}(i, root)
	}
	wg.Wait()
}

type recordingSystemModel struct {
	mu           sync.Mutex
	instructions []string
}

func (*recordingSystemModel) Name() string { return "recording-system" }
func (m *recordingSystemModel) GenerateContent(_ context.Context, req *model.LLMRequest, _ bool) iter.Seq2[*model.LLMResponse, error] {
	return func(yield func(*model.LLMResponse, error) bool) {
		var sb strings.Builder
		if req.Config != nil && req.Config.SystemInstruction != nil {
			for _, p := range req.Config.SystemInstruction.Parts {
				if p != nil {
					sb.WriteString(p.Text)
				}
			}
		}
		m.mu.Lock()
		m.instructions = append(m.instructions, sb.String())
		m.mu.Unlock()
		yield(&model.LLMResponse{Content: genai.NewContentFromText("ok", genai.RoleModel), TurnComplete: true}, nil)
	}
}

func TestWorkspaceSnapshotFreezesPromptAndSkillsUntilCompactionOrRootChange(t *testing.T) {
	home := t.TempDir()
	root1, err := filepath.EvalSymlinks(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	root2, err := filepath.EvalSymlinks(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	writeFile := func(path, data string) {
		t.Helper()
		if err := os.MkdirAll(filepath.Dir(path), 0700); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(path, []byte(data), 0600); err != nil {
			t.Fatal(err)
		}
	}
	writeFile(filepath.Join(root1, "AGENTS.md"), "rule-v1")
	writeFile(filepath.Join(root2, "AGENTS.md"), "rule-root2")
	writeFile(filepath.Join(home, ".agents", "skills", "alpha", "SKILL.md"), "---\nname: alpha\ndescription: alpha v1\n---\nALPHA_BODY")

	sessions := session.InMemoryService()
	loader := workspace.Loader{Home: home, Fallback: root1}
	wsPlugin, err := loader.Plugin(sessions)
	if err != nil {
		t.Fatal(err)
	}
	skillTS, err := skilltoolset.New(t.Context(), skilltoolset.Config{Source: loader.SkillSource(nil)})
	if err != nil {
		t.Fatal(err)
	}
	rec := &recordingSystemModel{}
	a, err := llmagent.New(llmagent.Config{
		Name:                 "freeze_test",
		Model:                rec,
		Toolsets:             []tool.Toolset{skillTS},
		BeforeModelCallbacks: []llmagent.BeforeModelCallback{loader.BeforeModel},
	})
	if err != nil {
		t.Fatal(err)
	}
	r, err := runner.New(runner.Config{
		AppName:           "freeze_test",
		Agent:             a,
		SessionService:    sessions,
		AutoCreateSession: true,
		PluginConfig:      runner.PluginConfig{Plugins: []*plugin.Plugin{wsPlugin}},
	})
	if err != nil {
		t.Fatal(err)
	}
	runTurn := func(text string, opts ...runner.RunOption) {
		t.Helper()
		for _, runErr := range r.Run(t.Context(), "u", "s", genai.NewContentFromText(text, genai.RoleUser), agent.RunConfig{}, opts...) {
			if runErr != nil {
				t.Fatal(runErr)
			}
		}
	}

	// Turn 1: freezes initial AGENTS.md and skill catalog.
	runTurn("turn1")
	if len(rec.instructions) != 1 || !strings.Contains(rec.instructions[0], "rule-v1") || !strings.Contains(rec.instructions[0], "alpha v1") {
		t.Fatalf("turn 1 instruction unexpected: %q", rec.instructions)
	}

	// Mutate AGENTS.md and add a new skill on disk mid-session.
	writeFile(filepath.Join(root1, "AGENTS.md"), "rule-v2")
	writeFile(filepath.Join(home, ".agents", "skills", "beta", "SKILL.md"), "---\nname: beta\ndescription: beta added\n---\nBETA_BODY")

	// Turn 2: SystemInstruction must remain byte-for-byte identical to Turn 1.
	runTurn("turn2")
	if rec.instructions[1] != rec.instructions[0] {
		t.Fatalf("SystemInstruction mutated mid-session:\nturn1=%q\nturn2=%q", rec.instructions[0], rec.instructions[1])
	}

	// Simulate context compaction event in the session.
	got, err := sessions.Get(t.Context(), &session.GetRequest{AppName: "freeze_test", UserID: "u", SessionID: "s"})
	if err != nil {
		t.Fatal(err)
	}
	var snapshotEvents int
	for e := range got.Session.Events().All() {
		if workspace.IsSnapshot(e) {
			snapshotEvents++
		}
	}
	if snapshotEvents != 1 {
		t.Fatalf("expected 1 snapshot event before compaction, got %d", snapshotEvents)
	}
	comp := session.NewEvent(t.Context(), "compaction-1")
	comp.Author = "system"
	comp.Actions.Compaction = &session.EventCompaction{CompactedContent: genai.NewContentFromText("summary", genai.RoleModel)}
	if err := sessions.AppendEvent(t.Context(), got.Session, comp); err != nil {
		t.Fatal(err)
	}

	// Turn 3 (after compaction): refreshes both AGENTS.md and skill catalog.
	runTurn("turn3")
	if !strings.Contains(rec.instructions[2], "rule-v2") || !strings.Contains(rec.instructions[2], "beta added") || strings.Contains(rec.instructions[2], "rule-v1") {
		t.Fatalf("turn 3 after compaction did not refresh snapshot: %q", rec.instructions[2])
	}

	// Turn 4 (workspace roots changed): refreshes to root2.
	runTurn("turn4", runner.WithStateDelta(map[string]any{workspace.RootsKey: []string{root2}}))
	if !strings.Contains(rec.instructions[3], "rule-root2") || strings.Contains(rec.instructions[3], "rule-v2") {
		t.Fatalf("turn 4 after root change did not refresh snapshot: %q", rec.instructions[3])
	}
}
