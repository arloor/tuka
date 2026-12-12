import Foundation
import Testing
@testable import MacCtlCore

@Test func safetyBlocksSensitiveAppsByDefault() {
    #expect(Safety.isSensitive(bundleId: "com.apple.keychainaccess", appName: "Keychain Access"))
    #expect(Safety.isSensitive(bundleId: "com.apple.systempreferences", appName: "System Settings"))
    #expect(Safety.isSensitive(bundleId: "com.agilebits.onepassword7", appName: "1Password"))
    #expect(Safety.isSensitive(bundleId: "", appName: "系统设置"))
    #expect(!Safety.isSensitive(bundleId: "com.apple.calculator", appName: "Calculator"))
    #expect(!Safety.isSensitive(bundleId: "com.tuka.desktop", appName: "Tuka"))

    let sensitiveWin = WindowInfo(
        windowId: 1,
        pid: 99,
        appName: "System Settings",
        bundleId: "com.apple.systempreferences",
        title: "Privacy",
        bounds: RectDTO(x: 0, y: 0, w: 800, h: 600),
        isOnScreen: true,
        isFrontmost: false
    )
    #expect(throws: MacCtlError.self) {
        try Safety.checkAllowed(sensitiveWin, allowSensitive: false)
    }
    #expect(throws: Never.self) {
        try Safety.checkAllowed(sensitiveWin, allowSensitive: true)
    }
}

@Test func keystrokeParsingHandlesCombosAndErrors() throws {
    let cmdB = try EventInjector.parseKeystroke("cmd+b")
    #expect(cmdB.keyCode == 11)
    #expect(cmdB.flags.contains(.maskCommand))

    let combo = try EventInjector.parseKeystroke("Command+Shift+I")
    #expect(combo.keyCode == 34)
    #expect(combo.flags.contains(.maskCommand))
    #expect(combo.flags.contains(.maskShift))

    let esc = try EventInjector.parseKeystroke("esc")
    #expect(esc.keyCode == 53)
    #expect(esc.flags.isEmpty)

    let enter = try EventInjector.parseKeystroke("enter")
    #expect(enter.keyCode == 36)

    #expect(throws: MacCtlError.self) { try EventInjector.parseKeystroke("") }
    #expect(throws: MacCtlError.self) { try EventInjector.parseKeystroke("cmd+") }
    #expect(throws: MacCtlError.self) { try EventInjector.parseKeystroke("cmd+nonexistent_key") }
}

@Test func snapshotSessionCacheRoundTripsCleanly() {
    let win = WindowInfo(
        windowId: 987654,
        pid: 1234,
        appName: "Calculator",
        bundleId: "com.apple.calculator",
        title: "Calculator",
        bounds: RectDTO(x: 100, y: 100, w: 300, h: 420),
        isOnScreen: true,
        isFrontmost: false
    )
    let node = AxNode(
        ref: "@e1",
        role: "AXButton",
        title: "7",
        enabled: true,
        focused: false,
        actions: ["AXPress"],
        frame: RectDTO(x: 12, y: 180, w: 50, h: 50),
        axPath: [0, 2, 1]
    )
    var snap = SnapshotResult(window: win, nodeCount: 1, truncated: false, nodes: [node])
    snap.processStartMicros = 1_797_070_285_843_053
    Accessibility.saveSnapshot(snap)

    let loaded = Accessibility.loadSnapshot(windowId: 987654)
    #expect(loaded == snap)
    try? FileManager.default.removeItem(at: Accessibility.sessionFileURL(windowId: 987654))
}

@Test func mcpProtocolHandshakeAndTools() async {
    let notifResp = await McpServer.handleLine(#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
    #expect(notifResp == nil)

    let badResp = await McpServer.handleLine("not-json")
    #expect((badResp?["error"] as? [String: Any])?["code"] as? Int == -32700)

    let initResp = await McpServer.handleLine(#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#)
    let initResult = initResp?["result"] as? [String: Any]
    #expect(initResult?["protocolVersion"] as? String == "2024-11-05")

    let listResp = await McpServer.handleLine(#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#)
    let tools = (listResp?["result"] as? [String: Any])?["tools"] as? [[String: Any]]
    #expect(tools?.count == 9)
    for name in ["mac_show", "mac_restore_focus"] {
        #expect(tools?.contains { $0["name"] as? String == name } == false)
    }

    let docResp = await McpServer.handleLine(#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"mac_doctor","arguments":{}}}"#)
    let docResult = docResp?["result"] as? [String: Any]
    #expect(docResult?["isError"] as? Bool == false)
    let docText = ((docResult?["content"] as? [[String: Any]])?.first?["text"] as? String) ?? ""
    #expect(docText.contains("doctor |"))
    #expect(!docText.hasPrefix("{"))

    for tool in tools ?? [] {
        let schema = tool["inputSchema"] as? [String: Any]
        let properties = schema?["properties"] as? [String: Any]
        #expect(properties?["format"] == nil)
    }
    let snapshotTool = tools?.first { $0["name"] as? String == "mac_snapshot" }
    let snapshotSchema = snapshotTool?["inputSchema"] as? [String: Any]
    let snapshotProperties = snapshotSchema?["properties"] as? [String: Any]
    for key in ["maxDepth", "interactiveOnly", "withBounds", "query", "diff"] {
        #expect(snapshotProperties?[key] != nil)
    }
    let invalid = await McpServer.handleLine(#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"mac_key","arguments":{}}}"#)
    let invalidResult = invalid?["result"] as? [String: Any]
    let errorText = ((invalidResult?["content"] as? [[String: Any]])?.first?["text"] as? String) ?? ""
    #expect(invalidResult?["isError"] as? Bool == true)
    #expect(errorText.hasPrefix("error [invalid_argument]:"))
}

@Test func compactSnapshotFormattingReducesSizeAndDeduplicatesFields() {
    let win = WindowInfo(
        windowId: 42,
        pid: 100,
        appName: "Calculator",
        bundleId: "com.apple.calculator",
        title: "Calculator",
        bounds: RectDTO(x: 10, y: 20, w: 300, h: 420),
        isOnScreen: true,
        isFrontmost: true
    )
    let nodes = [
        AxNode(
            ref: "@e1",
            role: "AXButton",
            subrole: "AXCloseButton",
            title: "Close",
            description: "Close",
            value: nil,
            enabled: true,
            focused: false,
            actions: ["AXPress", "AXShowMenu"],
            frame: RectDTO(x: 10, y: 10, w: 14, h: 14),
            axPath: [0, 1, 2, 0],
            depth: 0
        ),
        AxNode(
            ref: "@e2",
            role: "AXTextField",
            title: "Search",
            description: "Filter items",
            value: "hello",
            enabled: true,
            focused: true,
            actions: ["AXConfirm"],
            frame: RectDTO(x: 20, y: 40, w: 200, h: 28),
            axPath: [0, 1, 3],
            depth: 1
        ),
        AxNode(
            ref: "@e3",
            role: "AXStaticText",
            title: nil,
            description: nil,
            value: "Result: 42",
            enabled: false,
            focused: false,
            actions: [],
            frame: RectDTO(x: 20, y: 80, w: 120, h: 20),
            axPath: [0, 1, 4],
            depth: 1
        ),
    ]
    let snap = SnapshotResult(window: win, nodeCount: nodes.count, truncated: false, nodes: nodes)
    let compact = OutputFormatter.formatSnapshot(snap)
    let json = JSONUtil.encode(snap)

    #expect(compact.contains("# wid=42 Calculator 300x420 | nodes=3"))
    #expect(compact.contains(#"@e1 button/close "Close""#))
    #expect(!compact.contains("desc=\"Close\""))
    #expect(!compact.contains("axPath"))
    #expect(!compact.contains("AXPress"))
    #expect(compact.contains(#"  @e2 textfield "Search" desc="Filter items" val="hello" [focused]"#))
    #expect(compact.contains(#"  @e3 text "Result: 42" [disabled]"#))
    #expect(compact.count * 2 < json.count)

    let withBounds = OutputFormatter.formatSnapshot(snap, options: SnapshotFormatOptions(withBounds: true))
    #expect(withBounds.contains("[20,40 200x28]"))

    let queried = OutputFormatter.formatSnapshot(snap, options: SnapshotFormatOptions(query: "result"))
    #expect(queried.contains("matched=1/3"))
    #expect(queried.contains("@e3 text"))
    #expect(!queried.contains("@e1"))
}

@Test func compactSnapshotDiffDetectsNoChangesAndModifications() {
    let win = WindowInfo(
        windowId: 77,
        pid: 200,
        appName: "Demo",
        bundleId: "com.example.demo",
        title: "Main",
        bounds: RectDTO(x: 0, y: 0, w: 400, h: 300),
        isOnScreen: true,
        isFrontmost: false
    )
    let n1 = AxNode(ref: "@e1", role: "AXButton", title: "Run", frame: RectDTO(x: 10, y: 10, w: 60, h: 24), axPath: [0, 0])
    let n2 = AxNode(ref: "@e2", role: "AXStaticText", value: "0", frame: RectDTO(x: 10, y: 50, w: 60, h: 20), axPath: [0, 1])
    let prev = SnapshotResult(window: win, nodeCount: 2, truncated: false, nodes: [n1, n2])

    let sameDiff = OutputFormatter.formatSnapshot(prev, options: SnapshotFormatOptions(previous: prev))
    #expect(sameDiff.contains("diff: no changes"))
    #expect(!sameDiff.contains("@e1"))

    var n2Updated = n2
    n2Updated.value = "1"
    let n3Added = AxNode(ref: "@e3", role: "AXButton", title: "Reset", frame: RectDTO(x: 80, y: 10, w: 60, h: 24), axPath: [0, 2])
    let curr = SnapshotResult(window: win, nodeCount: 3, truncated: false, nodes: [n1, n2Updated, n3Added])
    let changedDiff = OutputFormatter.formatSnapshot(curr, options: SnapshotFormatOptions(previous: prev))
    #expect(changedDiff.contains("diff: +1 ~1 -0"))
    #expect(changedDiff.contains(#"~ @e2 text "1""#))
    #expect(changedDiff.contains(#"+ @e3 button "Reset""#))
    #expect(!changedDiff.contains("@e1"))
}

@Test func compactActionWindowsAndLegacyAxNodeDecoding() throws {
    let win = WindowInfo(
        windowId: 88,
        pid: 300,
        appName: "Finder",
        bundleId: "com.apple.finder",
        title: "Desktop",
        bounds: RectDTO(x: 100, y: 50, w: 800, h: 600),
        isOnScreen: true,
        isFrontmost: true
    )
    let winText = OutputFormatter.formatWindows([win])
    #expect(winText.contains(#"wid=88 pid=300 "Finder" (com.apple.finder) title="Desktop" 800x600@100,50 [front]"#))

    let action = ActionResult(ok: true, action: "click", mode: .ax, window: win, detail: "AXPress @e1", restoredFocus: false, screenshotPath: "/tmp/a.png")
    let actionText = OutputFormatter.formatAction(action)
    #expect(actionText == "ok click [ax] wid=88: AXPress @e1 | screenshot=/tmp/a.png")

    let shot = ScreenshotResult(window: win, path: "/tmp/shot.png", width: 1600, height: 1200, captureMethod: "screencapturekit", annotated: false, grid: true, nodeCount: 0)
    let shotText = OutputFormatter.formatScreenshot(shot)
    #expect(shotText == "ok screenshot wid=88 1600x1200 logical=800x600 method=screencapturekit path=/tmp/shot.png grid=true")

    // Legacy cached AxNode JSON without `depth` field must decode cleanly.
    let legacyJSON = #"{"actions":["AXPress"],"axPath":[0,1],"enabled":true,"focused":false,"frame":{"h":20,"w":40,"x":5,"y":6},"ref":"@e1","role":"AXButton","title":"OK"}"#
    let decoded = try JSONDecoder().decode(AxNode.self, from: Data(legacyJSON.utf8))
    #expect(decoded.depth == 0)
    #expect(decoded.ref == "@e1")
}

@Test func snapshotDiffIncludesBoundsAndQueryMembershipChanges() {
    let win = WindowInfo(windowId: 91, pid: 300, appName: "Demo", bundleId: "demo", title: "Demo",
                         bounds: RectDTO(x: 0, y: 0, w: 400, h: 300), isOnScreen: true, isFrontmost: false)
    let node = AxNode(ref: "@e1", role: "AXTextField", title: "Status", value: "pending",
                      frame: RectDTO(x: 10, y: 10, w: 100, h: 24), axPath: [0])
    let before = SnapshotResult(window: win, nodeCount: 1, truncated: false, nodes: [node])
    var after = before
    after.nodes[0].frame.x = 30
    let moved = OutputFormatter.formatSnapshot(after, options: SnapshotFormatOptions(withBounds: true, previous: before))
    #expect(moved.contains("diff: +0 ~1 -0"))
    #expect(moved.contains("[30,10 100x24]"))

    after.nodes[0].value = "done"
    let left = OutputFormatter.formatSnapshot(after, options: SnapshotFormatOptions(query: "PENDING", previous: before))
    #expect(left.contains("diff: +0 ~0 -1"))
    #expect(left.contains("- @e1 textfield"))
    let entered = OutputFormatter.formatSnapshot(after, options: SnapshotFormatOptions(query: "done", previous: before))
    #expect(entered.contains("diff: +1 ~0 -0"))
    #expect(entered.contains("+ @e1 textfield"))
}

@Test func snapshotDiffFallsBackForShiftedReferencesAndIncompleteBaselines() {
    let win = WindowInfo(windowId: 92, pid: 300, appName: "Demo", bundleId: "demo", title: "Demo",
                         bounds: RectDTO(x: 0, y: 0, w: 400, h: 300), isOnScreen: true, isFrontmost: false)
    let nodes = (0..<7).map { i in
        AxNode(ref: "@e\(i + 1)", role: "AXButton", title: "Item \(i)",
               frame: RectDTO(x: 10, y: Double(i * 30), w: 80, h: 24), axPath: [i])
    }
    let before = SnapshotResult(window: win, nodeCount: 7, truncated: false, nodes: nodes)
    var shifted = before
    for i in shifted.nodes.indices { shifted.nodes[i].ref = "@e\(i + 11)" }
    let fallback = OutputFormatter.formatSnapshot(shifted, options: SnapshotFormatOptions(previous: before))
    #expect(fallback.contains("diff fallback (full snapshot)"))
    #expect(fallback.contains("@e11 button"))
    #expect(fallback.contains("@e17 button"))
    #expect(!fallback.contains("~ @e"))

    var incomplete = before
    incomplete.truncated = true
    #expect(OutputFormatter.formatSnapshot(before, options: SnapshotFormatOptions(previous: incomplete)).contains("diff fallback"))
    var reusedWindow = before
    reusedWindow.window.pid = 301
    #expect(OutputFormatter.formatSnapshot(reusedWindow, options: SnapshotFormatOptions(previous: before)).contains("diff fallback"))

    var removed = before
    removed.nodes = []
    removed.nodeCount = 0
    let removal = OutputFormatter.formatSnapshot(removed, options: SnapshotFormatOptions(previous: before))
    #expect(removal.contains("diff: +0 ~0 -7"))
}

@Test func doctorReportsStaleSignatureGuidanceWhenPermissionsMissing() {
    let ok = Permissions.doctor(screenRecording: true, accessibility: true, screenLocked: false, macOSVersion: "15.7")
    #expect(ok.ok)
    #expect(ok.hints.isEmpty)

    let missingAx = Permissions.doctor(screenRecording: true, accessibility: false, screenLocked: false, macOSVersion: "15.7")
    #expect(!missingAx.ok)
    #expect(missingAx.hints.contains { $0.contains("辅助功能") })
    #expect(missingAx.hints.contains { $0.contains("TCC") && $0.contains("「-」") })

    let missingBoth = Permissions.doctor(screenRecording: false, accessibility: false, screenLocked: false, macOSVersion: "15.7")
    #expect(!missingBoth.ok)
    #expect(missingBoth.hints.count == 3)
    let formatted = OutputFormatter.formatDoctor(missingBoth)
    #expect(formatted.contains("fail doctor | 15.7 | screenRecording=false accessibility=false"))
    #expect(formatted.contains("ad-hoc"))
}

@Test func modeValidationRejectsConflicts() throws {
    try BackgroundPolicy.validate(["--mode", "auto"])
    try BackgroundPolicy.validate(["--mode=background"])
    try BackgroundPolicy.validate(["--mode=activate"])
    for args in [["--activate"], ["--mode=invalid"], ["--mode", "auto", "--background"], ["--allow-sensitive"], ["-w", "1", "--window=2"]] {
        #expect(throws: MacCtlError.self) { try BackgroundPolicy.validate(args) }
    }
    #expect(!BackgroundPolicy.approved("test", action: "click", grants: ""))
    #expect(!BackgroundPolicy.approved("test", action: "key", grants: "test:key"))
    #expect(BackgroundPolicy.approved("test", action: "fill", grants: "test:fill,test:click"))
}

@Test func windowExclusionFiltersCursorNoiseAndOffscreenChromeStrips() {
    #expect(WindowManager.shouldExcludeWindow(
        owner: "CursorUIViewService",
        bundleId: "com.apple.CursorUIViewService",
        title: "",
        bounds: RectDTO(x: 0, y: 0, w: 84, h: 77),
        isOnScreen: false
    ))
    // Edge offscreen 41px title-bar strip.
    #expect(WindowManager.shouldExcludeWindow(
        owner: "Microsoft Edge",
        bundleId: "com.microsoft.edgemac",
        title: "",
        bounds: RectDTO(x: 0, y: 0, w: 1920, h: 41),
        isOnScreen: false
    ))
    // VS Code offscreen 44px strip at y=-44.
    #expect(WindowManager.shouldExcludeWindow(
        owner: "Code",
        bundleId: "com.microsoft.VSCode",
        title: "",
        bounds: RectDTO(x: 0, y: -44, w: 1920, h: 44),
        isOnScreen: false
    ))
    // Electron fullscreen title-bar strip at y=-44 (even when marked on-screen for frontmost app).
    #expect(WindowManager.shouldExcludeWindow(
        owner: "Antigravity",
        bundleId: "com.google.antigravity",
        title: "",
        bounds: RectDTO(x: 0, y: -44, w: 1920, h: 44),
        isOnScreen: true
    ))
    // Real main windows must remain visible even when offscreen or untitled.
    #expect(!WindowManager.shouldExcludeWindow(
        owner: "Microsoft Edge",
        bundleId: "com.microsoft.edgemac",
        title: "新建标签页",
        bounds: RectDTO(x: 0, y: 113, w: 1920, h: 967),
        isOnScreen: false
    ))
    #expect(!WindowManager.shouldExcludeWindow(
        owner: "活动监视器",
        bundleId: "com.apple.ActivityMonitor",
        title: "",
        bounds: RectDTO(x: 234, y: 59, w: 1274, h: 780),
        isOnScreen: false
    ))
    #expect(!WindowManager.shouldExcludeWindow(
        owner: "Tuka",
        bundleId: "com.arloor.tuka",
        title: "",
        bounds: RectDTO(x: 280, y: 80, w: 1360, h: 889),
        isOnScreen: true
    ))
}

@Test func cursorOverlayEndpointParsingAndEventRoundTrip() throws {
    let ep1 = CursorOverlayClient.parseLoopbackEndpoint("127.0.0.1:54321")
    #expect(ep1?.host == "127.0.0.1")
    #expect(ep1?.port == 54321)

    let ep2 = CursorOverlayClient.parseLoopbackEndpoint("localhost:9999")
    #expect(ep2?.host == "127.0.0.1")
    #expect(ep2?.port == 9999)

    #expect(CursorOverlayClient.parseLoopbackEndpoint("192.168.1.5:9999") == nil)
    #expect(CursorOverlayClient.parseLoopbackEndpoint("127.0.0.1:0") == nil)
    #expect(CursorOverlayClient.parseLoopbackEndpoint("invalid") == nil)

    let event = OverlayEvent(
        action: "click",
        x: 520.5,
        y: 310.0,
        rect: RectDTO(x: 480, y: 295, w: 80, h: 30),
        app: "Tuka",
        label: "点击",
        background: false
    )
    let encoded = try JSONEncoder().encode(event)
    let decoded = try JSONDecoder().decode(OverlayEvent.self, from: encoded)
    #expect(decoded == event)
}

@Test func mcpStrictPolicyPrecedesAnyWindowInteraction() async {
    for fields in [#""mode":"invalid""#, #""activate":true"#, #""restoreFocus":false"#, #""allowSensitive":true"#] {
        let request = #"{"id":1,"method":"tools/call","params":{"name":"mac_click","arguments":{\#(fields)}}}"#
        let result = await McpServer.handleLine(request)?["result"] as? [String: Any]
        let content = result?["content"] as? [[String: Any]]
        #expect((content?.first?["text"] as? String)?.contains("background_requires_activation") == true)
    }
    let request = #"{"id":1,"method":"tools/call","params":{"name":"mac_fill","arguments":{}}}"#
    let result = await McpServer.handleLine(request, paused: true)?["result"] as? [String: Any]
    let content = result?["content"] as? [[String: Any]]
    #expect((content?.first?["text"] as? String)?.contains("background_isolation_changed") == true)
}
