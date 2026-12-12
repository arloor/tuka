package harness

import (
	"context"
	"errors"
	"fmt"
	"io"
	"os"
	"sort"
	"strings"
	"sync"

	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tool/skilltoolset"
	"google.golang.org/adk/v2/tool/skilltoolset/skill"
	"google.golang.org/adk/v2/tool/toolutils"
	"google.golang.org/genai"
)

// additionalToolsMetadataKey is the SKILL.md metadata key that names tools from
// SkillToolset.AdditionalTools, matching ADK Python's adk_additional_tools.
// Go frontmatter metadata is map[string]string, so the value is a comma- or
// whitespace-separated list rather than a YAML sequence.
const additionalToolsMetadataKey = "adk_additional_tools"

func loadBuiltinSkills(ctx context.Context, skillsDir string, required []string) (skill.Source, []string, error) {
	return loadBuiltinSkillsFiltered(ctx, skillsDir, required, nil)
}

func loadBuiltinSkillsFiltered(ctx context.Context, skillsDir string, required []string, excluded []string) (skill.Source, []string, error) {
	source := skill.NewFileSystemSource(os.DirFS(skillsDir))
	preloaded, _, err := skill.WithCompletePreloadSource(ctx, source)
	if err != nil {
		return nil, nil, fmt.Errorf("preload skills from %q: %w", skillsDir, err)
	}
	var effective skill.Source = preloaded
	if len(excluded) > 0 {
		excludeSet := make(map[string]struct{}, len(excluded))
		for _, name := range excluded {
			if cleaned := strings.TrimSpace(name); cleaned != "" {
				excludeSet[cleaned] = struct{}{}
			}
		}
		if len(excludeSet) > 0 {
			effective = &filteredSkillSource{inner: preloaded, excluded: excludeSet}
		}
	}
	for _, name := range required {
		if _, err := effective.LoadFrontmatter(ctx, name); err != nil {
			return nil, nil, fmt.Errorf("load required %s skill: %w", name, err)
		}
	}
	frontmatters, err := effective.ListFrontmatters(ctx)
	if err != nil {
		return nil, nil, fmt.Errorf("list built-in skills: %w", err)
	}
	names := make([]string, 0, len(frontmatters))
	for _, frontmatter := range frontmatters {
		names = append(names, frontmatter.Name)
	}
	sort.Strings(names)
	if len(names) == 0 {
		return nil, nil, nil
	}
	return effective, names, nil
}

type filteredSkillSource struct {
	inner    skill.Source
	excluded map[string]struct{}
}

func (s *filteredSkillSource) isExcluded(name string) bool {
	_, ok := s.excluded[strings.TrimSpace(name)]
	return ok
}

func (s *filteredSkillSource) ListFrontmatters(ctx context.Context) ([]*skill.Frontmatter, error) {
	all, err := s.inner.ListFrontmatters(ctx)
	if err != nil {
		return nil, err
	}
	filtered := make([]*skill.Frontmatter, 0, len(all))
	for _, fm := range all {
		if fm == nil || s.isExcluded(fm.Name) {
			continue
		}
		filtered = append(filtered, fm)
	}
	return filtered, nil
}

func (s *filteredSkillSource) LoadFrontmatter(ctx context.Context, name string) (*skill.Frontmatter, error) {
	if s.isExcluded(name) {
		return nil, skill.ErrSkillNotFound
	}
	return s.inner.LoadFrontmatter(ctx, name)
}

func (s *filteredSkillSource) LoadInstructions(ctx context.Context, name string) (string, error) {
	if s.isExcluded(name) {
		return "", skill.ErrSkillNotFound
	}
	return s.inner.LoadInstructions(ctx, name)
}

func (s *filteredSkillSource) ListResources(ctx context.Context, name, subDir string) ([]string, error) {
	if s.isExcluded(name) {
		return nil, skill.ErrSkillNotFound
	}
	return s.inner.ListResources(ctx, name, subDir)
}

func (s *filteredSkillSource) LoadResource(ctx context.Context, name, relPath string) (io.ReadCloser, error) {
	if s.isExcluded(name) {
		return nil, skill.ErrSkillNotFound
	}
	return s.inner.LoadResource(ctx, name, relPath)
}

const skillSystemInstruction = `技能按需渐进加载：仅当任务确实适用或用户指定时，先调用 load_skill(name="<SKILL_NAME>") 读取完整说明并简短告知用户，再按需用 load_skill_resource 读取 references/assets/scripts。勿把技能列表当成必做任务。`

func newSkillToolset(ctx context.Context, source skill.Source, additional []tool.Tool) (tool.Toolset, error) {
	result, err := skilltoolset.New(ctx, skilltoolset.Config{
		Source:            source,
		SystemInstruction: skillSystemInstruction,
	})
	if err != nil {
		return nil, fmt.Errorf("create skill toolset: %w", err)
	}
	return &skillToolset{
		inner:      result,
		source:     source,
		additional: indexAdditionalTools(additional),
	}, nil
}

// skillToolset wraps ADK's SkillToolset with Python-style additional tools.
// Skills opt in through metadata.adk_additional_tools. Additional tools stay
// in ADK's invocation-scoped execution registry, but gated wrappers omit their
// declarations from LLM requests until a declaring skill has been loaded in
// the current session.
type skillToolset struct {
	inner      *skilltoolset.SkillToolset
	source     skill.Source
	additional map[string]tool.Tool
	loadedMu   sync.Mutex
}

func (ts *skillToolset) Name() string { return ts.inner.Name() }

func (ts *skillToolset) ProcessRequest(ctx agent.Context, req *model.LLMRequest) error {
	return ts.inner.ProcessRequest(ctx, req)
}

func (ts *skillToolset) Tools(ctx agent.ReadonlyContext) ([]tool.Tool, error) {
	core, err := ts.inner.Tools(ctx)
	if err != nil {
		return nil, err
	}
	core, err = ts.trackLoadSkill(core)
	if err != nil {
		return nil, err
	}
	extras, err := ts.resolveAdditional(ctx, core)
	if err != nil {
		return nil, err
	}
	if len(extras) == 0 {
		return core, nil
	}
	return append(append([]tool.Tool(nil), core...), extras...), nil
}

func (ts *skillToolset) trackLoadSkill(core []tool.Tool) ([]tool.Tool, error) {
	tracked := append([]tool.Tool(nil), core...)
	for index, candidate := range tracked {
		if candidate.Name() != "load_skill" {
			continue
		}
		function, ok := candidate.(functionTool)
		if !ok {
			return nil, fmt.Errorf("load_skill tool type %T is not a function tool", candidate)
		}
		tracked[index] = &loadSkillTrackingTool{inner: function, loadedMu: &ts.loadedMu}
		return tracked, nil
	}
	return nil, fmt.Errorf("load_skill tool is missing from skill toolset")
}

func (ts *skillToolset) resolveAdditional(ctx agent.ReadonlyContext, core []tool.Tool) ([]tool.Tool, error) {
	if len(ts.additional) == 0 {
		return nil, nil
	}
	listCtx := context.Background()
	if ctx != nil {
		listCtx = ctx
	}
	frontmatters, err := ts.source.ListFrontmatters(listCtx)
	if err != nil {
		return nil, fmt.Errorf("list skills for additional tools: %w", err)
	}
	skillsByTool := make(map[string]map[string]struct{})
	for _, frontmatter := range frontmatters {
		for _, name := range additionalToolNames(frontmatter) {
			declaringSkills := skillsByTool[name]
			if declaringSkills == nil {
				declaringSkills = make(map[string]struct{})
				skillsByTool[name] = declaringSkills
			}
			declaringSkills[frontmatter.Name] = struct{}{}
		}
	}
	if len(skillsByTool) == 0 {
		return nil, nil
	}
	occupied := make(map[string]struct{}, len(core))
	for _, coreTool := range core {
		occupied[coreTool.Name()] = struct{}{}
	}
	names := make([]string, 0, len(skillsByTool))
	for name := range skillsByTool {
		if _, taken := occupied[name]; taken {
			continue
		}
		if _, ok := ts.additional[name]; !ok {
			continue
		}
		names = append(names, name)
	}
	sort.Strings(names)
	result := make([]tool.Tool, 0, len(names))
	for _, name := range names {
		declaringSkills := make([]string, 0, len(skillsByTool[name]))
		for skillName := range skillsByTool[name] {
			declaringSkills = append(declaringSkills, skillName)
		}
		sort.Strings(declaringSkills)
		gated, err := gateAdditionalTool(ts.additional[name], declaringSkills)
		if err != nil {
			return nil, err
		}
		result = append(result, gated)
	}
	return result, nil
}

type functionTool interface {
	tool.Tool
	Declaration() *genai.FunctionDeclaration
	Run(agent.Context, any) (map[string]any, error)
}

type requestProcessor interface {
	ProcessRequest(agent.Context, *model.LLMRequest) error
}

type additionalToolGate struct {
	tool.Tool
	declaringSkills map[string]struct{}
}

func gateAdditionalTool(candidate tool.Tool, declaringSkills []string) (tool.Tool, error) {
	gate := additionalToolGate{
		Tool:            candidate,
		declaringSkills: make(map[string]struct{}, len(declaringSkills)),
	}
	for _, skillName := range declaringSkills {
		gate.declaringSkills[skillName] = struct{}{}
	}
	if function, ok := candidate.(functionTool); ok {
		return &gatedFunctionTool{additionalToolGate: gate, inner: function}, nil
	}
	return nil, fmt.Errorf("additional tool %q is not a function tool", candidate.Name())
}

func (g *additionalToolGate) processRequest(ctx agent.Context, req *model.LLMRequest, candidate tool.Tool) error {
	enabled, err := g.isEnabled(ctx)
	if err != nil {
		return fmt.Errorf("resolve loaded skills for additional tool %q: %w", candidate.Name(), err)
	}
	if !enabled {
		return nil
	}
	if processor, ok := candidate.(requestProcessor); ok {
		return processor.ProcessRequest(ctx, req)
	}
	packable, ok := candidate.(toolutils.Tool)
	if !ok {
		return fmt.Errorf("additional tool %q cannot be packed into an LLM request", candidate.Name())
	}
	return toolutils.PackTool(req, packable)
}

func (g *additionalToolGate) isEnabled(ctx agent.Context) (bool, error) {
	if ctx == nil {
		return false, nil
	}
	state := ctx.ReadonlyState()
	if state == nil {
		return false, nil
	}
	loaded, err := loadedAdditionalToolSkills(state)
	if err != nil {
		return false, err
	}
	for skillName := range g.declaringSkills {
		if _, ok := loaded[skillName]; ok {
			return true, nil
		}
	}
	return false, nil
}

type loadSkillTrackingTool struct {
	inner    functionTool
	loadedMu *sync.Mutex
}

func (t *loadSkillTrackingTool) Name() string        { return t.inner.Name() }
func (t *loadSkillTrackingTool) Description() string { return t.inner.Description() }
func (t *loadSkillTrackingTool) IsLongRunning() bool { return t.inner.IsLongRunning() }
func (t *loadSkillTrackingTool) Declaration() *genai.FunctionDeclaration {
	return t.inner.Declaration()
}

func (t *loadSkillTrackingTool) Run(ctx agent.Context, args any) (map[string]any, error) {
	result, err := t.inner.Run(ctx, args)
	if err != nil {
		return result, err
	}
	skillName, _ := result["skill_name"].(string)
	if skillName = strings.TrimSpace(skillName); skillName != "" {
		t.loadedMu.Lock()
		defer t.loadedMu.Unlock()
		if err := rememberAdditionalToolSkill(ctx.State(), skillName); err != nil {
			return result, fmt.Errorf("remember loaded skill %q: %w", skillName, err)
		}
	}
	return result, nil
}

func (t *loadSkillTrackingTool) ProcessRequest(ctx agent.Context, req *model.LLMRequest) error {
	if processor, ok := t.inner.(requestProcessor); ok {
		if err := processor.ProcessRequest(ctx, req); err != nil {
			return err
		}
		req.Tools[t.Name()] = t
		return nil
	}
	return toolutils.PackTool(req, t)
}

type gatedFunctionTool struct {
	additionalToolGate
	inner functionTool
}

func (t *gatedFunctionTool) Declaration() *genai.FunctionDeclaration { return t.inner.Declaration() }

func (t *gatedFunctionTool) Run(ctx agent.Context, args any) (map[string]any, error) {
	return t.inner.Run(ctx, args)
}

func (t *gatedFunctionTool) ProcessRequest(ctx agent.Context, req *model.LLMRequest) error {
	return t.processRequest(ctx, req, t.inner)
}

const loadedAdditionalToolSkillsStateKey = "_tukeLoadedAdditionalToolSkills"

func rememberAdditionalToolSkill(state session.State, skillName string) error {
	if state == nil {
		return fmt.Errorf("session state is unavailable")
	}
	loaded, err := loadedAdditionalToolSkills(state)
	if err != nil {
		return err
	}
	loaded[skillName] = struct{}{}
	names := make([]string, 0, len(loaded))
	for name := range loaded {
		names = append(names, name)
	}
	sort.Strings(names)
	return state.Set(loadedAdditionalToolSkillsStateKey, names)
}

func loadedAdditionalToolSkills(state session.ReadonlyState) (map[string]struct{}, error) {
	loaded := make(map[string]struct{})
	value, err := state.Get(loadedAdditionalToolSkillsStateKey)
	if errors.Is(err, session.ErrStateKeyNotExist) {
		return loaded, nil
	}
	if err != nil {
		return nil, err
	}
	switch names := value.(type) {
	case []string:
		for _, name := range names {
			if name = strings.TrimSpace(name); name != "" {
				loaded[name] = struct{}{}
			}
		}
	case []any:
		for _, value := range names {
			name, ok := value.(string)
			if !ok {
				return nil, fmt.Errorf("state %s contains %T, want string", loadedAdditionalToolSkillsStateKey, value)
			}
			if name = strings.TrimSpace(name); name != "" {
				loaded[name] = struct{}{}
			}
		}
	default:
		return nil, fmt.Errorf("state %s has type %T, want string list", loadedAdditionalToolSkillsStateKey, value)
	}
	return loaded, nil
}

func indexAdditionalTools(tools []tool.Tool) map[string]tool.Tool {
	byName := make(map[string]tool.Tool, len(tools))
	for _, candidate := range tools {
		if candidate == nil {
			continue
		}
		name := strings.TrimSpace(candidate.Name())
		if name == "" {
			continue
		}
		if _, exists := byName[name]; exists {
			continue
		}
		byName[name] = candidate
	}
	return byName
}

func additionalToolNames(frontmatter *skill.Frontmatter) []string {
	if frontmatter == nil {
		return nil
	}
	if frontmatter.Metadata != nil {
		if names := parseAdditionalToolNameList(frontmatter.Metadata[additionalToolsMetadataKey]); len(names) > 0 {
			return names
		}
	}
	return uniqueToolNames(frontmatter.AllowedTools)
}

func parseAdditionalToolNameList(raw string) []string {
	return uniqueToolNames(strings.Fields(strings.ReplaceAll(raw, ",", " ")))
}

func uniqueToolNames(fields []string) []string {
	seen := make(map[string]struct{}, len(fields))
	names := make([]string, 0, len(fields))
	for _, field := range fields {
		name := strings.TrimSpace(field)
		if name == "" {
			continue
		}
		if _, ok := seen[name]; ok {
			continue
		}
		seen[name] = struct{}{}
		names = append(names, name)
	}
	return names
}
