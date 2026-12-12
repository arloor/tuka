package workspace

import (
	"encoding/json"
	"fmt"
	"maps"
	"slices"
	"strings"

	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/plugin"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tool/skilltoolset/skill"
	"google.golang.org/genai"
)

const (
	contextSnapshotKey  = "_tukeWorkspaceContextV1"
	snapshotMetadataKey = "tuke_workspace_snapshot"
)

type contextSnapshot struct {
	Roots          []string        `json:"roots"`
	CompactionMark string          `json:"compactionMark,omitempty"`
	Prompt         string          `json:"prompt"`
	Skills         []snapshotSkill `json:"skills"`
}

type snapshotSkill struct {
	Name          string            `json:"name"`
	Description   string            `json:"description"`
	Path          string            `json:"path"`
	License       string            `json:"license,omitempty"`
	Compatibility string            `json:"compatibility,omitempty"`
	AllowedTools  []string          `json:"allowedTools,omitempty"`
	Metadata      map[string]string `json:"metadata,omitempty"`
}

// IsSnapshot reports whether event is an internal workspace-context snapshot
// metadata event that should stay hidden from chat timelines and activity counters.
func IsSnapshot(event *session.Event) bool {
	if event == nil {
		return false
	}
	_, ok := event.CustomMetadata[snapshotMetadataKey]
	return ok || strings.HasPrefix(event.InvocationID, "metadata-workspace-")
}

// Plugin freezes each session's workspace instructions (AGENTS.md / TUKA.md) and
// local skill catalog on first run, refreshing only when bound workspace roots
// change or after a context compaction event. Keeping SystemInstruction frozen
// across turns prevents external file or skill edits from invalidating Prompt Cache.
func (l Loader) Plugin(sessions session.Service) (*plugin.Plugin, error) {
	return plugin.New(plugin.Config{
		Name: "tuke_workspace_snapshot",
		BeforeRunCallback: func(ctx agent.InvocationContext) (*genai.Content, error) {
			return l.ensureSessionSnapshot(ctx, sessions)
		},
	})
}

func (l Loader) ensureSessionSnapshot(ctx agent.InvocationContext, sessions session.Service) (*genai.Content, error) {
	if ctx == nil || sessions == nil {
		return nil, nil
	}
	sess := ctx.Session()
	if sess == nil {
		return nil, nil
	}
	roots := SessionRoots(sess.State(), l.Fallback)
	if len(roots) > 0 {
		// Never silently fall back when a bound directory is moved or deleted.
		if _, err := NormalizeRoots(roots, l.Denied); err != nil {
			return nil, err
		}
	}
	mark := compactionMark(sess.Events())
	if existing, ok := loadSessionSnapshot(sess.State()); ok &&
		slices.Equal(existing.Roots, roots) && existing.CompactionMark == mark {
		return nil, nil
	}
	loaded := l.Load(roots)
	snap := makeContextSnapshot(roots, mark, loaded)
	raw, err := json.Marshal(snap)
	if err != nil {
		return nil, err
	}
	event := session.NewEvent(ctx, "metadata-workspace-"+ctx.InvocationID())
	event.Author = "system"
	if ctx.Agent() != nil && ctx.Agent().Name() != "" {
		event.Author = ctx.Agent().Name()
	}
	event.Actions.StateDelta = map[string]any{contextSnapshotKey: string(raw)}
	event.CustomMetadata = map[string]any{snapshotMetadataKey: ctx.InvocationID()}
	if err := sessions.AppendEvent(ctx, sess, event); err != nil {
		return nil, err
	}
	return nil, nil
}

func compactionMark(events session.Events) string {
	if events == nil {
		return ""
	}
	count := 0
	lastID := ""
	for e := range events.All() {
		if e != nil && e.Actions.Compaction != nil {
			count++
			lastID = e.ID
		}
	}
	if count == 0 {
		return ""
	}
	return fmt.Sprintf("%d:%s", count, lastID)
}

func makeContextSnapshot(roots []string, mark string, loaded Context) contextSnapshot {
	skills := make([]snapshotSkill, 0, len(loaded.Skills))
	for _, sk := range loaded.Skills {
		item := snapshotSkill{
			Name:        sk.Name,
			Description: sk.Description,
			Path:        sk.Path,
		}
		if sk.frontmatter != nil {
			item.License = sk.frontmatter.License
			item.Compatibility = sk.frontmatter.Compatibility
			item.AllowedTools = slices.Clone(sk.frontmatter.AllowedTools)
			if len(sk.frontmatter.Metadata) > 0 {
				item.Metadata = maps.Clone(sk.frontmatter.Metadata)
			}
		}
		skills = append(skills, item)
	}
	return contextSnapshot{
		Roots:          slices.Clone(roots),
		CompactionMark: mark,
		Prompt:         loaded.Prompt(),
		Skills:         skills,
	}
}

func loadSessionSnapshot(state session.ReadonlyState) (contextSnapshot, bool) {
	if state == nil {
		return contextSnapshot{}, false
	}
	value, err := state.Get(contextSnapshotKey)
	if err != nil || value == nil {
		return contextSnapshot{}, false
	}
	raw, ok := value.(string)
	if !ok || strings.TrimSpace(raw) == "" {
		return contextSnapshot{}, false
	}
	var snap contextSnapshot
	if err := json.Unmarshal([]byte(raw), &snap); err != nil {
		return contextSnapshot{}, false
	}
	return snap, true
}

func (s contextSnapshot) toSkills() []Skill {
	out := make([]Skill, 0, len(s.Skills))
	for _, item := range s.Skills {
		fm := &skill.Frontmatter{
			Name:          item.Name,
			Description:   item.Description,
			License:       item.License,
			Compatibility: item.Compatibility,
			AllowedTools:  slices.Clone(item.AllowedTools),
		}
		if len(item.Metadata) > 0 {
			fm.Metadata = maps.Clone(item.Metadata)
		}
		out = append(out, Skill{
			Name:        item.Name,
			Description: item.Description,
			Path:        item.Path,
			frontmatter: fm,
		})
	}
	return out
}
