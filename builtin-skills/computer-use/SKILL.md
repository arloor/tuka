---
name: computer-use
description: Background-first desktop application automation via Tuka's isolated computer subagent (`computer_agent`), backed by native `win-ctl` (Windows UI Automation + PrintWindow + PostMessageW) and `mac-ctl` (macOS AXUIElement + ScreenCaptureKit + CGEvent). Use when the user needs to inspect, screenshot, click, type, or automate native desktop applications (such as GPUI/Electron/Win32/AppKit apps) outside web browsers.
metadata:
  adk_additional_tools: inspect_image
---

# computer-use (Subagent Mode)

In Tuka, native desktop application control runs inside an **isolated computer subagent** via the `computer_agent` tool rather than directly in the main agent's shell. This keeps verbose UI Automation / Accessibility trees, annotated screenshots, and multi-step GUI exploration out of the main agent's context window.

## How to use

Call the `computer_agent` tool with a clear task description and completion criteria:

- `task` (required): What desktop operation to perform, what to inspect or verify, and when to stop.
- `app` (optional): Target application/process name substring (e.g. `tuka`, `notepad`, `WeChat`, `Finder`).
- `title` (optional): Optional window title substring filter.
- `window_id` (optional): Optional explicit target window ID (HWND on Windows / CGWindowID on macOS) when known.

## Scope and completion

- Preserve the user's scope. For a single-item lookup, request the item's identity, relevant field/value, and a stopping condition. Do not add a full inventory, unavailable history/diffs, or tool diagnostics as requirements.
- Example: “Read the target rule's account override field and value. Return once identified; report original value or enablement only if visible, otherwise say it is not shown. Read only.”
- If the current detail pane already answers the question, return the evidence. Additional screenshots or navigation are needed only to resolve a real ambiguity.
- A `partial` result may already answer the user’s question. Use verified findings first and explain uncertainty. Continue only for an unmet core requirement with new information or a materially different method; do not automatically repeat the same task.

## Background-first execution tiers

1. **L1 Semantic Background (`snapshot` + `@eN`)**: Uses Windows UI Automation (`Invoke` / `Toggle` / `Select` / `ExpandCollapse` / `SetValue`) or macOS `AXUIElement` without stealing foreground focus or moving the cursor—even when the window is occluded.
2. **Windows only: L2 Window/Process Event (`PostMessageW`)**: Handles scrolling, plain keys, text typing, and coordinate clicks when L1.5 semantic hit-testing cannot act. Runs in the background.
3. **Windows only: L3 Temporary Activation (`--mode activate`)**: Last resort only (global modifier shortcuts like `ctrl+b`, or apps verified via screenshot to ignore background messages), automatically restoring the user's previous foreground window and cursor afterward.

## Compact output (macOS & Windows)

Both `mac-ctl` and `win-ctl` return compact text for agents, with window IDs shown as `wid=` and controls as `@eN`. The subagent can use `snapshot --interactive` for interactive controls, `--query <text>` to match text, `--bounds` to include coordinates, and `--diff` for changes. Take a full snapshot first, keep the same filtering options for incremental reads, and use the latest references after each snapshot. A diff uses `+` / `~` / `-` for added / modified / removed nodes and falls back to a full snapshot when necessary.

## Important rules

- For web pages and browser workflows, use `browser_agent`. To stop a desktop task, cancel the current request in Tuka.
- Use `--direction up|down|left|right --amount 120` and verify visible rows. Windows uses wheel units. macOS requests 10% of the native scrollbar range at 120, capped at 25% per call; event gestures use pixels.
- Do **not** invoke `win-ctl` or `mac-ctl` directly in the main agent's `shell` for routine desktop automation—delegate to `computer_agent` so snapshots and visual loops stay isolated.
- Sensitive system/security/password apps (Windows Settings, Windows Security, UAC, Keychain, 1Password, Bitwarden, etc.) are blocked by default. Never attempt to bypass authentication, UAC, or CAPTCHAs.
- When `computer_agent` returns `screenshot_details` (or `screenshots`) and you genuinely need to visually verify a window state yourself, pick the exact screenshot `path` using `screenshot_details` (`step`, `kind`, `label`, `app`, `title`, `window_id`) rather than guessing by filename, and call `inspect_image` with that path. Avoid redundant `inspect_image` calls when the subagent already verified the outcome cleanly.
- By default, `win-ctl` / `mac-ctl` `screenshot` scales HiDPI/Retina captures (e.g. Windows 4K 200%, macOS 2×) down to 1× logical pixels for routine navigation. When the user wants an original, unscaled high-res PNG (such as README/documentation screenshots, font rendering / color-fringe checks, or pixel-level UI review), explicitly instruct `computer_agent` in `task` to pass `--retina` and omit `--grid` / `--annotate` for the final deliverable screenshot.

## Spaces / Virtual Desktops and read-only tasks

- On macOS, read hidden, minimized, offscreen and other-Space windows directly with `snapshot` / `screenshot` without `show` or switching Spaces.
- On Windows, read occluded windows on the current desktop and `[other-desktop]` windows directly with `snapshot` / `screenshot` without switching desktops. A `[minimized]` window reports Win32 minimized bounds. If inspection returns empty or stub output, use `show` before retrying.
- After `show_failed`, `window_other_space` or `window_other_desktop`, use the snapshot directly when it already contains nodes. Avoid repeated `show` calls.
- Try both Chinese and English identifiers with `--query`: e.g. 香港 and URL/Header values such as `hongkong` or `account`. A Chinese-only `matched=0` is not evidence of absence.
- macOS marks other-Space windows with `[other-space]` and reports `window_other_space` for blocked input. Its detection uses an offscreen window with normal bounds while the foreground window fills an active display. Windows uses `[other-desktop]` and `window_other_desktop` for windows on another virtual desktop. Occluded windows on the current Space or desktop remain on-screen.
- macOS: Snapshot the explicit window before each write. `auto` prefers AX, then eligible PID clicks and scrolling, then temporary foreground activation only when necessary (may change Spaces; focus restoration is best effort). A coordinate single click first resolves a unique AX branch. If AX cannot act, try a single PID click without a bundle allowlist. Some apps ignore it. Explicit right or double clicks can also use PID. Never substitute double for single. Verify ordinary AXPress and PID clicks via the resulting UI; do not replay. `key` and `type` require foreground. Use `--mode background` to prohibit activation. For scrolling, `pid_event` means dispatched only: wait and verify the pane before using `--mode activate` for a confirmed no-op away from a boundary. Never replay uncertain actions.
- Windows only: use `show --window <WID> --no-restore-focus` if necessary and return `previousPid` via `restore-focus --pid` (`win_show` / `win_restore_focus`).
