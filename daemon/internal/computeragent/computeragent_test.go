package computeragent

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"image"
	"image/color"
	"image/png"
	"iter"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/agentworker"
	"github.com/arloor/tuka/daemon/internal/contracts"
	"github.com/arloor/tuka/daemon/internal/controlrun"
	"github.com/arloor/tuka/daemon/internal/hitl"
	tukaruntime "github.com/arloor/tuka/daemon/internal/runtime"
	"github.com/arloor/tuka/daemon/internal/subagentrun"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/agent/llmagent"
	adkmodel "google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/runner"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/session/compaction"
	adktool "google.golang.org/adk/v2/tool"
	"google.golang.org/genai"
)

// Exercise the same worker entry point used by the packaged daemon.
func TestMain(m *testing.M) {
	if len(os.Args) == 2 && os.Args[1] == agentworker.Argument {
		if err := agentworker.Serve(); err != nil {
			fmt.Fprintln(os.Stderr, err)
			os.Exit(1)
		}
		os.Exit(0)
	}
	os.Exit(m.Run())
}

func TestValidateSubagentCLIArgs(t *testing.T) {
	t.Parallel()

	got, err := validateSubagentCLIArgs([]string{"win-ctl.exe", "windows", "--app", "tuka"})
	if err != nil {
		t.Fatalf("unexpected error: %v", err)
	}
	if len(got) != 3 || got[0] != "windows" || got[2] != "tuka" {
		t.Fatalf("unexpected cleaned args: %#v", got)
	}

	if _, err := validateSubagentCLIArgs([]string{"mcp"}); err == nil {
		t.Fatalf("expected mcp subcommand to be blocked")
	}
	if _, err := validateSubagentCLIArgs([]string{"click", "--window", "123", "@e1", "--allow-sensitive"}); err == nil {
		t.Fatalf("expected --allow-sensitive to be blocked")
	}
	if _, err := validateSubagentCLIArgs(nil); err == nil {
		t.Fatalf("expected empty args error")
	}
}

func TestNormalizeScreenshotArgs(t *testing.T) {
	t.Parallel()

	dir := t.TempDir()
	args, shot := normalizeScreenshotArgs([]string{"screenshot", "--window", "42", "--grid"}, dir, 3)
	want := filepath.Join(dir, "shot-3.png")
	if shot != want {
		t.Fatalf("screenshot path = %q, want %q", shot, want)
	}
	if len(args) < 2 || args[len(args)-2] != "-o" || args[len(args)-1] != want {
		t.Fatalf("unexpected normalized args: %#v", args)
	}

	args2, shot2 := normalizeScreenshotArgs([]string{"click", "--window", "42", "@e1", "--screenshot", "after.png"}, dir, 4)
	want2 := filepath.Join(dir, "shot-4-after.png")
	if shot2 != want2 || args2[len(args2)-1] != want2 {
		t.Fatalf("unexpected click screenshot normalization: args=%#v shot=%q", args2, shot2)
	}
}

func TestResolveBinaryPrefersAdjacentExecutable(t *testing.T) {
	t.Parallel()

	dir := t.TempDir()
	fakeExe := filepath.Join(dir, "tukad.exe")
	fakeBin := filepath.Join(dir, "win-ctl.exe")
	if err := os.WriteFile(fakeBin, []byte("stub"), 0o600); err != nil {
		t.Fatalf("write stub binary: %v", err)
	}

	mgr := NewManager(ManagerConfig{
		goos:           "windows",
		executablePath: func() (string, error) { return fakeExe, nil },
		homeDir:        func() (string, error) { return t.TempDir(), nil },
		workingDir:     func() (string, error) { return t.TempDir(), nil },
		lookPath:       func(string) (string, error) { return "", os.ErrNotExist },
	})

	resolved, err := mgr.ResolveBinary()
	if err != nil {
		t.Fatalf("ResolveBinary error: %v", err)
	}
	if resolved != fakeBin {
		t.Fatalf("resolved = %q, want %q", resolved, fakeBin)
	}
}

func TestResolveBinaryPrefersDarwinBareHelper(t *testing.T) {
	t.Parallel()

	root := t.TempDir()
	macosDir := filepath.Join(root, "Contents", "MacOS")
	helperBin := filepath.Join(root, "Contents", "Helpers", "mac-ctl")
	legacyBin := filepath.Join(root, "Contents", "Helpers", "mac-ctl.app", "Contents", "MacOS", "mac-ctl")
	sibling := filepath.Join(macosDir, "mac-ctl")
	if err := os.MkdirAll(filepath.Dir(legacyBin), 0o755); err != nil {
		t.Fatalf("mkdir helper: %v", err)
	}
	if err := os.MkdirAll(macosDir, 0o755); err != nil {
		t.Fatalf("mkdir MacOS: %v", err)
	}
	if err := os.WriteFile(legacyBin, []byte("legacy"), 0o600); err != nil {
		t.Fatalf("write legacy helper: %v", err)
	}
	if err := os.WriteFile(helperBin, []byte("helper"), 0o600); err != nil {
		t.Fatalf("write helper: %v", err)
	}
	if err := os.WriteFile(sibling, []byte("sibling"), 0o600); err != nil {
		t.Fatalf("write sibling: %v", err)
	}

	mgr := NewManager(ManagerConfig{
		goos:           "darwin",
		executablePath: func() (string, error) { return filepath.Join(macosDir, "tukad"), nil },
		homeDir:        func() (string, error) { return t.TempDir(), nil },
		workingDir:     func() (string, error) { return t.TempDir(), nil },
		lookPath:       func(string) (string, error) { return "", os.ErrNotExist },
	})
	resolved, err := mgr.ResolveBinary()
	if err != nil {
		t.Fatalf("ResolveBinary error: %v", err)
	}
	want, err := filepath.Abs(helperBin)
	if err != nil {
		t.Fatalf("abs helper: %v", err)
	}
	if resolved != want {
		t.Fatalf("resolved = %q, want helper %q", resolved, want)
	}
}

func TestResolveBinaryFallsBackToAdjacentDarwinBinary(t *testing.T) {
	t.Parallel()

	dir := t.TempDir()
	fakeBin := filepath.Join(dir, "mac-ctl")
	if err := os.WriteFile(fakeBin, []byte("stub"), 0o600); err != nil {
		t.Fatalf("write stub binary: %v", err)
	}

	mgr := NewManager(ManagerConfig{
		goos:           "darwin",
		executablePath: func() (string, error) { return filepath.Join(dir, "tukad"), nil },
		homeDir:        func() (string, error) { return t.TempDir(), nil },
		workingDir:     func() (string, error) { return t.TempDir(), nil },
		lookPath:       func(string) (string, error) { return "", os.ErrNotExist },
	})
	resolved, err := mgr.ResolveBinary()
	if err != nil {
		t.Fatalf("ResolveBinary error: %v", err)
	}
	want, err := filepath.Abs(fakeBin)
	if err != nil {
		t.Fatalf("abs stub: %v", err)
	}
	if resolved != want {
		t.Fatalf("resolved = %q, want adjacent %q", resolved, want)
	}
}

type scriptedModel struct {
	mu        sync.Mutex
	responses []*adkmodel.LLMResponse
	calls     int
}

func (m *scriptedModel) Name() string { return "scripted-test-model" }

func (m *scriptedModel) GenerateContent(_ context.Context, _ *adkmodel.LLMRequest, _ bool) iter.Seq2[*adkmodel.LLMResponse, error] {
	return func(yield func(*adkmodel.LLMResponse, error) bool) {
		m.mu.Lock()
		idx := m.calls
		m.calls++
		var resp *adkmodel.LLMResponse
		if idx < len(m.responses) {
			resp = m.responses[idx]
		}
		m.mu.Unlock()
		if resp == nil {
			yield(&adkmodel.LLMResponse{
				Content: genai.NewContentFromText("done", genai.RoleModel),
			}, nil)
			return
		}
		yield(resp, nil)
	}
}

func TestComputerAgentSubagentEndToEnd(t *testing.T) {
	t.Parallel()

	binDir := t.TempDir()
	fakeBin := filepath.Join(binDir, "win-ctl.exe")
	if err := os.WriteFile(fakeBin, []byte("stub"), 0o600); err != nil {
		t.Fatalf("write stub binary: %v", err)
	}

	var invoked [][]string
	mgr := NewManager(ManagerConfig{
		goos:       "windows",
		ControlBin: fakeBin,
		runCLICommandFn: func(_ context.Context, _ string, args []string) (cliExecResult, error) {
			invoked = append(invoked, append([]string(nil), args...))
			switch args[0] {
			case "windows":
				return cliExecResult{Stdout: `[{"windowId":999,"appName":"tuka","title":"Tuka"}]`}, nil
			case "snapshot":
				return cliExecResult{Stdout: `{"nodeCount":1,"nodes":[{"ref":"@e1","role":"Button","title":"设置"}]}`}, nil
			case "screenshot":
				return cliExecResult{Stdout: `{"path":"ok.png","width":800,"height":600}`}, nil
			default:
				return cliExecResult{Stdout: `{"ok":true}`}, nil
			}
		},
	})

	subModel := &scriptedModel{
		responses: []*adkmodel.LLMResponse{
			{
				Content: &genai.Content{
					Role: genai.RoleModel,
					Parts: []*genai.Part{
						genai.NewPartFromFunctionCall("computer_ctl", map[string]any{
							"args": []any{"windows", "--app", "tuka"},
						}),
					},
				},
			},
			{
				Content: &genai.Content{
					Role: genai.RoleModel,
					Parts: []*genai.Part{
						genai.NewPartFromFunctionCall("computer_ctl", map[string]any{
							"args": []any{"screenshot", "--window", "999", "--grid"},
						}),
					},
				},
			},
			{
				Content: genai.NewContentFromText("已后台定位并截取 Tuka 窗口（windowId=999）。", genai.RoleModel),
			},
		},
	}

	var progressActions []string
	databasePath := filepath.Join(t.TempDir(), "sessions.db")
	persistent, err := tukaruntime.NewPersistentServices(context.Background(), databasePath)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = persistent.Close() })
	parentSessions := persistent.Sessions
	workerExecutable, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	controls := controlrun.New()
	compTool, err := NewTool(ToolConfig{SessionService: parentSessions, ControlRuns: controls, RunLogDir: t.TempDir(),
		WorkerExecutable: workerExecutable,
		Manager:          mgr,
		Model:            subModel,
		OnProgress: func(_, _, _ string, _ int, action string) {
			progressActions = append(progressActions, action)
		},
	})
	if err != nil {
		t.Fatalf("NewTool error: %v", err)
	}

	parentModel := &scriptedModel{
		responses: []*adkmodel.LLMResponse{
			{
				Content: &genai.Content{
					Role: genai.RoleModel,
					Parts: []*genai.Part{
						genai.NewPartFromFunctionCall(ToolName, map[string]any{
							"task": "查看 Tuka 窗口并后台截图",
							"app":  "tuka",
						}),
					},
				},
			},
			{
				Content: genai.NewContentFromText("任务已完成。", genai.RoleModel),
			},
		},
	}

	parentAgent, err := llmagent.New(llmagent.Config{
		Name:  "test_parent",
		Model: parentModel,
		Tools: []adktool.Tool{compTool},
		Mode:  llmagent.ModeChat,
	})
	if err != nil {
		t.Fatalf("llmagent.New error: %v", err)
	}
	r, err := runner.New(runner.Config{
		AppName:           "tuka_test",
		Agent:             parentAgent,
		SessionService:    parentSessions,
		AutoCreateSession: true,
	})
	if err != nil {
		t.Fatalf("runner.New error: %v", err)
	}

	var toolOutput ComputerAgentOutput
	for ev, runErr := range r.Run(context.Background(), "u1", "s1", genai.NewContentFromText("帮我看下 Tuka 界面", genai.RoleUser), agent.RunConfig{}) {
		if runErr != nil {
			t.Fatalf("runner.Run error: %v", runErr)
		}
		if ev == nil || ev.LLMResponse.Content == nil {
			continue
		}
		for _, part := range ev.LLMResponse.Content.Parts {
			if part != nil && part.FunctionResponse != nil && part.FunctionResponse.Name == ToolName {
				raw, _ := json.Marshal(part.FunctionResponse.Response)
				_ = json.Unmarshal(raw, &toolOutput)
			}
		}
	}

	runs := controls.Snapshot("u1").Runs
	if len(runs) != 1 || runs[0].Status != "completed" || runs[0].PID == 0 || runs[0].PID == os.Getpid() {
		t.Fatalf("desktop worker did not complete in a child process: %+v", runs)
	}
	if len(invoked) != 2 {
		t.Fatalf("expected 2 CLI invocations, got %d (%#v)", len(invoked), invoked)
	}
	if !strings.Contains(toolOutput.Summary, "999") {
		t.Fatalf("unexpected summary: %q", toolOutput.Summary)
	}
	if toolOutput.Steps != 2 || len(toolOutput.Screenshots) != 1 {
		t.Fatalf("unexpected tool output: %+v", toolOutput)
	}
	if len(progressActions) != 2 || progressActions[0] != "windows" || progressActions[1] != "screenshot" {
		t.Fatalf("unexpected progress actions: %#v", progressActions)
	}

	if toolOutput.RunID == "" || toolOutput.SubagentSessionID != toolOutput.RunID || toolOutput.SubagentAppName != SubagentName || toolOutput.SessionError != "" || toolOutput.TraceError != "" {
		t.Fatalf("missing run identity: %+v", toolOutput)
	}
	if err := persistent.Close(); err != nil {
		t.Fatal(err)
	}
	reopened, err := tukaruntime.NewPersistentServices(context.Background(), databasePath)
	if err != nil {
		t.Fatal(err)
	}
	defer reopened.Close()
	child, err := reopened.Sessions.Get(context.Background(), &session.GetRequest{AppName: SubagentName, UserID: "u1", SessionID: toolOutput.RunID})
	if err != nil {
		t.Fatal(err)
	}
	state, err := child.Session.State().Get("subagent_run")
	if err != nil {
		t.Fatal(err)
	}
	meta := state.(map[string]any)
	if meta["status"] != "completed" || meta["parent_session_id"] != "s1" || meta["trace_path"] != toolOutput.TracePath {
		t.Fatalf("bad state: %+v", meta)
	}
	calls, results, texts := 0, 0, 0
	for ev := range child.Session.Events().All() {
		if ev.Content == nil {
			continue
		}
		for _, p := range ev.Content.Parts {
			if p.FunctionCall != nil {
				calls++
			}
			if p.FunctionResponse != nil {
				results++
			}
			if p.Text != "" {
				texts++
			}
		}
	}
	if calls != 2 || results != 2 || texts < 2 {
		t.Fatalf("lost full child history: calls=%d results=%d texts=%d", calls, results, texts)
	}
	parent, err := reopened.Sessions.Get(context.Background(), &session.GetRequest{AppName: "tuka_test", UserID: "u1", SessionID: "s1"})
	if err != nil {
		t.Fatal(err)
	}
	linked := false
	for ev := range parent.Session.Events().All() {
		if link, ok := ev.CustomMetadata["subagent_run"].(map[string]any); ok && link["run_id"] == toolOutput.RunID {
			linked = true
		}
	}
	if !linked {
		t.Fatal("parent run link missing")
	}
	data, err := os.ReadFile(toolOutput.TracePath)
	if err != nil {
		t.Fatal(err)
	}
	lines := strings.Split(strings.TrimSpace(string(data)), "\n")
	kinds := map[string]int{}
	for _, line := range lines {
		var ev struct {
			RunID string `json:"run_id"`
			Type  string `json:"type"`
		}
		if err := json.Unmarshal([]byte(line), &ev); err != nil {
			t.Fatal(err)
		}
		if ev.RunID != toolOutput.RunID {
			t.Fatal("journal identity mismatch")
		}
		kinds[ev.Type]++
	}
	if kinds["worker_start"] != 1 || kinds["command_end"] != 2 || kinds["model_end"] != 3 || kinds["run_end"] != 1 {
		t.Fatalf("missing computer execution log: %v", kinds)
	}
	for _, path := range toolOutput.Screenshots {
		if filepath.Dir(path) != meta["screenshot_dir"] {
			t.Fatalf("screenshot not linked to run: %s", path)
		}
	}
}

type recordingScriptedModel struct {
	scriptedModel
	imagesPerCall  []int
	headersPerCall []string
	requestTexts   []string
}

func (m *recordingScriptedModel) GenerateContent(ctx context.Context, req *adkmodel.LLMRequest, stream bool) iter.Seq2[*adkmodel.LLMResponse, error] {
	count := 0
	var headers, texts []string
	for _, c := range req.Contents {
		if c == nil {
			continue
		}
		for _, p := range c.Parts {
			if p == nil {
				continue
			}
			texts = append(texts, p.Text)
			if p.InlineData != nil {
				count++
			}
			if p.Text != "" && strings.Contains(p.Text, "Ephemeral") {
				headers = append(headers, p.Text)
			}
		}
	}
	m.requestTexts = append(m.requestTexts, strings.Join(texts, "\n"))
	m.imagesPerCall = append(m.imagesPerCall, count)
	m.headersPerCall = append(m.headersPerCall, strings.Join(headers, "\n"))
	return m.scriptedModel.GenerateContent(ctx, req, stream)
}

func TestComputerSubagentEphemeralVisionAttachment(t *testing.T) {
	t.Parallel()
	if defaultSubagentMaxCalls != 150 {
		t.Fatalf("defaultSubagentMaxCalls = %d, want 150", defaultSubagentMaxCalls)
	}
	if defaultSubagentTimeout != 10*time.Minute {
		t.Fatalf("defaultSubagentTimeout = %v, want 10m", defaultSubagentTimeout)
	}

	binDir := t.TempDir()
	fakeBin := filepath.Join(binDir, "win-ctl.exe")
	if err := os.WriteFile(fakeBin, []byte("stub"), 0o600); err != nil {
		t.Fatalf("write stub binary: %v", err)
	}

	writeDummyPNG := func(p string) error {
		img := image.NewRGBA(image.Rect(0, 0, 800, 600))
		img.SetRGBA(5, 5, color.RGBA{R: 0, G: 200, B: 255, A: 255})
		var buf bytes.Buffer
		if err := png.Encode(&buf, img); err != nil {
			return err
		}
		return os.WriteFile(p, buf.Bytes(), 0o600)
	}

	steer := hitl.NewSteerBroker()
	const steering = "Verify the window title before any further action."
	mgr := NewManager(ManagerConfig{
		goos:       "windows",
		ControlBin: fakeBin,
		runCLICommandFn: func(_ context.Context, _ string, args []string) (cliExecResult, error) {
			if len(args) > 0 && args[0] == "screenshot" {
				for i := 0; i < len(args)-1; i++ {
					if args[i] == "-o" {
						if err := writeDummyPNG(args[i+1]); err != nil {
							return cliExecResult{}, err
						}
					}
				}
				if _, err := steer.Enqueue("u1", "s-vision", steering); err != nil {
					t.Errorf("enqueue desktop steering: %v", err)
				}
				return cliExecResult{Stdout: `{"width":800,"height":600}`}, nil
			}
			return cliExecResult{Stdout: `{"ok":true}`}, nil
		},
	})

	subModel := &recordingScriptedModel{
		scriptedModel: scriptedModel{
			responses: []*adkmodel.LLMResponse{
				{Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{
					genai.NewPartFromFunctionCall("computer_ctl", map[string]any{"args": []any{"snapshot", "--window", "999"}}),
				}}},
				{
					Content: &genai.Content{
						Role: genai.RoleModel,
						Parts: []*genai.Part{
							genai.NewPartFromFunctionCall("computer_ctl", map[string]any{
								"args": []any{"screenshot", "--window", "999", "--grid"},
							}),
						},
					},
				},
				{
					Content: &genai.Content{
						Role: genai.RoleModel,
						Parts: []*genai.Part{
							genai.NewPartFromFunctionCall("computer_ctl", map[string]any{
								"args": []any{"click", "--window", "999", "400", "300"},
							}),
						},
					},
				},
				{
					Content: genai.NewContentFromText("已完成桌面截图与点击。", genai.RoleModel),
				},
			},
		},
	}

	databasePath := filepath.Join(t.TempDir(), "sessions.db")
	persistent, err := tukaruntime.NewPersistentServices(context.Background(), databasePath)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = persistent.Close() })
	parentSessions := persistent.Sessions

	exe, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	var statuses []subagentrun.CompactionSummary
	compTool, err := NewTool(ToolConfig{SessionService: parentSessions, RunLogDir: t.TempDir(),
		WorkerExecutable: exe,
		MaxLLMCalls:      3,
		Steer:            steer,
		Compaction:       &compaction.Config{TokenThreshold: 100, EventRetentionSize: 2, Summarizer: desktopVisionSummarizer{}},
		EstimateBudget: func(_ context.Context, req *adkmodel.LLMRequest) (int, error) {
			if subModel.calls == 2 {
				for _, content := range req.Contents {
					for _, part := range content.Parts {
						if call := part.FunctionCall; call != nil {
							raw, _ := json.Marshal(call.Args)
							if strings.Contains(string(raw), "snapshot") {
								return 128, nil
							}
						}
					}
				}
			}
			return 24, nil
		},
		OnCompaction: func(sid, inv, call string, info subagentrun.CompactionSummary) {
			if sid != "s-vision" || inv == "" || call == "" {
				t.Errorf("unexpected desktop callback identity: %s %s %s", sid, inv, call)
			}
			statuses = append(statuses, info)
		},
		Manager: mgr,
		Model:   subModel,
	})
	if err != nil {
		t.Fatalf("NewTool error: %v", err)
	}

	parentModel := &scriptedModel{
		responses: []*adkmodel.LLMResponse{
			{
				Content: &genai.Content{
					Role: genai.RoleModel,
					Parts: []*genai.Part{
						genai.NewPartFromFunctionCall(ToolName, map[string]any{
							"task": "截图并点击窗口中心",
							"app":  "tuka",
						}),
					},
				},
			},
			{
				Content: genai.NewContentFromText("done", genai.RoleModel),
			},
		},
	}

	parentAgent, err := llmagent.New(llmagent.Config{
		Name:  "test_parent",
		Model: parentModel,
		Tools: []adktool.Tool{compTool},
		Mode:  llmagent.ModeChat,
	})
	if err != nil {
		t.Fatalf("llmagent.New error: %v", err)
	}
	r, err := runner.New(runner.Config{
		AppName:           "tuka_test",
		Agent:             parentAgent,
		SessionService:    parentSessions,
		AutoCreateSession: true,
	})
	if err != nil {
		t.Fatalf("runner.New error: %v", err)
	}

	var output ComputerAgentOutput
	for event, runErr := range r.Run(context.Background(), "u1", "s-vision", genai.NewContentFromText("test", genai.RoleUser), agent.RunConfig{}) {
		if runErr != nil {
			t.Fatalf("runner.Run error: %v", runErr)
		}
		if event != nil && event.Content != nil {
			for _, part := range event.Content.Parts {
				if res := part.FunctionResponse; res != nil && res.Name == ToolName {
					raw, _ := json.Marshal(res.Response)
					if err := json.Unmarshal(raw, &output); err != nil {
						t.Fatal(err)
					}
				}
			}
		}
	}

	wantImages := []int{0, 0, 1, 0}
	if !slices.Equal(subModel.imagesPerCall, wantImages) {
		t.Fatalf("imagesPerCall = %v, want %v (ephemeral tail attachment)", subModel.imagesPerCall, wantImages)
	}
	if !strings.Contains(subModel.headersPerCall[2], "viewport (window logical px): 800x600") {
		t.Fatalf("call 2 missing window logical px viewport metadata: %q", subModel.headersPerCall[2])
	}
	if len(statuses) != 2 || statuses[0].Status != contracts.CompactionStatusCompacting ||
		statuses[1].Status != contracts.CompactionStatusCompleted || output.Compaction == nil ||
		*output.Compaction != statuses[1] || output.Compaction.Count != 1 || output.Compaction.BudgetAfter != 24 {
		t.Fatalf("desktop compaction output=%+v callbacks=%+v", output.Compaction, statuses)
	}
	if output.Usage == nil || output.Usage.TotalTokens != 25 {
		t.Fatalf("missing compaction usage: %+v", output.Usage)
	}
	if !strings.Contains(subModel.requestTexts[2], steering) || !strings.Contains(subModel.requestTexts[2], "desktop compacted handoff") {
		t.Fatal("desktop compacted request lost steering or the handoff")
	}
	if !output.Partial || output.StopReason != "max_llm_calls_exceeded" ||
		!strings.Contains(output.Summary, "已完成桌面截图与点击") ||
		!strings.Contains(subModel.requestTexts[3], "desktop compacted handoff") {
		t.Fatalf("desktop interrupted finalization did not use the persisted summary: %+v", output)
	}
	raw, err := os.ReadFile(output.TracePath)
	if err != nil {
		t.Fatal(err)
	}
	for _, want := range []string{`"type":"compaction_start"`, `"type":"compaction_end"`, `"budget_after_tokens":24`} {
		if !bytes.Contains(raw, []byte(want)) {
			t.Errorf("missing desktop journal record %s", want)
		}
	}
}

type desktopVisionSummarizer struct{}

func (desktopVisionSummarizer) SummarizeEvents(_ context.Context, _ []*session.Event) (compaction.SummarizeResult, error) {
	return compaction.SummarizeResult{
		Content: genai.NewContentFromText("desktop compacted handoff", genai.RoleModel),
		Usage:   &genai.GenerateContentResponseUsageMetadata{PromptTokenCount: 20, CandidatesTokenCount: 5, TotalTokenCount: 25},
	}, nil
}

type fakeOverlayHandle struct {
	addr   string
	closed bool
}

func (f *fakeOverlayHandle) Addr() string { return f.addr }
func (f *fakeOverlayHandle) Close()       { f.closed = true }

func TestOverlaySessionStartsLazilyOnActionAndClosesCleanly(t *testing.T) {
	t.Parallel()

	startCount := 0
	var handle *fakeOverlayHandle
	mgr := NewManager(ManagerConfig{
		goos: "windows",
		startOverlayFn: func(_ context.Context, _ string) (overlayHandle, error) {
			startCount++
			handle = &fakeOverlayHandle{addr: "127.0.0.1:51234"}
			return handle, nil
		},
	})

	sess := newOverlaySession(mgr, "/tmp/mac-ctl", nil)
	defer sess.Close()

	// Read-only commands must not spawn the overlay process.
	if addr := sess.AddrForArgs(context.Background(), []string{"windows", "--app", "tuka"}); addr != "" {
		t.Fatalf("expected empty addr for windows, got %q", addr)
	}
	if addr := sess.AddrForArgs(context.Background(), []string{"snapshot", "--window", "42"}); addr != "" {
		t.Fatalf("expected empty addr for snapshot, got %q", addr)
	}
	if startCount != 0 {
		t.Fatalf("expected 0 overlay starts for read-only commands, got %d", startCount)
	}

	// First visual action lazily starts the overlay once and reuses it across actions.
	if addr := sess.AddrForArgs(context.Background(), []string{"click", "--window", "42", "@e1"}); addr != "127.0.0.1:51234" {
		t.Fatalf("click overlay addr = %q, want 127.0.0.1:51234", addr)
	}
	if addr := sess.AddrForArgs(context.Background(), []string{"scroll", "--window", "42", "200", "200", "--direction", "down", "--amount", "120"}); addr != "127.0.0.1:51234" {
		t.Fatalf("scroll overlay addr = %q, want 127.0.0.1:51234", addr)
	}
	if startCount != 1 {
		t.Fatalf("expected 1 lazy overlay start, got %d", startCount)
	}

	sess.Close()
	if handle == nil || !handle.closed {
		t.Fatalf("expected overlay handle to be closed")
	}
	if addr := sess.AddrForArgs(context.Background(), []string{"click", "--window", "42", "@e2"}); addr != "" {
		t.Fatalf("expected empty addr after close, got %q", addr)
	}
}

func TestComputerSubagentRetinaCropMapsLogicalCoordsWindowsAndMacOS(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name         string
		goos         string
		binName      string
		imgW, imgH   int
		stdout       string
		wantLogicalW int
		wantLogicalH int
		wantDPR      float64
		wantApp      string
		wantTitle    string
		wantWid      uint64
	}{
		{
			name:         "windows_hidpi_150_retina_json",
			goos:         "windows",
			binName:      "win-ctl.exe",
			imgW:         1800,
			imgH:         1200,
			stdout:       `{"window":{"windowId":42,"appName":"tuka.exe","title":"Tuka","bounds":{"x":0,"y":0,"w":1200,"h":800}},"path":"shot.png","width":1800,"height":1200,"grid":true}`,
			wantLogicalW: 1200,
			wantLogicalH: 800,
			wantDPR:      1.5,
			wantApp:      "tuka.exe",
			wantTitle:    "Tuka",
			wantWid:      42,
		},
		{
			name:         "macos_2x_retina_compact",
			goos:         "darwin",
			binName:      "mac-ctl",
			imgW:         1600,
			imgH:         1200,
			stdout:       "ok screenshot wid=88 1600x1200 logical=800x600 method=screencapturekit path=/tmp/shot.png grid=true",
			wantLogicalW: 800,
			wantLogicalH: 600,
			wantDPR:      2,
			wantWid:      88,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			binDir := t.TempDir()
			fakeBin := filepath.Join(binDir, tc.binName)
			if err := os.WriteFile(fakeBin, []byte("stub"), 0o600); err != nil {
				t.Fatalf("write stub binary: %v", err)
			}

			var capturedShotPath string
			mgr := NewManager(ManagerConfig{
				goos:       tc.goos,
				ControlBin: fakeBin,
				runCLICommandFn: func(_ context.Context, _ string, args []string) (cliExecResult, error) {
					if len(args) > 0 && args[0] == "screenshot" {
						for i := 0; i < len(args)-1; i++ {
							if args[i] == "-o" {
								capturedShotPath = args[i+1]
								img := image.NewRGBA(image.Rect(0, 0, tc.imgW, tc.imgH))
								img.SetRGBA(10, 10, color.RGBA{R: 255, G: 0, B: 0, A: 255})
								var buf bytes.Buffer
								if err := png.Encode(&buf, img); err != nil {
									return cliExecResult{}, err
								}
								if err := os.WriteFile(capturedShotPath, buf.Bytes(), 0o600); err != nil {
									return cliExecResult{}, err
								}
							}
						}
						return cliExecResult{Stdout: tc.stdout}, nil
					}
					return cliExecResult{Stdout: "ok"}, nil
				},
			})

			var subCall int
			var headers []string
			subModel := &dynamicComputerTestModel{
				onCall: func(req *adkmodel.LLMRequest) *adkmodel.LLMResponse {
					subCall++
					var hdr []string
					for _, c := range req.Contents {
						if c == nil {
							continue
						}
						for _, p := range c.Parts {
							if p != nil && strings.Contains(p.Text, "Ephemeral") {
								hdr = append(hdr, p.Text)
							}
						}
					}
					headers = append(headers, strings.Join(hdr, "\n"))
					switch subCall {
					case 1:
						return &adkmodel.LLMResponse{
							Content: &genai.Content{
								Role: genai.RoleModel,
								Parts: []*genai.Part{
									genai.NewPartFromFunctionCall("computer_ctl", map[string]any{
										"args": []any{"screenshot", "--window", "88", "--retina", "--grid"},
									}),
								},
							},
						}
					case 2:
						return &adkmodel.LLMResponse{
							Content: &genai.Content{
								Role: genai.RoleModel,
								Parts: []*genai.Part{
									genai.NewPartFromFunctionCall("crop_screenshot", map[string]any{
										"path":   capturedShotPath,
										"x":      100,
										"y":      120,
										"width":  200,
										"height": 150,
									}),
								},
							},
						}
					default:
						return &adkmodel.LLMResponse{
							Content: genai.NewContentFromText("已定位图标坐标。", genai.RoleModel),
						}
					}
				},
			}

			databasePath := filepath.Join(t.TempDir(), "sessions.db")
			persistent, err := tukaruntime.NewPersistentServices(context.Background(), databasePath)
			if err != nil {
				t.Fatal(err)
			}
			t.Cleanup(func() { _ = persistent.Close() })
			parentSessions := persistent.Sessions

			compTool, err := NewTool(ToolConfig{SessionService: parentSessions, RunLogDir: t.TempDir(), Manager: mgr, Model: subModel})
			if err != nil {
				t.Fatalf("NewTool: %v", err)
			}
			parentModel := &scriptedModel{
				responses: []*adkmodel.LLMResponse{
					{
						Content: &genai.Content{
							Role: genai.RoleModel,
							Parts: []*genai.Part{
								genai.NewPartFromFunctionCall(ToolName, map[string]any{"task": "检查高分屏小图标"}),
							},
						},
					},
					{Content: genai.NewContentFromText("done", genai.RoleModel)},
				},
			}
			parentAgent, err := llmagent.New(llmagent.Config{
				Name:  "test_parent",
				Model: parentModel,
				Tools: []adktool.Tool{compTool},
				Mode:  llmagent.ModeChat,
			})
			if err != nil {
				t.Fatalf("llmagent.New: %v", err)
			}
			r, err := runner.New(runner.Config{
				AppName:           "tuka_test",
				Agent:             parentAgent,
				SessionService:    parentSessions,
				AutoCreateSession: true,
			})
			if err != nil {
				t.Fatalf("runner.New: %v", err)
			}
			var toolOutput ComputerAgentOutput
			for ev, runErr := range r.Run(context.Background(), "u1", "s-retina", genai.NewContentFromText("go", genai.RoleUser), agent.RunConfig{}) {
				if runErr != nil {
					t.Fatalf("runner.Run: %v", runErr)
				}
				if ev == nil || ev.LLMResponse.Content == nil {
					continue
				}
				for _, p := range ev.LLMResponse.Content.Parts {
					if p != nil && p.FunctionResponse != nil && p.FunctionResponse.Name == ToolName {
						raw, _ := json.Marshal(p.FunctionResponse.Response)
						_ = json.Unmarshal(raw, &toolOutput)
					}
				}
			}

			wantVPHeader := fmt.Sprintf("viewport (window logical px): %dx%d", tc.wantLogicalW, tc.wantLogicalH)
			if len(headers) < 3 || !strings.Contains(headers[1], wantVPHeader) {
				t.Fatalf("call 2 missing logical viewport header %q: got %q", wantVPHeader, headers)
			}
			if !strings.Contains(headers[2], "crop (window logical px): x=100, y=120, width=200, height=150") {
				t.Fatalf("call 3 missing logical crop metadata: %q", headers[2])
			}
			if len(toolOutput.ScreenshotDetails) != 2 {
				t.Fatalf("expected 2 screenshot_details, got %+v", toolOutput.ScreenshotDetails)
			}
			first := toolOutput.ScreenshotDetails[0]
			if first.WindowID != tc.wantWid || first.App != tc.wantApp || first.Title != tc.wantTitle || first.Kind != "window" {
				t.Fatalf("unexpected screenshot_details[0]: %+v", first)
			}
			if toolOutput.ScreenshotDetails[1].Kind != "crop" {
				t.Fatalf("unexpected screenshot_details[1]: %+v", toolOutput.ScreenshotDetails[1])
			}
		})
	}
}

type dynamicComputerTestModel struct {
	onCall func(req *adkmodel.LLMRequest) *adkmodel.LLMResponse
}

func (m *dynamicComputerTestModel) Name() string { return "dynamic-test" }

func (m *dynamicComputerTestModel) GenerateContent(_ context.Context, req *adkmodel.LLMRequest, _ bool) iter.Seq2[*adkmodel.LLMResponse, error] {
	return func(yield func(*adkmodel.LLMResponse, error) bool) {
		resp := m.onCall(req)
		resp.TurnComplete = true
		yield(resp, nil)
	}
}

func TestComputerSubagentStepRecordsAttachScreenshotPaths(t *testing.T) {
	bin := filepath.Join(t.TempDir(), "win-ctl.exe")
	if err := os.WriteFile(bin, []byte("stub"), 0o600); err != nil {
		t.Fatal(err)
	}

	mgr := NewManager(ManagerConfig{
		goos:       "windows",
		ControlBin: bin,
		runCLICommandFn: func(_ context.Context, _ string, args []string) (cliExecResult, error) {
			switch args[0] {
			case "snapshot":
				return cliExecResult{Stdout: "# wid=777 tuka \"Tuka\" 800x600 | nodes=1\n@e1 button \"设置\""}, nil
			case "screenshot":
				for i := 0; i < len(args)-1; i++ {
					if args[i] == "-o" {
						outPath := args[i+1]
						if err := os.MkdirAll(filepath.Dir(outPath), 0o700); err != nil {
							return cliExecResult{ExitCode: 1}, err
						}
						img := image.NewRGBA(image.Rect(0, 0, 16, 12))
						img.Set(0, 0, color.RGBA{R: 50, G: 180, B: 90, A: 255})
						var buf bytes.Buffer
						if err := png.Encode(&buf, img); err != nil {
							return cliExecResult{ExitCode: 1}, err
						}
						if err := os.WriteFile(outPath, buf.Bytes(), 0o600); err != nil {
							return cliExecResult{ExitCode: 1}, err
						}
					}
				}
				return cliExecResult{Stdout: "ok screenshot wid=777 16x12 logical=800x600"}, nil
			default:
				return cliExecResult{Stdout: "ok"}, nil
			}
		},
	})

	var subCalls int
	subModel := &dynamicComputerTestModel{
		onCall: func(_ *adkmodel.LLMRequest) *adkmodel.LLMResponse {
			subCalls++
			switch subCalls {
			case 1:
				return &adkmodel.LLMResponse{Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{
					genai.NewPartFromFunctionCall("computer_ctl", map[string]any{"args": []any{"snapshot", "--window", "777"}}),
				}}}
			case 2:
				return &adkmodel.LLMResponse{Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{
					genai.NewPartFromFunctionCall("computer_ctl", map[string]any{"args": []any{"screenshot", "--window", "777", "--grid"}}),
				}}}
			default:
				return &adkmodel.LLMResponse{Content: genai.NewContentFromText("已截取窗口截图。", genai.RoleModel)}
			}
		},
	}

	type shotEvt struct {
		step   int
		action string
		path   string
	}
	var shotEvts []shotEvt
	exe, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	runnerTask, err := NewTaskRunner(ToolConfig{
		WorkerExecutable: exe,
		ControlRuns:      controlrun.New(),
		SessionService:   session.InMemoryService(),
		Manager:          mgr,
		Model:            subModel,
		RunLogDir:        t.TempDir(),
		OnScreenshot: func(_, _, _ string, step int, action, screenshotPath string) {
			shotEvts = append(shotEvts, shotEvt{step: step, action: action, path: screenshotPath})
		},
	})
	if err != nil {
		t.Fatalf("NewTaskRunner: %v", err)
	}

	out, err := runnerTask.Run(context.Background(), "local", ComputerAgentInput{Task: "检查并截取 Tuka 窗口", App: "tuka"})
	if err != nil {
		t.Fatalf("Run: %v", err)
	}
	if len(shotEvts) != 1 || shotEvts[0].step != 2 || shotEvts[0].action != "screenshot" || !strings.HasSuffix(shotEvts[0].path, "shot-2.png") {
		t.Fatalf("unexpected OnScreenshot events: %+v", shotEvts)
	}
	if len(out.StepRecords) != 2 {
		t.Fatalf("expected 2 step_records, got %+v", out.StepRecords)
	}
	if out.StepRecords[0].Action != "snapshot" || out.StepRecords[0].ScreenshotPath != "" {
		t.Fatalf("snapshot step must not capture or attach screenshot: %+v", out.StepRecords[0])
	}
	if out.StepRecords[1].Action != "screenshot" || out.StepRecords[1].ScreenshotPath != shotEvts[0].path {
		t.Fatalf("unexpected screenshot step record: %+v", out.StepRecords[1])
	}
}
