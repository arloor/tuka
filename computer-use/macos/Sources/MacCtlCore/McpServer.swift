import Foundation
import CoreFoundation

/// Minimal zero-dependency stdio JSON-RPC 2.0 MCP Server exposing all `mac-ctl` capabilities.
/// Supports Antigravity and any MCP-compatible coding agent directly via `mac-ctl mcp`.
public enum McpServer {
    public static let instructions = """
    Background first. Read snapshot/screenshot directly across Spaces. Use the latest windowId and snapshot.
    Auto prefers AX, then eligible PID clicks and scrolling, with temporary activation last. Background never activates. Never retry uncertain results. Check visible rows after scroll.
    """

    public static func runStdioLoop() async {
        var paused = false
        while let line = readLine(strippingNewline: true) {
            let trimmed = line.trimmingCharacters(in: .whitespacesAndNewlines)
            if trimmed.isEmpty { continue }
            if let response = await handleLine(trimmed, paused: paused) {
                if let result = response["result"] as? [String: Any], result["isError"] as? Bool == true,
                   let text = (result["content"] as? [[String: Any]])?.first?["text"] as? String,
                   ["background_effect_unverified", "background_isolation_changed", "internal_error"].contains(where: { text.hasPrefix("error [\($0)]") }) {
                    paused = true
                }
                if let data = try? JSONSerialization.data(withJSONObject: response, options: [.sortedKeys]),
                   let str = String(data: data, encoding: .utf8)
                {
                    FileHandle.standardOutput.write((str + "\n").data(using: .utf8)!)
                }
            }
        }
    }

    public static func handleLine(_ line: String, paused: Bool = false) async -> [String: Any]? {
        guard let data = line.data(using: .utf8),
              let req = try? JSONSerialization.jsonObject(with: data) as? [String: Any]
        else {
            return errorResponse(id: NSNull(), code: -32700, message: "Parse error")
        }

        let id = req["id"]
        let method = req["method"] as? String ?? ""
        let params = req["params"] as? [String: Any] ?? [:]

        // Notifications have no id and expect no response.
        if id == nil {
            return nil
        }
        let respId = id!

        switch method {
        case "initialize":
            return okResponse(id: respId, result: [
                "protocolVersion": "2024-11-05",
                "instructions": instructions,
                "capabilities": [
                    "tools": [:]
                ],
                "serverInfo": [
                    "name": "mac-ctl",
                    "version": "1.0.0",
                ],
            ])
        case "ping":
            return okResponse(id: respId, result: [:])
        case "tools/list":
            return okResponse(id: respId, result: ["tools": toolSchemas()])
        case "tools/call":
            let name = params["name"] as? String ?? ""
            let args = params["arguments"] as? [String: Any] ?? [:]
            return await dispatchTool(id: respId, name: name, args: args, paused: paused)
        default:
            return errorResponse(id: respId, code: -32601, message: "Method not found: \(method)")
        }
    }

    public static func toolSchemas() -> [[String: Any]] {
        let targetProps: [String: Any] = [
            "windowId": ["type": "integer", "description": "Target macOS CGWindowID (preferred when known)."],
            "app": ["type": "string", "description": "Target application name or bundle ID substring."],
            "title": ["type": "string", "description": "Optional window title substring filter."],
            "pid": ["type": "integer", "description": "Optional owning process PID."],
        ]

        func merge(_ extra: [String: Any]) -> [String: Any] {
            var merged = targetProps
            for (k, v) in extra { merged[k] = v }
            return merged
        }

        func writeProperties(_ extra: [String: Any]) -> [String: Any] {
            merge(extra).filter { $0.key != "app" && $0.key != "title" }
        }

        return [
            [
                "name": "mac_doctor",
                "description": "Check macOS Screen Recording and Accessibility permissions required for computer use.",
                "inputSchema": ["type": "object", "properties": [:]],
            ],
            [
                "name": "mac_list_windows",
                "description": "List desktop windows and running tray/windowless UI apps, including hidden/minimized state.",
                "inputSchema": [
                    "type": "object",
                    "properties": [
                        "app": ["type": "string", "description": "Optional app name or bundle ID substring filter."],
                        "title": ["type": "string", "description": "Optional window title substring filter."],
                        "pid": ["type": "integer", "description": "Optional process PID filter."],
                        "onScreenOnly": ["type": "boolean", "description": "Only return on-screen windows (default false)."],
                    ],
                ],
            ],
            [
                "name": "mac_snapshot",
                "description": "Capture a pruned macOS Accessibility tree for a target window without activating it, assigning @e1/@e2 refs in a token-efficient compact format.",
                "inputSchema": [
                    "type": "object",
                    "properties": merge([
                        "maxNodes": ["type": "integer", "description": "Max interactive/text nodes to return (default 250)."],
                        "maxDepth": ["type": "integer", "description": "Max AX tree traversal depth (default 16)."],
                        "interactiveOnly": ["type": "boolean", "description": "Omit static text nodes and return interactive controls only (default false)."],
                        "withBounds": ["type": "boolean", "description": "Include compact [x,y wxh] logical bounds per node (default false)."],
                        "query": ["type": "string", "description": "Optional case-insensitive substring filter on role, title, description, or value."],
                        "diff": ["type": "boolean", "description": "Return only changes relative to the previous cached snapshot for this window (default false)."],
                    ]),
                ],
            ],
            [
                "name": "mac_screenshot",
                "description": "Capture a target window completely in the background via ScreenCaptureKit, optionally with @eN SoM annotations or 100px coordinate grid. Returns inline PNG image + metadata.",
                "inputSchema": [
                    "type": "object",
                    "properties": merge([
                        "annotate": ["type": "boolean", "description": "Overlay @eN bounding boxes from Accessibility tree."],
                        "grid": ["type": "boolean", "description": "Overlay 100px logical coordinate grid (useful for GPU/self-drawn apps)."],
                        "outPath": ["type": "string", "description": "Optional file path to save PNG."],
                    ]),
                ],
            ],
            [
                "name": "mac_key", "description": "Temporary foreground key in a verified window.",
                "inputSchema": ["type": "object", "required": ["windowId", "key"],
                    "properties": writeProperties(["key": ["type": "string"],
                        "mode": ["type": "string", "enum": ["auto", "activate"]]])],
            ],
            [
                "name": "mac_type", "description": "Temporary foreground type in a verified window.",
                "inputSchema": ["type": "object", "required": ["windowId", "text"],
                    "properties": writeProperties(["text": ["type": "string"],
                        "mode": ["type": "string", "enum": ["auto", "activate"]]])],
            ],
            [
                "name": "mac_click",
                "description": "Prefer a snapshot ref. Single clicks use AX first, including coordinate matches. If AX cannot act, try one PID click regardless of framework. Dispatch does not prove acceptance. Verify effects, never substitute double for single.",
                "inputSchema": [
                    "type": "object",
                    "required": ["windowId"],
                    "oneOf": [["required": ["ref"]], ["required": ["rx", "ry"]]],
                    "properties": writeProperties([
                        "rx": ["type": "number"], "ry": ["type": "number"],
                        "rightButton": ["type": "boolean"], "doubleClick": ["type": "boolean"],
                        "ref": ["type": "string", "description": "Element reference like @e3 from mac_snapshot."],
                        "mode": ["type": "string", "enum": ["auto", "background", "activate"]],
                    ]),
                ],
            ],
            [
                "name": "mac_fill",
                "description": "Fill text into an @eN input field via AXSetValue first, then temporary activation if necessary.",
                "inputSchema": [
                    "type": "object",
                    "required": ["windowId", "ref", "text"],
                    "properties": writeProperties([
                        "ref": ["type": "string", "description": "Input element reference like @e5."],
                        "text": ["type": "string", "description": "Text to set in the input field."],
                        "mode": ["type": "string", "enum": ["auto", "background", "activate"]],
                    ]),
                ],
            ],
            [
                "name": "mac_scroll",
                "description": "Prefer AX (120 = 10%), then PID gesture (pixels). Verify visible rows before any explicit activation.",
                "inputSchema": [
                    "type": "object",
                    "required": ["windowId", "rx", "ry", "direction"],
                    "additionalProperties": false,
                    "properties": writeProperties([
                        "rx": ["type": "number", "description": "X in logical points from window left; choose a point inside the target scrollable pane, not a normalized fraction or screenshot physical pixel."],
                        "ry": ["type": "number", "description": "Y in logical points from window top; choose a point inside the target scrollable pane."],
                        "direction": ["type": "string", "enum": ["up", "down", "left", "right"], "description": "Which content to reveal: down reveals lower content, right reveals content to the right."],
                        "amount": ["type": "integer", "minimum": 1, "maximum": 2147483647, "default": 120, "description": "Positive step size for direction. Requires direction; actual movement depends on app handling and boundaries."],
                        "mode": ["type": "string", "enum": ["auto", "background", "activate"]],
                    ]),
                ],
            ],
        ]
    }

    private static func dispatchTool(id: Any, name: String, args: [String: Any], paused: Bool) async -> [String: Any] {
        do {
            if paused && ["mac_click", "mac_scroll", "mac_fill", "mac_key", "mac_type"].contains(name) { throw BackgroundPolicy.changed }
            if ["mac_show", "mac_restore_focus"].contains(name) ||
                args.keys.contains(where: { ["restorefocus", "activate", "background", "allowsensitive"].contains($0.lowercased()) }) {
                throw BackgroundPolicy.denied
            }
            if let mode = args["mode"], !["auto", "background", "activate"].contains(mode as? String ?? "") { throw BackgroundPolicy.denied }
            if let value = args["windowId"], !(value is UInt32) || CFGetTypeID(value as CFTypeRef) == CFBooleanGetTypeID() {
                throw MacCtlError("invalid_argument", "Invalid windowId")
            }
            if ["mac_click", "mac_fill", "mac_scroll", "mac_key", "mac_type"].contains(name) {
                for key in ["rx", "ry", "rightButton", "doubleClick"] {
                    guard let value = args[key] else { continue }
                    guard let number = value as? NSNumber,
                          (CFGetTypeID(number) == CFBooleanGetTypeID()) == (key == "rightButton" || key == "doubleClick") else {
                        throw MacCtlError("invalid_argument", "Invalid \(key)")
                    }
                }
                let actionKeys: Set<String> = name == "mac_scroll" ? ["rx", "ry", "direction", "amount"] :
                    (name == "mac_fill" ? ["ref", "text"] : name == "mac_click" ? ["ref", "rx", "ry", "rightButton", "doubleClick"] :
                     [name == "mac_key" ? "key" : "text"])
                guard Set(args.keys).isSubset(of: actionKeys.union(["windowId", "mode", "pid"])) else {
                    throw MacCtlError("invalid_argument", "Unsupported action option")
                }
            }
            let selector = WindowSelector(
                windowId: (args["windowId"] as? NSNumber)?.uint32Value,
                app: args["app"] as? String,
                title: args["title"] as? String,
                pid: (args["pid"] as? NSNumber)?.int32Value
            )
            let allowSensitive = false
            let mode = RequestedMode(rawValue: (args["mode"] as? String) ?? "auto") ?? .auto
            let opts = ActionOptions(mode: mode)

            switch name {
            case "mac_doctor":
                let res = Engine.doctor()
                return toolTextResult(id: id, text: OutputFormatter.formatDoctor(res))

            case "mac_list_windows":
                let onScreenOnly = (args["onScreenOnly"] as? Bool) ?? false
                let res = Engine.listWindows(
                    app: selector.app,
                    title: selector.title,
                    pid: selector.pid,
                    includeOffScreen: !onScreenOnly
                )
                return toolTextResult(id: id, text: OutputFormatter.formatWindows(res, windowlessApps: onScreenOnly || selector.title != nil ? [] : WindowManager.windowlessApps(app: selector.app, pid: selector.pid)))

            case "mac_snapshot":
                let maxNodes = (args["maxNodes"] as? NSNumber)?.intValue ?? 250
                let maxDepth = (args["maxDepth"] as? NSNumber)?.intValue ?? 16
                let interactiveOnly = (args["interactiveOnly"] as? Bool) ?? false
                let withBounds = (args["withBounds"] as? Bool) ?? false
                let query = args["query"] as? String
                let diff = (args["diff"] as? Bool) ?? false
                let (res, prev) = try Engine.snapshotWithPrevious(
                    selector: selector,
                    maxNodes: maxNodes,
                    maxDepth: maxDepth,
                    includeStaticText: !interactiveOnly,
                    allowSensitive: allowSensitive
                )
                let fmtOpts = SnapshotFormatOptions(
                    withBounds: withBounds,
                    query: query,
                    previous: diff ? prev : nil
                )
                return toolTextResult(id: id, text: OutputFormatter.formatSnapshot(res, options: fmtOpts))

            case "mac_screenshot":
                let annotate = (args["annotate"] as? Bool) ?? false
                let grid = (args["grid"] as? Bool) ?? false
                let out = (args["outPath"] as? String)
                    ?? FileManager.default.temporaryDirectory
                        .appendingPathComponent("mac-ctl-mcp-\(UUID().uuidString).png").path
                let res = try await Engine.screenshot(
                    selector: selector,
                    outPath: out,
                    retina: false,
                    annotate: annotate,
                    grid: grid,
                    allowSensitive: allowSensitive
                )
                var content: [[String: Any]] = [
                    ["type": "text", "text": OutputFormatter.formatScreenshot(res)]
                ]
                if let imgData = try? Data(contentsOf: URL(fileURLWithPath: res.path)) {
                    content.append([
                        "type": "image",
                        "mimeType": "image/png",
                        "data": imgData.base64EncodedString(),
                    ])
                }
                return okResponse(id: id, result: ["content": content, "isError": false])

            case "mac_key", "mac_type":
                let key = name == "mac_key"
                guard let value = args[key ? "key" : "text"] as? String else { throw MacCtlError("invalid_argument", "Missing key or text") }
                let res = try await Engine.keyboard(selector: selector, value: value, key: key, options: opts)
                return toolTextResult(id: id, text: OutputFormatter.formatAction(res))

            case "mac_click":
                let res = try await Engine.click(
                    selector: selector,
                    ref: args["ref"] as? String,
                    rx: (args["rx"] as? NSNumber)?.doubleValue,
                    ry: (args["ry"] as? NSNumber)?.doubleValue,
                    rightButton: (args["rightButton"] as? Bool) ?? false,
                    doubleClick: (args["doubleClick"] as? Bool) ?? false,
                    options: opts
                )
                return toolTextResult(id: id, text: OutputFormatter.formatAction(res))

            case "mac_fill":
                guard let ref = args["ref"] as? String, let text = args["text"] as? String else {
                    throw MacCtlError("invalid_argument", "mac_fill 需要 ref 和 text 参数。")
                }
                let res = try await Engine.fill(selector: selector, ref: ref, text: text, options: opts)
                return toolTextResult(id: id, text: OutputFormatter.formatAction(res))

            case "mac_scroll":
                guard let rx = (args["rx"] as? NSNumber)?.doubleValue,
                      let ry = (args["ry"] as? NSNumber)?.doubleValue else {
                    throw MacCtlError("invalid_argument", "mac_scroll 需要 rx, ry 参数。")
                }
                if args["direction"] != nil && !(args["direction"] is String) {
                    throw MacCtlError("invalid_argument", "direction 必须是字符串。")
                }
                guard args["dx"] == nil && args["dy"] == nil else {
                    throw MacCtlError("invalid_argument", "dx/dy 已移除，请使用 direction 和 amount。")
                }
                var amount: String?
                if let value = args["amount"] {
                    guard let number = value as? NSNumber, CFGetTypeID(number) != CFBooleanGetTypeID() else {
                        throw MacCtlError("invalid_argument", "amount 必须是正整数。")
                    }
                    amount = number.stringValue
                }
                let input = try ScrollInput.parse(direction: args["direction"] as? String, amount: amount)
                let res = try await Engine.scroll(selector: selector, rx: rx, ry: ry, input: input, options: opts)
                return toolTextResult(id: id, text: OutputFormatter.formatAction(res))

            default:
                return errorResponse(id: id, code: -32602, message: "Unknown tool: \(name)")
            }
        } catch let err as MacCtlError {
            return okResponse(id: id, result: [
                "content": [["type": "text", "text": OutputFormatter.formatError(ErrorResponse(code: err.code, error: err.message))]],
                "isError": true,
            ])
        } catch {
            return okResponse(id: id, result: [
                "content": [["type": "text", "text": OutputFormatter.formatError(ErrorResponse(code: "internal_error", error: error.localizedDescription))]],
                "isError": true,
            ])
        }
    }

    private static func okResponse(id: Any, result: [String: Any]) -> [String: Any] {
        ["jsonrpc": "2.0", "id": id, "result": result]
    }

    private static func errorResponse(id: Any, code: Int, message: String) -> [String: Any] {
        ["jsonrpc": "2.0", "id": id, "error": ["code": code, "message": message]]
    }

    private static func toolTextResult(id: Any, text: String) -> [String: Any] {
        okResponse(id: id, result: [
            "content": [["type": "text", "text": text]],
            "isError": false,
        ])
    }
}
