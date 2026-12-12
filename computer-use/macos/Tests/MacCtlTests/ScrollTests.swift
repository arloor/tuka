import CoreGraphics
import Foundation
import Testing
@testable import MacCtlCore

@Test func semanticScrollMapsAllDirectionsAndRejectsAmbiguity() throws {
    for (direction, x, y) in [(ScrollDirection.up, 0, 125), (.down, 0, -125), (.left, 125, 0), (.right, -125, 0)] {
        let input = try ScrollInput.parse(direction: direction.rawValue, amount: "125")
        #expect(input.dx == Int32(x))
        #expect(input.dy == Int32(y))
        #expect(input.direction == direction)
    }
    let defaultInput = try ScrollInput.parse(direction: "down", amount: nil)
    #expect(defaultInput.amount == 120)
    for amount in ["0", "-1", "1.5", "2147483648", "oops"] {
        #expect(throws: MacCtlError.self) {
            try ScrollInput.parse(direction: "down", amount: amount)
        }
    }
    for (direction, amount): (String?, String?) in [("diagonal", nil), (nil, "120"), (nil, nil)] {
        #expect(throws: MacCtlError.self) {
            try ScrollInput.parse(direction: direction, amount: amount)
        }
    }
}

@Test func scrollGestureHasBalancedPhasesAndExactPixelTotals() throws {
    for (direction, amount): (ScrollDirection, Int32) in [(.down, 1), (.left, 5), (.right, 125), (.up, 120)] {
        let input = try ScrollInput(direction: direction, amount: amount)
        let dx = input.dx, dy = input.dy
        let events = try EventInjector.makeScrollEvents(input: input)
        #expect(events.count >= 3)
        // CGScrollPhase uses 1/2/4, not NSEvent.Phase's 1/4/8.
        #expect(events.first?.getIntegerValueField(.scrollWheelEventScrollPhase) == 1)
        #expect(events.last?.getIntegerValueField(.scrollWheelEventScrollPhase) == 4)
        for event in events.dropFirst().dropLast() {
            #expect(event.getIntegerValueField(.scrollWheelEventScrollPhase) == 2)
        }
        for event in events {
            #expect(event.getIntegerValueField(.scrollWheelEventIsContinuous) == 1)
            #expect(event.getIntegerValueField(.scrollWheelEventMomentumPhase) == 0)
        }
        for event in [events.first!, events.last!] {
            #expect(event.getIntegerValueField(.scrollWheelEventPointDeltaAxis1) == 0)
            #expect(event.getIntegerValueField(.scrollWheelEventPointDeltaAxis2) == 0)
        }
        #expect(events.reduce(Int64(0)) { $0 + $1.getIntegerValueField(.scrollWheelEventPointDeltaAxis1) } == Int64(dy))
        #expect(events.reduce(Int64(0)) { $0 + $1.getIntegerValueField(.scrollWheelEventPointDeltaAxis2) } == Int64(dx))
    }
}

@Test func mcpScrollRejectsInvalidArgumentsBeforeWindowInteraction() async throws {
    let schema = McpServer.toolSchemas().first { $0["name"] as? String == "mac_scroll" }?["inputSchema"] as? [String: Any]
    #expect(schema?["required"] as? [String] == ["windowId", "rx", "ry", "direction"])
    #expect(schema?["additionalProperties"] as? Bool == false)
    let properties = schema?["properties"] as? [String: Any]
    #expect(properties?["dx"] == nil)
    #expect(properties?["dy"] == nil)
    for fields in [
        #""direction":"down","dy":0"#, #""direction":"down","dx":0"#,
        #""direction":"down","amount":false"#, #""direction":"down","amount":1.5"#,
        #""direction":"down","amount":2147483648"#, #""direction":"down","amount":0"#,
        #""direction":123"#, #""direction":"diagonal""#, #""dy":true"#,
        #""dx":0"#, #""dy":120"#, #""mode":"background""#, #""direction":"down","amount":null"#,
        #""dy":2147483648"#, #""dy":"120""#, #""amount":120"#,
    ] {
        let request = #"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"mac_scroll","arguments":{"rx":1,"ry":1,"windowId":0,"# + fields + "}}}"
        let result = await McpServer.handleLine(request)?["result"] as? [String: Any]
        #expect(result?["isError"] as? Bool == true)
        let message = (result?["content"] as? [[String: Any]])?.first?["text"] as? String
        #expect(message?.hasPrefix("error [invalid_argument]:") == true)
    }
}

@Test func pidGestureBindsEveryPhaseToWindowWithoutPosting() throws {
    let window = WindowInfo(windowId: 42, pid: 8, appName: "Demo", bundleId: "test", title: "",
                            bounds: RectDTO(x: -100, y: 35, w: 600, h: 400), isOnScreen: true, isFrontmost: false)
    let input = try ScrollInput(direction: .down, amount: 120)
    guard let events = try EventInjector.routedScroll(input, window: window, point: CGPoint(x: 120, y: 50)) else { return }
    #expect(events.count == 8)
    for event in events {
        #expect(event.location == CGPoint(x: 20, y: 85))
        // Mouse-only fields 91/92 read as zero on scroll events on this system.
        #expect(event.getIntegerValueField(CGEventField(rawValue: 51)!) == 42)
    }
}
