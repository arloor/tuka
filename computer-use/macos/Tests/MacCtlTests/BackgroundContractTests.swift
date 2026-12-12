import Foundation
import CoreGraphics
import Testing
@testable import MacCtlCore

@Test func backgroundScrollUsesPrivateEventState() throws {
    let events = try EventInjector.makeScrollEvents(input: ScrollInput(direction: .down, amount: 5))
    #expect(EventInjector.privateEventSource.sourceStateID != .combinedSessionState)
    #expect(EventInjector.privateEventSource.sourceStateID != .hidSystemState)
    for event in events {
        #expect(event.getIntegerValueField(.eventSourceStateID) == Int64(EventInjector.privateEventSource.sourceStateID.rawValue))
    }
}

@Test func allInputEventsUseIsolatedStateAndExactModifiers() throws {
    let parsed = try EventInjector.parseKeystroke("cmd+shift+a")
    var text = Array("字😀".utf16)
    let keys = [try #require(EventInjector.makeKeyEvent(parsed, down: true)),
                try #require(EventInjector.makeKeyEvent(parsed, down: false))]
    let neutral = [try #require(EventInjector.makeUnicodeEvent(&text, down: true)),
                   try #require(EventInjector.makeUnicodeEvent(&text, down: false))]
        + [CGEventType.mouseMoved, .leftMouseDown, .leftMouseUp, .rightMouseDown, .rightMouseUp].map {
            EventInjector.makeMouseEvent(type: $0, point: CGPoint(x: 23, y: 47), button: .left)!
        } + (try EventInjector.makeScrollEvents(input: ScrollInput(direction: .right, amount: 120)))
    for event in keys + neutral {
        #expect(event.getIntegerValueField(.eventSourceStateID) == Int64(EventInjector.privateEventSource.sourceStateID.rawValue))
    }
    for event in keys { #expect(event.flags == parsed.flags) }
    for event in neutral { #expect(event.flags.isEmpty) }
}

@Test func legacyWindowJSONAndVisibilityGuards() throws {
    let json = #"{"windowId":7,"pid":8,"appName":"Example","bundleId":"test","title":"Test","bounds":{"x":0,"y":0,"w":600,"h":400},"isOnScreen":true,"isFrontmost":false}"#
    var window = try JSONDecoder().decode(WindowInfo.self, from: Data(json.utf8))
    #expect(!window.isMinimized && !window.isHidden)
    try Engine.requireVisible(window) // Occluded is still on screen.
    window.isOnScreen = false
    #expect(throws: MacCtlError("window_offscreen", "窗口离屏，严格后台模式不恢复窗口。")) { try Engine.requireVisible(window) }
    window.isMinimized = true
    #expect(OutputFormatter.formatWindows([window]).contains("[minimized]"))
    #expect(throws: MacCtlError.self) { try Engine.requireVisible(window) }
    window.isHidden = true
    #expect(OutputFormatter.formatWindows([window]).contains("[hidden]"))
    #expect(throws: MacCtlError.self) { try Engine.requireVisible(window) }
    #expect(try JSONDecoder().decode(WindowInfo.self, from: Data(JSONUtil.encode(window).utf8)) == window)
}

@Test func lockedDoctorReportsUnlockHintWithoutChangingUnlockedFormat() throws {
    let locked = Permissions.doctor(screenRecording: true, accessibility: true, screenLocked: true, macOSVersion: "15.7")
    #expect(!locked.ok)
    #expect(locked.screenLocked)
    #expect(locked.hints.contains { $0.contains("解锁") && $0.contains("CGSSessionScreenIsLocked=1") })
    #expect(OutputFormatter.formatDoctor(locked).contains(" | screenLocked=true"))
    #expect(try JSONDecoder().decode(DoctorResult.self, from: Data(JSONUtil.encode(locked).utf8)) == locked)

    let unlocked = Permissions.doctor(screenRecording: true, accessibility: true, screenLocked: false, macOSVersion: "15.7")
    #expect(unlocked.ok)
    #expect(OutputFormatter.formatDoctor(unlocked) == "ok doctor | 15.7 | screenRecording=true accessibility=true")
}

@Test func legacyDoctorResultDefaultsToUnlocked() throws {
    let json = #"{"ok":true,"screenRecording":true,"accessibility":true,"macOSVersion":"15.7","hints":[]}"#
    let decoded = try JSONDecoder().decode(DoctorResult.self, from: Data(json.utf8))
    let constructed = DoctorResult(ok: true, screenRecording: true, accessibility: true, macOSVersion: "15.7", hints: [])
    #expect(!decoded.screenLocked)
    #expect(decoded == constructed)
}

@Test func coveringWindowsSelectOnlyOverlapsAheadOfTargetBackToFront() {
    let target = WindowInfo(windowId: 100, pid: 8, appName: "Target", bundleId: "test", title: "Target",
                            bounds: RectDTO(x: 100, y: 100, w: 600, h: 400), isOnScreen: true, isFrontmost: false)
    var top = target
    top.windowId = 1
    top.bounds = RectDTO(x: 50, y: 50, w: 100, h: 100) // Partial intersection.
    var lower = target
    lower.windowId = 2
    var touching = top
    touching.windowId = 3
    touching.bounds.x = 700 // Touching edges do not overlap.
    var outside = touching
    outside.windowId = 4
    outside.bounds.y = 600
    var cursor = lower
    cursor.windowId = 5
    cursor.appName = "CursorUIViewService"
    var tiny = lower
    tiny.windowId = 6
    tiny.bounds.w = 20
    var offscreen = lower
    offscreen.windowId = 7
    offscreen.isOnScreen = false
    var behind = lower
    behind.windowId = 8
    let windows = [top, touching, outside, cursor, tiny, offscreen, lower, target, behind]
    #expect(EventInjector.coveringWindows(target: target, onScreenWindows: windows).map(\.windowId) == [2, 1])
    #expect(EventInjector.coveringWindows(target: target, onScreenWindows: [top, lower]).isEmpty)
    #expect(EventInjector.coveringWindows(target: target, onScreenWindows: [target, top]).isEmpty)
    let many = (1...8).map { id in
        var cover = lower
        cover.windowId = UInt32(id)
        return cover
    }
    #expect(EventInjector.coveringWindows(target: target, onScreenWindows: many + [target]).map(\.windowId) == [6, 5, 4, 3, 2, 1])
}

@Test func displacedCoversRetainOriginalBackToFrontOrder() {
    let before: [UInt32] = [3, 2, 1]
    #expect(EventInjector.displacedCoveringWindows(targetId: 100, beforeCoveringIds: before, afterOrder: [1, 2, 3, 100]).isEmpty)
    #expect(EventInjector.displacedCoveringWindows(targetId: 100, beforeCoveringIds: before, afterOrder: [100, 1, 2, 3]) == before)
    #expect(EventInjector.displacedCoveringWindows(targetId: 100, beforeCoveringIds: before, afterOrder: [1, 100, 2, 3]) == [3, 2])
    #expect(EventInjector.displacedCoveringWindows(targetId: 100, beforeCoveringIds: before, afterOrder: [100, 3, 1]) == [3, 1])
    #expect(EventInjector.displacedCoveringWindows(targetId: 100, beforeCoveringIds: before, afterOrder: [1, 2, 3]).isEmpty)
    #expect(EventInjector.displacedCoveringWindows(targetId: 100, beforeCoveringIds: [], afterOrder: [100, 1]).isEmpty)
}

@Test func processIdentityIsStableAndRejectsInvalidPIDs() throws {
    let pid = ProcessInfo.processInfo.processIdentifier
    let start = try #require(BackgroundPolicy.processStartMicros(pid))
    #expect(start > 0)
    #expect(BackgroundPolicy.processStartMicros(pid) == start)
    #expect(BackgroundPolicy.processStartMicros(0) == nil)
    #expect(BackgroundPolicy.processStartMicros(-1) == nil)
}

@Test func keyboardCannotActivateInBackgroundMode() async {
    for key in [true, false] {
        await #expect(throws: BackgroundPolicy.denied) {
            _ = try await Engine.keyboard(selector: WindowSelector(windowId: 0), value: "a", key: key,
                                          options: ActionOptions(mode: .background))
        }
    }
}
