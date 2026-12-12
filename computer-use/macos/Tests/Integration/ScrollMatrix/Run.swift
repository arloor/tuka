// Test-only. A caller cannot supply a target PID, window, executable or coordinates.
import AppKit
@testable import MacCtlCore

private func require(_ ok: Bool, _ reason: String) throws {
    if !ok { throw ProbeError(reason) }
}
private func delay(_ ms: Int) async throws {
    try await Task.sleep(nanoseconds: UInt64(ms) * 1_000_000)
}
private func offset(_ file: URL) async throws -> (Double, Double) {
    for _ in 0..<25 {
        if let s = try? String(contentsOf: file, encoding: .utf8) {
            let parts = s.split(separator: " ").compactMap { Double($0) }
            if parts.count >= 2 && parts[1] > 1500 {
                return (parts[0], parts.count == 3 ? parts[2] : 0)
            }
        }
        try await delay(20)
    }
    throw ProbeError("no live scroll range")
}
@main struct Run {
    static func main() async {
        do { try await run() } catch { print("ERROR", error); exit(1) }
    }
    static func run() async throws {
        let a = CommandLine.arguments
        guard a.count == 7, a[1] == "--confirmed-gui", ["AX", "PID", "switch", "single", "double", "right"].contains(a[3]),
              let display = UInt32(a[5]) else { throw ProbeError("use matrix.py") }
        let kind = a[2], route = a[3], mode = a[4]
        let clicking = ["single", "double", "right"].contains(route)
        let dir = URL(fileURLWithPath: a[6], isDirectory: true)
        let root = URL(fileURLWithPath: a[0]).deletingLastPathComponent()
        let state = dir.appendingPathComponent("offset")
        let d = display == 0 ? CGMainDisplayID() : display
        let bounds = CGDisplayBounds(d)
        let proc = Process()
        var env = ProcessInfo.processInfo.environment
        env.removeValue(forKey: "TUKA_MAC_AX_GRANTS")
        env["CLICK_MATRIX"] = clicking ? "1" : "0"
        env["STATE"] = state.path
        env["DISPLAY_ID"] = String(d)
        let bundle: String
        switch kind {
        case "electron":
            proc.executableURL = root.appendingPathComponent("electron/Electron.app/Contents/MacOS/Electron")
            let profile = dir.appendingPathComponent("profile").path
            env["PROFILE"] = profile
            proc.arguments = ["--user-data-dir=" + profile, root.appendingPathComponent("fixture.js").path]
            bundle = "com.github.Electron"
        case "gpui":
            proc.executableURL = root.appendingPathComponent(route == "switch" ? "Switch.app/Contents/MacOS/switch-check" : "GP.app/Contents/MacOS/gp-check")
            proc.arguments = [String(d)]
            bundle = "dev.arloor.strict-gp"
        case "appkit", "swiftui":
            proc.executableURL = root.appendingPathComponent("Native.app/Contents/MacOS/native")
            proc.arguments = [String(d), kind, mode]
            bundle = "dev.arloor.strict-native"
        default: throw ProbeError("unknown fixture")
        }
        proc.environment = env
        try proc.run()
        defer {
            if kind == "electron" {
                try? Data().write(to: state.appendingPathExtension("stop"))
                for _ in 0..<40 where proc.isRunning { usleep(20000) }
            }
            if proc.isRunning { proc.terminate(); proc.waitUntilExit() }
        }
        let pid = proc.processIdentifier
        try await delay(kind == "electron" ? 2200 : 1150)
        let ws = WindowManager.listWindows(pidFilter: pid, includeOffScreen: false)
        let title = kind == "gpui" ? "Strict GPUI Fixture" : "Strict Scroll " + kind
        guard proc.isRunning, let w = ws.first(where: { $0.bundleId == bundle && $0.pid == pid && $0.title == title }),
              let initial = windows().first(where: { $0.id == w.windowId && $0.pid == pid && $0.on }),
              bounds.contains(initial.rect), (!w.isFrontmost || mode == "covered" || mode == "full") else { throw ProbeError("fixture placement: running=\(proc.isRunning) windows=\(ws)") }
        let decoy = ws.first { $0.title == "Strict decoy" }
        try require(mode != "windows" || decoy != nil, "missing decoy")
        try Data().write(to: dir.appendingPathComponent("ready"))
        let guardFile = dir.appendingPathComponent("guard")
        for _ in 0..<120 where !FileManager.default.fileExists(atPath: guardFile.path) { try await delay(50) }
        guard let gp = Int32(try String(contentsOf: guardFile, encoding: .utf8)),
              let guardApp = NSRunningApplication(processIdentifier: gp), guardApp.bundleIdentifier == "dev.arloor.strict-fixture",
              let g = windows().first(where: { $0.pid == gp && $0.on && $0.layer == 0 }),
              let t = windows().first(where: { $0.id == initial.id && $0.pid == pid }),
              t.rect == initial.rect, t.on == (mode != "full"), let cursor = CGEvent(source: nil)?.location
        else { throw ProbeError("guard or Space placement") }
        let sel = WindowSelector(windowId: t.id, pid: pid)
        let cache = Accessibility.sessionFileURL(windowId: t.id)
        try require(!FileManager.default.fileExists(atPath: cache.path), "foreign cache")
        defer { if Accessibility.loadSnapshot(windowId: t.id)?.window.pid == pid { try? FileManager.default.removeItem(at: cache) } }
        let cover = decoy?.windowId ?? g.id
        let covered = mode == "covered" || mode == "windows"
        var base = Sample(front: g, target: t, guardApp: guardApp)
        // Only settle launch ordering before any snapshot or gesture.
        for _ in 0..<12 where covered && !base.ahead.contains(cover) {
            try await delay(50)
            base = Sample(front: g, target: t, guardApp: guardApp)
        }
        try require(base.spaceID >= 0 && (!covered || base.ahead.contains(cover)), "unable to verify cover/Space: guard=\(g.rect) target=\(t.rect)")
        try require(mode != "covered" || g.rect.contains(t.rect), "incomplete coverage")
        if mode == "windows" {
            try require(windows().contains { $0.id == cover && $0.pid == pid && $0.on && $0.rect.contains(CGPoint(x: t.rect.midX, y: t.rect.midY)) }, "decoy placement")
        }
        func safe() throws {
            let s = Sample(front: g, target: t, guardApp: guardApp)
            try require(proc.isRunning && guardApp.isActive && s.axFocused == gp && !s.targetActive && s.frontOn
                && s.cursor == cursor && s.spaceID == base.spaceID && s.targetOn == t.on && s.targetBounds == t.rect
                && s.frontBounds == g.rect && (!covered || s.ahead.contains(cover)) && CGDisplayIsActive(d) != 0
                && CGDisplayBounds(d) == bounds, "isolation changed")
        }
        try safe()
        let monitor = Monitor(front: g, target: t, cover: cover, guardApp: guardApp)
        var rows = [[String: Any]]()
        defer {
            let trace = monitor.end(baseline: base)
            let result: [String: Any] = ["target": pid, "guard": gp, "wid": t.id, "display": d, "rows": rows, "trace": trace]
            try? writeJSON(result, to: dir.appendingPathComponent("result.json"))
        }
        if clicking {
            try await clickMatrix(action: route, window: w, state: state, rows: &rows, safe: safe)
            return
        }
        _ = try Engine.snapshot(selector: sel)
        try await delay(route == "switch" ? 700 : 450)
        let x = t.rect.width / (mode == "panes" ? 4 : 2), y = t.rect.height / 2
        let input = try ScrollInput(direction: .down, amount: 120)
        if route != "switch" {
            let start = try await offset(state)
            try require(abs(start.0) < 1 && start.1 == 0, "not at top")
        }
        let count = mode == "stress" ? 100 : (route == "switch" ? 4 : 3)
        for index in 0..<count {
            try safe()
            let snap = try Engine.snapshot(selector: sel)
            let before = route == "switch" ? (0.0, 0.0) : try await offset(state)
            try safe()
            var status: String
            if route == "switch" && index > 0 {
                if let node = snap.nodes.first(where: { ["AXSwitch", "AXCheckBox"].contains($0.role) }) {
                    status = try await Engine.click(selector: sel, ref: node.ref).detail
                } else { status = "no switch ref" }
            } else if route != "PID" {
                do { status = try await Engine.scroll(selector: sel, rx: x, ry: y, input: input).detail }
                catch let e as MacCtlError {
                    if e.code != "background_action_unsupported" {
                        rows.append(["status": e.code, "nodes": snap.nodeCount, "before": before.0])
                        throw e
                    }
                    status = e.code
                }
            } else {
                guard let symbol = dlsym(UnsafeMutableRawPointer(bitPattern: -2), "CGEventSetWindowLocation") else { throw ProbeError("missing local coordinates") }
                let local = unsafeBitCast(symbol, to: (@convention(c) (CGEvent, Double, Double) -> Void).self)
                for event in try EventInjector.makeScrollEvents(input: input) {
                    try safe()
                    event.location = CGPoint(x: t.rect.minX + x, y: t.rect.minY + y)
                    local(event, x, t.rect.height - y)
                    for field in [CGEventField.mouseEventWindowUnderMousePointer, .mouseEventWindowUnderMousePointerThatCanHandleThisEvent, CGEventField(rawValue: 51)!] {
                        event.setIntegerValueField(field, value: Int64(t.id))
                    }
                    event.timestamp = DispatchTime.now().uptimeNanoseconds
                    event.postToPid(pid)
                    try await delay(20)
                }
                status = "posted"
            }
            try await delay(355)
            try safe()
            var after = route == "switch" ? (0.0, 0.0) : try await offset(state)
            // Never replay a gesture on a late frame. Observe the receiver only.
            var extraWait = 0
            while route == "PID" && after.0 == before.0 && after.1 == 0 && extraWait < 1500 {
                try await delay(100)
                try safe()
                extraWait += 100
                after = try await offset(state)
            }
            let modified = try? state.resourceValues(forKeys: [.contentModificationDateKey]).contentModificationDate
            let age = modified.map { -$0.timeIntervalSinceNow } ?? -1
            rows.append(["extraWaitMs": extraWait, "stateAgeSec": age, "before": before.0, "after": after.0, "otherBefore": before.1, "otherAfter": after.1, "status": status, "nodes": snap.nodeCount])
            print(index, status, before, after); fflush(stdout)
            try require(before.1 == 0 && after.1 == 0, "decoy moved")
            if route != "switch" && status != "background_action_unsupported" { try require(after.0 > before.0, "no forward motion") }
        }
    }
}

// No global posting or activation. The receiver owns the counters; delivery alone is not success.
private func clickMatrix(action: String, window: WindowInfo, state: URL, rows: inout [[String: Any]], safe: () throws -> Void) async throws {
    func counters() async throws -> [Int] {
        for _ in 0..<20 {
            if let modified = try? URL(fileURLWithPath: state.path).resourceValues(forKeys: [.contentModificationDateKey]).contentModificationDate,
               abs(modified.timeIntervalSinceNow) < 0.4,
               let text = try? String(contentsOf: state, encoding: .utf8) {
                let values = text.split(separator: " ").compactMap { Double($0).map(Int.init) }
                if values.count == 4 { return values }
            }
            try await delay(25)
        }
        throw ProbeError("missing receiver heartbeat")
    }
    let point = CGPoint(x: window.bounds.w / 2, y: window.bounds.h / 2)
    let before = try await counters()
    try require(before == [0, 0, 0, 0], "unexpected callback")
    // Exercise the production event builder directly, without AX or foreground fallback.
    let kind = try ClickKind(right: action == "right", double: action == "double")
    guard let events = try EventInjector.routedClick(kind, window: window, point: point) else {
        throw ProbeError("no window routing")
    }
    for i in stride(from: 0, to: events.count, by: 2) {
        let pair = events[i...i+1]
        try safe()
        for event in pair {
            event.timestamp = DispatchTime.now().uptimeNanoseconds
            event.postToPid(window.pid)
            usleep(20_000)
        }
        try await delay(45)
    }
    for _ in 0..<16 { try await delay(60); try safe() }
    let after = try await counters()
    rows.append(["action": action, "before": before, "after": after])
    try require(after[3] == 0, "wrong window")
}
