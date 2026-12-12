package harness

import (
	"context"
	"fmt"
	"iter"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"testing/fstest"

	"github.com/arloor/tuka/daemon/internal/workspace"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/agent/llmagent"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/runner"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tool/skilltoolset/skill"
	"google.golang.org/genai"
)

// Exercise the native ADK tools through real concurrent runner sessions, rather
// than assuming the source receives the same context as BeforeModel.
func TestLocalSkillToolsUseSessionCatalog(t *testing.T) {
	home := t.TempDir()
	fallback := t.TempDir()
	base := skill.NewFileSystemSource(fstest.MapFS{
		"shared/SKILL.md":  &fstest.MapFile{Data: []byte("---\nname: shared\ndescription: bundled shared\n---\nBUNDLED_BODY")},
		"bundled/SKILL.md": &fstest.MapFile{Data: []byte("---\nname: bundled\ndescription: bundled only\n---\nBUNDLED_ONLY_BODY")},
	})
	loader := workspace.Loader{Home: home, Fallback: fallback}
	ts, err := newSkillToolset(context.Background(), loader.SkillSource(base), nil)
	if err != nil {
		t.Fatal(err)
	}
	a, err := llmagent.New(llmagent.Config{
		Name: "local_skills", Model: &localSkillModel{}, Toolsets: []tool.Toolset{ts},
		BeforeModelCallbacks: []llmagent.BeforeModelCallback{loader.BeforeModel},
	})
	if err != nil {
		t.Fatal(err)
	}
	r, err := runner.New(runner.Config{AppName: "local_skills", Agent: a, SessionService: session.InMemoryService(), AutoCreateSession: true})
	if err != nil {
		t.Fatal(err)
	}
	var wg sync.WaitGroup
	for i := 0; i < 2; i++ {
		root := t.TempDir()
		for relative, data := range map[string]string{
			".codex/skills/shared/SKILL.md":          "---\nname: shared\ndescription: lower priority\n---\nLOWER_PRIORITY_BODY",
			".agents/skills/shared/SKILL.md":         "---\nname: shared\ndescription: agents priority\n---\nAGENTS_BODY",
			".tuka/skills/shared/SKILL.md":           "---\nname: shared\ndescription: session " + root + "\nversion: 1.0\nallowed-tools: Read, Bash(go test:*)\n---\nbody:" + root,
			".tuka/skills/shared/references/info.md": "resource:" + root,
		} {
			p := filepath.Join(root, relative)
			if err := os.MkdirAll(filepath.Dir(p), 0700); err != nil {
				t.Fatal(err)
			}
			if err := os.WriteFile(p, []byte(data), 0600); err != nil {
				t.Fatal(err)
			}
		}
		wg.Add(1)
		go func() {
			defer wg.Done()
			verified := false
			for event, err := range r.Run(context.Background(), "user", fmt.Sprint(i), genai.NewContentFromText(root, genai.RoleUser), agent.RunConfig{}, runner.WithStateDelta(map[string]any{workspace.RootsKey: []string{root}})) {
				if err != nil {
					t.Error(err)
					return
				}
				if event.Content != nil {
					for _, p := range event.Content.Parts {
						if p.Text == "verified" {
							verified = true
						}
					}
				}
			}
			if !verified {
				t.Error("runner did not complete tool verification")
			}
		}()
	}
	wg.Wait()
}

type localSkillModel struct{}

func (*localSkillModel) Name() string { return "local-skill-test" }
func (*localSkillModel) GenerateContent(_ context.Context, req *model.LLMRequest, _ bool) iter.Seq2[*model.LLMResponse, error] {
	return func(yield func(*model.LLMResponse, error) bool) {
		root := ""
		results := map[string]map[string]any{}
		for _, c := range req.Contents {
			for _, p := range c.Parts {
				if c.Role == genai.RoleUser && p.Text != "" {
					root = p.Text
				}
				if p.FunctionResponse != nil {
					results[p.FunctionResponse.ID] = p.FunctionResponse.Response
				}
			}
		}
		var prompt strings.Builder
		for _, p := range req.Config.SystemInstruction.Parts {
			prompt.WriteString(p.Text)
		}
		if !strings.Contains(prompt.String(), "session "+root) || strings.Contains(prompt.String(), "bundled shared") || strings.Contains(prompt.String(), "not load_skill") {
			yield(nil, fmt.Errorf("wrong skill catalog or conflicting instructions for %s", root))
			return
		}
		if len(results) == 0 {
			yield(&model.LLMResponse{Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{
				{FunctionCall: &genai.FunctionCall{ID: "list", Name: "list_skills", Args: map[string]any{}}},
				{FunctionCall: &genai.FunctionCall{ID: "local", Name: "load_skill", Args: map[string]any{"name": "shared"}}},
				{FunctionCall: &genai.FunctionCall{ID: "resource", Name: "load_skill_resource", Args: map[string]any{"skill_name": "shared", "resource_path": "references/info.md"}}},
				{FunctionCall: &genai.FunctionCall{ID: "builtin", Name: "load_skill", Args: map[string]any{"name": "bundled"}}},
			}}}, nil)
			return
		}
		for id, want := range map[string]string{"list": "session " + root, "local": "body:" + root, "resource": "resource:" + root, "builtin": "BUNDLED_ONLY_BODY"} {
			if !strings.Contains(fmt.Sprint(results[id]), want) {
				yield(nil, fmt.Errorf("%s: got %v, want %s", id, results[id], want))
				return
			}
		}
		if strings.Count(fmt.Sprint(results["list"]), "\nshared\n") != 1 {
			yield(nil, fmt.Errorf("duplicate skill listing: %v", results["list"]))
			return
		}
		yield(&model.LLMResponse{Content: genai.NewContentFromText("verified", genai.RoleModel), TurnComplete: true}, nil)
	}
}

func TestLocalSkillSourceRespectsRootsAndRefresh(t *testing.T) {
	home, first, second := t.TempDir(), t.TempDir(), t.TempDir()
	for _, item := range []struct{ root, relative, marker string }{
		{home, ".codex/skills/.system/ignored-codex-sys", "codex-system-ignored"},
		{home, ".codex/skills/shared", "codex-user"},
		{home, ".agents/skills/shared", "user-agents"},
		{home, ".tuka/skills/shared", "user-tuka"},
		{first, ".tuka/skills/shared", "first"},
		{second, ".codex/skills/shared", "second"},
	} {
		p := filepath.Join(item.root, item.relative, "SKILL.md")
		if err := os.MkdirAll(filepath.Dir(p), 0700); err != nil {
			t.Fatal(err)
		}
		name := filepath.Base(item.relative)
		if err := os.WriteFile(p, []byte("---\nname: "+name+"\ndescription: "+item.marker+"\n---\n"+item.marker), 0600); err != nil {
			t.Fatal(err)
		}
	}
	src := (workspace.Loader{Home: home, Fallback: first}).SkillSource(nil)
	if _, err := src.LoadFrontmatter(context.Background(), "ignored-codex-sys"); err == nil {
		t.Fatal("~/.codex/skills/.system must be ignored")
	}
	for _, tc := range []struct {
		name  string
		roots any
		want  string
	}{
		{"default-workspace", nil, "first"},
		{"last-root-wins", []string{first, second}, "second"},
		{"restored-state", []any{second, first}, "first"},
		{"user-skills", []string{t.TempDir()}, "user-tuka"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			ctx := newTestAgentContext(tc.name)
			if tc.roots != nil {
				ctx.state[workspace.RootsKey] = tc.roots
			}
			fm, err := src.LoadFrontmatter(ctx, "shared")
			if err != nil || fm.Description != tc.want {
				t.Fatalf("expected %s, got %v, %v", tc.want, fm, err)
			}
		})
	}
	// Removing a skill takes effect on the next lookup without recreating Source.
	if err := os.Remove(filepath.Join(first, ".tuka/skills/shared/SKILL.md")); err != nil {
		t.Fatal(err)
	}
	fm, err := src.LoadFrontmatter(context.Background(), "shared")
	if err != nil || fm.Description != "user-tuka" {
		t.Fatalf("deleted skill stayed cached: %v, %v", fm, err)
	}
	// A vanished bound workspace must not silently switch to the fallback root.
	ctx := newTestAgentContext("missing-workspace")
	ctx.state[workspace.RootsKey] = []string{filepath.Join(second, "missing")}
	if _, err := src.ListFrontmatters(ctx); err == nil {
		t.Fatal("missing bound root was ignored")
	}
}
