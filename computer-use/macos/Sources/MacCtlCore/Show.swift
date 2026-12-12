import AppKit
import ApplicationServices
import Carbon

/// Separate from WindowInfo: a running application is not a synthetic window ID.
public struct RunningAppInfo: Codable, Sendable {
    public var pid: Int32
    public var name: String
    public var bundleId: String
    public var isHidden: Bool
    public var isTray: Bool
}

extension WindowManager {
    public static func windowlessApps(app: String? = nil, pid: Int32? = nil) -> [RunningAppInfo] {
        let runningApplications = NSWorkspace.shared.runningApplications
        let candidates = windowlessPids(runningPids: runningApplications.map(\.processIdentifier),
                                       normalWindows: listWindows(includeOffScreen: true))
        let raw = CGWindowListCopyWindowInfo(.optionAll, kCGNullWindowID) as? [[String: Any]] ?? []
        let trayPids = Set(raw.filter { ($0[kCGWindowLayer as String] as? Int) == 25 }
            .compactMap { $0[kCGWindowOwnerPID as String] as? Int32 })
        return runningApplications.compactMap { running in
            let id = running.processIdentifier
            guard candidates.contains(id), pid == nil || pid == id else { return nil }
            let name = running.localizedName ?? "", bundle = running.bundleIdentifier ?? ""
            if let app, !app.isEmpty, !name.localizedCaseInsensitiveContains(app), !bundle.localizedCaseInsensitiveContains(app) { return nil }
            var extras: CFTypeRef?
            // Only probe AX for candidates; a prohibited process can still own a status item.
            let ax = AXUIElementCreateApplication(id)
            AXUIElementSetMessagingTimeout(ax, 0.15)
            var hasStatusItems = false
            if !trayPids.contains(id), AXUIElementCopyAttributeValue(ax, "AXExtrasMenuBar" as CFString, &extras) == .success,
               let extras {
                var children: CFTypeRef?
                if AXUIElementCopyAttributeValue(extras as! AXUIElement, kAXChildrenAttribute as CFString, &children) == .success {
                    hasStatusItems = !(children as? [AXUIElement] ?? []).isEmpty
                }
            }
            let tray = trayPids.contains(id) || hasStatusItems
            guard running.activationPolicy == .regular || running.isHidden || tray else { return nil }
            return RunningAppInfo(pid: id, name: name, bundleId: bundle, isHidden: running.isHidden, isTray: tray)
        }
    }
}
