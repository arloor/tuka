import Foundation
import AppKit

public struct ActionOptions: Sendable {
    public var mode: RequestedMode
    public var allowSensitive: Bool
    public var waitMs: Int
    public var screenshotOut: String?
    public var annotateScreenshot: Bool
    public var gridScreenshot: Bool

    public init(
        mode: RequestedMode = .auto,
        allowSensitive: Bool = false,
        waitMs: Int = 150,
        screenshotOut: String? = nil,
        annotateScreenshot: Bool = false,
        gridScreenshot: Bool = false
    ) {
        self.mode = mode
        self.allowSensitive = allowSensitive
        self.waitMs = waitMs
        self.screenshotOut = screenshotOut
        self.annotateScreenshot = annotateScreenshot
        self.gridScreenshot = gridScreenshot
    }
}

enum ClickKind: Equatable {
    case single, double, right

    init(right: Bool, double: Bool) throws {
        guard !(right && double) else { throw MacCtlError("invalid_argument", "右键与双击不能组合。") }
        self = right ? .right : double ? .double : .single
    }
}

public enum Engine {
    public static func doctor() -> DoctorResult {
        Permissions.doctor()
    }

    public static func listWindows(
        app: String? = nil,
        title: String? = nil,
        pid: Int32? = nil,
        includeOffScreen: Bool = true
    ) -> [WindowInfo] {
        WindowManager.listWindows(
            appFilter: app,
            titleFilter: title,
            pidFilter: pid,
            includeOffScreen: includeOffScreen
        )
    }

    public static func snapshot(
        selector: WindowSelector,
        maxNodes: Int = 250,
        maxDepth: Int = 16,
        includeStaticText: Bool = true,
        allowSensitive: Bool = false
    ) throws -> SnapshotResult {
        try snapshotWithPrevious(
            selector: selector,
            maxNodes: maxNodes,
            maxDepth: maxDepth,
            includeStaticText: includeStaticText,
            allowSensitive: allowSensitive
        ).current
    }

    public static func snapshotWithPrevious(
        selector: WindowSelector,
        maxNodes: Int = 250,
        maxDepth: Int = 16,
        includeStaticText: Bool = true,
        allowSensitive: Bool = false
    ) throws -> (current: SnapshotResult, previous: SnapshotResult?) {
        let win = try WindowManager.resolveWindow(selector)
        try Safety.checkAllowed(win, allowSensitive: allowSensitive)
        let previous = Accessibility.loadSnapshot(windowId: win.windowId)
        let current = try Accessibility.snapshot(
            window: win,
            maxNodes: maxNodes,
            maxDepth: maxDepth,
            includeStaticText: includeStaticText
        )
        return (current, previous)
    }

    public static func screenshot(
        selector: WindowSelector,
        outPath: String,
        retina: Bool = false,
        annotate: Bool = false,
        grid: Bool = false,
        allowSensitive: Bool = false
    ) async throws -> ScreenshotResult {
        let win = try WindowManager.resolveWindow(selector)
        try Safety.checkAllowed(win, allowSensitive: allowSensitive)
        var nodes: [AxNode] = []
        if annotate {
            if let snap = try? Accessibility.snapshot(window: win, cache: false) {
                nodes = snap.nodes
            }
        }
        return try await ScreenCapture.captureWindow(
            window: win,
            outPath: outPath,
            retina: retina,
            annotateNodes: nodes,
            drawGrid: grid
        )
    }

    public static func click(
        selector: WindowSelector,
        ref: String? = nil,
        rx: Double? = nil,
        ry: Double? = nil,
        rightButton: Bool = false,
        doubleClick: Bool = false,
        options: ActionOptions = ActionOptions()
    ) async throws -> ActionResult {
        let kind = try ClickKind(right: rightButton, double: doubleClick)
        let target = try BackgroundTarget(selector, options: options, action: "click")
        let point: CGPoint
        let resolved: (AxNode, AXUIElement)?
        if let ref, rx == nil, ry == nil {
            let pair = try Accessibility.resolveRef(ref, snapshot: target.snapshot)
            point = CGPoint(x: pair.0.frame.centerX, y: pair.0.frame.centerY)
            resolved = pair
        } else if ref == nil, let rx, let ry {
            point = CGPoint(x: rx, y: ry)
            _ = try target.absolute(point)
            if options.mode != .activate, !target.axOnly, kind == .single,
               let node = try Accessibility.clickNode(at: point, nodes: target.snapshot.nodes) {
                resolved = try Accessibility.resolveRef(node.ref, snapshot: target.snapshot)
            } else { resolved = nil }
        } else { throw MacCtlError("invalid_argument", "需要 ref 或窗口内坐标。") }

        if options.mode != .activate, kind == .single, let (node, element) = resolved,
           let detail = try await Accessibility.clickIfSupported(element: element, target: target) {
            return try await finish(target, action: "click", detail: "\(detail) \(node.ref)", options: options)
        }
        let absolute = try target.absolute(point)
        guard !target.axOnly else { throw BackgroundPolicy.unsupported }
        // A routable event is an attempt, not evidence that the application accepts it.
        // Once posted, never fall through to a foreground replay.
        if options.mode != .activate,
           let events = try EventInjector.routedClick(kind, window: target.window, point: point) {
            try await EventInjector.postClick(events, target: target)
            return try await finish(target, action: "click", detail: "\(kind) posted only; verify effect, do not replay",
                                    options: options, mode: .pidEvent)
        }
        return try await foreground(target, action: "click", options: options) {
            if let ref { _ = try Accessibility.resolveRef(ref, snapshot: target.snapshot) }
            let button: CGMouseButton = rightButton ? .right : .left
            for count in 1...(doubleClick ? 2 : 1) {
                try target.checkPoint(absolute)
                let down = EventInjector.makeMouseEvent(type: rightButton ? .rightMouseDown : .leftMouseDown, point: absolute, button: button)
                let up = EventInjector.makeMouseEvent(type: rightButton ? .rightMouseUp : .leftMouseUp, point: absolute, button: button)
                for event in [down, up] { event?.setIntegerValueField(.mouseEventClickState, value: Int64(count)) }
                try target.postPair(down, up)
            }
        }
    }

    public static func fill(
        selector: WindowSelector,
        ref: String,
        text: String,
        options: ActionOptions = ActionOptions()
    ) async throws -> ActionResult {
        let target = try BackgroundTarget(selector, options: options, action: "fill")
        let (node, element) = try Accessibility.resolveRef(ref, snapshot: target.snapshot)
        if options.mode != .activate {
            do {
                try Accessibility.performFill(element: element, text: text, target: target)
                return try await finish(target, action: "fill", detail: "AX value verified \(node.ref)", options: options)
            } catch let error as MacCtlError where error == BackgroundPolicy.unsupported { /* No writable AX value. */ }
        }
        guard [kAXTextFieldRole, kAXTextAreaRole].contains(node.role) else { throw BackgroundPolicy.unsupported }
        return try await foreground(target, action: "fill", options: options) {
            let (_, field) = try Accessibility.resolveRef(ref, snapshot: target.snapshot)
            try target.checkForeground()
            _ = AXUIElementSetAttributeValue(field, kAXFocusedAttribute as CFString, kCFBooleanTrue)
            try await Task.sleep(nanoseconds: 50_000_000)
            try target.input("cmd+a", key: true, field: field)
            try await Task.sleep(nanoseconds: 50_000_000)
            try target.input(text.isEmpty ? "backspace" : text, key: text.isEmpty, field: field)
        }
    }

    public static func scroll(
        selector: WindowSelector,
        rx: Double,
        ry: Double,
        input: ScrollInput,
        options: ActionOptions = ActionOptions()
    ) async throws -> ActionResult {
        let target = try BackgroundTarget(selector, options: options, action: "scroll")
        let point = CGPoint(x: rx, y: ry)
        let absolute = try target.absolute(point)
        guard options.mode != .activate,
              let bar = Accessibility.scrollBar(at: point, in: target.window, direction: input.direction),
              let before = Accessibility.scrollBarValue(bar) else {
            guard !target.axOnly else { throw BackgroundPolicy.unsupported }
            if options.mode != .activate, let events = try EventInjector.routedScroll(input, window: target.window, point: point) {
                try await EventInjector.postGesture(events, target: target, foreground: false)
                return try await finish(target, action: "scroll", detail: "posted only; verify visible rows before continuing", options: options, mode: .pidEvent)
            }
            return try await foreground(target, action: "scroll", options: options) {
                try target.checkPoint(absolute)
                let events = try EventInjector.makeScrollEvents(input: input)
                for event in events { event.location = absolute }
                try await EventInjector.postGesture(events, target: target, foreground: true)
            }
        }
        let boundary = scrollAtBoundary(before, direction: input.direction)
        if !boundary {
            // AX exposes normalized progress, not pixel offsets. Use a bounded step.
            let step = min(0.25, Double(input.amount) / 1200)
            let forward = input.direction == .down || input.direction == .right
            let next = max(0, min(1, before + (forward ? step : -step)))
            try target.check()
            _ = AXUIElementSetAttributeValue(bar, kAXValueAttribute as CFString, NSNumber(value: next))
            var moved = false
            for _ in 0..<4 {
                try await Task.sleep(nanoseconds: 70_000_000)
                if let after = Accessibility.scrollBarValue(bar), verifiedScroll(from: before, to: after, direction: input.direction) {
                    moved = true
                    break
                }
            }
            guard moved else { throw BackgroundPolicy.unknown }
        }
        return try await finish(target, action: "scroll", detail: boundary ? "at boundary" : "AXScrollBar verified", options: options)
    }

    private static func finish(_ target: BackgroundTarget, action: String, detail: String, options: ActionOptions, mode: ExecutionMode = .ax) async throws -> ActionResult {
        try target.check()
        let shot = try await postActionWaitAndCapture(window: target.window, options: options)
        try target.check()
        return ActionResult(ok: true, action: action, mode: mode, window: target.window, detail: detail,
                            restoredFocus: false, screenshotPath: shot)
    }

    static func requireVisible(_ window: WindowInfo) throws {
        if window.isHidden {
            throw MacCtlError("app_hidden", "应用已隐藏，严格后台模式不恢复窗口。")
        }
        if window.isMinimized {
            throw MacCtlError("window_minimized", "窗口已最小化，严格后台模式不恢复窗口。")
        }
        if window.isOtherSpace {
            throw otherSpaceError(window)
        }
        if !window.isOnScreen {
            throw MacCtlError("window_offscreen", "窗口离屏，严格后台模式不恢复窗口。")
        }
    }

    private static func otherSpaceError(_ window: WindowInfo) -> MacCtlError {
        MacCtlError("window_other_space", "窗口位于其他 Space，此操作无法在后台核验。仅可直接 snapshot/screenshot。")
    }

    static func scrollAtBoundary(_ value: Double, direction: ScrollDirection) -> Bool {
        switch direction {
        case .up, .left: value == 0
        case .down, .right: value == 1
        }
    }

    static func verifiedScroll(from before: Double, to after: Double, direction: ScrollDirection) -> Bool {
        guard (0...1).contains(before), (0...1).contains(after) else { return false }
        switch direction {
        case .up, .left: return after < before
        case .down, .right: return after > before
        }
    }

    static func postActionWaitAndCapture(
        window: WindowInfo,
        options: ActionOptions
    ) async throws -> String? {
        if options.waitMs > 0 {
            try? await Task.sleep(nanoseconds: UInt64(min(options.waitMs, 10000)) * 1_000_000)
        }
        guard let out = options.screenshotOut, !out.isEmpty else { return nil }
        var nodes: [AxNode] = []
        if options.annotateScreenshot {
            if let snap = try? Accessibility.snapshot(window: window, cache: false) {
                nodes = snap.nodes
            }
        }
        let shot = try await ScreenCapture.captureWindow(
            window: window,
            outPath: out,
            retina: false,
            annotateNodes: nodes,
            drawGrid: options.gridScreenshot
        )
        return shot.path
    }
}
