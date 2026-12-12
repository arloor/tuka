import Foundation
import CoreGraphics
import Testing
@testable import MacCtlCore

@Test func otherSpaceRequiresFullScreenAndNormalInvisibleWindow() {
    let displays = [RectDTO(x: 0, y: 0, w: 1920, h: 1080), RectDTO(x: -1440, y: 0, w: 1440, h: 900)]
    let normal = WindowInfo(windowId: 7, pid: 8, appName: "Example", bundleId: "test", title: "Test",
        bounds: RectDTO(x: 96, y: 60, w: 1728, h: 929), isOnScreen: false, isFrontmost: false)
    #expect(WindowManager.isOtherSpace(window: normal, frontIsFullScreen: true, displays: displays))
    #expect(!WindowManager.isOtherSpace(window: normal, frontIsFullScreen: false, displays: displays))
    #expect(!WindowManager.isOtherSpace(window: normal, frontIsFullScreen: true, displays: []))
    var occluded = normal
    occluded.isOnScreen = true
    #expect(!WindowManager.isOtherSpace(window: occluded, frontIsFullScreen: true, displays: displays))
    var hidden = normal
    hidden.isHidden = true
    #expect(!WindowManager.isOtherSpace(window: hidden, frontIsFullScreen: true, displays: displays))
    var minimized = normal
    minimized.isMinimized = true
    #expect(!WindowManager.isOtherSpace(window: minimized, frontIsFullScreen: true, displays: displays))
    for bounds in [RectDTO(x: -10000, y: -10000, w: 600, h: 400),
                   RectDTO(x: 1920, y: 0, w: 600, h: 400),
                   RectDTO(x: 0, y: 0, w: 20, h: 20),
                   RectDTO(x: .infinity, y: 0, w: 600, h: 400),
                   RectDTO(x: 0, y: 0, w: .nan, h: 400)] {
        var invalid = normal
        invalid.bounds = bounds
        #expect(!WindowManager.isOtherSpace(window: invalid, frontIsFullScreen: true, displays: displays))
    }
    var secondary = normal
    secondary.bounds = RectDTO(x: -1400, y: 30, w: 600, h: 400)
    #expect(WindowManager.isOtherSpace(window: secondary, frontIsFullScreen: true, displays: displays))
    #expect(WindowManager.isFullScreen(bounds: displays[0], displays: displays))
    #expect(WindowManager.isFullScreen(bounds: displays[1], displays: displays))
    // Ordinary maximization leaves the menu bar (and usually Dock) outside the window.
    #expect(!WindowManager.isFullScreen(bounds: RectDTO(x: 0, y: 25, w: 1920, h: 1055), displays: displays))
}

@Test func fullScreenDetectionUsesUnfilteredFrontPidLayerZeroWindows() {
    let displays = [RectDTO(x: 0, y: 0, w: 1920, h: 1080)]
    let front: [String: Any] = [kCGWindowOwnerPID as String: Int32(10), kCGWindowOwnerName as String: "Antigravity",
        kCGWindowLayer as String: 0, kCGWindowIsOnscreen as String: true,
        kCGWindowBounds as String: ["X": 0.0, "Y": 0.0, "Width": 1920.0, "Height": 1080.0]]
    let target: [String: Any] = [kCGWindowOwnerPID as String: Int32(20), kCGWindowOwnerName as String: "MITM Desktop",
        kCGWindowLayer as String: 0, kCGWindowIsOnscreen as String: false,
        kCGWindowBounds as String: ["X": 96.0, "Y": 60.0, "Width": 1728.0, "Height": 929.0]]
    let desktopFront: [String: Any] = [kCGWindowOwnerPID as String: Int32(20), kCGWindowOwnerName as String: "MITM Desktop",
        kCGWindowLayer as String: 0, kCGWindowIsOnscreen as String: true,
        kCGWindowBounds as String: ["X": 96.0, "Y": 60.0, "Width": 1728.0, "Height": 929.0]]
    let dock: [String: Any] = [kCGWindowOwnerPID as String: Int32(30), kCGWindowOwnerName as String: "Dock",
        kCGWindowLayer as String: 0, kCGWindowIsOnscreen as String: true,
        kCGWindowBounds as String: ["X": 0.0, "Y": 0.0, "Width": 1920.0, "Height": 1080.0]]
    #expect(WindowManager.frontHasFullScreenWindow(rawList: [target, front], frontPid: 10, displays: displays))
    // Transient focus on an offscreen app (e.g. right after unhide) does not leave the visible full-screen Space.
    #expect(WindowManager.frontHasFullScreenWindow(rawList: [target, front], frontPid: 20, displays: displays))
    // On a normal desktop Space, a visible non-fullscreen frontmost app or Dock backdrop is not full-screen.
    #expect(!WindowManager.frontHasFullScreenWindow(rawList: [desktopFront, dock], frontPid: 20, displays: displays))
    #expect(!WindowManager.frontHasFullScreenWindow(rawList: [target, dock], frontPid: 20, displays: displays))
    for (key, value) in [(kCGWindowLayer as String, 25 as Any), (kCGWindowIsOnscreen as String, false as Any)] {
        var invalid = front
        invalid[key] = value
        #expect(!WindowManager.frontHasFullScreenWindow(rawList: [target, invalid], frontPid: 10, displays: displays))
    }
}

@Test func normalWindowOwnersAreExcludedFromWindowlessRegardlessOfVisibility() {
    let windows: [WindowInfo] = (0..<4).map { (index: Int) -> WindowInfo in
        WindowInfo(windowId: UInt32(index+1), pid: Int32(index+10), appName: "App", bundleId: "test", title: "Window",
            bounds: RectDTO(x: 96, y: 60, w: 800, h: 600), isOnScreen: false, isFrontmost: false,
            isMinimized: index == 1, isHidden: index == 2, isOtherSpace: index == 3)
    }
    let running: [Int32] = [10, 11, 12, 13, 99]
    #expect(WindowManager.windowlessPids(runningPids: running, normalWindows: windows) == Set([99]))
    // Closing all normal windows leaves every still-running process eligible for tray discovery.
    #expect(WindowManager.windowlessPids(runningPids: running, normalWindows: []) == Set(running))
}

@Test func otherSpaceErrorsAndBackwardCompatibleActionMetadata() throws {
    let legacyWindow = #"{"windowId":7,"pid":8,"appName":"Example","bundleId":"test","title":"Test","bounds":{"x":0,"y":0,"w":600,"h":400},"isOnScreen":false,"isFrontmost":false}"#
    var window = try JSONDecoder().decode(WindowInfo.self, from: Data(legacyWindow.utf8))
    #expect(!window.isOtherSpace)
    window.isOtherSpace = true
    do {
        try Engine.requireVisible(window)
        Issue.record("other Space must reject default input")
    } catch let error as MacCtlError {
        #expect(error.code == "window_other_space")
        for hint in ["其他 Space", "snapshot/screenshot"] {
            #expect(error.message.contains(hint))
        }
    }
    let listing = OutputFormatter.formatWindows([window])
    #expect(listing.contains("[other-space]"))
    #expect(!listing.contains("[offscreen]"))
    #expect(try JSONDecoder().decode(WindowInfo.self, from: Data(JSONUtil.encode(window).utf8)) == window)
    let legacyAction = "{\"ok\":true,\"action\":\"show\",\"mode\":\"ax\",\"window\":\(legacyWindow),\"detail\":\"visible\",\"restoredFocus\":false}"
    let old = try JSONDecoder().decode(ActionResult.self, from: Data(legacyAction.utf8))
    #expect(old.previousPid == nil)
    var result = ActionResult(ok: true, action: "show", mode: .activated, window: window, detail: "visible", previousPid: 42)
    #expect(OutputFormatter.formatAction(result).contains(" | previousPid=42"))
    #expect(try JSONDecoder().decode(ActionResult.self, from: Data(JSONUtil.encode(result).utf8)) == result)
    result.restoredFocus = true
    #expect(!OutputFormatter.formatAction(result).contains("previousPid="))
}

@Test func mcpRestoreFocusAlwaysDenied() async {
    for pid in ["true", "false", "0", "-1", "1.5", "2147483648", "null", "\"42\""] {
        let response = await McpServer.handleLine("{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"mac_restore_focus\",\"arguments\":{\"pid\":\(pid)}}}")
        let result = response?["result"] as? [String: Any]
        let text = ((result?["content"] as? [[String: Any]])?.first?["text"] as? String) ?? ""
        #expect(result?["isError"] as? Bool == true)
        #expect(text.contains("[background_requires_activation]"))
    }
}

@Test func windowReadinessRequiresConvergedOnScreenGeometry() {
    let normal = WindowInfo(windowId: 7, pid: 8, appName: "App", bundleId: "", title: "",
        bounds: RectDTO(x: 150, y: 237, w: 725, h: 533), isOnScreen: true, isFrontmost: true)
    var thumbnail = normal
    thumbnail.bounds = RectDTO(x: 1457, y: 863, w: 319, h: 284)
    #expect(!WindowManager.stableVisibleWindow(nil, normal))
    #expect(!WindowManager.stableVisibleWindow(thumbnail, normal))
    #expect(!WindowManager.stableVisibleWindow(thumbnail, thumbnail, expectedSize: normal.bounds))
    #expect(WindowManager.stableVisibleWindow(normal, normal, expectedSize: normal.bounds))

    for key in [\WindowInfo.isMinimized, \WindowInfo.isHidden, \WindowInfo.isOtherSpace] {
        var invisible = normal
        invisible[keyPath: key] = true
        #expect(!WindowManager.stableVisibleWindow(invisible, normal))
        #expect(!WindowManager.stableVisibleWindow(normal, invisible))
    }
    var offscreen = normal
    offscreen.isOnScreen = false
    #expect(!WindowManager.stableVisibleWindow(offscreen, normal))

    var fullscreen = normal
    fullscreen.bounds = RectDTO(x: 0, y: 0, w: 1920, h: 1080)
    var sliding = fullscreen
    sliding.bounds.x = 1430
    #expect(!WindowManager.stableVisibleWindow(sliding, sliding, expectedFrame: fullscreen.bounds))
    #expect(!WindowManager.stableVisibleWindow(sliding, fullscreen))
    #expect(WindowManager.stableVisibleWindow(fullscreen, fullscreen, expectedFrame: fullscreen.bounds))
}

@Test func crossSpacePressNeedsReadableChangedStateEvenWhenAXCannotComplete() {
    let off = NSNumber(value: false), on = NSNumber(value: true)
    #expect(!Accessibility.crossSpacePressRoles.contains("AXButton"))
    #expect(Accessibility.crossSpacePressRoles.contains("AXCheckBox"))
    #expect(Accessibility.verifiedPress(.cannotComplete, before: off, after: on))
    #expect(Accessibility.verifiedPress(.success, before: on, after: off))
    #expect(!Accessibility.verifiedPress(.cannotComplete, before: off, after: off))
    #expect(!Accessibility.verifiedPress(.success, before: nil, after: on))
    #expect(!Accessibility.verifiedPress(.success, before: off, after: nil))
    #expect(!Accessibility.verifiedPress(.actionUnsupported, before: off, after: on))
}

@Test func crossSpaceScrollRequiresVerifiedDirectionalMovementOrAnExactBoundary() {
    for direction in [ScrollDirection.down, .right] {
        #expect(Engine.scrollAtBoundary(1, direction: direction))
        #expect(!Engine.scrollAtBoundary(0, direction: direction))
        #expect(Engine.verifiedScroll(from: 0.5, to: 0.6, direction: direction))
        #expect(!Engine.verifiedScroll(from: 0.5, to: 0.4, direction: direction))
    }
    for direction in [ScrollDirection.up, .left] {
        #expect(Engine.scrollAtBoundary(0, direction: direction))
        #expect(!Engine.scrollAtBoundary(1, direction: direction))
        #expect(Engine.verifiedScroll(from: 0.5, to: 0.4, direction: direction))
        #expect(!Engine.verifiedScroll(from: 0.5, to: 0.6, direction: direction))
    }
    #expect(!Engine.scrollAtBoundary(0.999, direction: .down))
    #expect(!Engine.verifiedScroll(from: 0.5, to: 0.5, direction: .down))
    #expect(!Engine.verifiedScroll(from: 0.5, to: 1.01, direction: .down))
    #expect(!Engine.verifiedScroll(from: 0.5, to: .nan, direction: .up))
}
