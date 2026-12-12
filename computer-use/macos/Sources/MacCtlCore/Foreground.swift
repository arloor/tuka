import AppKit
import ApplicationServices

extension BackgroundTarget {
    func absolute(_ point: CGPoint) throws -> CGPoint {
        let b = window.bounds
        guard point.x >= 0, point.x < b.w, point.y >= 0, point.y < b.h else {
            throw MacCtlError("invalid_argument", "坐标必须在目标窗口内。")
        }
        return CGPoint(x: b.x + point.x, y: b.y + point.y)
    }

    func checkPoint(_ point: CGPoint) throws {
        try checkForeground()
        var hit: AXUIElement?
        guard AXUIElementCopyElementAtPosition(AXUIElementCreateSystemWide(), Float(point.x), Float(point.y), &hit) == .success,
              let hit, let root = Accessibility.owningWindow(of: hit), Accessibility.windowID(root) == window.windowId,
              Accessibility.stringAttr(hit, kAXSubroleAttribute) != "AXSecureTextField" else { throw BackgroundPolicy.ambiguous }
    }

    func postPair(_ down: CGEvent?, _ up: CGEvent?) throws {
        guard let down, let up else { throw BackgroundPolicy.unsupported }
        try checkForeground()
        down.post(tap: .cgSessionEventTap)
        up.post(tap: .cgSessionEventTap)
    }

    func input(_ text: String, key: Bool, field: AXUIElement? = nil) throws {
        let app = AXUIElementCreateApplication(window.pid)
        var value: CFTypeRef?
        guard AXUIElementCopyAttributeValue(app, kAXFocusedUIElementAttribute as CFString, &value) == .success,
              let value, CFGetTypeID(value) == AXUIElementGetTypeID() else { throw BackgroundPolicy.ambiguous }
        let focus = value as! AXUIElement
        guard field == nil || focus == field,
              Accessibility.stringAttr(focus, kAXSubroleAttribute) != "AXSecureTextField",
              Accessibility.stringAttr(focus, kAXRoleAttribute) != "AXSecureTextField" else { throw BackgroundPolicy.denied }
        if key {
            let parsed = try EventInjector.parseKeystroke(text)
            try postPair(EventInjector.makeKeyEvent(parsed, down: true), EventInjector.makeKeyEvent(parsed, down: false))
            return
        }
        var units = text[...]
        while !units.isEmpty {
            let chunk = units.prefix(8)
            var chars = Array(chunk.utf16)
            guard chars.count <= 255 else { throw BackgroundPolicy.unsupported }
            var live: CFTypeRef?
            guard AXUIElementCopyAttributeValue(app, kAXFocusedUIElementAttribute as CFString, &live) == .success,
                  let live, CFEqual(live, focus) else { throw BackgroundPolicy.changed }
            try postPair(EventInjector.makeUnicodeEvent(&chars, down: true), EventInjector.makeUnicodeEvent(&chars, down: false))
            units = units.dropFirst(chunk.count)
        }
    }
}

extension Engine {
    static func foreground(_ target: BackgroundTarget, action: String, options: ActionOptions,
                           perform: () async throws -> Void) async throws -> ActionResult {
        guard options.mode != .background, !target.axOnly else { throw BackgroundPolicy.denied }
        var changed = false
        let restored: Bool
        do {
            try await target.activate(changed: &changed)
            try await perform()
            try await Task.sleep(nanoseconds: 80_000_000)
            restored = changed && target.restore()
        } catch {
            if changed { _ = target.restore() }
            throw error
        }
        let shot = try await postActionWaitAndCapture(window: target.window, options: options)
        return ActionResult(ok: true, action: action, mode: .activated, window: target.window,
                            detail: "dispatched; verify effect; focus restored=\(restored)", restoredFocus: restored, screenshotPath: shot)
    }

    public static func keyboard(selector: WindowSelector, value: String, key: Bool, options: ActionOptions) async throws -> ActionResult {
        guard options.mode != .background else { throw BackgroundPolicy.denied }
        guard !value.isEmpty else { throw MacCtlError("invalid_argument", "缺少输入内容。") }
        if key { _ = try EventInjector.parseKeystroke(value) }
        let action = key ? "key" : "type"
        let target = try BackgroundTarget(selector, options: options, action: action)
        return try await foreground(target, action: action, options: options) {
            try target.input(value, key: key)
        }
    }
}
