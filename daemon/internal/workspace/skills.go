package workspace

import (
	"context"
	"fmt"
	"io"
	"io/fs"
	"os"
	"path/filepath"
	"slices"
	"sort"
	"strings"

	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/tool/skilltoolset/skill"
	"gopkg.in/yaml.v3"
)

// SkillSource overlays the current session's local skills on bundled
// skills. No session-specific catalog is stored on this shared source.
func (l Loader) SkillSource(fallback skill.Source) skill.Source {
	return &localSkillSource{loader: l, fallback: fallback}
}

type localSkillSource struct {
	loader   Loader
	fallback skill.Source
}

func (s *localSkillSource) catalog(ctx context.Context, useFrozen bool) ([]Skill, error) {
	roots := SessionRoots(nil, s.loader.Fallback)
	var state agent.ReadonlyContext
	if rc, ok := ctx.(agent.ReadonlyContext); ok {
		state = rc
		roots = SessionRoots(rc.ReadonlyState(), s.loader.Fallback)
	}
	if len(roots) > 0 {
		if _, err := NormalizeRoots(roots, s.loader.Denied); err != nil {
			return nil, err
		}
	}
	if useFrozen && state != nil {
		if snap, ok := loadSessionSnapshot(state.ReadonlyState()); ok && slices.Equal(snap.Roots, roots) {
			return snap.toSkills(), nil
		}
	}
	return s.loader.Load(roots).Skills, nil
}

func (s *localSkillSource) find(ctx context.Context, name string, useFrozen bool) (*Skill, error) {
	catalog, err := s.catalog(ctx, useFrozen)
	if err != nil {
		return nil, err
	}
	for _, sk := range catalog {
		if sk.Name == name {
			return &sk, nil
		}
	}
	if s.fallback == nil {
		return nil, fmt.Errorf("%w: %s", skill.ErrSkillNotFound, name)
	}
	return nil, nil
}

func (s *localSkillSource) ListFrontmatters(ctx context.Context) ([]*skill.Frontmatter, error) {
	catalog, err := s.catalog(ctx, true)
	if err != nil {
		return nil, err
	}
	byName := make(map[string]*skill.Frontmatter, len(catalog))
	if s.fallback != nil {
		items, err := s.fallback.ListFrontmatters(ctx)
		if err != nil {
			return nil, err
		}
		for _, fm := range items {
			byName[fm.Name] = fm
		}
	}
	for _, sk := range catalog {
		byName[sk.Name] = sk.frontmatter
	}
	result := make([]*skill.Frontmatter, 0, len(byName))
	for _, fm := range byName {
		result = append(result, fm)
	}
	sort.Slice(result, func(i, j int) bool { return result[i].Name < result[j].Name })
	return result, nil
}

func (s *localSkillSource) LoadFrontmatter(ctx context.Context, name string) (*skill.Frontmatter, error) {
	sk, err := s.find(ctx, name, true)
	if err != nil {
		return nil, err
	}
	if sk == nil {
		return s.fallback.LoadFrontmatter(ctx, name)
	}
	return sk.frontmatter, nil
}

func (s *localSkillSource) LoadInstructions(ctx context.Context, name string) (string, error) {
	sk, err := s.find(ctx, name, false)
	if err != nil {
		return "", err
	}
	if sk == nil {
		return s.fallback.LoadInstructions(ctx, name)
	}
	file, err := s.openFile(*sk, "SKILL.md")
	if err != nil {
		return "", err
	}
	defer file.Close()
	data, err := io.ReadAll(file)
	if err != nil {
		return "", err
	}
	fm, body, err := parseLocalSkill(data)
	if err != nil {
		return "", err
	}
	if fm.Name != name {
		return "", fmt.Errorf("%w: skill name changed while loading %q", skill.ErrInvalidSkillName, name)
	}
	return strings.TrimSpace(body) + "\n\n---\nLocal skill directory (accessible via shell): `" + filepath.Dir(sk.Path) + "`\n", nil
}

func (s *localSkillSource) LoadResource(ctx context.Context, name, resourcePath string) (io.ReadCloser, error) {
	sk, err := s.find(ctx, name, false)
	if err != nil {
		return nil, err
	}
	if sk == nil {
		return s.fallback.LoadResource(ctx, name, resourcePath)
	}
	if !validSkillResourcePath(resourcePath) {
		return nil, fmt.Errorf("%w: %q", skill.ErrInvalidResourcePath, resourcePath)
	}
	return s.openFile(*sk, resourcePath)
}

func (s *localSkillSource) ListResources(ctx context.Context, name, subpath string) ([]string, error) {
	sk, err := s.find(ctx, name, false)
	if err != nil {
		return nil, err
	}
	if sk == nil {
		return s.fallback.ListResources(ctx, name, subpath)
	}
	targets := []string{"references", "scripts", "assets"}
	if subpath != "" && subpath != "." {
		if !validSkillResourcePath(subpath) {
			return nil, fmt.Errorf("%w: %q", skill.ErrInvalidResourcePath, subpath)
		}
		targets = []string{subpath}
	}
	root, err := filepath.EvalSymlinks(filepath.Dir(sk.Path))
	if err != nil {
		return nil, err
	}
	var result []string
	for _, target := range targets {
		err := filepath.WalkDir(filepath.Join(root, filepath.FromSlash(target)), func(p string, entry fs.DirEntry, err error) error {
			if os.IsNotExist(err) && (subpath == "" || subpath == ".") {
				return nil
			}
			if err != nil {
				return err
			}
			if entry.IsDir() {
				return nil
			}
			rel, err := filepath.Rel(root, p)
			if err != nil {
				return err
			}
			rel = filepath.ToSlash(rel)
			file, err := s.openFile(*sk, rel)
			if err != nil {
				return err
			}
			file.Close()
			result = append(result, rel)
			return nil
		})
		if os.IsNotExist(err) {
			return nil, fmt.Errorf("%w: %s", skill.ErrResourceNotFound, subpath)
		}
		if err != nil {
			return nil, err
		}
	}
	sort.Strings(result)
	return result, nil
}

func validSkillResourcePath(p string) bool {
	if !fs.ValidPath(p) || strings.Contains(p, "\\") {
		return false
	}
	switch strings.SplitN(p, "/", 2)[0] {
	case "references", "scripts", "assets":
		return true
	}
	return false
}

// Skill directory symlinks are supported; individual files must still resolve
// within that directory and outside the application's protected directories.
func (s *localSkillSource) openFile(sk Skill, relative string) (*os.File, error) {
	root, err := filepath.EvalSymlinks(filepath.Dir(sk.Path))
	if err != nil {
		return nil, err
	}
	resolved, err := filepath.EvalSymlinks(filepath.Join(root, filepath.FromSlash(relative)))
	if os.IsNotExist(err) {
		return nil, fmt.Errorf("%w: %s", skill.ErrResourceNotFound, relative)
	}
	if err != nil {
		return nil, err
	}
	if !Within(root, resolved) {
		return nil, fmt.Errorf("%w: %s escapes skill directory", skill.ErrInvalidResourcePath, relative)
	}
	for _, denied := range s.loader.Denied {
		if Within(denied, resolved) {
			return nil, fmt.Errorf("%w: protected application directory", fs.ErrPermission)
		}
	}
	info, err := os.Stat(resolved)
	if err != nil {
		return nil, err
	}
	if !info.Mode().IsRegular() {
		return nil, fmt.Errorf("%w: %s is not a regular file", skill.ErrInvalidResourcePath, relative)
	}
	return os.Open(resolved)
}

// Local skills can have extensions such as version and argument-hint. Retain
// ADK's validation and allowed-tools parsing without rejecting unrelated keys.
// Discovery supplies only the first 64 KiB; loading supplies the complete file.
func parseLocalSkill(data []byte) (*skill.Frontmatter, string, error) {
	normalized := strings.ReplaceAll(string(data), "\r\n", "\n")
	if !strings.HasPrefix(normalized, "---\n") {
		return nil, "", fmt.Errorf("%w: missing YAML frontmatter", skill.ErrInvalidFrontmatter)
	}
	end := strings.Index(normalized[4:], "\n---\n")
	if end < 0 {
		return nil, "", fmt.Errorf("%w: missing closing frontmatter separator", skill.ErrInvalidFrontmatter)
	}
	var header map[string]yaml.Node
	if err := yaml.Unmarshal([]byte(normalized[4:4+end]), &header); err != nil {
		return nil, "", fmt.Errorf("%w: %v", skill.ErrInvalidFrontmatter, err)
	}
	for key := range header {
		switch key {
		case "name", "description", "license", "compatibility", "metadata", "allowed-tools":
		default:
			delete(header, key)
		}
	}
	// ADK exposes metadata as map[string]string, while local skills may use
	// structured extension values (for example requires: {bins: [lark-cli]}).
	// Preserve those values as YAML text rather than rejecting the whole skill.
	if metadata, ok := header["metadata"]; ok && metadata.Kind == yaml.MappingNode {
		for i := 1; i < len(metadata.Content); i += 2 {
			value := metadata.Content[i]
			if value.Kind == yaml.ScalarNode {
				continue
			}
			encoded, err := yaml.Marshal(value)
			if err != nil {
				return nil, "", fmt.Errorf("%w: %v", skill.ErrInvalidFrontmatter, err)
			}
			metadata.Content[i] = &yaml.Node{Kind: yaml.ScalarNode, Tag: "!!str", Value: strings.TrimSpace(string(encoded))}
		}
		header["metadata"] = metadata
	}
	encoded, err := yaml.Marshal(header)
	if err != nil {
		return nil, "", fmt.Errorf("%w: %v", skill.ErrInvalidFrontmatter, err)
	}
	fm, _, err := skill.ParseBytes([]byte("---\n" + string(encoded) + "---\n"))
	if err != nil {
		return nil, "", fmt.Errorf("%w: %v", skill.ErrInvalidFrontmatter, err)
	}
	return fm, normalized[4+end+len("\n---\n"):], nil
}
