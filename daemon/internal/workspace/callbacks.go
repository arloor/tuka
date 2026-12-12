package workspace

import (
	"path/filepath"
	"slices"
	"strings"

	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/genai"
)

func (l Loader) BeforeModel(ctx agent.Context, req *model.LLMRequest) (*model.LLMResponse, error) {
	roots := SessionRoots(ctx.ReadonlyState(), l.Fallback)
	// Never silently fall back when a bound directory is moved or deleted.
	if _, err := NormalizeRoots(roots, l.Denied); err != nil {
		return nil, err
	}
	var prompt string
	if snap, ok := loadSessionSnapshot(ctx.ReadonlyState()); ok && slices.Equal(snap.Roots, roots) {
		prompt = snap.Prompt
	} else {
		prompt = l.Load(roots).Prompt()
	}
	if req.Config == nil {
		req.Config = &genai.GenerateContentConfig{}
	}
	if req.Config.SystemInstruction == nil {
		req.Config.SystemInstruction = genai.NewContentFromText(prompt, genai.RoleUser)
	} else {
		req.Config.SystemInstruction.Parts = append(req.Config.SystemInstruction.Parts, genai.NewPartFromText(prompt))
	}
	return nil, nil
}

// Resolve invocation arguments without changing process cwd or shared services.
func (l Loader) BeforeTool(ctx agent.Context, t tool.Tool, args map[string]any) (map[string]any, error) {
	roots := SessionRoots(ctx.ReadonlyState(), l.Fallback)
	if args == nil || len(roots) == 0 {
		return nil, nil
	}
	key := ""
	switch t.Name() {
	case "shell":
		key = "working_directory"
	case "Read", "Write", "Edit", "Grep", "Glob":
		key = "path"
	case "inspect_image":
		path, _ := args["path"].(string)
		if path == "" {
			return nil, nil
		}
		key = "path"
	default:
		return nil, nil
	}
	value, _ := args[key].(string)
	if value == "" && (t.Name() == "Read" || t.Name() == "Write" || t.Name() == "Edit") {
		return nil, nil
	}
	if l.Home != "" {
		switch {
		case value == "~":
			value = l.Home
			args[key] = value
		case strings.HasPrefix(value, "~/"):
			value = filepath.Join(l.Home, strings.TrimPrefix(value, "~/"))
			args[key] = value
		case strings.HasPrefix(value, `~\`):
			value = filepath.Join(l.Home, strings.TrimPrefix(value, `~\`))
			args[key] = value
		}
	}
	if !filepath.IsAbs(value) {
		args[key] = filepath.Join(roots[0], value)
	}
	return nil, nil
}
