import AppKit
import SwiftUI

let args = CommandLine.arguments
let state = URL(fileURLWithPath: ProcessInfo.processInfo.environment["STATE"]!)
func save(_ values: [CGFloat]) {
    let text = values.map { String(Double($0)) }.joined(separator: " ")
    try? text.write(to: state, atomically: true, encoding: .utf8)
}
class Flipped: NSView { override var isFlipped: Bool { true } }
struct ListView: View {
    var body: some View {
        ScrollView(.vertical) {
            VStack(spacing: 0) {
                ForEach(0..<100, id: \.self) { i in Text("Row \(i)").frame(height: 30) }
            }.frame(maxWidth: .infinity)
        }.onScrollGeometryChange(for: CGPoint.self) { g in
            CGPoint(x: g.contentOffset.y + g.contentInsets.top, y: g.contentSize.height - g.containerSize.height)
        } action: { _, v in save([v.x, v.y]) }
    }
}
func pane(_ rect: NSRect) -> NSScrollView {
    let view = NSScrollView(frame: rect)
    view.hasVerticalScroller = true
    view.scrollerStyle = .legacy
    let doc = Flipped(frame: NSRect(x: 0, y: 0, width: rect.width - 22, height: 3000))
    for i in 0..<100 {
        let row = NSTextField(labelWithString: "Row \(i)")
        row.setFrameOrigin(NSPoint(x: 10, y: i * 30))
        doc.addSubview(row)
    }
    view.documentView = doc
    return view
}
// Cumulative completed left clicks, double recognitions, right clicks and decoy hits.
var hits = [CGFloat](repeating: 0, count: 4)
class ClickPane: NSView {
    override func mouseDown(with event: NSEvent) {}
    override func mouseUp(with event: NSEvent) {
        if window !== target { hits[3] += 1; return }
        hits[0] += 1
        if event.clickCount == 2 { hits[1] += 1 }
    }
    override func rightMouseDown(with event: NSEvent) {}
    override func rightMouseUp(with event: NSEvent) { hits[window === target ? 2 : 3] += 1 }
}
struct TapPane: View {
    var body: some View {
        Color.blue.frame(width: 400, height: 300).overlay(Text("Click fixture")).contentShape(Rectangle())
            .gesture(TapGesture(count: 2).exclusively(before: TapGesture()).onEnded { gesture in
                switch gesture {
                case .first: hits[1] += 1
                case .second: hits[0] += 1
                }
            })
    }
}
class TapHost: NSHostingView<TapPane> {
    override func rightMouseDown(with event: NSEvent) {}
    override func rightMouseUp(with event: NSEvent) { hits[2] += 1 }
}
let app = NSApplication.shared
app.setActivationPolicy(.accessory)
NSWindow.allowsAutomaticWindowTabbing = false
let screen = NSScreen.screens.first { ($0.deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as? NSNumber)?.stringValue == args[1] }!
let rect = NSRect(x: screen.frame.midX - 200, y: screen.frame.midY - 150, width: 400, height: 300)
func window(_ title: String, _ origin: NSPoint) -> NSWindow {
    let w = NSWindow(contentRect: NSRect(origin: origin, size: rect.size), styleMask: [.titled, .closable, .resizable], backing: .buffered, defer: false)
    w.title = title
    w.orderFrontRegardless()
    DispatchQueue.main.asyncAfter(deadline: .now() + 0.2) { w.setFrameOrigin(origin) }
    return w
}
let target = window("Strict Scroll " + args[2], rect.origin)
var decoy: NSWindow?
if ProcessInfo.processInfo.environment["CLICK_MATRIX"] == "1" {
    if args[2] == "swiftui" { target.contentView = TapHost(rootView: TapPane()) }
    else { target.contentView = ClickPane(frame: target.contentView!.bounds) }
    if args[3] == "windows" {
        decoy = window("Strict decoy", NSPoint(x: rect.minX + 30, y: rect.minY + 30))
        decoy!.contentView = ClickPane(frame: decoy!.contentView!.bounds)
        decoy!.order(.above, relativeTo: target.windowNumber)
    }
    Timer.scheduledTimer(withTimeInterval: 0.04, repeats: true) { _ in save(hits) }
} else if args[2] == "swiftui" {
    target.contentView = NSHostingView(rootView: ListView())
} else {
    let split = args[3] == "panes"
    let primary = pane(NSRect(x: 0, y: 0, width: split ? 200 : 400, height: 300))
    let other = pane(NSRect(x: split ? 200 : 0, y: 0, width: split ? 200 : 400, height: 300))
    target.contentView!.addSubview(primary)
    if split { target.contentView!.addSubview(other) }
    if args[3] == "windows" {
        decoy = window("Strict decoy", NSPoint(x: rect.minX + 30, y: rect.minY + 30))
        decoy!.contentView!.addSubview(other)
        decoy!.order(.above, relativeTo: target.windowNumber)
    }
    Timer.scheduledTimer(withTimeInterval: 0.02, repeats: true) { _ in
        save([primary.documentVisibleRect.minY, 3000 - primary.documentVisibleRect.height, other.documentVisibleRect.minY])
    }
}
Timer.scheduledTimer(withTimeInterval: 16, repeats: false) { _ in exit(2) }
app.run()
