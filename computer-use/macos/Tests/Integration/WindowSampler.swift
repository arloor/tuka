// A coordinator, separate AppKit receiver processes, and a WindowServer sampler.
import AppKit
import ApplicationServices
import CoreGraphics


func uptime() -> Double { ProcessInfo.processInfo.systemUptime }

struct ProbeError: Error, CustomStringConvertible {
    let description: String
    init(_ description: String) { self.description = description }
}

func axValue(_ element: AXUIElement, _ name: String) -> CFTypeRef? {
    var value: CFTypeRef?
    return AXUIElementCopyAttributeValue(element, name as CFString, &value) == .success ? value : nil
}

func axFocusedPID() -> Int32 {
    let system = AXUIElementCreateSystemWide()
    AXUIElementSetMessagingTimeout(system, 0.04)
    if let value = axValue(system, "AXFocusedApplication"), CFGetTypeID(value) == AXUIElementGetTypeID() {
        var pid: pid_t = 0
        if AXUIElementGetPid(value as! AXUIElement, &pid) == .success, pid > 0 { return pid }
    }
    return -1
}

struct Window {
    let id: UInt32
    let pid: Int32
    let rect: CGRect
    let on: Bool
    let layer: Int
    init?(_ row: [String: Any]) {
        guard let id = row[kCGWindowNumber as String] as? UInt32,
              let pid = row[kCGWindowOwnerPID as String] as? Int32,
              let dictionary = row[kCGWindowBounds as String] as? [String: Any],
              let rect = CGRect(dictionaryRepresentation: dictionary as CFDictionary) else { return nil }
        self.id = id
        self.pid = pid
        self.rect = rect
        on = row[kCGWindowIsOnscreen as String] as? Bool ?? false
        layer = row[kCGWindowLayer as String] as? Int ?? -1
    }
}

func windows() -> [Window] {
    (CGWindowListCopyWindowInfo([.optionAll, .excludeDesktopElements], 0) as? [[String: Any]] ?? []).compactMap(Window.init)
}

// Read-only corroboration when an AppKit/Electron provider has no reliable AXFullScreen.
enum Spaces {
    typealias Copy = @convention(c) (Int32) -> Unmanaged<CFArray>?
    private static let functions: (Copy, Int32)? = {
        let handle = UnsafeMutableRawPointer(bitPattern: -2)
        guard let copy = dlsym(handle, "SLSCopyManagedDisplaySpaces"),
              let connection = dlsym(handle, "SLSMainConnectionID") else { return nil }
        return (unsafeBitCast(copy, to: Copy.self),
                unsafeBitCast(connection, to: (@convention(c) () -> Int32).self)())
    }()
    private static let displayID: String? = {
        guard let uuid = CGDisplayCreateUUIDFromDisplayID(CGMainDisplayID())?.takeRetainedValue() else { return nil }
        return CFUUIDCreateString(nil, uuid) as String
    }()

    static func current() -> [String: Any] {
        guard let (copy, connection) = functions,
              let displays = copy(connection)?.takeRetainedValue() as? [[String: Any]] else { return [:] }
        let display = displays.count == 1 ? displays.first : displays.first {
            let name = $0["Display Identifier"] as? String
            return name == "Main" || name == displayID
        }
        return display?["Current Space"] as? [String: Any] ?? [:]
    }
}

struct Sample {
    let time: Double
    let focused: Int32
    let axFocused: Int32
    let frontActive: Bool
    let targetActive: Bool
    let frontOn: Bool
    let targetOn: Bool
    let targetBounds: CGRect?
    let frontBounds: CGRect?
    let cursor: CGPoint
    let ahead: Set<UInt32>
    let targetListed: Bool
    let spaceID: Int

    init(front: Window, target: Window, guardApp: NSRunningApplication) {
        time = uptime()
        let list = windows()
        frontActive = guardApp.isActive
        targetActive = NSRunningApplication(processIdentifier: target.pid)?.isActive == true
        axFocused = axFocusedPID()
        spaceID = Spaces.current()["id64"] as? Int ?? -1
        if frontActive {
            focused = front.pid
        } else if targetActive {
            focused = target.pid
        } else if axFocused > 0 && NSRunningApplication(processIdentifier: axFocused)?.isActive == true {
            focused = axFocused
        } else {
            let candidates = Set(list.filter { $0.layer == 0 && $0.on }.map(\.pid))
            focused = candidates.first { NSRunningApplication(processIdentifier: $0)?.isActive == true } ?? -1
        }
        frontOn = list.first { $0.id == front.id }?.on == true
        let listedTarget = list.first { $0.id == target.id }
        targetOn = listedTarget?.on == true
        targetBounds = listedTarget?.rect
        frontBounds = list.first { $0.id == front.id }?.rect
        cursor = CGEvent(source: nil)?.location ?? CGPoint(x: -1, y: -1)
        if let index = list.firstIndex(where: { $0.id == target.id }) {
            targetListed = true
            ahead = Set(list[..<index].filter { $0.layer == 0 && $0.rect.intersects(target.rect) }.map(\.id))
        } else {
            targetListed = false
            ahead = []
        }
    }

    func json(start: Double, cover: UInt32) -> [String: Any] {
        func bounds(_ frame: CGRect?) -> [Double] {
            guard let frame else { return [] }
            return [frame.minX, frame.minY, frame.width, frame.height]
        }
        return ["ms": (time - start) * 1000, "focused": focused, "axFocused": axFocused, "frontActive": frontActive,
         "targetActive": targetActive, "frontOn": frontOn, "targetOn": targetOn, "cursor": xy(cursor),
         "targetBounds": bounds(targetBounds), "frontBounds": bounds(frontBounds),
         "spaceID": spaceID, "targetListed": targetListed, "coverAhead": ahead.contains(cover), "ahead": ahead.sorted()]
    }
}

final class Monitor {
    let front: Window
    let target: Window
    let cover: UInt32
    let guardApp: NSRunningApplication
    let queue = DispatchQueue(label: "cross-space.sample", qos: .userInteractive)
    var timer: DispatchSourceTimer?
    var samples: [Sample] = []

    init(front: Window, target: Window, cover: UInt32, guardApp: NSRunningApplication) {
        self.front = front
        self.target = target
        self.cover = cover
        self.guardApp = guardApp
        samples = [Sample(front: front, target: target, guardApp: guardApp)]
        let timer = DispatchSource.makeTimerSource(queue: queue)
        timer.schedule(deadline: .now() + .milliseconds(15), repeating: .milliseconds(15), leeway: .milliseconds(1))
        timer.setEventHandler { [weak self] in
            guard let self else { return }
            self.samples.append(Sample(front: self.front, target: self.target, guardApp: guardApp))
        }
        self.timer = timer
        timer.resume()
    }

    func end(baseline: Sample) -> [String: Any] {
        queue.sync {
            timer?.cancel()
            timer = nil
            samples.append(Sample(front: front, target: target, guardApp: guardApp))
            let first = samples[0]
            let last = samples[samples.count - 1]
            let maxGap = zip(samples, samples.dropFirst()).map { ($1.time - $0.time) * 1000 }.max() ?? 0
            let excursions = samples.filter { ($0.focused > 0 && $0.focused != front.pid) || $0.targetActive || ($0.axFocused > 0 && $0.axFocused != front.pid) }
            let reorder = Set(samples.filter(\.targetListed).flatMap { first.ahead.subtracting($0.ahead) })
            return [
                "samples": samples.map { $0.json(start: first.time, cover: cover) },
                "startUptime": first.time, "maxGapMs": maxGap, "ms": (last.time - first.time) * 1000,
                "focusChanged": !excursions.isEmpty, "focusedPIDs": Set(samples.map(\.focused)).sorted(),
                 "axFocusedPIDs": Set(samples.map(\.axFocused)).sorted(),
                "frontInactiveSamples": samples.filter { !$0.frontActive }.count,
                "unresolvedFocusSamples": samples.filter { $0.focused < 0 && $0.axFocused < 0 }.count,
                "spaceChanged": samples.contains { !$0.frontOn || $0.targetOn != baseline.targetOn || $0.spaceID != baseline.spaceID },
                "cursorMoved": samples.contains { $0.cursor != baseline.cursor },
                "maxCursorDelta": samples.map { hypot($0.cursor.x - baseline.cursor.x, $0.cursor.y - baseline.cursor.y) }.max() ?? 0,
                "orderChangedAgainst": reorder.sorted(),
                "coverWasAhead": first.ahead.contains(cover),
                "raisedOverCover": first.ahead.contains(cover) && samples.contains { $0.targetListed && !$0.ahead.contains(cover) },
                "targetMissing": samples.contains { !$0.targetListed },
                "firstTargetOnMs": samples.first { $0.targetOn }.map { ($0.time - first.time) * 1000 } as Any? ?? NSNull(),
                "firstTargetActiveMs": samples.first { $0.targetActive }.map { ($0.time - first.time) * 1000 } as Any? ?? NSNull(),
                "firstFrontOffMs": samples.first { !$0.frontOn }.map { ($0.time - first.time) * 1000 } as Any? ?? NSNull(),
            ]
        }
    }
}
