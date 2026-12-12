import AppKit
import ApplicationServices

/// Validate before resolving any target.
public enum BackgroundPolicy {
    public static let denied = MacCtlError("background_requires_activation", "此模式或授权不允许该操作。")
    static let ambiguous = MacCtlError("background_target_ambiguous", "目标或前台状态无法确认，请重新读取窗口和快照。")
    static let unknown = MacCtlError("background_effect_unverified", "可能已经生效，只读核对，不要重复执行。")
    static let changed = MacCtlError("background_isolation_changed", "前台或窗口状态变化，停止写入，不恢复焦点。")
    static let unsupported = MacCtlError("background_action_unsupported", "此目标没有已验证的后台操作路径。")

    // LaunchServices can omit launchDate for executables started via Process.
    // Use the same kernel identity at capture, resolution and every mutation check.
    static func processStartMicros(_ pid: Int32) -> UInt64? {
        var info = proc_bsdinfo()
        let size = Int32(MemoryLayout<proc_bsdinfo>.size)
        guard pid > 0, proc_pidinfo(pid, PROC_PIDTBSDINFO, 0, &info, size) == size,
              info.pbi_pid == UInt32(pid), info.pbi_start_tvsec > 0, info.pbi_start_tvusec < 1_000_000
        else { return nil }
        return info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec
    }

    public static func validate(_ args: [String]) throws {
        var modeSeen = false
        var windowSeen = false
        var pidSeen = false
        for (i, raw) in args.enumerated() {
            if raw == "--" { break }
            let pair = raw.lowercased().split(separator: "=", maxSplits: 1, omittingEmptySubsequences: false)
            switch pair.first {
            case "--activate", "--no-restore-focus", "--restore-focus", "--allow-sensitive": throw denied
            case "--mode", "--background":
                guard !modeSeen, raw == raw.lowercased() else { throw denied }
                modeSeen = true
                if raw == "--background" { continue }
                let value = pair.count == 2 ? String(pair[1]) : (i + 1 < args.count ? args[i + 1] : "")
                guard ["auto", "background", "activate"].contains(value) else { throw denied }
            case "--pid":
                let value = pair.count == 2 ? String(pair[1]) : (i + 1 < args.count ? args[i + 1] : "")
                guard !pidSeen, let pid = Int32(value), pid > 0 else { throw ambiguous }
                pidSeen = true
            case "--window", "-w":
                guard !windowSeen else { throw ambiguous }
                windowSeen = true
            default: break
            }
        }
    }

    // Host-only exact bundle:action pairs. No wildcards, foreground or PID input grants.
    static func approved(_ bundle: String, action: String, grants: String) -> Bool {
        !bundle.isEmpty && ["click", "fill", "scroll"].contains(action)
            && grants.split(separator: ",").contains(Substring("\(bundle):\(action)"))
    }
}

/// Sample both sides of each AX mutation. Never warp the cursor or repair focus.
struct BackgroundTarget {
    let window: WindowInfo
    let snapshot: SnapshotResult
    let front: Int32
    let axOnly: Bool
    let focused: AXUIElement
    private let spaces: [UInt64]
    private let covers: [UInt32]

    static func focusedWindow(_ pid: Int32) -> AXUIElement? {
        var value: CFTypeRef?
        guard AXUIElementCopyAttributeValue(AXUIElementCreateApplication(pid), kAXFocusedWindowAttribute as CFString, &value) == .success,
              let value, CFGetTypeID(value) == AXUIElementGetTypeID() else { return nil }
        return (value as! AXUIElement)
    }

    private static func activeSpaces() -> [UInt64]? {
        let handle = UnsafeMutableRawPointer(bitPattern: -2)
        guard let symbol = dlsym(handle, "SLSCopyManagedDisplaySpaces"),
              let conn = dlsym(handle, "SLSMainConnectionID") else { return nil }
        let copy = unsafeBitCast(symbol, to: (@convention(c) (Int32) -> Unmanaged<CFArray>?).self)
        let id = unsafeBitCast(conn, to: (@convention(c) () -> Int32).self)()
        guard let displays = copy(id)?.takeRetainedValue() as? [[String: Any]], !displays.isEmpty else { return nil }
        let ids = displays.compactMap { display -> UInt64? in
            let space = display["Current Space"] as? [String: Any]
            return (space?["id64"] ?? space?["ManagedSpaceID"]) as? UInt64
        }
        return ids.count == displays.count ? ids : nil
    }

    init(_ selector: WindowSelector, options: ActionOptions, action: String) throws {
        guard !options.allowSensitive else { throw BackgroundPolicy.denied }
        guard let id = selector.windowId, id != 0 else { throw BackgroundPolicy.ambiguous }
        try Permissions.requireUnlockedSession()
        try Permissions.requireAccessibility()
        let win = try WindowManager.resolveWindow(selector)
        try Safety.checkAllowed(win, allowSensitive: false)
        if !win.isOtherSpace || win.isHidden || win.isMinimized { try Engine.requireVisible(win) }
        func ambiguous(_ reason: String) -> MacCtlError {
            MacCtlError("background_target_ambiguous", "目标或前台状态无法确认（\(reason)），请重新读取窗口和快照。")
        }
        guard selector.app == nil, selector.title == nil, selector.pid == nil || selector.pid == win.pid
        else { throw ambiguous("selector") }
        guard let app = NSRunningApplication(processIdentifier: win.pid), app.bundleIdentifier == win.bundleId
        else { throw ambiguous("bundle") }
        guard let liveStart = BackgroundPolicy.processStartMicros(win.pid) else { throw ambiguous("process_start_unavailable") }
        guard let snap = Accessibility.loadSnapshot(windowId: id) else { throw ambiguous("snapshot_missing") }
        guard snap.window == win else { throw ambiguous("window_changed") }
        guard let start = snap.processStartMicros else { throw ambiguous("snapshot_identity_missing") }
        guard start == liveStart else { throw ambiguous("process_changed") }
        guard let pid = EventInjector.currentFrontmostApplication()?.processIdentifier
        else { throw ambiguous("front_pid") }
        guard let focus = Self.focusedWindow(pid) else { throw ambiguous("focused_window") }
        guard let active = Self.activeSpaces() else { throw ambiguous("active_spaces") }
        let grants = ProcessInfo.processInfo.environment["TUKA_MAC_AX_GRANTS"]
        axOnly = grants != nil
        if let grants {
            guard pid != win.pid, options.mode != .activate,
                  BackgroundPolicy.approved(win.bundleId, action: action, grants: grants) else { throw BackgroundPolicy.denied }
        }
        if pid == win.pid && options.mode == .background { throw BackgroundPolicy.denied }
        window = win
        snapshot = snap
        front = pid
        focused = focus
        spaces = active
        covers = EventInjector.coveringWindows(target: win, onScreenWindows: WindowManager.listWindows(includeOffScreen: false)).map(\.windowId)
    }

    func check() throws {
        try Task.checkCancellation()
        try Permissions.requireUnlockedSession()
        guard let app = NSRunningApplication(processIdentifier: window.pid), app.isActive == (front == window.pid),
              let start = BackgroundPolicy.processStartMicros(window.pid), start == snapshot.processStartMicros,
              (try? WindowManager.resolveWindow(WindowSelector(windowId: window.windowId))) == window,
              Self.activeSpaces() == spaces, Self.focusedWindow(front) == focused,
              EventInjector.currentFrontmostApplication()?.processIdentifier == front,
              EventInjector.displacedCoveringWindows(targetId: window.windowId, beforeCoveringIds: covers,
                afterOrder: WindowManager.listWindows(includeOffScreen: false).map(\.windowId)).isEmpty
        else { throw BackgroundPolicy.changed }
    }
}

extension BackgroundTarget {
    func checkForeground() throws {
        try Task.checkCancellation()
        try Permissions.requireUnlockedSession()
        guard EventInjector.currentFrontmostApplication()?.processIdentifier == window.pid,
              let focus = Self.focusedWindow(window.pid), Accessibility.windowID(focus) == window.windowId,
              BackgroundPolicy.processStartMicros(window.pid) == snapshot.processStartMicros,
              let live = try? WindowManager.resolveWindow(WindowSelector(windowId: window.windowId)),
              live.pid == window.pid, live.bundleId == window.bundleId, live.bounds == window.bounds,
              live.isOnScreen, !live.isHidden, !live.isMinimized else { throw BackgroundPolicy.changed }
    }

    func activate(changed: inout Bool) async throws {
        try check()
        guard let app = NSRunningApplication(processIdentifier: window.pid),
              let root = Accessibility.findAXWindow(appEl: AXUIElementCreateApplication(window.pid), target: window),
              Accessibility.windowID(root) == window.windowId else { throw BackgroundPolicy.ambiguous }
        if front != window.pid {
            guard app.activate(options: []) else { throw BackgroundPolicy.denied }
            changed = true
        }
        for _ in 0..<40 {
            let active = EventInjector.currentFrontmostApplication()?.processIdentifier
            if active == window.pid {
                if Self.focusedWindow(window.pid) != root {
                    changed = true
                    _ = AXUIElementPerformAction(root, kAXRaiseAction as CFString)
                }
                break
            }
            if let active, active != front { throw BackgroundPolicy.changed }
            try await Task.sleep(nanoseconds: 25_000_000)
        }
        for _ in 0..<40 {
            if (try? checkForeground()) != nil { return }
            try await Task.sleep(nanoseconds: 25_000_000)
        }
        throw BackgroundPolicy.changed
    }

    func restore() -> Bool {
        guard (try? Permissions.requireUnlockedSession()) != nil,
              let original = NSRunningApplication(processIdentifier: front),
              EventInjector.currentFrontmostApplication()?.processIdentifier == window.pid,
              let current = Self.focusedWindow(window.pid), Accessibility.windowID(current) == window.windowId,
              current != focused else { return false }
        if front != window.pid && !original.activate(options: []) { return false }
        for _ in 0..<30 {
            if EventInjector.currentFrontmostApplication()?.processIdentifier == front {
                if Self.focusedWindow(front) != focused { _ = AXUIElementPerformAction(focused, kAXRaiseAction as CFString) }
                return Self.focusedWindow(front) == focused
            }
            usleep(20_000)
        }
        return false
    }
}
