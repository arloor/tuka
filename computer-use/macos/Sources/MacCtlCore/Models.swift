import Foundation

public struct RectDTO: Codable, Equatable, Sendable {
    public var x: Double
    public var y: Double
    public var w: Double
    public var h: Double

    public init(x: Double, y: Double, w: Double, h: Double) {
        self.x = (x * 10).rounded() / 10
        self.y = (y * 10).rounded() / 10
        self.w = (w * 10).rounded() / 10
        self.h = (h * 10).rounded() / 10
    }

    public var centerX: Double { x + w / 2.0 }
    public var centerY: Double { y + h / 2.0 }
}

public struct WindowInfo: Codable, Equatable, Sendable {
    public var windowId: UInt32
    public var pid: Int32
    public var appName: String
    public var bundleId: String
    public var title: String
    public var bounds: RectDTO
    public var isOnScreen: Bool
    public var isFrontmost: Bool
    public var isMinimized: Bool
    public var isHidden: Bool
    public var isOtherSpace: Bool = false

    public init(
        windowId: UInt32,
        pid: Int32,
        appName: String,
        bundleId: String,
        title: String,
        bounds: RectDTO,
        isOnScreen: Bool,
        isFrontmost: Bool,
        isMinimized: Bool = false,
        isHidden: Bool = false,
        isOtherSpace: Bool = false
    ) {
        self.windowId = windowId
        self.pid = pid
        self.appName = appName
        self.bundleId = bundleId
        self.title = title
        self.bounds = bounds
        self.isOnScreen = isOnScreen
        self.isFrontmost = isFrontmost
        self.isMinimized = isMinimized
        self.isHidden = isHidden
        self.isOtherSpace = isOtherSpace
    }

    private enum CodingKeys: String, CodingKey {
        case windowId, pid, appName, bundleId, title, bounds, isOnScreen, isFrontmost, isMinimized, isHidden, isOtherSpace
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        windowId = try c.decode(UInt32.self, forKey: .windowId)
        pid = try c.decode(Int32.self, forKey: .pid)
        appName = try c.decode(String.self, forKey: .appName)
        bundleId = try c.decode(String.self, forKey: .bundleId)
        title = try c.decode(String.self, forKey: .title)
        bounds = try c.decode(RectDTO.self, forKey: .bounds)
        isOnScreen = try c.decode(Bool.self, forKey: .isOnScreen)
        isFrontmost = try c.decode(Bool.self, forKey: .isFrontmost)
        isMinimized = try c.decodeIfPresent(Bool.self, forKey: .isMinimized) ?? false
        isHidden = try c.decodeIfPresent(Bool.self, forKey: .isHidden) ?? false
        isOtherSpace = try c.decodeIfPresent(Bool.self, forKey: .isOtherSpace) ?? false
    }
}

public struct DoctorResult: Codable, Equatable, Sendable {
    public var ok: Bool
    public var screenRecording: Bool
    public var accessibility: Bool
    public var macOSVersion: String
    public var hints: [String]
    public var screenLocked: Bool = false

    public init(
        ok: Bool,
        screenRecording: Bool,
        accessibility: Bool,
        macOSVersion: String,
        hints: [String],
        screenLocked: Bool = false
    ) {
        self.ok = ok
        self.screenRecording = screenRecording
        self.accessibility = accessibility
        self.macOSVersion = macOSVersion
        self.hints = hints
        self.screenLocked = screenLocked
    }

    private enum CodingKeys: String, CodingKey {
        case ok, screenRecording, accessibility, macOSVersion, hints, screenLocked
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        ok = try c.decode(Bool.self, forKey: .ok)
        screenRecording = try c.decode(Bool.self, forKey: .screenRecording)
        accessibility = try c.decode(Bool.self, forKey: .accessibility)
        macOSVersion = try c.decode(String.self, forKey: .macOSVersion)
        hints = try c.decode([String].self, forKey: .hints)
        screenLocked = try c.decodeIfPresent(Bool.self, forKey: .screenLocked) ?? false
    }
}

public struct AxNode: Codable, Equatable, Sendable {
    public var ref: String
    public var role: String
    public var subrole: String?
    public var title: String?
    public var description: String?
    public var value: String?
    public var enabled: Bool
    public var focused: Bool
    public var actions: [String]
    /// Frame relative to the target window top-left corner (in logical points).
    public var frame: RectDTO
    /// Internal child-index path from the target AXWindow root for fast re-resolution.
    public var axPath: [Int]
    /// Semantic indentation depth for compact tree rendering (0 = top-level).
    public var depth: Int

    public init(
        ref: String,
        role: String,
        subrole: String? = nil,
        title: String? = nil,
        description: String? = nil,
        value: String? = nil,
        enabled: Bool = true,
        focused: Bool = false,
        actions: [String] = [],
        frame: RectDTO,
        axPath: [Int],
        depth: Int = 0
    ) {
        self.ref = ref
        self.role = role
        self.subrole = subrole
        self.title = title
        self.description = description
        self.value = value
        self.enabled = enabled
        self.focused = focused
        self.actions = actions
        self.frame = frame
        self.axPath = axPath
        self.depth = depth
    }

    private enum CodingKeys: String, CodingKey {
        case ref, role, subrole, title, description, value, enabled, focused, actions, frame, axPath, depth
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.ref = try c.decode(String.self, forKey: .ref)
        self.role = try c.decode(String.self, forKey: .role)
        self.subrole = try c.decodeIfPresent(String.self, forKey: .subrole)
        self.title = try c.decodeIfPresent(String.self, forKey: .title)
        self.description = try c.decodeIfPresent(String.self, forKey: .description)
        self.value = try c.decodeIfPresent(String.self, forKey: .value)
        self.enabled = try c.decodeIfPresent(Bool.self, forKey: .enabled) ?? true
        self.focused = try c.decodeIfPresent(Bool.self, forKey: .focused) ?? false
        self.actions = try c.decodeIfPresent([String].self, forKey: .actions) ?? []
        self.frame = try c.decode(RectDTO.self, forKey: .frame)
        self.axPath = try c.decodeIfPresent([Int].self, forKey: .axPath) ?? []
        self.depth = try c.decodeIfPresent(Int.self, forKey: .depth) ?? 0
    }
}

public struct SnapshotFormatOptions: Sendable {
    public var withBounds: Bool
    public var query: String?
    public var previous: SnapshotResult?

    public init(withBounds: Bool = false, query: String? = nil, previous: SnapshotResult? = nil) {
        self.withBounds = withBounds
        self.query = query
        self.previous = previous
    }
}

public struct SnapshotResult: Codable, Equatable, Sendable {
    var processStartMicros: UInt64?
    public var window: WindowInfo
    public var nodeCount: Int
    public var truncated: Bool
    public var nodes: [AxNode]
    public var note: String?

    public init(
        window: WindowInfo,
        nodeCount: Int,
        truncated: Bool,
        nodes: [AxNode],
        note: String? = nil
    ) {
        self.window = window
        self.nodeCount = nodeCount
        self.truncated = truncated
        self.nodes = nodes
        self.note = note
    }
}

public struct ScreenshotResult: Codable, Equatable, Sendable {
    public var window: WindowInfo
    public var path: String
    public var width: Int
    public var height: Int
    public var captureMethod: String
    public var annotated: Bool
    public var grid: Bool
    public var nodeCount: Int

    public init(
        window: WindowInfo,
        path: String,
        width: Int,
        height: Int,
        captureMethod: String,
        annotated: Bool,
        grid: Bool,
        nodeCount: Int
    ) {
        self.window = window
        self.path = path
        self.width = width
        self.height = height
        self.captureMethod = captureMethod
        self.annotated = annotated
        self.grid = grid
        self.nodeCount = nodeCount
    }
}

public enum ExecutionMode: String, Codable, Equatable, Sendable {
    case ax = "ax"
    case pidEvent = "pid_event"
    case activated = "activated"
}

public enum RequestedMode: String, Codable, Equatable, Sendable {
    case auto = "auto"
    case background = "background"
    case activate = "activate"
}

public struct ActionResult: Codable, Equatable, Sendable {
    public var ok: Bool
    public var action: String
    public var mode: ExecutionMode
    public var window: WindowInfo
    public var detail: String
    public var restoredFocus: Bool
    public var previousPid: Int32? = nil
    public var screenshotPath: String?

    public init(
        ok: Bool,
        action: String,
        mode: ExecutionMode,
        window: WindowInfo,
        detail: String,
        restoredFocus: Bool = false,
        screenshotPath: String? = nil,
        previousPid: Int32? = nil
    ) {
        self.ok = ok
        self.action = action
        self.mode = mode
        self.window = window
        self.detail = detail
        self.restoredFocus = restoredFocus
        self.screenshotPath = screenshotPath
        self.previousPid = previousPid
    }
}

public struct ErrorResponse: Codable, Equatable, Sendable {
    public var ok: Bool = false
    public var error: String
    public var code: String

    public init(code: String, error: String) {
        self.code = code
        self.error = error
    }
}

public struct MacCtlError: Error, LocalizedError, Equatable {
    public let code: String
    public let message: String

    public init(_ code: String, _ message: String) {
        self.code = code
        self.message = message
    }

    public var errorDescription: String? { message }
}

public enum JSONUtil {
    public static func encode<T: Encodable>(_ value: T) -> String {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys]
        guard let data = try? encoder.encode(value),
              let str = String(data: data, encoding: .utf8)
        else {
            return "{\"ok\":false,\"code\":\"encode_error\",\"error\":\"failed to serialize JSON\"}"
        }
        return str
    }
}
