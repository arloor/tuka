package workspace

import (
	"fmt"
	"io"
	"os"
	"path/filepath"
	"sort"
	"strings"

	"google.golang.org/adk/v2/tool/skilltoolset/skill"
)

type Instruction struct {
	Path    string `json:"path"`
	Scope   string `json:"scope"`
	Content string `json:"-"`
}
type Skill struct {
	Name        string `json:"name"`
	Description string `json:"description"`
	Path        string `json:"path"`
	frontmatter *skill.Frontmatter
}
type Context struct {
	Roots        []string      `json:"roots"`
	Instructions []Instruction `json:"instructions"`
	Skills       []Skill       `json:"skills"`
	Warnings     []string      `json:"warnings"`
}
type Loader struct {
	Home     string
	Fallback string
	Denied   []string
}

// Read only bounded, regular files, including after symlink resolution.
func (l Loader) read(path string, metadataOnly bool) ([]byte, string, error) {
	resolved, err := filepath.EvalSymlinks(path)
	if err != nil {
		return nil, "", err
	}
	for _, dir := range l.Denied {
		if Within(dir, resolved) {
			return nil, "", fmt.Errorf("protected application directory")
		}
	}
	info, err := os.Stat(resolved)
	if err != nil {
		return nil, "", err
	}
	if !info.Mode().IsRegular() {
		return nil, "", fmt.Errorf("context file must be regular")
	}
	f, err := os.Open(resolved)
	if err != nil {
		return nil, "", err
	}
	defer f.Close()
	info, err = f.Stat()
	if err != nil {
		return nil, "", err
	}
	if !info.Mode().IsRegular() || (!metadataOnly && info.Size() > 64<<10) {
		return nil, "", fmt.Errorf("context file must be a regular file smaller than 64 KiB")
	}
	data, err := io.ReadAll(io.LimitReader(f, (64<<10)+1))
	if !metadataOnly && len(data) > 64<<10 {
		return nil, "", fmt.Errorf("context file exceeds 64 KiB")
	}
	return data, resolved, err
}

func (l Loader) Load(roots []string) Context {
	c := Context{Roots: roots, Instructions: []Instruction{}, Skills: []Skill{}, Warnings: []string{}}
	seen := map[string]bool{}
	seenResolved := map[string]bool{}
	instructionBytes := 0
	addInstruction := func(path, scope string) {
		if seen[path] {
			return
		}
		seen[path] = true
		data, resolved, err := l.read(path, false)
		if os.IsNotExist(err) {
			return
		}
		if err != nil {
			c.Warnings = append(c.Warnings, path+": "+err.Error())
			return
		}
		if seenResolved[resolved] {
			return
		}
		seenResolved[resolved] = true
		if instructionBytes+len(data) > 256<<10 {
			c.Warnings = append(c.Warnings, "instruction context limit exceeded: "+path)
			return
		}
		instructionBytes += len(data)
		c.Instructions = append(c.Instructions, Instruction{Path: path, Scope: scope, Content: string(data)})
	}
	skillDirs := []string{}
	if l.Home != "" {
		addInstruction(filepath.Join(l.Home, ".agents", "AGENTS.md"), "user")
		addInstruction(filepath.Join(l.Home, ".tuka", "TUKA.md"), "user")
		for _, name := range []string{".codex", ".agents", ".tuka"} {
			// Skip ~/.codex/skills/.system: those are Codex CLI internal skills
			// auto-refreshed on CLI updates and would mutate live Tuka prompts.
			if name != ".codex" {
				skillDirs = append(skillDirs, filepath.Join(l.Home, name, "skills", ".system"))
			}
			skillDirs = append(skillDirs, filepath.Join(l.Home, name, "skills"))
		}
	}
	for _, root := range roots {
		ancestors := []string{}
		for dir := root; ; dir = filepath.Dir(dir) {
			ancestors = append(ancestors, dir)
			if filepath.Dir(dir) == dir {
				break
			}
		}
		for i := len(ancestors) - 1; i >= 0; i-- {
			dir := ancestors[i]
			addInstruction(filepath.Join(dir, "AGENTS.md"), dir)
			addInstruction(filepath.Join(dir, "TUKA.md"), dir)
			addInstruction(filepath.Join(dir, ".tuka", "TUKA.md"), dir)
		}
		for _, name := range []string{".codex", ".agents", ".tuka"} {
			skillDirs = append(skillDirs, filepath.Join(root, name, "skills"))
		}
	}
	// Later sources override names: project > user, .tuka > .agents > .codex.
	skills := map[string]Skill{}
	for _, dir := range skillDirs {
		entries, err := os.ReadDir(dir)
		if err != nil {
			if !os.IsNotExist(err) {
				c.Warnings = append(c.Warnings, dir+": "+err.Error())
			}
			continue
		}
		for _, entry := range entries {
			if strings.HasPrefix(entry.Name(), ".") {
				continue
			}
			path := filepath.Join(dir, entry.Name(), "SKILL.md")
			data, _, err := l.read(path, true)
			if os.IsNotExist(err) {
				continue
			}
			if err != nil {
				c.Warnings = append(c.Warnings, path+": "+err.Error())
				continue
			}
			fm, _, err := parseLocalSkill(data)
			if err != nil {
				c.Warnings = append(c.Warnings, path+": "+err.Error())
				continue
			}
			sk := Skill{Name: fm.Name, Description: fm.Description, Path: path, frontmatter: fm}
			skills[sk.Name] = sk
		}
	}
	names := make([]string, 0, len(skills))
	for name := range skills {
		names = append(names, name)
	}
	sort.Strings(names)
	for _, name := range names {
		if len(c.Skills) >= 256 {
			c.Warnings = append(c.Warnings, "Skill catalog limited to 256 entries")
			break
		}
		c.Skills = append(c.Skills, skills[name])
	}
	return c
}

func (c Context) Prompt() string {
	var b strings.Builder
	b.WriteString("\n\n## Local coding workspace\n")
	if len(c.Roots) > 0 {
		fmt.Fprintf(&b, "Default working directory (cwd): %s\n", c.Roots[0])
		if len(c.Roots) > 1 {
			b.WriteString("\nAdditional project directories (use absolute paths):\n")
			for _, root := range c.Roots[1:] {
				fmt.Fprintf(&b, "- %s\n", root)
			}
		}
		b.WriteString("Relative file paths and shell working directories resolve against cwd only.\n")
		b.WriteString("These directories are task context, not a write allowlist.\n")
	}
	b.WriteString("Before editing a subdirectory, check for local AGENTS.md / TUKA.md / .tuka/TUKA.md (deeper scope wins; TUKA.md overrides AGENTS.md; user request takes precedence).\n")
	for _, rule := range c.Instructions {
		fmt.Fprintf(&b, "\n### Instructions: %s (scope: %s)\n%s\n", rule.Path, rule.Scope, rule.Content)
	}
	for _, warning := range c.Warnings {
		fmt.Fprintf(&b, "\nContext warning: %s\n", warning)
	}
	return b.String()
}
