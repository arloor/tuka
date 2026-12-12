package workspace_test

import (
	"context"
	"database/sql"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"testing"

	"github.com/arloor/tuka/daemon/internal/workspace"
	"github.com/glebarez/sqlite"
)

func TestContextScopePrecedenceAndProgressiveSkills(t *testing.T) {
	base := t.TempDir()
	home := filepath.Join(base, "home")
	root := filepath.Join(base, "repo")
	second := filepath.Join(base, "second")
	files := map[string]string{
		filepath.Join(home, ".codex", "AGENTS.md"):                             "codex-user-rule",
		filepath.Join(home, ".codex", "skills", ".system", "core", "SKILL.md"): "---\nname: core\ndescription: codex system skill\n---\n" + strings.Repeat("BODY_CANARY", 10000),
		filepath.Join(home, ".codex", "skills", "custom", "SKILL.md"):          "---\nname: custom\ndescription: large skill body\n---\n" + strings.Repeat("BODY_CANARY", 10000),
		filepath.Join(home, ".agents", "AGENTS.md"):                            "user-rule",
		filepath.Join(home, ".tuka", "TUKA.md"):                                "tuka-user-rule",
		filepath.Join(home, ".tuka", "skills", ".system", "sys", "SKILL.md"):   "---\nname: sys\ndescription: tuka system skill\n---\nTUKA_SYS_BODY",
		filepath.Join(home, ".tuka", "skills", "deploy", "SKILL.md"):           "---\nname: deploy\ndescription: tuka user deploy\n---\nTUKA_USER_SKILL_BODY",
		filepath.Join(home, ".agents", "skills", "deploy", "SKILL.md"):         "---\nname: deploy\ndescription: agents user deploy\n---\nAGENTS_USER_SKILL_BODY",
		filepath.Join(base, "AGENTS.md"):                                       "parent-rule",
		filepath.Join(base, "TUKA.md"):                                         "parent-tuka-rule",
		filepath.Join(base, ".tuka", "TUKA.md"):                                "parent-dot-tuka-rule",
		filepath.Join(root, "AGENTS.md"):                                       "repo-rule",
		filepath.Join(root, "TUKA.md"):                                         "repo-tuka-rule",
		filepath.Join(root, ".tuka", "TUKA.md"):                                "repo-dot-tuka-rule",
		filepath.Join(root, "sub", "AGENTS.md"):                                "nested-rule",
		filepath.Join(root, "sub", "TUKA.md"):                                  "nested-tuka-rule",
		filepath.Join(root, "sub", ".tuka", "TUKA.md"):                         "nested-dot-tuka-rule",
		filepath.Join(second, "AGENTS.md"):                                     "second-rule",
		filepath.Join(home, ".agents", "skills", "build", "SKILL.md"):          "---\nname: build\ndescription: user build\n---\nSECRET_SKILL_BODY",
		filepath.Join(root, ".agents", "skills", "build", "SKILL.md"):          "---\nname: build\ndescription: project agents build\n---\nPROJECT_SKILL_BODY",
		filepath.Join(root, ".tuka", "skills", "build", "SKILL.md"):            "---\nname: build\ndescription: project tuka build\n---\nPROJECT_TUKA_SKILL_BODY",
		filepath.Join(root, ".agents", "skills", "broken", "SKILL.md"):         "not a skill",
	}
	for path, data := range files {
		if err := os.MkdirAll(filepath.Dir(path), 0700); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(path, []byte(data), 0600); err != nil {
			t.Fatal(err)
		}
	}
	loader := workspace.Loader{Home: home}
	c := loader.Load([]string{root, second})
	prompt := c.Prompt()
	for _, text := range []string{
		"Default working directory (cwd): " + root + "\n",
		"Additional project directories (use absolute paths):\n- " + second + "\n",
		"Relative file paths and shell working directories resolve against cwd only.",
		"These directories are task context, not a write allowlist.",
	} {
		if !strings.Contains(prompt, text) {
			t.Errorf("workspace prompt missing %q", text)
		}
	}
	orderedRules := []string{
		"user-rule",
		"tuka-user-rule",
		"parent-rule",
		"parent-tuka-rule",
		"parent-dot-tuka-rule",
		"repo-rule",
		"repo-tuka-rule",
		"repo-dot-tuka-rule",
		"second-rule",
	}
	lastIdx := -1
	for _, text := range orderedRules {
		idx := strings.Index(prompt, text)
		if idx < 0 {
			t.Fatalf("missing %s", text)
		}
		if idx <= lastIdx {
			t.Fatalf("rule %s appeared out of precedence order in prompt", text)
		}
		lastIdx = idx
	}
	for _, text := range []string{
		"codex-user-rule",
		"nested-rule",
		"nested-tuka-rule",
		"nested-dot-tuka-rule",
		"SECRET_SKILL_BODY",
		"PROJECT_SKILL_BODY",
		"PROJECT_TUKA_SKILL_BODY",
		"TUKA_USER_SKILL_BODY",
		"AGENTS_USER_SKILL_BODY",
		"TUKA_SYS_BODY",
		"BODY_CANARY",
	} {
		if strings.Contains(prompt, text) {
			t.Fatalf("unexpectedly loaded %s", text)
		}
	}
	if len(c.Skills) != 4 ||
		c.Skills[0].Name != "build" || c.Skills[0].Description != "project tuka build" ||
		c.Skills[1].Name != "custom" || c.Skills[1].Description != "large skill body" ||
		c.Skills[2].Name != "deploy" || c.Skills[2].Description != "tuka user deploy" ||
		c.Skills[3].Name != "sys" || c.Skills[3].Description != "tuka system skill" {
		t.Fatalf("skills: %#v", c.Skills)
	}
	for _, parentRule := range []string{"parent-rule", "parent-tuka-rule", "parent-dot-tuka-rule"} {
		if strings.Count(prompt, parentRule) != 1 {
			t.Fatalf("duplicate ancestor rule: %s", parentRule)
		}
	}
	if len(c.Warnings) != 1 {
		t.Fatalf("warnings: %v", c.Warnings)
	}
	if err := os.WriteFile(filepath.Join(root, "AGENTS.md"), []byte("updated-rule"), 0600); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(root, ".tuka", "TUKA.md"), []byte("updated-tuka-rule"), 0600); err != nil {
		t.Fatal(err)
	}
	reloaded := loader.Load([]string{root}).Prompt()
	if !strings.Contains(reloaded, "updated-rule") || !strings.Contains(reloaded, "updated-tuka-rule") {
		t.Fatal("context not refreshed")
	}
}

func TestContextDeduplicatesSymlinkedAndHomeAncestorTukaInstructions(t *testing.T) {
	home := t.TempDir()
	root := filepath.Join(home, "workspace", "app")
	agentsRule := filepath.Join(home, ".agents", "AGENTS.md")
	tukaRule := filepath.Join(home, ".tuka", "TUKA.md")
	for _, dir := range []string{filepath.Dir(agentsRule), filepath.Dir(tukaRule), root} {
		if err := os.MkdirAll(dir, 0700); err != nil {
			t.Fatal(err)
		}
	}
	if err := os.WriteFile(agentsRule, []byte("shared-user-rule"), 0600); err != nil {
		t.Fatal(err)
	}
	// Symlink ~/.tuka/TUKA.md -> ~/.agents/AGENTS.md should not inject duplicate content.
	if err := os.Symlink(agentsRule, tukaRule); err != nil {
		if runtime.GOOS == "windows" {
			t.Skipf("symlink creation requires elevated privileges on Windows: %v", err)
		}
		t.Fatal(err)
	}
	resolvedRoot, err := filepath.EvalSymlinks(root)
	if err != nil {
		t.Fatal(err)
	}
	c := (workspace.Loader{Home: home}).Load([]string{resolvedRoot})
	if len(c.Instructions) != 1 || c.Instructions[0].Scope != "user" {
		t.Fatalf("expected deduplicated user instruction, got %#v", c.Instructions)
	}

	// Replace symlink with a distinct private ~/.tuka/TUKA.md; walking ancestors of a root
	// inside home must still keep ~/.tuka/TUKA.md loaded only once at user scope.
	if err := os.Remove(tukaRule); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(tukaRule, []byte("private-tuka-user-rule"), 0600); err != nil {
		t.Fatal(err)
	}
	c = (workspace.Loader{Home: home}).Load([]string{resolvedRoot})
	if len(c.Instructions) != 2 {
		t.Fatalf("expected 2 instructions (shared + private user), got %#v", c.Instructions)
	}
	if c.Instructions[0].Scope != "user" || c.Instructions[1].Scope != "user" {
		t.Fatalf("unexpected scopes: %#v", c.Instructions)
	}
	if strings.Count(c.Prompt(), "private-tuka-user-rule") != 1 {
		t.Fatalf("private user rule duplicated in prompt: %s", c.Prompt())
	}

	// Symlinked skill directory under ~/.tuka/skills/ should be discovered cleanly.
	externalSkillDir := filepath.Join(t.TempDir(), "mac-computer-use")
	if err := os.MkdirAll(externalSkillDir, 0700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(externalSkillDir, "SKILL.md"), []byte("---\nname: mac-computer-use\ndescription: macOS controller\n---\nBODY"), 0600); err != nil {
		t.Fatal(err)
	}
	tukaSkillsDir := filepath.Join(home, ".tuka", "skills")
	if err := os.MkdirAll(tukaSkillsDir, 0700); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(externalSkillDir, filepath.Join(tukaSkillsDir, "mac-computer-use")); err != nil {
		t.Fatal(err)
	}
	c = (workspace.Loader{Home: home}).Load([]string{resolvedRoot})
	if len(c.Skills) != 1 || c.Skills[0].Name != "mac-computer-use" || c.Skills[0].Description != "macOS controller" {
		t.Fatalf("expected symlinked ~/.tuka/skills entry, got %#v (warnings: %v)", c.Skills, c.Warnings)
	}
}

func TestContextRejectsProtectedSymlinkAndOversizedRules(t *testing.T) {
	root := t.TempDir()
	denied := t.TempDir()
	secret := filepath.Join(denied, "secret")
	if err := os.WriteFile(secret, []byte("DO_NOT_LOAD"), 0600); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(secret, filepath.Join(root, "AGENTS.md")); err != nil {
		if runtime.GOOS == "windows" {
			t.Logf("skipping protected symlink sub-check on Windows without symlink privilege: %v", err)
		} else {
			t.Fatal(err)
		}
	} else {
		c := (workspace.Loader{Denied: []string{denied}}).Load([]string{root})
		if strings.Contains(c.Prompt(), "DO_NOT_LOAD") || len(c.Warnings) == 0 {
			t.Fatalf("protected context: %#v", c)
		}
		if err := os.Remove(filepath.Join(root, "AGENTS.md")); err != nil {
			t.Fatal(err)
		}
	}
	if err := os.WriteFile(filepath.Join(root, "AGENTS.md"), []byte(strings.Repeat("x", 65<<10)), 0600); err != nil {
		t.Fatal(err)
	}
	c := (workspace.Loader{}).Load([]string{root})
	if len(c.Instructions) != 0 || len(c.Warnings) == 0 {
		t.Fatal("oversized instructions accepted")
	}
}

func TestProjectsPersistValidateAndIsolateOwners(t *testing.T) {
	ctx := context.Background()
	path := filepath.Join(t.TempDir(), "projects.db")
	db, err := sql.Open(sqlite.DriverName, path)
	if err != nil {
		t.Fatal(err)
	}
	denied := t.TempDir()
	root := t.TempDir()
	second := t.TempDir()
	store, err := workspace.NewStore(ctx, db, []string{denied})
	if err != nil {
		t.Fatal(err)
	}
	p, err := store.Save(ctx, "alice", "", "Client + Server", []string{root, second, root})
	if err != nil {
		t.Fatal(err)
	}
	if len(p.Roots) != 2 {
		t.Fatal("roots not deduplicated")
	}
	if _, err := store.Get(ctx, "bob", p.ID); err != sql.ErrNoRows {
		t.Fatalf("other owner: %v", err)
	}
	if _, err := store.Save(ctx, "bob", p.ID, "stolen", []string{root}); err != sql.ErrNoRows {
		t.Fatalf("other owner update: %v", err)
	}
	for _, roots := range [][]string{nil, {"relative"}, {denied}, {filepath.Join(root, "missing")}} {
		if _, err := store.Save(ctx, "alice", "", "invalid", roots); err == nil {
			t.Fatalf("accepted invalid roots: %v", roots)
		}
	}
	if err := db.Close(); err != nil {
		t.Fatal(err)
	}
	db, err = sql.Open(sqlite.DriverName, path)
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	store, err = workspace.NewStore(ctx, db, []string{denied})
	if err != nil {
		t.Fatal(err)
	}
	restored, err := store.Get(ctx, "alice", p.ID)
	if err != nil {
		t.Fatal(err)
	}
	if restored.Name != p.Name || len(restored.Roots) != 2 {
		t.Fatalf("restored %#v", restored)
	}
}

func TestProjectSaveDerivesNameFromPrimaryRootWhenOmitted(t *testing.T) {
	ctx := context.Background()
	db, err := sql.Open(sqlite.DriverName, filepath.Join(t.TempDir(), "projects_autoname.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	store, err := workspace.NewStore(ctx, db, nil)
	if err != nil {
		t.Fatal(err)
	}
	namedRoot := filepath.Join(t.TempDir(), "my-awesome-repo")
	secondRoot := filepath.Join(t.TempDir(), "shared-lib")
	for _, dir := range []string{namedRoot, secondRoot} {
		if err := os.MkdirAll(dir, 0700); err != nil {
			t.Fatal(err)
		}
	}
	p, err := store.Save(ctx, "alice", "", "   ", []string{namedRoot, secondRoot})
	if err != nil {
		t.Fatalf("save with empty name failed: %v", err)
	}
	if p.Name != "my-awesome-repo" {
		t.Fatalf("got auto-derived name %q, want %q", p.Name, "my-awesome-repo")
	}
	updated, err := store.Save(ctx, "alice", p.ID, "", []string{secondRoot, namedRoot})
	if err != nil {
		t.Fatalf("update with empty name failed: %v", err)
	}
	if updated.Name != "shared-lib" {
		t.Fatalf("got updated auto-derived name %q, want %q", updated.Name, "shared-lib")
	}
	if _, err := store.Save(ctx, "alice", "", strings.Repeat("a", 101), []string{namedRoot}); err == nil {
		t.Fatal("expected error for >100 rune project name")
	}
}
