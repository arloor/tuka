import Foundation

public enum Safety {
    /// Bundle ID prefixes for sensitive macOS security/credential apps blocked by default.
    public static let blockedBundlePrefixes: [String] = [
        "com.apple.keychainaccess",
        "com.apple.systempreferences",
        "com.apple.settings",
        "com.apple.securityagent",
        "com.apple.coreauthui",
        "com.apple.passwords",
        "com.agilebits.onepassword",
        "com.bitwarden.",
        "org.keepassxc.",
        "com.lastpass.",
        "com.dashlane.",
    ]

    /// Lowercased app names blocked by default.
    public static let blockedAppNames: Set<String> = [
        "keychain access",
        "钥匙串访问",
        "system settings",
        "system preferences",
        "系统设置",
        "系统偏好设置",
        "passwords",
        "密码",
        "1password",
        "bitwarden",
        "keepassxc",
        "securityagent",
        "coreauthui",
    ]

    public static func isSensitive(bundleId: String, appName: String) -> Bool {
        let lowerBundle = bundleId.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        let lowerName = appName.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        if !lowerBundle.isEmpty {
            for prefix in blockedBundlePrefixes {
                if lowerBundle == prefix || lowerBundle.hasPrefix(prefix) {
                    return true
                }
            }
        }
        if blockedAppNames.contains(lowerName) {
            return true
        }
        return false
    }

    public static func checkAllowed(_ window: WindowInfo, allowSensitive: Bool) throws {
        if allowSensitive { return }
        if isSensitive(bundleId: window.bundleId, appName: window.appName) {
            throw MacCtlError(
                "blocked_sensitive_app",
                "安全保护：默认禁止自动化操作敏感系统或密码应用（\(window.appName) / \(window.bundleId)）。"
            )
        }
    }
}
