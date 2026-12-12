# macOS integration matrix

[后台操控决策与下一轮验收计划](../../../../docs/background-automation.md)

[2026-12-12 后台滚动对照、扩展用例与复跑说明](ScrollMatrix/README.md) · [脱敏观测数据](ScrollMatrix/observations.json)

PID posting is experimental and confined to disposable test receivers. It is not a production fallback.

Historical foreground experiments only (not strict acceptance; require explicit GUI consent):

```sh
computer-use/macos/Tests/Integration/run_all.sh --legacy-gui --output /tmp/tuka-red-report
# Select the freshly rebuilt release binary:
computer-use/macos/Tests/Integration/run_all.sh --legacy-gui --configuration release --output /tmp/tuka-red-release
```

The runner always builds **both** configurations from the current tree, runs all
Swift tests and both Go packages (with `-gcflags="all=-N -l"`), then runs the two
existing integration tests and the new matrix. It continues after failures and
returns nonzero for RED assertions. It records source/binary SHA-256 identities,
per-suite logs, durations, and machine-readable assertions. It never installs the
binary or edits production code.

Accessibility and Screen Recording must already be authorized. The host does not
request permissions. Keep the desktop idle during invariant measurements; mouse
or focus changes caused by another user/process are failures of the observation,
not automatically proof of a controller bug. The trace includes timestamps and
the in-flight command. Mos and Natural Scrolling are verified, never changed.

`RedMatrix.swift` uses an inactive, nonactivating 600×440 native host and opaque
cover. It re-establishes occlusion between actions if a previous action raised the
target, retaining the violation. A separate status-item process has never created
a normal window. Hidden/minimized/orderOut preconditions are asserted. Every input
assertion checks host control state or received events, not just `ok` output.
The default NSButton is not overridden: on this macOS it accepts first mouse;
separate default-false and explicit-true custom NSViews test both policies.

The grid tests all directions and amounts 1/5/120/300/**400**, covering both the
request and original plan. Every case creates fresh native scroll views so a
previous view's asynchronous scrolling cannot contaminate the next case. Exact
received pixel deltas, phases and coordinates are distinct from native content
movement; AppKit animation/scroll policy can make the latter differ. The GPUI
consumer uses `window.frame.height - event.locationInWindow.y` and records all
precise deltas/phases. Its tests use asymmetric top and bottom positions.

A separate queue samples frontmost PID, cursor and relative window ordering every
15 ms, recording the actual largest sampling gap (macOS scheduling is not real
time). Z-order assertions compare against windows that were ahead of the target.
The overlay test launches the actual CLI and sends background/foreground click,
scroll and status events through stdin. `OverlayRenderingProbe.swift` additionally
executes layer-state assertions against temporary concatenations of the unchanged
current production sources; it does not claim compositor pixel verification.

The suite deliberately does not synthesize physical modifier keys or activate
user applications. The Swift source-state test and source audit detect nonprivate
CGEvent sources. The Go prompt test requires an explicit restore-before-activate
prohibition for invisible windows. S3.3 activation latency and the plan's S4.1
foreground/background comparison are not exercised because they would deliberately
switch foreground focus. S4.3 performs a read-only `windows --app` preflight
(default `MITM Desktop`, override with `--real-app`); it never sends input to a real
user app. An unavailable/offscreen real target is reported as unverified, not PASS.

Each command has a deadline, the matrix has a 58-second watchdog, and the runner
kills only process groups it created on failure, timeout or interrupt. Scratch
files, snapshot caches, helper executables, PNGs, status items and windows are
removed; logs/results remain in the output directory. Native AppKit and the full
40-case scroll matrix make the UI suite take roughly 40–45 seconds on this machine,
longer than the requested 15–30 second target. Build/unit-test time is additional.


Phase 2 implementation and exact remaining failures are in [GREEN_REPORT.md](GREEN_REPORT.md).
The report name does not imply the suite is green. The final measured runner takes about
62 seconds; its matrix takes about 45 seconds, exceeding the requested 20–35 second target.

For independent first-mouse/ordering and native-scroll experiments, add `--investigate`.
`PointerDeliveryProbe.swift` tests only its own fresh windows and records rejected
Command/fake-double-click alternatives. `ScrollInterpretation.swift` compares in-process
AppKit delivery (bypassing Mos) with PID delivery and logs raw scroll fields.
These diagnostics add runtime and do not replace the strict matrix assertions.

The tray fixture now implements actual status-item/reopen behavior and waits until ready.
Lifecycle tests call `show`; genuine and lying stateful controls supplement the original
stateless liar. Private-source tests check the allocated runtime state ID, not the -1
allocation-request constant. Retina fallback has a unit regression that removes its
source PNG before encoding the returned image.

## Strict background (current)

The earlier RED/GREEN reports and general matrix above describe legacy PID/activation behavior, not acceptance for strict mode. Do not run GUI tests unattended.

From `computer-use/macos`, `bash Tests/Integration/build-strict.sh` compiles the helper and both probes. `.build/display-probe` checks selectors only. `.build/display-probe --self-test` exercises synthetic topology comparisons without mounting anything. `--confirmed-empty-display` requests a 1440×900 1× extension at 30 Hz for at least 2 seconds and 100 stable observations. The separate `--confirmed-app-display` option holds it for 8 seconds for an external disposable fixture; only use after both GUI runs and the empty test pass. Both mounts need explicit consent. Wait for `ready id=...` before launching any fixture, check its PID, bundle, bounds and foreground state, then close it before teardown. A display probe exit of 0 alone does not verify any application action. When the virtual output lacks a CGDisplayMode the probe requires matching CG dimensions, NSScreen backing scale and fixed refresh intervals; original displays always require readable, unchanged CG modes. It checks original modes, primary, cursor entry and teardown, without warping or reconfiguring displays. A crash, KVM or sleep test needs external observation. Do not retry after a failed restore.

After explicit GUI consent: `bash Tests/Integration/run_all.sh --cross-space --confirmed-gui same` or `--confirmed-gui full`. The disposable guard deliberately becomes foreground (and enters fullscreen for full). Keep input idle for this baseline. The target has a second decoy window and reports independent state. Only the fixture bundle receives grants in the child environment. The runner stops on the first uncertain result, records traces including sampling gaps, and never uses real app targets or activation recovery. Each run attempts 20 checkbox, text and scrollbar actions. No claim of concurrent input isolation until a separate monitored test. The virtual display test does not place windows or run this matrix automatically.

The runner launches `.build/StrictFixture.app/Contents/MacOS/CrossSpaceProbe`; the controller itself remains a bare executable. The full case creates a covered main window plus a non-main decoy before entering fullscreen. This exercises providers that expose the target via AXMainWindow even when AXWindows is empty. If only the decoy is exposed, a matching title or position is not enough to authorize input. A fresh snapshot is required after upgrading from the legacy process-start cache format. Inspect `cross-space.json` for action verification, cursor, foreground, Space and cover samples, and `CrossSpaceProbe.log` for setup/AX diagnostics.
