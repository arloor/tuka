// Package computeragent runs native desktop computer-use control (win-ctl on
// Windows, mac-ctl on macOS) inside an isolated ADK subagent so verbose UI
// Automation / Accessibility trees, screenshots, and multi-step GUI exploration
// stay out of the main agent's context window.
package computeragent

import (
	"bytes"
	"context"
	"errors"
	"fmt"
	"log/slog"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
	"sync"
	"time"
	"unicode/utf8"

	"github.com/arloor/tuka/daemon/internal/subagentrun"
	"github.com/arloor/tuka/daemon/internal/subagentvision"
	"github.com/arloor/tuka/daemon/internal/tools"
)

const (
	defaultCLITimeout = 45 * time.Second
	maxCLITimeout     = 180 * time.Second
	maxCLIOutputBytes = 64 << 10
	maxCLIArgs        = 64
)

// ManagerConfig configures native computer-use binary discovery and execution.
type ManagerConfig struct {
	// ControlBin overrides auto-discovery for win-ctl.exe / mac-ctl when non-empty.
	ControlBin string
	Logger     *slog.Logger

	// Test hooks (nil in production).
	goos            string
	executablePath  func() (string, error)
	homeDir         func() (string, error)
	workingDir      func() (string, error)
	statFile        func(string) (os.FileInfo, error)
	lookPath        func(string) (string, error)
	runCLICommandFn func(ctx context.Context, bin string, args []string) (cliExecResult, error)
	startOverlayFn  func(ctx context.Context, bin string) (overlayHandle, error)
	disableOverlay  bool
}

// Manager resolves the platform-native desktop controller binary and serializes
// subagent runs so concurrent turns do not fight over desktop UI state.
type Manager struct {
	cfg          ManagerConfig
	logger       *slog.Logger
	runMu        sync.Mutex
	customRunner bool
}

type cliExecResult struct {
	Stdout    string
	Stderr    string
	ExitCode  int
	TimedOut  bool
	Truncated bool
}

// SubagentCLIInput is the internal tool schema exposed only to the isolated
// computer subagent for invoking win-ctl / mac-ctl.
type SubagentCLIInput struct {
	Args           []string `json:"args" jsonschema:"Arguments passed to win-ctl/mac-ctl (for example ['windows', '--app', 'tuka'], ['snapshot', '--window', '12345'], ['click', '--window', '12345', '@e5'], ['screenshot', '--window', '12345', '--grid'], ['scroll', '--window', '12345', '500', '300', '--direction', 'down', '--amount', '120'])."`
	TimeoutSeconds *int     `json:"timeout_seconds,omitempty" jsonschema:"Optional command timeout in seconds (1-180, default 45)."`
}

// SubagentCLIOutput is returned to the computer subagent after one CLI invocation.
type SubagentCLIOutput struct {
	Stdout         string                       `json:"stdout"`
	Stderr         string                       `json:"stderr,omitempty"`
	ExitCode       int                          `json:"exit_code"`
	TimedOut       bool                         `json:"timed_out,omitempty"`
	Truncated      bool                         `json:"truncated,omitempty"`
	ScreenshotPath string                       `json:"screenshot_path,omitempty"`
	ImageWidth     int                          `json:"image_width,omitempty"`
	ImageHeight    int                          `json:"image_height,omitempty"`
	Viewport       *subagentvision.ViewportMeta `json:"viewport,omitempty"`
	VisionAttached bool                         `json:"vision_attached,omitempty"`
}

// NewManager constructs a desktop computer-use manager.
func NewManager(cfg ManagerConfig) *Manager {
	if cfg.Logger == nil {
		cfg.Logger = slog.Default()
	}
	if cfg.goos == "" {
		cfg.goos = runtime.GOOS
	}
	if cfg.executablePath == nil {
		cfg.executablePath = os.Executable
	}
	if cfg.homeDir == nil {
		cfg.homeDir = os.UserHomeDir
	}
	if cfg.workingDir == nil {
		cfg.workingDir = os.Getwd
	}
	if cfg.statFile == nil {
		cfg.statFile = os.Stat
	}
	if cfg.lookPath == nil {
		cfg.lookPath = exec.LookPath
	}
	customRunner := cfg.runCLICommandFn != nil
	if cfg.runCLICommandFn == nil {
		cfg.runCLICommandFn = defaultRunCLICommand
	}
	return &Manager{
		cfg:          cfg,
		logger:       cfg.Logger,
		customRunner: customRunner,
	}
}

func (m *Manager) shouldStartOverlay() bool {
	if m == nil || m.cfg.goos == "darwin" || m.cfg.disableOverlay || !isOverlayEnabled() {
		return false
	}
	if m.cfg.startOverlayFn != nil {
		return true
	}
	if m.customRunner {
		return false
	}
	return m.cfg.goos == "windows"
}

func (m *Manager) startOverlay(ctx context.Context, bin string) (overlayHandle, error) {
	if m.cfg.startOverlayFn != nil {
		return m.cfg.startOverlayFn(ctx, bin)
	}
	return startNativeOverlayProcess(ctx, bin, m.logger)
}

// Platform returns the configured target operating system ("windows", "darwin", ...).
func (m *Manager) Platform() string {
	return m.cfg.goos
}

func (m *Manager) binaryName() (string, error) {
	switch m.cfg.goos {
	case "windows":
		return "win-ctl.exe", nil
	case "darwin":
		return "mac-ctl", nil
	default:
		return "", &tools.ToolError{
			Code:      tools.ErrorUnavailable,
			Operation: ToolName,
			Detail:    fmt.Sprintf("computer_agent currently supports Windows (win-ctl.exe) and macOS (mac-ctl), not %s", m.cfg.goos),
		}
	}
}

// ResolveBinary locates the native desktop controller executable (win-ctl.exe on
// Windows, mac-ctl on macOS).
func (m *Manager) ResolveBinary() (string, error) {
	binName, err := m.binaryName()
	if err != nil {
		return "", err
	}

	if explicit := strings.TrimSpace(m.cfg.ControlBin); explicit != "" {
		if m.fileExists(explicit) {
			return explicit, nil
		}
		if resolved, lookErr := m.cfg.lookPath(explicit); lookErr == nil {
			return resolved, nil
		}
		return "", &tools.ToolError{
			Code:      tools.ErrorUnavailable,
			Operation: ToolName,
			Detail:    fmt.Sprintf("configured computer control binary %q not found", explicit),
		}
	}

	candidates := make([]string, 0, 12)
	if exe, exeErr := m.cfg.executablePath(); exeErr == nil && strings.TrimSpace(exe) != "" {
		exeDir := filepath.Dir(exe)
		if m.cfg.goos == "darwin" {
			candidates = append(candidates, darwinHelperBinaryCandidates(exeDir, binName)...)
		}
		candidates = append(candidates,
			filepath.Join(exeDir, binName),
			filepath.Join(exeDir, "..", "Resources", binName),
		)
	}

	if wd, wdErr := m.cfg.workingDir(); wdErr == nil && strings.TrimSpace(wd) != "" {
		if m.cfg.goos == "windows" {
			candidates = append(candidates,
				filepath.Join(wd, "computer-use", "windows", "target", "release", binName),
				filepath.Join(wd, "..", "computer-use", "windows", "target", "release", binName),
				filepath.Join(wd, "computer-use", "bin", binName),
				filepath.Join(wd, "..", "computer-use", "bin", binName),
			)
		} else if m.cfg.goos == "darwin" {
			candidates = append(candidates,
				filepath.Join(wd, "computer-use", "macos", ".build", "release", binName),
				filepath.Join(wd, "..", "computer-use", "macos", ".build", "release", binName),
				filepath.Join(wd, "computer-use", "bin", binName),
				filepath.Join(wd, "..", "computer-use", "bin", binName),
			)
		}
	}

	if home, homeErr := m.cfg.homeDir(); homeErr == nil && strings.TrimSpace(home) != "" {
		if m.cfg.goos == "windows" {
			candidates = append(candidates,
				filepath.Join(home, ".tuka", "skills", "win-computer-use", "bin", binName),
				filepath.Join(home, ".agents", "skills", "win-computer-use", "bin", binName),
			)
		} else if m.cfg.goos == "darwin" {
			candidates = append(candidates,
				filepath.Join(home, ".tuka", "skills", "mac-computer-use", "bin", binName),
				filepath.Join(home, ".agents", "skills", "mac-computer-use", "bin", binName),
			)
		}
	}

	for _, c := range candidates {
		if m.fileExists(c) {
			if abs, absErr := filepath.Abs(c); absErr == nil {
				return abs, nil
			}
			return c, nil
		}
	}

	if resolved, lookErr := m.cfg.lookPath(binName); lookErr == nil {
		return resolved, nil
	}
	if m.cfg.goos == "windows" {
		if resolved, lookErr := m.cfg.lookPath("win-ctl"); lookErr == nil {
			return resolved, nil
		}
	}

	return "", &tools.ToolError{
		Code:      tools.ErrorUnavailable,
		Operation: ToolName,
		Detail: fmt.Sprintf(
			"native computer-use binary %q not found; build it via scripts/bundle-windows.ps1 (or scripts/bundle-macos.sh) or set TUKA_COMPUTER_CTL_BIN",
			binName,
		),
	}
}

func darwinHelperBinaryCandidates(exeDir, binName string) []string {
	helperApp := binName + ".app"
	return []string{
		filepath.Join(exeDir, "..", "Helpers", binName),
		filepath.Join(exeDir, "..", "Helpers", helperApp, "Contents", "MacOS", binName),
		filepath.Join(exeDir, helperApp, "Contents", "MacOS", binName),
	}
}

func (m *Manager) fileExists(path string) bool {
	info, err := m.cfg.statFile(path)
	return err == nil && !info.IsDir()
}

func (m *Manager) acquireRunSlot(ctx context.Context) (func(), error) {
	ch := make(chan struct{}, 1)
	go func() {
		m.runMu.Lock()
		select {
		case ch <- struct{}{}:
		default:
			m.runMu.Unlock()
		}
	}()
	select {
	case <-ch:
		var once sync.Once
		return func() {
			once.Do(func() { m.runMu.Unlock() })
		}, nil
	case <-ctx.Done():
		return nil, ctx.Err()
	}
}

// Called after stripping a redundant executable. Never pass unknown options to a legacy helper.
func strictMacCommand(args []string) (bool, error) {
	denied := &tools.ToolError{Code: tools.ErrorPermissionDenied, Operation: "computer_ctl", Detail: "unsupported macOS command or option"}
	write := false
	switch args[0] {
	case "windows", "list-windows", "snapshot", "screenshot", "capture", "doctor":
	case "click", "fill", "scroll", "key", "type":
		write = true
	default:
		return false, denied
	}
	mode := false
	for i, arg := range args {
		if !strings.HasPrefix(arg, "-") {
			continue
		}
		switch arg {
		case "--right", "--double":
			if args[0] != "click" {
				return false, denied
			}
		case "--mode", "--background":
			if mode || arg == "--mode" && (i+1 >= len(args) || args[i+1] != "auto" && args[i+1] != "background" && args[i+1] != "activate") {
				return false, denied
			}
			mode = true
		case "--window", "-w", "--pid", "--app", "-a", "--title", "-t", "--out", "-o", "--query", "-q", "--max-nodes", "--max-depth", "--on-screen", "--interactive", "--no-text", "--diff", "--bounds", "--with-bounds", "--grid", "--annotate", "--retina", "--wait", "--wait-ms", "--screenshot", "--direction", "--amount":
		default:
			return false, denied
		}
	}
	return write, nil
}

func (m *Manager) executeCLI(
	ctx context.Context,
	bin string,
	input SubagentCLIInput,
	screenshotDir string,
	seq int,
) (SubagentCLIOutput, error) {
	args, err := validateSubagentCLIArgs(input.Args)
	if err != nil {
		return SubagentCLIOutput{}, err
	}

	write := false
	if m.Platform() == "darwin" {
		write, err = strictMacCommand(args)
		if err != nil {
			return SubagentCLIOutput{}, err
		}
	}
	args, shotPath := normalizeScreenshotArgs(args, screenshotDir, seq)

	timeout := defaultCLITimeout
	if input.TimeoutSeconds != nil && *input.TimeoutSeconds > 0 {
		t := time.Duration(*input.TimeoutSeconds) * time.Second
		if t > maxCLITimeout {
			t = maxCLITimeout
		}
		timeout = t
	}
	cmdCtx, cancel := context.WithTimeout(ctx, timeout)
	defer cancel()

	if write {
		cap, probeErr := m.cfg.runCLICommandFn(cmdCtx, bin, []string{"capabilities"})
		if probeErr != nil || cap.ExitCode != 0 || cap.TimedOut || cap.Truncated || strings.TrimSpace(cap.Stdout) != "background-first-v4" {
			return SubagentCLIOutput{}, &tools.ToolError{Code: tools.ErrorUnavailable, Operation: "computer_ctl", Detail: "background-first helper unavailable; read only"}
		}
	}
	journal, _ := ctx.Value(subagentrun.ContextKey{}).(*subagentrun.Run)
	started := time.Now()
	commandID := 0
	if journal != nil {
		commandID = journal.NextCommand()
		journal.Record("command_start", map[string]any{"command_id": commandID, "computer_step": seq, "source": "subagent", "attempt": 1, "args": subagentrun.CLIArgs(args), "timeout_ms": timeout.Milliseconds()})
	}
	res, runErr := m.cfg.runCLICommandFn(cmdCtx, bin, args)
	if journal != nil {
		stdout, stderr, errText := res.Stdout, res.Stderr, ""
		if runErr != nil {
			errText = runErr.Error()
		}
		if subagentrun.PrivateCLIOutput(args) {
			stdout, stderr, errText = "<redacted>", "<redacted>", "<redacted>"
		}
		journal.Record("command_end", map[string]any{"command_id": commandID, "computer_step": seq, "attempt": 1, "duration_ms": time.Since(started).Milliseconds(), "exit_code": res.ExitCode, "timed_out": res.TimedOut, "truncated": res.Truncated, "stdout": subagentrun.BoundedData(stdout), "stderr": subagentrun.BoundedData(stderr), "error": errText, "screenshot_path": shotPath})
	}

	out := SubagentCLIOutput{
		Stdout:    strings.TrimSpace(res.Stdout),
		Stderr:    strings.TrimSpace(res.Stderr),
		ExitCode:  res.ExitCode,
		TimedOut:  res.TimedOut,
		Truncated: res.Truncated,
	}
	if runErr != nil {
		return out, &tools.ToolError{
			Code:      tools.ErrorUnavailable,
			Operation: "computer_ctl",
			Detail:    fmt.Sprintf("failed to execute %s: %v", filepath.Base(bin), runErr),
		}
	}

	if shotPath != "" && res.ExitCode == 0 {
		out.ScreenshotPath = shotPath
	}
	return out, nil
}

func actionLabel(args []string) string {
	if len(args) == 0 {
		return ""
	}
	first := strings.TrimSpace(args[0])
	lower := strings.ToLower(first)
	if lower == "win-ctl" || lower == "win-ctl.exe" || lower == "mac-ctl" {
		if len(args) < 2 {
			return ""
		}
		first = strings.TrimSpace(args[1])
	}
	return first
}

func validateSubagentCLIArgs(args []string) ([]string, error) {
	if len(args) == 0 {
		return nil, &tools.ToolError{
			Code:      tools.ErrorInvalidArgument,
			Operation: "computer_ctl",
			Detail:    "args must not be empty",
		}
	}
	if len(args) > maxCLIArgs {
		return nil, &tools.ToolError{
			Code:      tools.ErrorInvalidArgument,
			Operation: "computer_ctl",
			Detail:    fmt.Sprintf("args count exceeds limit (%d)", maxCLIArgs),
		}
	}

	cleaned := make([]string, 0, len(args))
	for _, raw := range args {
		if !utf8.ValidString(raw) || strings.IndexByte(raw, 0) >= 0 {
			return nil, &tools.ToolError{
				Code:      tools.ErrorInvalidArgument,
				Operation: "computer_ctl",
				Detail:    "args must be valid UTF-8 without NUL bytes",
			}
		}
		cleaned = append(cleaned, raw)
	}

	// Drop a redundant leading binary name if the model includes it.
	firstLower := strings.ToLower(strings.TrimSpace(cleaned[0]))
	if firstLower == "win-ctl" || firstLower == "win-ctl.exe" || firstLower == "mac-ctl" {
		cleaned = cleaned[1:]
		if len(cleaned) == 0 {
			return nil, &tools.ToolError{
				Code:      tools.ErrorInvalidArgument,
				Operation: "computer_ctl",
				Detail:    "args must include a subcommand",
			}
		}
	}

	allowedSubcommands := map[string]bool{
		"doctor":        true,
		"windows":       true,
		"list-windows":  true,
		"snapshot":      true,
		"screenshot":    true,
		"capture":       true,
		"click":         true,
		"fill":          true,
		"key":           true,
		"type":          true,
		"scroll":        true,
		"show":          true,
		"restore-focus": true,
	}

	subcmd := strings.ToLower(strings.TrimSpace(cleaned[0]))
	if !allowedSubcommands[subcmd] {
		return nil, &tools.ToolError{
			Code:      tools.ErrorPermissionDenied,
			Operation: "computer_ctl",
			Detail:    fmt.Sprintf("subcommand %q is not allowed in computer_ctl", cleaned[0]),
		}
	}

	for _, arg := range cleaned {
		lower := strings.ToLower(strings.TrimSpace(arg))
		if lower == "--allow-sensitive" || strings.HasPrefix(lower, "--allow-sensitive=") {
			return nil, &tools.ToolError{
				Code:      tools.ErrorPermissionDenied,
				Operation: "computer_ctl",
				Detail:    "flag --allow-sensitive is blocked by host safety policy",
			}
		}
	}

	return cleaned, nil
}

// normalizeScreenshotArgs ensures screenshot commands (and --screenshot flags on
// action commands) write into a predictable path inside screenshotDir so the
// subagent can pass screenshot_path directly to inspect_image.
func normalizeScreenshotArgs(args []string, screenshotDir string, seq int) ([]string, string) {
	if len(args) == 0 {
		return args, ""
	}
	out := append([]string(nil), args...)
	subcmd := strings.ToLower(strings.TrimSpace(out[0]))

	if subcmd == "screenshot" || subcmd == "capture" {
		for i := 1; i < len(out); i++ {
			a := out[i]
			if a == "-o" || a == "--out" {
				if i+1 < len(out) {
					p := normalizePathInDir(out[i+1], screenshotDir, seq)
					out[i+1] = p
					return out, p
				}
			}
			if strings.HasPrefix(a, "--out=") {
				raw := strings.TrimPrefix(a, "--out=")
				p := normalizePathInDir(raw, screenshotDir, seq)
				out[i] = "--out=" + p
				return out, p
			}
			if strings.HasPrefix(a, "-o=") {
				raw := strings.TrimPrefix(a, "-o=")
				p := normalizePathInDir(raw, screenshotDir, seq)
				out[i] = "-o=" + p
				return out, p
			}
		}

		// Look for a positional output path (skipping value flags).
		skipNext := false
		for i := 1; i < len(out); i++ {
			if skipNext {
				skipNext = false
				continue
			}
			a := out[i]
			if strings.HasPrefix(a, "-") {
				switch a {
				case "--window", "-w", "--app", "-a", "--title", "-t", "--pid":
					skipNext = true
				}
				continue
			}
			p := normalizePathInDir(a, screenshotDir, seq)
			out[i] = p
			return out, p
		}

		if screenshotDir == "" {
			return out, ""
		}
		target := filepath.Join(screenshotDir, fmt.Sprintf("shot-%d.png", seq))
		out = append(out, "-o", target)
		return out, target
	}

	// Action commands may pass `--screenshot <path>` or `--screenshot=<path>`.
	for i := 1; i < len(out); i++ {
		a := out[i]
		if a == "--screenshot" && i+1 < len(out) {
			p := normalizePathInDir(out[i+1], screenshotDir, seq)
			out[i+1] = p
			return out, p
		}
		if strings.HasPrefix(a, "--screenshot=") {
			raw := strings.TrimPrefix(a, "--screenshot=")
			p := normalizePathInDir(raw, screenshotDir, seq)
			out[i] = "--screenshot=" + p
			return out, p
		}
	}
	return out, ""
}

func normalizePathInDir(targetPath, screenshotDir string, seq int) string {
	trimmed := strings.TrimSpace(targetPath)
	if trimmed == "" || screenshotDir == "" {
		return trimmed
	}
	return filepath.Join(screenshotDir, fmt.Sprintf("shot-%d-%s", seq, filepath.Base(strings.ReplaceAll(trimmed, "\\", "/"))))
}

func defaultRunCLICommand(ctx context.Context, bin string, args []string) (cliExecResult, error) {
	cmd := exec.CommandContext(ctx, bin, args...)
	configureCLICommand(cmd)
	if addr := overlayAddrFromContext(ctx); addr != "" {
		cmd.Env = append(os.Environ(), overlayAddrEnv+"="+addr)
	}
	stdout := &boundedBuffer{limit: maxCLIOutputBytes}
	stderr := &boundedBuffer{limit: maxCLIOutputBytes}
	cmd.Stdout = stdout
	cmd.Stderr = stderr
	cmd.WaitDelay = 3 * time.Second

	err := cmd.Run()
	res := cliExecResult{
		Stdout:    stdout.String(),
		Stderr:    stderr.String(),
		Truncated: stdout.truncated || stderr.truncated,
	}
	if err == nil {
		return res, nil
	}
	if errors.Is(ctx.Err(), context.DeadlineExceeded) {
		res.TimedOut = true
		res.ExitCode = -1
		return res, nil
	}
	var exitErr *exec.ExitError
	if errors.As(err, &exitErr) {
		res.ExitCode = exitErr.ExitCode()
		return res, nil
	}
	return res, err
}

type boundedBuffer struct {
	buf       bytes.Buffer
	limit     int
	truncated bool
}

func (b *boundedBuffer) Write(p []byte) (int, error) {
	if b.limit <= 0 {
		return len(p), nil
	}
	remaining := b.limit - b.buf.Len()
	if remaining <= 0 {
		b.truncated = true
		return len(p), nil
	}
	if len(p) > remaining {
		_, _ = b.buf.Write(p[:remaining])
		b.truncated = true
		return len(p), nil
	}
	_, _ = b.buf.Write(p)
	return len(p), nil
}

func (b *boundedBuffer) String() string {
	return b.buf.String()
}
