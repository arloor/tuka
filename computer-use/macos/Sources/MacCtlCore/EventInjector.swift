import AppKit
import ApplicationServices
import CoreGraphics
import Darwin
import Dispatch
import Foundation

public struct ParsedKeystroke: Equatable, Sendable {
    public var keyCode: CGKeyCode
    public var flags: CGEventFlags

    public init(keyCode: CGKeyCode, flags: CGEventFlags) {
        self.keyCode = keyCode
        self.flags = flags
    }
}

public enum EventInjector {
    // A private source receives its own positive runtime state ID on macOS 15;
    // -1 requests allocation, it is not the ID stamped on resulting events.
    static let privateEventSource = CGEventSource(stateID: .privateState)!

    private static let keyMap: [String: CGKeyCode] = [
        "a": 0, "s": 1, "d": 2, "f": 3, "h": 4, "g": 5, "z": 6, "x": 7, "c": 8, "v": 9,
        "b": 11, "q": 12, "w": 13, "e": 14, "r": 15, "y": 16, "t": 17,
        "1": 18, "2": 19, "3": 20, "4": 21, "6": 22, "5": 23, "=": 24, "9": 25, "7": 26,
        "-": 27, "8": 28, "0": 29, "]": 30, "o": 31, "u": 32, "[": 33, "i": 34, "p": 35,
        "enter": 36, "return": 36, "l": 37, "j": 38, "'": 39, "k": 40, ";": 41, "\\": 42,
        ",": 43, "comma": 43, "/": 44, "slash": 44, "n": 45, "m": 46, ".": 47, "period": 47,
        "tab": 48, "space": 49, "`": 50, "backspace": 51, "delete": 51, "esc": 53, "escape": 53,
        "f1": 122, "f2": 120, "f3": 99, "f4": 118, "f5": 96, "f6": 97, "f7": 98, "f8": 100,
        "f9": 101, "f10": 109, "f11": 103, "f12": 111,
        "home": 115, "pageup": 116, "forwarddelete": 117, "end": 119, "pagedown": 121,
        "left": 123, "right": 124, "down": 125, "up": 126,
    ]

    public static func parseKeystroke(_ spec: String) throws -> ParsedKeystroke {
        let rawTokens = spec
            .trimmingCharacters(in: .whitespacesAndNewlines)
            .split(separator: "+")
            .map { $0.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() }
            .filter { !$0.isEmpty }

        guard !rawTokens.isEmpty else {
            throw MacCtlError("invalid_key", "按键组合不能为空。")
        }

        var flags: CGEventFlags = []
        var keyToken: String?
        for tok in rawTokens {
            switch tok {
            case "cmd", "command", "meta", "super":
                flags.insert(.maskCommand)
            case "shift":
                flags.insert(.maskShift)
            case "alt", "opt", "option":
                flags.insert(.maskAlternate)
            case "ctrl", "control":
                flags.insert(.maskControl)
            default:
                keyToken = tok
            }
        }

        guard let key = keyToken else {
            throw MacCtlError("invalid_key", "按键组合缺少主键：\(spec)")
        }
        if let code = keyMap[key] {
            return ParsedKeystroke(keyCode: code, flags: flags)
        }
        if let numeric = UInt16(key) {
            return ParsedKeystroke(keyCode: numeric, flags: flags)
        }
        throw MacCtlError("invalid_key", "不支持的按键名：\(key)")
    }

    /// Input is the normal, visible window list in front-to-back CG order.
    /// Keep the top six overlapping windows, in back-to-front order for comparison only.
    static func coveringWindows(target: WindowInfo, onScreenWindows: [WindowInfo]) -> [WindowInfo] {
        guard let targetIndex = onScreenWindows.firstIndex(where: { $0.windowId == target.windowId }) else { return [] }
        let bounds = target.bounds
        return Array(onScreenWindows[..<targetIndex].filter { cover in
            let b = cover.bounds
            return cover.isOnScreen && !WindowManager.shouldExcludeWindow(
                owner: cover.appName, bundleId: cover.bundleId, title: cover.title,
                bounds: b, isOnScreen: cover.isOnScreen
            ) && b.x < bounds.x + bounds.w && b.x + b.w > bounds.x
                && b.y < bounds.y + bounds.h && b.y + b.h > bounds.y
        }.prefix(6).reversed())
    }

    /// Captured IDs are back-to-front; current CG order is front-to-back.
    /// The caller separately checks target identity and visibility.
    static func displacedCoveringWindows(targetId: UInt32, beforeCoveringIds: [UInt32], afterOrder: [UInt32]) -> [UInt32] {
        guard let targetIndex = afterOrder.firstIndex(of: targetId) else { return [] }
        let behindTarget = Set(afterOrder.dropFirst(targetIndex + 1))
        return beforeCoveringIds.filter { behindTarget.contains($0) }
    }

    static func makeKeyEvent(_ parsed: ParsedKeystroke, down: Bool) -> CGEvent? {
        let event = CGEvent(keyboardEventSource: privateEventSource, virtualKey: parsed.keyCode, keyDown: down)
        event?.flags = parsed.flags
        return event
    }

    static func makeUnicodeEvent(_ chars: inout [UniChar], down: Bool) -> CGEvent? {
        let event = makeKeyEvent(ParsedKeystroke(keyCode: 0, flags: []), down: down)
        event?.keyboardSetUnicodeString(stringLength: chars.count, unicodeString: &chars)
        return event
    }

    static func makeMouseEvent(type: CGEventType, point: CGPoint, button: CGMouseButton) -> CGEvent? {
        let event = CGEvent(mouseEventSource: privateEventSource, mouseType: type, mouseCursorPosition: point, mouseButton: button)
        event?.flags = []
        return event
    }

    /// Build the entire sequence before posting, so allocation failure cannot
    /// leave a partially opened gesture.
    static func makeScrollEvents(input: ScrollInput) throws -> [CGEvent] {
        let dx = input.dx, dy = input.dy
        let steps = Int(min(6, input.amount))
        var events: [CGEvent] = []
        func append(dx: Int32, dy: Int32, phase: CGScrollPhase) throws {
            guard let event = CGEvent(scrollWheelEvent2Source: privateEventSource, units: .pixel,
                                      wheelCount: 2, wheel1: dy, wheel2: dx, wheel3: 0) else {
                throw MacCtlError("event_creation_failed", "无法创建滚动事件；未发送事件。")
            }
            event.flags = []
            event.setIntegerValueField(.scrollWheelEventIsContinuous, value: 1)
            event.setIntegerValueField(.scrollWheelEventScrollPhase, value: Int64(phase.rawValue))
            event.setIntegerValueField(.scrollWheelEventMomentumPhase, value: 0)
            events.append(event)
        }
        try append(dx: 0, dy: 0, phase: .began)
        for index in 0..<steps {
            // Cumulative division keeps every pixel, including amounts below six
            // and signed Int32 extremes, without multiplication overflow.
            let x = Int64(dx) * Int64(index + 1) / Int64(steps) - Int64(dx) * Int64(index) / Int64(steps)
            let y = Int64(dy) * Int64(index + 1) / Int64(steps) - Int64(dy) * Int64(index) / Int64(steps)
            try append(dx: Int32(x), dy: Int32(y), phase: .changed)
        }
        try append(dx: 0, dy: 0, phase: .ended)
        return events
    }

    static func isFrontmost(pid: Int32) -> Bool {
        guard pid > 0 else { return false }
        return NSRunningApplication(processIdentifier: pid)?.isActive == true
    }

    /// Live frontmost application query safe under `dispatchMain()` without an AppKit RunLoop pump.
    static func currentFrontmostApplication() -> NSRunningApplication? {
        let systemWide = AXUIElementCreateSystemWide()
        var appRef: CFTypeRef?
        if AXUIElementCopyAttributeValue(systemWide, kAXFocusedApplicationAttribute as CFString, &appRef) == .success,
           let appRef {
            var pid: pid_t = 0
            if AXUIElementGetPid(appRef as! AXUIElement, &pid) == .success, pid > 0,
               let running = NSRunningApplication(processIdentifier: pid), running.isActive {
                return running
            }
        }
        for app in NSWorkspace.shared.runningApplications {
            let pid = app.processIdentifier
            if let fresh = NSRunningApplication(processIdentifier: pid), fresh.isActive {
                return fresh
            }
        }
        return nil
    }

}

extension EventInjector {
    static func routedScroll(_ input: ScrollInput, window: WindowInfo, point: CGPoint) throws -> [CGEvent]? {
        try route(makeScrollEvents(input: input), window: window, point: point)
    }

    static func routedClick(_ kind: ClickKind, window: WindowInfo, point: CGPoint) throws -> [CGEvent]? {
        let right = kind == .right
        let types: [CGEventType] = right ? [.rightMouseDown, .rightMouseUp] : [.leftMouseDown, .leftMouseUp]
        let absolute = CGPoint(x: window.bounds.x + point.x, y: window.bounds.y + point.y)
        var events: [CGEvent] = []
        for count in 1...(kind == .double ? 2 : 1) {
            for type in types {
                guard let event = makeMouseEvent(type: type, point: absolute, button: right ? .right : .left) else {
                    throw MacCtlError("event_creation_failed", "无法创建点击事件；未发送事件。")
                }
                event.setIntegerValueField(.mouseEventClickState, value: Int64(count))
                events.append(event)
            }
        }
        return route(events, window: window, point: point)
    }

    // Preflight every event before dispatch. Only a preflight miss permits another route.
    private static func route(_ events: [CGEvent], window: WindowInfo, point: CGPoint) -> [CGEvent]? {
        guard let symbol = dlsym(UnsafeMutableRawPointer(bitPattern: -2), "CGEventSetWindowLocation") else { return nil }
        let local = unsafeBitCast(symbol, to: (@convention(c) (CGEvent, Double, Double) -> Void).self)
        for event in events {
            event.location = CGPoint(x: window.bounds.x + point.x, y: window.bounds.y + point.y)
            local(event, point.x, window.bounds.h - point.y)
            guard let windowField = CGEventField(rawValue: 51) else { return nil }
            for field in [CGEventField.mouseEventWindowUnderMousePointer, .mouseEventWindowUnderMousePointerThatCanHandleThisEvent, windowField] {
                event.setIntegerValueField(field, value: Int64(window.windowId))
            }
            guard event.getIntegerValueField(windowField) == Int64(window.windowId) else { return nil }
        }
        return events
    }

    static func postClick(_ events: [CGEvent], target: BackgroundTarget) async throws {
        for i in stride(from: 0, to: events.count, by: 2) {
            try target.check()
            // Finish each down/up pair even on cancellation. Never redirect an up to a reused PID.
            for event in events[i...i+1] {
                guard BackgroundPolicy.processStartMicros(target.window.pid) == target.snapshot.processStartMicros else {
                    throw BackgroundPolicy.changed
                }
                event.timestamp = DispatchTime.now().uptimeNanoseconds
                event.postToPid(target.window.pid)
                usleep(20_000)
            }
            if i + 2 < events.count { try await Task.sleep(nanoseconds: 45_000_000) }
        }
    }

    static func postGesture(_ events: [CGEvent], target: BackgroundTarget, foreground: Bool) async throws {
        var open = false
        defer {
            // Close an interrupted gesture only on the original process, never on a new foreground app.
            if open, BackgroundPolicy.processStartMicros(target.window.pid) == target.snapshot.processStartMicros {
                events.last?.postToPid(target.window.pid)
            }
        }
        for (i, event) in events.enumerated() {
            if foreground {
                try target.checkForeground()
            } else {
                try target.check()
            }
            event.timestamp = DispatchTime.now().uptimeNanoseconds
            if foreground { event.post(tap: .cgSessionEventTap) } else { event.postToPid(target.window.pid) }
            open = i < events.count - 1
            try await Task.sleep(nanoseconds: 20_000_000)
        }
    }
}
