# Desktop Computer-Use (`win-ctl` / `mac-ctl`)

Desktop task delegation (**standalone Skill + MCP → local daemon → isolated worker**).

External agents now use `tukad computer-use run` or `tukad computer-use mcp`.
The daemon owns model configuration, persistent sessions, run logs, device control,
and cancellation. Each task launches `tukad --automation-worker`; the external
agent receives a summary and evidence paths. The native controllers remain available
for diagnostics:

- **Windows (`windows/` → `bin/win-ctl.exe`)**: Native Rust binary using Win32, COM UI Automation, `PrintWindow(PW_RENDERFULLCONTENT)`, `PostMessageW`, and `SendInput` (Per-Monitor DPI v2 aware).
- **macOS (`macos/` → `bin/mac-ctl`)**: Native Swift binary using `AXUIElement` and `ScreenCaptureKit`.

## Quick Install on Windows

```powershell
pwsh -NoProfile -ExecutionPolicy Bypass -File .\install.ps1
```

This runs unit tests, builds `bin\win-ctl.exe` and `bin\tukad.exe`, installs the Agent Skill to `%USERPROFILE%\.tuka\skills\win-computer-use\`, and runs `win-ctl doctor`.

Like `mac-ctl`, `win-ctl` returns compact agent output with `wid=` window IDs and `@eN` control references. Windows snapshots support `--interactive`, `--query`, `--bounds`, and `--diff`. Window listings report `[minimized]`, `[hidden]`, `[offscreen]`, `[other-desktop]`, and `[tray] [no-window]`. Use `show` to reveal a window and `restore-focus --pid <previousPid>` after temporarily switching desktops for interaction. The daemon automatically returns outstanding focus when the task ends. See the [native controller reference](references/native-controller.md) for commands and examples.

### Windows MCP Server Configuration (`%USERPROFILE%\.gemini\config\mcp_config.json`)

```json
{
  "mcpServers": {
    "win-computer-use": {
      "command": "C:\\Users\\<your-user>\\.tuka\\skills\\win-computer-use\\bin\\tukad.exe",
      "args": ["computer-use", "mcp"]
    }
  }
}
```

---

## macOS (`mac-ctl`)

Designed for **Antigravity**, **Tuka**, **Codex**, **Claude Code**, and any local coding agent that needs to inspect, screenshot, and interact with macOS desktop applications **without stealing foreground focus whenever possible**.

## macOS background-first mode

Snapshot the explicit window before each write. `auto` prefers AX, then eligible PID clicks and scrolling, then temporary foreground activation only when necessary (may change Spaces; focus restoration is best effort). A coordinate single click first resolves a unique AX branch. If AX cannot act, try a single PID click without a bundle allowlist. Some apps ignore it. Explicit right or double clicks can also use PID. Never substitute double for single. Verify ordinary AXPress and PID clicks via the resulting UI; do not replay. `key` and `type` require foreground. Use `--mode background` to prohibit activation. For scrolling, `pid_event` means dispatched only: wait and verify the pane before using `--mode activate` for a confirmed no-op away from a boundary. Never replay uncertain actions. Setting `TUKA_MAC_AX_GRANTS` restricts writes to listed AX `bundleID:action` pairs (empty means read-only).

## Requirements

- macOS 14+ (tested on macOS 15.7 Apple Silicon)
- Swift 5.10+ / Command Line Tools (`xcode-select --install`)
- macOS Permissions granted to the host app running `mac-ctl`:
  - **Screen Recording** (`System Settings → Privacy & Security → Screen & System Audio Recording`)
  - **Accessibility** (`System Settings → Privacy & Security → Accessibility`)

## Build and use on macOS

The source is maintained in this Tuka repository under `computer-use/macos/`. A bundled Tuka installation includes the controller at `/Applications/Tuka.app/Contents/Helpers/mac-ctl`; no separate global skill installation is needed for Tuka.

To build a standalone binary from this repository:

```bash
cd /path/to/tuka/computer-use
./install.sh
./bin/mac-ctl doctor
```

## CLI Quick Reference

All commands return compact text for agents, including errors. Repeated labels and internal AX paths/actions are omitted; coordinates are included only when requested for snapshots. There are no JSON output switches. MCP still uses JSON-RPC framing, with compact text in tool content and inline PNGs for screenshots. Snapshot caches remain JSON internally.

```bash
MAC_CTL="/Applications/Tuka.app/Contents/Helpers/mac-ctl"

# Discover windows
"$MAC_CTL" windows --app Calculator

# Capture Accessibility tree (@e1, @e2...) in background
"$MAC_CTL" snapshot --window <WID>
"$MAC_CTL" snapshot --window <WID> --interactive
"$MAC_CTL" snapshot --window <WID> --query "Submit"
"$MAC_CTL" snapshot --window <WID> --bounds
"$MAC_CTL" snapshot --window <WID> --diff

# Capture background window screenshot (with @eN boxes or 100px grid)
"$MAC_CTL" screenshot --window <WID> -o /tmp/win.png --annotate
"$MAC_CTL" screenshot --window <WID> -o /tmp/win.png --grid

# Request background-only click & fill
"$MAC_CTL" click --mode background --window <WID> @e6 --wait-ms 200 --screenshot /tmp/after.png
"$MAC_CTL" fill --mode background --window <WID> @e3 "hello world"

"$MAC_CTL" scroll --window <WID> 500 300 --direction down --amount 120
```

For `--diff`, first take a full snapshot and keep the same filtering options on subsequent calls. Changes are marked `+` (added), `~` (modified), and `-` (removed). Always use the latest `@eN` references; when the baseline is incomplete or too many references have shifted, the controller returns a full snapshot instead.

### Scroll direction and verification

Use `mac-ctl scroll --window <WID> <rx> <ry> --direction down --amount 120`
or MCP `mac_scroll` with `direction` and `amount`. Directions `up/down/left/right`
mean which content to reveal. 120 requests 10% of native scrollbar progress, capped at 25% per action.

The old CLI `--dx/--dy` and MCP `dx/dy` arguments have been removed; callers must
supply `direction`. Removed arguments are rejected even alongside valid direction
input, preventing silent execution of an outdated command. Windows `win-ctl` /
`win_scroll` use the same direction/amount interface, with amount in wheel units
(120 per notch, range 1–32767), while macOS uses normalized AX progress or gesture pixels. The controller owns
the platform-specific sign mapping.

Coordinates are logical points from the window's top-left and must lie inside
the intended pane. Start with a small scroll and compare visible rows or scrollbar
position after updates settle. If unchanged, check pane hit-testing and boundaries
without retrying uncertain writes. Keep user preferences and
utilities unchanged. Browser automation uses its own semantic interface, e.g.
`scroll down 300 --selector <verified-container>` for nested panes.

## Standalone Skill and Antigravity MCP

Build both the daemon/client and native controller:

```bash
./install.sh
# Optionally install the self-contained Skill (including binaries/references):
./install.sh --install-skill --skill-dir "$HOME/.agents/skills/win-computer-use"
```

On Windows use `install.ps1` (builds both executables and installs the Skill by
default). Builds require the Go toolchain specified in `../daemon/go.mod` plus
Swift on macOS or Rust on Windows. Network proxy environment variables are inherited.

Start the updated Tuka app, or run `./bin/tukad --addr 127.0.0.1:0` for a standalone
daemon. Configure a model in Tuka's data-directory `config.json` or through the
existing provider environment variables. Do not run a second daemon against the
same data directory while Tuka is active. The standalone CLI and MCP reuse the
running daemon, so they share the device control queue with Tuka. They never auto-start a second instance.

```bash
./bin/tukad computer-use status
./bin/tukad computer-use run --app Calculator --task 'Read the current display; do not click or type'
```

Load this folder's `SKILL.md` in the external agent, or configure
`~/.gemini/config/mcp_config.json`:

```json
{
  "mcpServers": {
    "computer-use": {
      "command": "/Applications/Tuka.app/Contents/MacOS/tukad",
      "args": ["computer-use", "mcp"]
    }
  }
}
```

A standalone installation can use its absolute `bin/tukad` path instead. Windows
uses `bin/tukad.exe`. Refresh the MCP connection after changing configuration.
The tools are `computer_agent` and `computer_status`. MCP startup and tool discovery work without a running daemon;
actual calls report a clear connection error until the daemon is ready.

The daemon atomically publishes a private `computer-endpoint.json` (0600 on Unix)
containing its loopback address and token, and removes its own file on shutdown.
Clients re-read this file for each request so a daemon restart does not require an
MCP restart. Custom data directories use `TUKA_DATA_DIR` or a subcommand
`--data-dir` flag; explicit connections use `TUKA_DAEMON_URL` plus
`TUKA_DAEMON_TOKEN`. Tokens must not be placed in command arguments. Loopback
connections bypass outbound proxies; model traffic retains the normal proxy setup.

`run` supports `--task`, `--app`, `--title`, `--window`, and `--model`. Each call
creates a fresh persisted session; include prior findings when continuing a task.
JSON results include summary, evidence paths, journal ID and partial/stop status.
Partial results have a nonzero CLI exit status and MCP `isError=true`.
Ctrl-C, request cancellation, and MCP disconnect cancel the task and worker.
`status` lists control runs and their current state. Control IDs differ from
journal IDs in task results.

For native-controller debugging only, `mac-ctl mcp` / `win-ctl mcp` still expose
the original low-level tools. They do not invoke the daemon worker and are not
the recommended external-agent configuration.

## Safety Guardrails

- macOS writes require an explicit `--window` and a matching snapshot.
- Sensitive security & credential apps (`System Settings`, `Keychain Access`, `Passwords`, `1Password`, `Bitwarden`, `KeePassXC`, `SecurityAgent`, `CoreAuthUI`) are blocked in all macOS modes.
- `AXSecureTextField` password values are always redacted as `<redacted>`.
