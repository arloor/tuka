import Foundation
import MacCtlCore

struct CLIParser {
    let args: [String]
    var flags: [String: String] = [:]
    var boolFlags: Set<String> = []
    var positionals: [String] = []

    init(_ rawArgs: [String]) {
        self.args = rawArgs
        let valueTaking: Set<String> = [
            "--window", "-w",
            "--app", "-a",
            "--title", "-t",
            "--pid",
            "--out", "-o",
            "--mode",
            "--wait", "--wait-ms",
            "--screenshot",
            "--max-nodes",
            "--max-depth",
            "--query", "-q",
            "--direction", "--amount",
            "--idle-timeout",
        ]
        var i = 0
        while i < rawArgs.count {
            let tok = rawArgs[i]
            if tok == "--" {
                positionals.append(contentsOf: rawArgs[(i + 1)...])
                break
            }
            if tok.hasPrefix("-") && !isNegativeNumber(tok) {
                if let eqIdx = tok.firstIndex(of: "=") {
                    let key = String(tok[..<eqIdx])
                    let val = String(tok[tok.index(after: eqIdx)...])
                    flags[key] = val
                } else if valueTaking.contains(tok), i + 1 < rawArgs.count {
                    flags[tok] = rawArgs[i + 1]
                    i += 1
                } else {
                    boolFlags.insert(tok)
                }
            } else {
                positionals.append(tok)
            }
            i += 1
        }
    }

    private func isNegativeNumber(_ s: String) -> Bool {
        s.hasPrefix("-") && Double(s) != nil
    }

    func string(_ keys: String...) -> String? {
        for k in keys {
            if let v = flags[k] { return v }
        }
        return nil
    }

    func int(_ keys: String...) -> Int? {
        for k in keys {
            if let v = flags[k], let n = Int(v) { return n }
        }
        return nil
    }

    func has(_ keys: String...) -> Bool {
        for k in keys {
            if boolFlags.contains(k) || flags[k] != nil { return true }
        }
        return false
    }

    func selector() -> WindowSelector {
        WindowSelector(
            windowId: string("--window", "-w").flatMap { UInt32($0) },
            app: string("--app", "-a"),
            title: string("--title", "-t"),
            pid: string("--pid").flatMap { Int32($0) }
        )
    }

    func actionOptions() -> ActionOptions {
        let modeStr = string("--mode") ?? (has("--background") ? "background" : "auto")
        let mode = RequestedMode(rawValue: modeStr) ?? .auto
        return ActionOptions(
            mode: mode,
            waitMs: int("--wait-ms", "--wait") ?? 150,
            screenshotOut: string("--screenshot"),
            annotateScreenshot: has("--annotate"),
            gridScreenshot: has("--grid")
        )
    }
}

func printUsage() {
    let usage = """
    mac-ctl — Strict background macOS Computer Use Controller (CLI + MCP)

    USAGE:
      mac-ctl doctor
      mac-ctl windows [--app <name>] [--title <substr>] [--pid <pid>] [--on-screen]
      mac-ctl snapshot --window <id> | --app <name> [--max-nodes N] [--max-depth N] [--interactive|--no-text] [--bounds] [--query <substr>] [--diff]
      mac-ctl screenshot --window <id> | --app <name> -o <path.png> [--annotate] [--grid] [--retina]
      mac-ctl capabilities | mcp
      mac-ctl click --window <id> <@eN | rx ry> [--right] [--double]
      mac-ctl key --window <id> <chord>
      mac-ctl type --window <id> <text>
      mac-ctl fill --window <id> <@eN> <text>
      mac-ctl scroll --window <id> <rx> <ry> --direction up|down|left|right [--amount N]

    Snapshot first. AX first, then eligible PID clicks/scrolls, temporary activation last. Verify effects; never replay uncertain clicks.
    --mode auto|background|activate. 120 requests 10% via AX or 120 pixels via events.
    """
    print(usage)
}

@main
struct MacCtlMain {
    static func main() {
        let raw = Array(CommandLine.arguments.dropFirst())
        guard let subcommand = raw.first else {
            printUsage()
            exit(0)
        }

        if subcommand == "-h" || subcommand == "--help" || subcommand == "help" {
            printUsage()
            exit(0)
        }

        Task {
            await runAsyncCommand(subcommand: subcommand, args: Array(raw.dropFirst()))
            exit(0)
        }
        dispatchMain()
    }

    private static func runAsyncCommand(subcommand: String, args: [String]) async {
        if subcommand == "mcp" && args.isEmpty {
            await McpServer.runStdioLoop()
            return
        }

        let parsed = CLIParser(args)

        do {
            try BackgroundPolicy.validate(args)
            switch subcommand {
            case "capabilities": print("background-first-v4")
            case "show", "restore-focus", "overlay": throw BackgroundPolicy.denied
            case "doctor":
                let res = Engine.doctor()
                print(OutputFormatter.formatDoctor(res))
                if !res.ok { exit(2) }

            case "windows", "list-windows":
                let list = Engine.listWindows(
                    app: parsed.string("--app", "-a"),
                    title: parsed.string("--title", "-t"),
                    pid: parsed.string("--pid").flatMap { Int32($0) },
                    includeOffScreen: !parsed.has("--on-screen")
                )
                print(OutputFormatter.formatWindows(list, windowlessApps: parsed.has("--on-screen") || parsed.string("--title", "-t") != nil ? [] :
                    WindowManager.windowlessApps(app: parsed.string("--app", "-a"), pid: parsed.string("--pid").flatMap { Int32($0) })))

            case "snapshot":
                let useDiff = parsed.has("--diff")
                let (res, prev) = try Engine.snapshotWithPrevious(
                    selector: parsed.selector(),
                    maxNodes: parsed.int("--max-nodes") ?? 250,
                    maxDepth: parsed.int("--max-depth") ?? 16,
                    includeStaticText: !parsed.has("--no-text", "--interactive"),
                    allowSensitive: false
                )
                let fmtOpts = SnapshotFormatOptions(
                    withBounds: parsed.has("--bounds", "--with-bounds"),
                    query: parsed.string("--query", "-q"),
                    previous: useDiff ? prev : nil
                )
                print(OutputFormatter.formatSnapshot(res, options: fmtOpts))

            case "screenshot", "capture":
                let out = parsed.string("--out", "-o")
                    ?? parsed.positionals.first
                    ?? FileManager.default.temporaryDirectory
                        .appendingPathComponent("mac-ctl-\(Int(Date().timeIntervalSince1970)).png").path
                let res = try await Engine.screenshot(
                    selector: parsed.selector(),
                    outPath: out,
                    retina: parsed.has("--retina"),
                    annotate: parsed.has("--annotate"),
                    grid: parsed.has("--grid"),
                    allowSensitive: false
                )
                print(OutputFormatter.formatScreenshot(res))

            case "key", "type":
                guard parsed.positionals.count == 1 else { throw MacCtlError("invalid_argument", "需要一个输入参数。") }
                let res = try await Engine.keyboard(selector: parsed.selector(), value: parsed.positionals[0], key: subcommand == "key", options: parsed.actionOptions())
                print(OutputFormatter.formatAction(res))

            case "click":
                let args = parsed.positionals
                guard (args.count == 1 && args[0].hasPrefix("@")) || (args.count == 2 && args.allSatisfy({ Double($0) != nil })) else {
                    throw MacCtlError("invalid_argument", "需要 @eN 或 rx ry。")
                }
                let res = try await Engine.click(selector: parsed.selector(), ref: args.count == 1 ? args[0] : nil,
                    rx: args.count == 2 ? Double(args[0]) : nil, ry: args.count == 2 ? Double(args[1]) : nil,
                    rightButton: parsed.has("--right"), doubleClick: parsed.has("--double"), options: parsed.actionOptions())
                print(OutputFormatter.formatAction(res))

            case "fill":
                guard parsed.positionals.count == 2 else {
                    throw MacCtlError("invalid_argument", "用法：mac-ctl fill --window <id> <@eN> <text>")
                }
                let res = try await Engine.fill(
                    selector: parsed.selector(),
                    ref: parsed.positionals[0],
                    text: parsed.positionals[1],
                    options: parsed.actionOptions()
                )
                print(OutputFormatter.formatAction(res))

            case "scroll":
                guard parsed.positionals.count == 2,
                      let rx = Double(parsed.positionals[0]),
                      let ry = Double(parsed.positionals[1])
                else {
                    throw MacCtlError("invalid_argument", "用法：mac-ctl scroll --window <id> <rx> <ry> --direction up|down|left|right [--amount <N>]")
                }
                if parsed.has("--dx") || parsed.has("--dy") {
                    throw MacCtlError("invalid_argument", "--dx/--dy 已移除，请使用 --direction 和 --amount。")
                }
                for flag in ["--direction", "--amount"] {
                    if parsed.has(flag) && parsed.string(flag) == nil {
                        throw MacCtlError("invalid_argument", "\(flag) 缺少参数值。")
                    }
                }
                let input = try ScrollInput.parse(
                    direction: parsed.string("--direction"), amount: parsed.string("--amount")
                )
                let res = try await Engine.scroll(
                    selector: parsed.selector(),
                    rx: rx,
                    ry: ry,
                    input: input,
                    options: parsed.actionOptions()
                )
                print(OutputFormatter.formatAction(res))

            default:
                throw MacCtlError("unknown_command", "未知子命令：\(subcommand)。运行 `mac-ctl --help` 查看帮助。")
            }
        } catch let err as MacCtlError {
            print(OutputFormatter.formatError(ErrorResponse(code: err.code, error: err.message)))
            exit(1)
        } catch {
            print(OutputFormatter.formatError(ErrorResponse(code: "internal_error", error: error.localizedDescription)))
            exit(1)
        }
    }
}
