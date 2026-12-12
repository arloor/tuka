// A coordinator, separate AppKit receiver processes, and a WindowServer sampler.
import AppKit
import ApplicationServices
import CoreGraphics
import MacCtlCore

private struct Invocation {
    let process: Process
    let path: URL
    let began: Double
    init(_ executable: String, _ args: [String], scratch: URL) throws {
        path = scratch.appendingPathComponent(UUID().uuidString + ".log")
        FileManager.default.createFile(atPath: path.path, contents: nil)
        let log = try FileHandle(forWritingTo: path)
        defer { try? log.close() }
        process = Process()
        process.executableURL = URL(fileURLWithPath: executable)
        process.arguments = args
        process.standardOutput = log
        process.standardError = log
        var env = ProcessInfo.processInfo.environment
        env["TUKA_MAC_AX_GRANTS"] = "dev.arloor.strict-fixture:click,dev.arloor.strict-fixture:fill,dev.arloor.strict-fixture:scroll"
        process.environment = env
        began = uptime()
        try process.run()
    }
    func result(timeout: Double = 6) -> [String: Any] {
        while process.isRunning && uptime() - began < timeout {
            RunLoop.current.run(until: Date(timeIntervalSinceNow: 0.005))
        }
        let timedOut = process.isRunning
        if timedOut { kill(process.processIdentifier, SIGKILL) }
        process.waitUntilExit()
        let output = (try? String(contentsOf: path, encoding: .utf8)) ?? ""
        try? FileManager.default.removeItem(at: path)
        return ["exit": timedOut ? 124 : Int(process.terminationStatus), "stdout": output,
                "startUptime": began, "ms": (uptime() - began) * 1000]
    }
}

private final class Receiver {
    let dir: URL
    let invocation: Invocation
    var state: [String: Any] { readJSON(dir.appendingPathComponent("state.json")) }

    init(directory: URL, origin: CGPoint, guardWindow: Bool) throws {
        dir = directory
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        invocation = try Invocation(CommandLine.arguments[0],
            [guardWindow ? "--key-guard" : "--fixture", dir.path, String(Double(origin.x)), String(Double(origin.y))], scratch: dir)
    }

    func close() {
        if invocation.process.isRunning { invocation.process.terminate() }
        _ = invocation.result(timeout: 0.5)
    }
}

@discardableResult
private func wait(_ seconds: Double, _ condition: () -> Bool) -> Bool {
    let until = uptime() + seconds
    repeat {
        if condition() { return true }
        RunLoop.current.run(until: Date(timeIntervalSinceNow: 0.015))
    } while uptime() < until
    return false
}

private func exercise(cli: String, scratch: URL, report: URL, full: Bool) throws {
    let target = try Receiver(directory: scratch.appendingPathComponent("target"), origin: CGPoint(x: 100, y: 100), guardWindow: false)
    defer { target.close() }
    guard wait(4, { target.state["cover"] as? Int ?? 0 > 0 }) else { throw ProbeError("target unavailable") }
    guard let cover = target.state["cover"] as? UInt32, cover != 0,
          let targetID = target.state["wid"] as? UInt32, wait(2, {
              let ids = windows().filter { $0.on && $0.pid == target.invocation.process.processIdentifier }.map(\.id)
              guard let c = ids.firstIndex(of: cover), let t = ids.firstIndex(of: targetID) else { return false }
              return c < t
          }) else {
        let order = windows().filter { $0.pid == target.invocation.process.processIdentifier }.map { "\($0.id):\($0.on)" }
        throw ProbeError("cover not above target before guard: \(target.state["cover"] ?? 0) / \(target.state["wid"] ?? 0), order=\(order)")
    }
    let front = try Receiver(directory: scratch.appendingPathComponent("guard"), origin: CGPoint(x: 125, y: 125), guardWindow: true)
    defer { front.close() }
    guard wait(6, { front.state["keyWindow"] as? Bool == true && front.state["full"] as? Bool == full }) else {
        throw ProbeError("guard unavailable")
    }
    RunLoop.current.run(until: Date(timeIntervalSinceNow: 0.9))
    func window(_ receiver: Receiver) throws -> Window {
        guard let w = windows().first(where: { $0.id == receiver.state["wid"] as? UInt32 && $0.pid == receiver.invocation.process.processIdentifier })
        else { throw ProbeError("fixture identity changed") }
        return w
    }
    let t = try window(target), g = try window(front)
    guard t.on != full, g.on else { throw ProbeError("placement: target=\(t.on) guard=\(g.on) full=\(full)") }
    guard let targetApp = NSRunningApplication(processIdentifier: t.pid),
          let guardApp = NSRunningApplication(processIdentifier: g.pid) else { throw ProbeError("fixture process missing") }
    guard let points = target.state["points"] as? [String: [Double]], let point = points["native"], point.count == 2,
          targetApp.bundleIdentifier == "dev.arloor.strict-fixture"
    else { throw ProbeError("fixture controls or bundle: \(targetApp.bundleIdentifier ?? "nil")") }
    let cache = Accessibility.sessionFileURL(windowId: t.id)
    func clearSnapshot() throws {
        if FileManager.default.fileExists(atPath: cache.path) {
            guard let snap = Accessibility.loadSnapshot(windowId: t.id), snap.window.pid == t.pid,
                  snap.window.windowId == t.id else { throw ProbeError("foreign snapshot") }
            try FileManager.default.removeItem(at: cache)
        }
    }
    defer { try? clearSnapshot() }
    let baseline = Sample(front: g, target: t, guardApp: guardApp)
    guard baseline.frontActive, baseline.axFocused == g.pid, baseline.spaceID >= 0,
          baseline.ahead.contains(cover) else {
        try writeJSON(baseline.json(start: baseline.time, cover: cover), to: report.deletingLastPathComponent().appendingPathComponent("baseline.json"))
        throw ProbeError("invalid baseline: cover=\(cover), target=\(t.id), ahead=\(baseline.ahead.sorted())")
    }
    let start = target.state, guardStart = front.state
    var rows: [[String: Any]] = []
    func stable() -> Bool {
        let current = target.state, active = front.state
        return current["activations"] as? Int == start["activations"] as? Int && current["active"] as? Bool == false
            && current["spaceChanges"] as? Int == start["spaceChanges"] as? Int && current["decoyChanged"] as? Bool == false
            && current["coverKeys"] as? Int == 0 && current["keyCount"] as? Int == 0
            && active["keyCount"] as? Int == guardStart["keyCount"] as? Int && active["keyWindow"] as? Bool == true
            && active["active"] as? Bool == true && active["full"] as? Bool == full
            && active["resignations"] as? Int == guardStart["resignations"] as? Int
            && active["activations"] as? Int == guardStart["activations"] as? Int
            && !FileManager.default.fileExists(atPath: scratch.appendingPathComponent("stop").path)
    }
    var output = ""
    func run(_ command: String, _ args: [String]) throws -> Int {
        guard stable(), try window(target).id == t.id, try window(front).id == g.id else { throw ProbeError("isolation changed") }
        let result = try Invocation(cli, [command, "--window", String(t.id), "--pid", String(t.pid)] + args, scratch: scratch).result()
        output = result["stdout"] as? String ?? ""
        return result["exit"] as? Int ?? -1
    }
    for index in 0..<20 {
        for action in ["click", "fill", "scroll"] {
            try clearSnapshot()
            let monitor = Monitor(front: g, target: t, cover: cover, guardApp: guardApp)
            let snapshotCode = try run("snapshot", [])
            let snapshot = Accessibility.loadSnapshot(windowId: t.id)
            guard snapshotCode == 0, let snap = snapshot, snap.window.pid == t.pid, snap.window.windowId == t.id,
                  let check = snap.nodes.first(where: { $0.role == "AXCheckBox" }),
                  let field = snap.nodes.first(where: { $0.role == "AXTextField" }) else {
                let app = AXUIElementCreateApplication(t.pid)
                for key in ["AXWindows", "AXChildren", "AXFocusedWindow", "AXMainWindow"] {
                    var value: CFTypeRef?
                    let status = AXUIElementCopyAttributeValue(app, key as CFString, &value)
                    var elements = value as? [AXUIElement] ?? []
                    if let value, CFGetTypeID(value) == AXUIElementGetTypeID() { elements = [value as! AXUIElement] }
                    let titles = elements.map { axValue($0, "AXTitle") as? String ?? "?" }
                    fputs("\(key) status=\(status.rawValue) titles=\(titles)\n", stderr)
                }
                rows.append(["action": "snapshot", "exit": snapshotCode, "nodes": snapshot?.nodeCount ?? -1,
                             "output": output, "trace": monitor.end(baseline: baseline)])
                try writeJSON(rows, to: report)
                throw ProbeError("snapshot missing or incomplete: \(output.prefix(500))")
            }
            let before = target.state
            let text = String(repeating: "x", count: index + 1)
            let direction = index.isMultiple(of: 2) ? "down" : "up"
            let args = action == "click" ? [check.ref] : action == "fill" ? [field.ref, text] :
                [String(point[0]), String(point[1]), "--direction", direction, "--amount", "60"]
            let code = try run(action, args)
            RunLoop.current.run(until: Date(timeIntervalSinceNow: 0.15))
            let after = target.state, trace = monitor.end(baseline: baseline)
            let effect: Bool
            switch action {
            case "click":
                effect = after["check"] as? Int != before["check"] as? Int && after["checkboxActions"] as? Int == (before["checkboxActions"] as? Int ?? -2) + 1
            case "fill": effect = after["textLength"] as? Int == text.count && after["testText"] as? Bool == true
            default:
                let y = (before["documentXY"] as? [Double])?.last ?? .nan
                let delta = ((after["documentXY"] as? [Double])?.last ?? .nan) - y
                effect = direction == "down" ? delta < 0 : delta > 0
            }
            let isolated = stable() && ["focusChanged", "spaceChanged", "raisedOverCover", "targetMissing", "cursorMoved"].allSatisfy { trace[$0] as? Bool == false }
                && trace["unresolvedFocusSamples"] as? Int == 0 && trace["frontInactiveSamples"] as? Int == 0
                && trace["coverWasAhead"] as? Bool == true
            if code != 0 { fputs(output, stderr) }
            rows.append(["round": index + 1, "output": output, "action": action, "exit": code, "effect": effect, "isolated": isolated, "trace": trace])
            try writeJSON(rows, to: report)
            guard effect, code == 0, isolated else { throw ProbeError("stopped at \(index) \(action); inspect trace") }
        }
    }
}

@main struct CrossSpaceMain {
    static func main() throws {
        let args = CommandLine.arguments
        if args.count == 5 && ["--fixture", "--key-guard"].contains(args[1]) {
            let app = NSApplication.shared
            app.setActivationPolicy(.accessory)
            let host = CrossFixture(directory: URL(fileURLWithPath: args[2]), guardWindow: args[1] == "--key-guard",
                                    origin: CGPoint(x: Double(args[3])!, y: Double(args[4])!))
            app.delegate = host
            withExtendedLifetime(host) { app.run() }
            return
        }
        guard args.count == 5, ["--confirmed-full", "--confirmed-same"].contains(args[4]) else { exit(2) }
        setenv("STRICT_FIXTURE_FULLSCREEN", args[4] == "--confirmed-full" ? "1" : "0", 1)
        do {
            try exercise(cli: args[1], scratch: URL(fileURLWithPath: args[2]), report: URL(fileURLWithPath: args[3]), full: args[4] == "--confirmed-full")
        } catch {
            fputs("\(error)\n", stderr)
            exit(1)
        }
    }
}
