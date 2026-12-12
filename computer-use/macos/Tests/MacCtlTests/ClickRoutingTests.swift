import CoreGraphics
import Testing
@testable import MacCtlCore

@Test func singleClickIsNotADoubleClickFallback() throws {
    #expect(throws: MacCtlError.self) { try ClickKind(right: true, double: true) }
    #expect(try ClickKind(right: false, double: false) == .single)
    #expect(try ClickKind(right: false, double: true) == .double)
    #expect(try ClickKind(right: true, double: false) == .right)
}

@Test func clickCoordinatesResolveOnlyOneControlBranch() throws {
    let point = CGPoint(x: 20, y: 30)
    let frame = RectDTO(x: 10, y: 20, w: 60, h: 40)
    let row = AxNode(ref: "@e1", role: "AXRow", frame: frame, axPath: [0])
    var button = AxNode(ref: "@e2", role: "AXButton", frame: frame, axPath: [0, 1])
    let label = AxNode(ref: "@e3", role: "AXStaticText", frame: frame, axPath: [0, 1, 2])
    #expect(try Accessibility.clickNode(at: point, nodes: [label, button, row])?.ref == button.ref)
    #expect(try Accessibility.clickNode(at: .zero, nodes: [button]) == nil)
    button.axPath = [1]
    #expect(throws: BackgroundPolicy.ambiguous) { try Accessibility.clickNode(at: point, nodes: [button, row]) }
    button.enabled = false
    #expect(throws: BackgroundPolicy.denied) { try Accessibility.clickNode(at: point, nodes: [button]) }
    button.enabled = true
    button.subrole = "AXSecureTextField"
    #expect(throws: BackgroundPolicy.denied) { try Accessibility.clickNode(at: point, nodes: [button]) }
}

@Test func pidClickEventRoutingWithoutPosting() throws {
    let window = WindowInfo(windowId: 42, pid: 8, appName: "Demo", bundleId: "org.example.unlisted", title: "",
                            bounds: RectDTO(x: -100, y: 35, w: 600, h: 400), isOnScreen: true, isFrontmost: false)
    for kind in [ClickKind.single, .double, .right] {
        let events = try #require(try EventInjector.routedClick(kind, window: window, point: CGPoint(x: 120, y: 50)))
        #expect(events.count == (kind == .double ? 4 : 2))
        let types: [CGEventType] = kind == .right ? [.rightMouseDown, .rightMouseUp] : [.leftMouseDown, .leftMouseUp]
        for (index, event) in events.enumerated() {
            #expect(event.type == types[index % 2])
            #expect(event.location == CGPoint(x: 20, y: 85))
            #expect(event.flags.isEmpty)
            #expect(event.getIntegerValueField(.mouseEventClickState) == Int64(index / 2 + 1))
            #expect(event.getIntegerValueField(CGEventField(rawValue: 51)!) == 42)
        }
    }
}
