import AppKit
import ApplicationServices
import CoreGraphics
import Foundation

public enum Accessibility {
    public static let interactiveRoles: Set<String> = [
        "AXButton",
        "AXTextField",
        "AXTextArea",
        "AXSearchField",
        "AXSecureTextField",
        "AXPopUpButton",
        "AXMenuButton",
        "AXMenuItem",
        "AXCheckBox",
        "AXRadioButton",
        "AXSwitch",
        "AXTab",
        "AXLink",
        "AXSlider",
        "AXDisclosureTriangle",
        "AXIncrementor",
        "AXComboBox",
        "AXCell",
        "AXRow",
        "AXSegmentedControl",
    ]

    public static let textRoles: Set<String> = [
        "AXStaticText",
        "AXHeading",
    ]

    /// Container roles whose children are indented one level in compact tree output.
    public static let semanticContainerRoles: Set<String> = [
        "AXToolbar",
        "AXSheet",
        "AXDialog",
        "AXDrawer",
        "AXPopover",
        "AXMenu",
        "AXTabGroup",
        "AXList",
        "AXTable",
        "AXOutline",
        "AXRow",
        "AXSplitGroup",
    ]

    /// Container-like interactive roles that are skipped when empty and not directly pressable.
    private static let prunableContainerRoles: Set<String> = [
        "AXRow",
        "AXCell",
    ]

    private static var sessionDir: URL {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent("mac-ctl", isDirectory: true)
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        return dir
    }

    public static func sessionFileURL(windowId: UInt32) -> URL {
        sessionDir.appendingPathComponent("session-\(windowId).json")
    }

    public static func saveSnapshot(_ snapshot: SnapshotResult) {
        let url = sessionFileURL(windowId: snapshot.window.windowId)
        let data = JSONUtil.encode(snapshot).data(using: .utf8) ?? Data()
        try? data.write(to: url, options: [.atomic])
        try? FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: url.path)
    }

    public static func loadSnapshot(windowId: UInt32) -> SnapshotResult? {
        let url = sessionFileURL(windowId: windowId)
        guard let data = try? Data(contentsOf: url) else { return nil }
        return try? JSONDecoder().decode(SnapshotResult.self, from: data)
    }

    /// Requests Electron/Chromium applications to expose their Accessibility tree on demand.
    /// Non-Electron apps safely ignore this attribute with `.attributeUnsupported`.
    @discardableResult
    public static func enableManualAccessibility(appEl: AXUIElement) -> Bool {
        AXUIElementSetAttributeValue(appEl, "AXManualAccessibility" as CFString, kCFBooleanTrue) == .success
    }

    /// Captures a pruned Accessibility tree for `window` without activating the app,
    /// assigns stable `@e1`, `@e2`... references, and caches them for subsequent commands.
    public static func snapshot(
        window: WindowInfo,
        cache: Bool = true,
        maxNodes: Int = 250,
        maxDepth: Int = 16,
        includeStaticText: Bool = true
    ) throws -> SnapshotResult {
        try Permissions.requireUnlockedSession()
        try Permissions.requireAccessibility()
        let appEl = AXUIElementCreateApplication(window.pid)
        let capturedStart = BackgroundPolicy.processStartMicros(window.pid)
        let enabledManual = enableManualAccessibility(appEl: appEl)
        var winElOpt = findAXWindow(appEl: appEl, target: window)
        if winElOpt == nil && enabledManual && window.isOnScreen {
            usleep(60_000)
            winElOpt = findAXWindow(appEl: appEl, target: window)
        }
        guard let winEl = winElOpt else {
            let note = window.isOnScreen
                ? "未获取到该窗口的 AXUIElement 节点（可能是自绘 GPU 窗口或窗口尚未暴露辅助功能树），请结合 `screenshot --grid` 只读查看。"
                : "该窗口当前处于离屏状态（可能位于其他桌面空间/全屏空间或已最小化/隐藏），macOS 辅助功能 API 无法直接读取其控件树；结合 `screenshot --grid` 查看。"
            var empty = SnapshotResult(
                window: window,
                nodeCount: 0,
                truncated: false,
                nodes: [],
                note: note
            )
            empty.processStartMicros = capturedStart
            if cache { saveSnapshot(empty) }
            return empty
        }

        func collectNodes(from root: AXUIElement) -> (nodes: [AxNode], truncated: Bool) {
            var nodes: [AxNode] = []
            var truncated = false
            var visited = 0
            let maxVisited = 4000

            func walk(_ el: AXUIElement, depth: Int, semanticDepth: Int, path: [Int]) {
                if nodes.count >= maxNodes || visited >= maxVisited {
                    truncated = true
                    return
                }
                if depth > maxDepth { return }
                visited += 1

                let role = stringAttr(el, kAXRoleAttribute) ?? ""
                let subrole = stringAttr(el, kAXSubroleAttribute)
                let title = cleanText(stringAttr(el, kAXTitleAttribute))
                let desc = cleanText(stringAttr(el, kAXDescriptionAttribute))
                let help = cleanText(stringAttr(el, kAXHelpAttribute))
                let label = desc ?? help
                let isSecure = role == "AXSecureTextField" || subrole == "AXSecureTextField"
                let rawValue = isSecure ? "<redacted>" : cleanValue(el)
                let enabled = boolAttr(el, kAXEnabledAttribute) ?? true
                let focused = boolAttr(el, kAXFocusedAttribute) ?? false
                let actions = actionNames(el)

                let frameAbs = elementFrame(el)
                let relFrame: RectDTO? = frameAbs.map { abs in
                    RectDTO(
                        x: abs.origin.x - window.bounds.x,
                        y: abs.origin.y - window.bounds.y,
                        w: abs.size.width,
                        h: abs.size.height
                    )
                }

                let hasLabel = (title?.isEmpty == false) || (label?.isEmpty == false) || (rawValue?.isEmpty == false)
                let hasDirectAction = actions.contains("AXPress") || actions.contains("AXConfirm") || actions.contains("AXPick")
                let isPrunableEmptyContainer = prunableContainerRoles.contains(role) && !hasLabel && !hasDirectAction

                let isInteractive = !isPrunableEmptyContainer && (
                    interactiveRoles.contains(role)
                    || actions.contains("AXPress")
                    || actions.contains("AXConfirm")
                )
                let isUsefulText = includeStaticText
                    && textRoles.contains(role)
                    && ((title?.isEmpty == false) || (rawValue?.isEmpty == false))

                var emitted = false
                if depth > 0, (isInteractive || isUsefulText), let rf = relFrame, rf.w >= 2, rf.h >= 2 {
                    // Skip elements completely outside window bounds (virtualized offscreen rows).
                    let insideWindow = (rf.x + rf.w) > -4 && rf.x < (window.bounds.w + 4)
                        && (rf.y + rf.h) > -4 && rf.y < (window.bounds.h + 4)
                    if insideWindow {
                        let ref = "@e\(nodes.count + 1)"
                        nodes.append(AxNode(
                            ref: ref,
                            role: role,
                            subrole: subrole,
                            title: title,
                            description: label,
                            value: rawValue,
                            enabled: enabled,
                            focused: focused,
                            actions: actions.filter { $0 != "AXShowMenu" || isInteractive },
                            frame: rf,
                            axPath: path,
                            depth: min(semanticDepth, 4)
                        ))
                        emitted = true
                    }
                }

                let nextSemanticDepth = (depth > 0 && (emitted || semanticContainerRoles.contains(role)))
                    ? min(semanticDepth + 1, 4)
                    : semanticDepth

                let children = childElements(el)
                for (idx, child) in children.enumerated() {
                    if nodes.count >= maxNodes || visited >= maxVisited {
                        truncated = true
                        break
                    }
                    walk(child, depth: depth + 1, semanticDepth: nextSemanticDepth, path: path + [idx])
                }
            }

            walk(root, depth: 0, semanticDepth: 0, path: [])
            return (nodes, truncated)
        }

        var (nodes, truncated) = collectNodes(from: winEl)
        if nodes.isEmpty && enabledManual {
            usleep(60_000)
            (nodes, truncated) = collectNodes(from: winEl)
        }

        let note: String? = nodes.isEmpty
            ? "该窗口未暴露交互式 AX 控件节点（常见于 Metal/Canvas/GPUI 自绘界面），可用 `screenshot --grid` 只读查看。"
            : nil

        var result = SnapshotResult(
            window: window,
            nodeCount: nodes.count,
            truncated: truncated,
            nodes: nodes,
            note: note
        )
        // CG identity also binds PID events for windows without an AX tree.
        // Ref and scrollbar resolution independently require an exact AX window.
        result.processStartMicros = capturedStart
        if cache { saveSnapshot(result) }
        return result
    }

    static func windowID(_ element: AXUIElement) -> UInt32? {
        guard let symbol = dlsym(UnsafeMutableRawPointer(bitPattern: -2), "_AXUIElementGetWindow") else { return nil }
        let getID = unsafeBitCast(symbol, to: (@convention(c) (AXUIElement, UnsafeMutablePointer<UInt32>) -> Int32).self)
        var id: UInt32 = 0
        return getID(element, &id) == 0 ? id : nil
    }

    // Never regenerate a missing reference or substitute the nearest similar control.
    static func resolveRef(_ ref: String, snapshot: SnapshotResult) throws -> (AxNode, AXUIElement) {
        let window = snapshot.window
        let app = AXUIElementCreateApplication(window.pid)
        guard let node = snapshot.nodes.first(where: { $0.ref == ref }), node.enabled, node.role != "AXSecureTextField",
              let root = findAXWindow(appEl: app, target: window, requireMatchingFrame: true),
              windowID(root) == window.windowId,
              let element = elementAtPath(root, path: node.axPath), owningWindow(of: element) == root,
              boolAttr(element, kAXEnabledAttribute) != false,
              stringAttr(element, kAXRoleAttribute) == node.role,
              stringAttr(element, kAXSubroleAttribute) == node.subrole, node.subrole != "AXSecureTextField",
              cleanText(stringAttr(element, kAXTitleAttribute)) == node.title,
              (cleanText(stringAttr(element, kAXDescriptionAttribute)) ?? cleanText(stringAttr(element, kAXHelpAttribute))) == node.description,
              cleanValue(element) == node.value, matchesCrossSpaceReference(element, node: node, window: window)
        else { throw MacCtlError("stale_ref", "控件已失效，请重新读取 snapshot。") }
        return (node, element)
    }

    static let crossSpacePressRoles: Set<String> = [
        "AXCheckBox", "AXSwitch", "AXRadioButton", "AXDisclosureTriangle", "AXTab", "AXRow", "AXToggleButton",
    ]

    // A label inside a button may be the deepest node. Never guess between overlapping siblings.
    static func clickNode(at point: CGPoint, nodes: [AxNode]) throws -> AxNode? {
        let hits = nodes.filter { node in
            let f = node.frame
            return CGRect(x: f.x, y: f.y, width: f.w, height: f.h).contains(point)
        }
        guard let leaf = hits.max(by: { $0.axPath.count < $1.axPath.count }) else { return nil }
        guard hits.allSatisfy({ leaf.axPath.starts(with: $0.axPath) }) else { throw BackgroundPolicy.ambiguous }
        guard hits.allSatisfy({ $0.enabled && $0.role != "AXSecureTextField" && $0.subrole != "AXSecureTextField" })
        else { throw BackgroundPolicy.denied }
        return hits.filter { interactiveRoles.contains($0.role) || crossSpacePressRoles.contains($0.role) || $0.actions.contains(kAXPressAction) }
            .max(by: { $0.axPath.count < $1.axPath.count })
    }

    // nil means no write was attempted; errors after AXPress must never trigger a second click.
    static func clickIfSupported(element: AXUIElement, target: BackgroundTarget) async throws -> String? {
        let role = stringAttr(element, kAXRoleAttribute) ?? ""
        if role == kAXButtonRole && !target.axOnly && actionNames(element).contains(kAXPressAction) {
            try target.check()
            guard AXUIElementPerformAction(element, kAXPressAction as CFString) == .success else {
                throw BackgroundPolicy.unknown
            }
            return "AXPress dispatched; verify effect"
        }
        do {
            try await performVerifiedClick(element: element, target: target)
            return "AX state verified"
        } catch let error as MacCtlError where error == BackgroundPolicy.unsupported {
            return nil
        }
    }

    private static func performVerifiedClick(element: AXUIElement, target: BackgroundTarget) async throws {
        let role = stringAttr(element, kAXRoleAttribute) ?? ""
        guard boolAttr(element, kAXEnabledAttribute) != false else { throw BackgroundPolicy.unsupported }
        if role == "AXRow" {
            guard let selected = boolAttr(element, kAXSelectedAttribute), isSettable(element, kAXSelectedAttribute),
                  let parent = parentElement(element), ["AXTable", "AXOutline"].contains(stringAttr(parent, kAXRoleAttribute) ?? "")
            else { throw BackgroundPolicy.unsupported }
            if selected { return }
            try target.check()
            _ = AXUIElementSetAttributeValue(element, kAXSelectedAttribute as CFString, kCFBooleanTrue)
            for _ in 0..<3 {
                try await Task.sleep(nanoseconds: 60_000_000)
                if boolAttr(element, kAXSelectedAttribute) == true { return }
            }
            throw BackgroundPolicy.unknown
        }
        guard crossSpacePressRoles.contains(role), actionNames(element).contains(kAXPressAction) else { throw BackgroundPolicy.unsupported }
        let observed = [kAXValueAttribute, kAXSelectedAttribute].compactMap { attribute in
            scalarValue(element, attribute).map { (attribute, $0) }
        }
        guard !observed.isEmpty else { throw BackgroundPolicy.unsupported }
        try target.check()
        let result = AXUIElementPerformAction(element, kAXPressAction as CFString)
        guard result == .success || result == .cannotComplete else { throw BackgroundPolicy.unknown }
        // AppKit can commit a press before AX returns cannotComplete. Observe only.
        for _ in 0..<3 {
            try await Task.sleep(nanoseconds: 60_000_000)
            if observed.contains(where: { verifiedPress(result, before: $0.1, after: scalarValue(element, $0.0)) }) { return }
        }
        throw BackgroundPolicy.unknown
    }

    static func verifiedPress(_ result: AXError, before: NSNumber?, after: NSNumber?) -> Bool {
        guard result == .success || result == .cannotComplete, let before, let after else { return false }
        return before != after
    }

    static func scrollBar(at point: CGPoint, in window: WindowInfo, direction: ScrollDirection) -> AXUIElement? {
        guard point.x >= 0, point.y >= 0, point.x < window.bounds.w, point.y < window.bounds.h else { return nil }
        let app = AXUIElementCreateApplication(window.pid)
        AXUIElementSetMessagingTimeout(app, 0.25)
        guard let root = findAXWindow(appEl: app, target: window, requireMatchingFrame: true), windowID(root) == window.windowId else { return nil }
        let absolute = CGPoint(x: point.x + window.bounds.x, y: point.y + window.bounds.y)
        // Global hit-testing would hit the foreground Space. Walk only the verified
        // target window and choose the innermost scroll area at the requested point.
        var pending: [(AXUIElement, [Int])] = [(root, [])]
        var visited = Set<AXUIElement>()
        var areas: [(AXUIElement, [Int])] = []
        while let (element, path) = pending.popLast() {
            guard visited.insert(element).inserted else { continue }
            guard visited.count <= 600, path.count <= 16 else { return nil }
            let role = stringAttr(element, kAXRoleAttribute)
            if role == kAXScrollAreaRole {
                guard let frame = elementFrame(element), frame.contains(absolute) else { continue }
                areas.append((element, path))
            }
            if role != kAXScrollBarRole {
                pending.append(contentsOf: childElements(element).enumerated().reversed().map { ($0.element, path + [$0.offset]) })
            }
        }
        guard let (area, path) = areas.max(by: { $0.1.count < $1.1.count }),
              areas.allSatisfy({ path.starts(with: $0.1) }) else { return nil }
        let attribute = direction == .up || direction == .down ? kAXVerticalScrollBarAttribute : kAXHorizontalScrollBarAttribute
        var value: CFTypeRef?
        guard AXUIElementCopyAttributeValue(area, attribute as CFString, &value) == .success,
              let value, CFGetTypeID(value) == AXUIElementGetTypeID() else { return nil }
        let bar = value as! AXUIElement
        guard owningWindow(of: bar) == root, stringAttr(bar, kAXRoleAttribute) == kAXScrollBarRole,
              boolAttr(bar, kAXEnabledAttribute) != false,
              isSettable(bar, kAXValueAttribute) else { return nil }
        return bar
    }

    static func scrollBarValue(_ bar: AXUIElement) -> Double? {
        guard let number = scalarValue(bar, kAXValueAttribute), CFGetTypeID(number) != CFBooleanGetTypeID() else { return nil }
        let value = number.doubleValue
        guard (0...1).contains(value),
              (scalarValue(bar, kAXMinValueAttribute)?.doubleValue ?? 0) == 0,
              (scalarValue(bar, kAXMaxValueAttribute)?.doubleValue ?? 1) == 1 else { return nil }
        return value
    }

    static func performFill(element: AXUIElement, text: String, target: BackgroundTarget) throws {
        guard [kAXTextFieldRole, kAXTextAreaRole].contains(stringAttr(element, kAXRoleAttribute) ?? ""),
              boolAttr(element, kAXEnabledAttribute) != false, let old = stringAttr(element, kAXValueAttribute),
              isSettable(element, kAXValueAttribute) else { throw BackgroundPolicy.unsupported }
        if old == text { return }
        try target.check()
        _ = AXUIElementSetAttributeValue(element, kAXValueAttribute as CFString, text as CFTypeRef)
        for _ in 0..<3 {
            if stringAttr(element, kAXValueAttribute) == text { return }
            usleep(40_000)
        }
        throw BackgroundPolicy.unknown
    }

    public static func findAXWindow(appEl: AXUIElement, target: WindowInfo, requireMatchingFrame: Bool = false) -> AXUIElement? {
        var value: CFTypeRef?
        let err = AXUIElementCopyAttributeValue(appEl, kAXWindowsAttribute as CFString, &value)
        if let windows = value as? [AXUIElement], let exact = windows.first(where: { windowID($0) == target.windowId && stringAttr($0, kAXRoleAttribute) == "AXWindow" }) {
            return !requireMatchingFrame || matchesWindowFrame(exact, target: target) ? exact : nil
        }
        // AXWindows may be empty across Spaces, while the focused window
        // belongs to a different panel. Accept only the exact main window.
        if target.isOtherSpace {
            var main: CFTypeRef?
            if AXUIElementCopyAttributeValue(appEl, kAXMainWindowAttribute as CFString, &main) == .success,
               let main, CFGetTypeID(main) == AXUIElementGetTypeID() {
                let element = main as! AXUIElement
                if windowID(element) == target.windowId, stringAttr(element, kAXRoleAttribute) == "AXWindow",
                   matchesWindowFrame(element, target: target) { return element }
            }
        }
        guard err == .success, let rawList = value as? [AXUIElement], !rawList.isEmpty else {
            // Fallback to focused window.
            var focused: CFTypeRef?
            if AXUIElementCopyAttributeValue(appEl, kAXFocusedWindowAttribute as CFString, &focused) == .success,
               let f = focused, CFGetTypeID(f) == AXUIElementGetTypeID()
            {
                let element = f as! AXUIElement
                guard windowID(element).map({ $0 == target.windowId }) ?? true,
                      stringAttr(element, kAXRoleAttribute) == "AXWindow",
                      !requireMatchingFrame || matchesWindowFrame(element, target: target) else { return nil }
                return element
            }
            return nil
        }
        // Some AX providers return application-root aliases in AXWindows. They
        // are not windows; traversing them can cycle through the whole app.
        let list = rawList.filter {
            stringAttr($0, kAXRoleAttribute) == "AXWindow" && windowID($0) == nil
                && (!requireMatchingFrame || matchesWindowFrame($0, target: target))
        }
        guard !list.isEmpty else { return nil }
        if requireMatchingFrame, list.count > 1 {
            let named = list.filter { stringAttr($0, kAXTitleAttribute) == target.title }
            return !target.title.isEmpty && named.count == 1 ? named.first : nil
        }

        // 1. Best match by frame proximity + title.
        var best: (el: AXUIElement, score: Double)?
        for win in list {
            var score = 0.0
            if let f = elementFrame(win) {
                let dx = abs(f.origin.x - target.bounds.x)
                let dy = abs(f.origin.y - target.bounds.y)
                let dw = abs(f.size.width - target.bounds.w)
                let dh = abs(f.size.height - target.bounds.h)
                let delta = dx + dy + dw + dh
                if delta <= 8.0 {
                    score += 100.0 - delta
                } else {
                    score += max(0.0, 40.0 - delta / 20.0)
                }
            }
            let title = stringAttr(win, kAXTitleAttribute) ?? ""
            if !target.title.isEmpty && title == target.title {
                score += 50.0
            }
            if best == nil || score > best!.score {
                best = (win, score)
            }
        }
        return best?.el ?? list.first
    }

    private static func matchesWindowFrame(_ element: AXUIElement, target: WindowInfo) -> Bool {
        guard let f = elementFrame(element) else { return false }
        let b = target.bounds
        let originDelta = abs(Double(f.minX) - b.x) + abs(Double(f.minY) - b.y)
        let sizeDelta = abs(Double(f.width) - b.w) + abs(Double(f.height) - b.h)
        return originDelta + sizeDelta <= 8
    }

    private static func matchesCrossSpaceReference(_ element: AXUIElement, node: AxNode, window: WindowInfo) -> Bool {
        guard let frame = elementFrame(element) else { return false }
        let origin = window.bounds
        return abs(frame.minX - origin.x - node.frame.x) + abs(frame.minY - origin.y - node.frame.y) <= 2
            && abs(frame.width - node.frame.w) + abs(frame.height - node.frame.h) <= 2
    }

    private static func elementAtPath(_ root: AXUIElement, path: [Int]) -> AXUIElement? {
        var cur = root
        for idx in path {
            let children = childElements(cur)
            guard idx >= 0 && idx < children.count else { return nil }
            cur = children[idx]
        }
        return cur
    }

    private static func parentElement(_ el: AXUIElement) -> AXUIElement? {
        var value: CFTypeRef?
        guard AXUIElementCopyAttributeValue(el, kAXParentAttribute as CFString, &value) == .success,
              let ref = value
        else { return nil }
        return (ref as! AXUIElement)
    }

    static func owningWindow(of el: AXUIElement) -> AXUIElement? {
        var value: CFTypeRef?
        if AXUIElementCopyAttributeValue(el, kAXWindowAttribute as CFString, &value) == .success,
           let ref = value
        {
            return (ref as! AXUIElement)
        }
        var cur: AXUIElement? = el
        for _ in 0..<24 {
            guard let node = cur else { break }
            if stringAttr(node, kAXRoleAttribute) == "AXWindow" {
                return node
            }
            cur = parentElement(node)
        }
        return nil
    }

    private static func childElements(_ el: AXUIElement) -> [AXUIElement] {
        var value: CFTypeRef?
        let err = AXUIElementCopyAttributeValue(el, kAXChildrenAttribute as CFString, &value)
        if err == .success, let arr = value as? [AXUIElement] {
            return arr
        }
        return []
    }

    static func stringAttr(_ el: AXUIElement, _ attr: String) -> String? {
        var value: CFTypeRef?
        guard AXUIElementCopyAttributeValue(el, attr as CFString, &value) == .success,
              let str = value as? String
        else { return nil }
        return str
    }

    private static func boolAttr(_ el: AXUIElement, _ attr: String) -> Bool? {
        var value: CFTypeRef?
        guard AXUIElementCopyAttributeValue(el, attr as CFString, &value) == .success else { return nil }
        if let b = value as? Bool { return b }
        if let n = value as? NSNumber { return n.boolValue }
        return nil
    }

    private static func isSettable(_ element: AXUIElement, _ attribute: String) -> Bool {
        var value: DarwinBoolean = false
        return AXUIElementIsAttributeSettable(element, attribute as CFString, &value) == .success && value.boolValue
    }

    private static func scalarValue(_ element: AXUIElement, _ attribute: String) -> NSNumber? {
        var value: CFTypeRef?
        guard AXUIElementCopyAttributeValue(element, attribute as CFString, &value) == .success else { return nil }
        return value as? NSNumber
    }

    private static func actionNames(_ el: AXUIElement) -> [String] {
        var names: CFArray?
        guard AXUIElementCopyActionNames(el, &names) == .success,
              let arr = names as? [String]
        else { return [] }
        return arr
    }

    private static func cleanText(_ raw: String?) -> String? {
        guard let raw else { return nil }
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed.isEmpty { return nil }
        if trimmed.count > 120 {
            return String(trimmed.prefix(120)) + "…"
        }
        return trimmed
    }

    private static func cleanValue(_ el: AXUIElement) -> String? {
        var value: CFTypeRef?
        guard AXUIElementCopyAttributeValue(el, kAXValueAttribute as CFString, &value) == .success,
              let value
        else { return nil }
        if let s = value as? String {
            return cleanText(s)
        }
        if let n = value as? NSNumber {
            return n.stringValue
        }
        return nil
    }

    private static func elementFrame(_ el: AXUIElement) -> CGRect? {
        var posVal: CFTypeRef?
        var sizeVal: CFTypeRef?
        guard AXUIElementCopyAttributeValue(el, kAXPositionAttribute as CFString, &posVal) == .success,
              AXUIElementCopyAttributeValue(el, kAXSizeAttribute as CFString, &sizeVal) == .success,
              let posRef = posVal,
              let sizeRef = sizeVal
        else { return nil }

        var pt = CGPoint.zero
        var sz = CGSize.zero
        guard AXValueGetValue(posRef as! AXValue, .cgPoint, &pt),
              AXValueGetValue(sizeRef as! AXValue, .cgSize, &sz)
        else { return nil }
        return CGRect(origin: pt, size: sz)
    }
}
