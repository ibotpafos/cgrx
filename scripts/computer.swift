// One selected AX window per process. Never post global mouse or keyboard events.
import AppKit
import AVFoundation
import ApplicationServices
import CryptoKit
import FreefallClient
import FreefallCore
import ScreenCaptureKit

struct Failure: Error {
    let message: String
    init(_ message: String) { self.message = message }
}

func label(_ element: AXNode) -> String? {
    for key in ["AXDescription", "AXTitle", "AXIdentifier"] {
        if let name = element.string(key), !name.isEmpty, name.utf8.count <= 120 {
            return name
        }
    }
    return nil
}

let app = NSApplication.shared
app.setActivationPolicy(.accessory)
func resolveTarget(_ input: String) -> pid_t {
    if let number = pid_t(input), number > 0 { return number }
    guard input.hasPrefix("app:") else { return 0 }
    let name = String(input.dropFirst(4))
    let matches = NSWorkspace.shared.runningApplications.filter {
        $0.bundleIdentifier == name || $0.localizedName == name || $0.executableURL?.lastPathComponent == name
    }
    return matches.count == 1 ? matches[0].processIdentifier : 0
}
let pid = resolveTarget(CommandLine.arguments[1])
if pid == 0 {
    if readLine() != nil { print(#"{"error":"Expected one running application with this exact name"}"#) }
    exit(1)
}
let folder = CommandLine.arguments[2]
let identity = ProcessIdentity.of(pid)
let target = NSRunningApplication(processIdentifier: pid)
let executor = FreefallClient.Executor(
    mode: .background, targetApp: target?.bundleIdentifier ?? target?.localizedName)
executor.boundTarget = { identity }
let owner = AXNode.application(pid: pid)
AXUIElementSetMessagingTimeout(owner.element, 0.3)
// AppKit publishes the sharing indicator as a dialog just before its button appears.
func sharingIndicator(_ node: AXNode) -> Bool {
    guard node.string("AXSubrole") == "AXDialog",
        node.attr("AXModal") as? Bool == false,
        node.attr("AXFocused") as? Bool == false
    else { return false }
    var children = node.children
    for _ in 0..<10 where children.isEmpty {
        usleep(10000)
        children = node.children
    }
    return children.count == 1 && children[0].role == "AXButton"
        && label(children[0]) == "WindowSharingSessionButton"
}

let initial = owner.windows.first { !sharingIndicator($0) }

var selected: (node: AXNode, id: Int, size: CGSize)?

func available(only requested: Int? = nil) throws -> [(AXNode, Int)] {
    guard AXIsProcessTrusted(), let identity,
        ProcessIdentity.stillBound(identity, current: ProcessIdentity.of(pid)),
        target?.isHidden == false
    else { throw Failure("Application unavailable") }
    return owner.windows.compactMap { win in
        guard win.pid == pid, win.attr("AXMinimized") as? Bool != true,
            let id = try? windowID(win), requested == nil || requested == id, !sharingIndicator(win)
        else { return nil }
        return (win, id)
    }
}

func window(captured: Int? = nil) throws -> AXNode {
    if let selected {
        guard captured == nil, let match = try available(only: selected.id).first,
            CFEqual(match.0.element, selected.node.element), match.0.frame?.size == selected.size
        else { throw Failure("Selected window changed or closed") }
        return match.0
    }
    let all = owner.windows
    let windows = all.filter { !sharingIndicator($0) }
    if let captured, captured != 1 && !(captured == 2 && all.count == 2 && windows.count == 1) {
        throw Failure("Expected one captured window")
    }
    guard AXIsProcessTrusted() else { throw Failure("Accessibility permission required") }
    guard let identity, ProcessIdentity.stillBound(identity, current: ProcessIdentity.of(pid)), let initial,
        windows.count == 1, CFEqual(initial.element, windows[0].element),
        initial.attr("AXMinimized") as? Bool != true,
        target?.isHidden == false
    else { throw Failure("Expected the original single visible window") }
    return initial
}

// Studio Pro uses the standard modal-panel level for floating preset menus.
func surfaces() throws -> [(id: Int, box: CGRect, level: Int)] {
    guard
        let rows = CGWindowListCopyWindowInfo(
            [.optionOnScreenOnly, .excludeDesktopElements],
            kCGNullWindowID) as? [[String: Any]]
    else { throw Failure("Window unavailable") }
    return rows.compactMap { row in
        guard row["kCGWindowOwnerPID"] as? Int32 == pid, let level = row["kCGWindowLayer"] as? Int,
            [NSWindow.Level.normal.rawValue, NSWindow.Level.floating.rawValue,
             NSWindow.Level.modalPanel.rawValue].contains(level),
            let raw = row["kCGWindowBounds"] as? NSDictionary,
            let box = CGRect(dictionaryRepresentation: raw), let id = row["kCGWindowNumber"] as? Int
        else { return nil }
        return (id, box, level)
    }
}

func windowID(_ window: AXNode) throws -> Int {
    guard let bounds = window.frame else { throw Failure("Window unavailable") }
    let ids = try surfaces().filter { $0.box.integral == bounds.integral }
    guard ids.count == 1 else { throw Failure("Cannot uniquely identify window") }
    return ids[0].id
}

let resource = FileManager.default.homeDirectoryForCurrentUser
    .appendingPathComponent(".local/share/cgrx/Artwork/CUACursor.tiff")
let artwork = NSImage(contentsOf: resource)
let cursor = artwork ?? NSCursor.arrow.image
let hotSpot = artwork == nil ? NSCursor.arrow.hotSpot : NSPoint(x: 5, y: 5)
let pointer = NSPanel(
    contentRect: NSRect(origin: .zero, size: cursor.size),
    styleMask: [.borderless, .nonactivatingPanel], backing: .buffered, defer: false)
pointer.ignoresMouseEvents = true
pointer.isOpaque = false
pointer.backgroundColor = .clear
pointer.hasShadow = false
pointer.hidesOnDeactivate = false
let icon = NSImageView(image: cursor)
pointer.contentView = icon
var pointerTimer: Timer?
var pointerWindow: Int?

func hidePointer() {
    pointerTimer?.invalidate()
    pointerTimer = nil
    pointerWindow = nil
    pointer.orderOut(nil)
    if !busy && !watching { removeListeners() }
}

@MainActor
func trackPointer(_ id: Int, in bounds: CGRect) {
    if pointerWindow == id && pointer.isVisible { return }
    pointerTimer?.invalidate()
    pointerWindow = id
    let top = CGDisplayBounds(CGMainDisplayID()).height
    pointer.setFrameTopLeftPoint(NSPoint(x: bounds.midX - hotSpot.x, y: top - bounds.midY + hotSpot.y))
    pointer.order(.above, relativeTo: id)
    var previous = bounds
    pointerTimer = Timer.scheduledTimer(withTimeInterval: 0.25, repeats: true) { _ in
        MainActor.assumeIsolated {
            guard !busy else { return }
            guard let box = try? surfaces().first(where: { $0.id == id })?.box,
                box.size == previous.size, target?.isHidden == false
            else {
                hidePointer()
                return
            }
            if box.origin != previous.origin {
                let origin = pointer.frame.origin
                pointer.setFrameOrigin(
                    NSPoint(x: origin.x + box.minX - previous.minX, y: origin.y - box.minY + previous.minY))
                previous = box
            }
        }
    }
}
let annotation = NSPanel(
    contentRect: .zero, styleMask: [.borderless, .nonactivatingPanel], backing: .buffered, defer: false)
annotation.ignoresMouseEvents = true
annotation.hidesOnDeactivate = false
annotation.isOpaque = false
annotation.backgroundColor = .clear
let caption = NSTextField(labelWithString: "")
caption.font = .boldSystemFont(ofSize: 14)
caption.textColor = .white
caption.backgroundColor = .systemIndigo
caption.drawsBackground = true
annotation.contentView = caption
var removeMark: Timer?
func mark(_ text: String, at pos: CGPoint, in win: AXNode) throws {
    guard let bounds = win.frame else { throw Failure("Window unavailable") }
    caption.stringValue = "  " + text + "  "
    let width = min(caption.intrinsicContentSize.width, bounds.width)
    let x = min(max(bounds.minX, pos.x - width / 2), bounds.maxX - width)
    let y = CGDisplayBounds(CGMainDisplayID()).height - max(bounds.minY + 24, pos.y - 20)
    annotation.setFrame(CGRect(x: x, y: y, width: width, height: 24), display: true)
    annotation.order(.above, relativeTo: try windowID(win))
    removeMark?.invalidate()
    removeMark = Timer.scheduledTimer(withTimeInterval: 2, repeats: false) { _ in annotation.orderOut(nil) }
}

@MainActor
func point(_ element: AXNode?, in win: AXNode, speed: String, at: CGRect? = nil) async throws -> CGPoint {
    guard let frame = at ?? element?.frame, let bounds = win.frame, !frame.isEmpty,
        bounds.contains(CGPoint(x: frame.midX, y: frame.midY))
    else {
        throw Failure("Control outside window")
    }
    let id = try windowID(win)
    pointer.level = NSWindow.Level(rawValue: try surfaces().first { $0.id == id }?.level ?? 0)
    let top = CGDisplayBounds(CGMainDisplayID()).height
    let dest = NSPoint(x: frame.midX - hotSpot.x, y: top - frame.midY + hotSpot.y)
    trackPointer(id, in: bounds)
    let start = NSPoint(x: pointer.frame.minX, y: pointer.frame.maxY)
    let dx = dest.x - start.x
    let dy = dest.y - start.y
    let distance = hypot(dx, dy)
    if speed != "instant", pointer.isVisible, distance > 1,
        bounds.contains(CGPoint(x: start.x + hotSpot.x, y: top - start.y + hotSpot.y)),
        !NSWorkspace.shared.accessibilityDisplayShouldReduceMotion
    {
        let duration = speed == "demo" ? min(0.4, 0.16 + distance / 900) : min(0.08, 0.03 + distance / 3600)
        let began = CACurrentMediaTime()
        while true {
            try checkStop()
            let t = (CACurrentMediaTime() - began) / duration
            if t >= 1 { break }
            let progress = t * t * (3 - 2 * t)
            pointer.setFrameTopLeftPoint(NSPoint(x: start.x + dx * progress, y: start.y + dy * progress))
            try await Task.sleep(nanoseconds: 8_333_333)
        }
        try checkStop()
        guard try windowID(window()) == id, (at ?? element?.frame) == frame, element?.enabled != false else {
            throw Failure("Target changed during pointer movement")
        }
    }
    pointer.setFrameTopLeftPoint(dest)
    pointer.order(.above, relativeTo: id)
    pointer.display()
    return CGPoint(x: frame.midX, y: frame.midY)
}

@MainActor
func coordinateAction(_ step: [String], win: AXNode, speed: String) async throws -> String? {
    guard let selected, let box = win.frame, CGEventPoster.canPost else { throw Failure("Select window first") }
    func xy(_ index: Int) throws -> (Int, Int) {
        guard let x = Int(step[index]), let y = Int(step[index + 1]),
            x >= 0, y >= 0, x < Int(box.width), y < Int(box.height)
        else { throw Failure("Point outside window") }
        return (x, y)
    }
    let (x, y) = try xy(1)
    let command: FreefallCore.Command
    switch step[0] {
    case "drag":
        let (u, v) = try xy(3)
        command = .drag(x1: x, y1: y, x2: u, y2: v)
    case "move", "inspect": command = .move(x: x, y: y)
    case "scrollAt":
        guard let dx = Int(step[3]), let dy = Int(step[4]), (-4000...4000).contains(dx),
            (-4000...4000).contains(dy)
        else { throw Failure("Invalid scroll distance") }
        command = .scroll(x: x, y: y, dx: dx, dy: dy)
    default:
        command = .click(
            x: x, y: y, button: step[0] == "rightAt" ? .right : .left, count: step[0] == "doubleAt" ? 2 : 1)
    }
    let mapping = Mapping(
        shotW: Int(box.width), shotH: Int(box.height),
        display: DisplayGeometry(
            id: 0, x: box.minX, y: box.minY, widthPt: box.width, heightPt: box.height, scale: 1))
    var held = HeldState()
    let plan = try EventPlanner.plan(command, mapping: mapping, held: &held)
    let rect = CGRect(x: box.minX + CGFloat(x), y: box.minY + CGFloat(y), width: 1, height: 1)
    let pos = try await point(nil, in: win, speed: speed, at: rect)
    guard try window().frame == box,
        !owner.windows.contains(where: {
            $0.attr("AXModal") as? Bool == true && !CFEqual($0.element, win.element)
        })
    else { throw Failure("Window moved or blocked") }
    if step[0] == "inspect" {
        guard let node = owner.element(at: pos), node.pid == pid, !node.isSecure else { return "unavailable" }
        return node.role + " " + (label(node) ?? "")
    }
    var release: CGEvent?
    defer { release?.postToPid(pid) }
    for event in plan {
        try checkStop()
        if event.kind == .sleep {
            try await Task.sleep(nanoseconds: UInt64(event.ms) * 1_000_000)
            continue
        }
        guard let gx = event.x, let gy = event.y, win.frame == box,
            try surfaces().first(where: { $0.box.contains(CGPoint(x: gx, y: gy)) })?.id == selected.id
        else { throw Failure("Window moved or blocked") }
        if event.kind == .scroll {
            try executor.poster.post(event, to: .process(pid))
            continue
        }
        // AppKit requires a window number and local coordinates. The CGEvent bridge flips Y.
        let local = CGPoint(x: gx - box.minX, y: CGDisplayBounds(CGMainDisplayID()).height - (gy - box.minY))
        func mouse(_ kind: NSEvent.EventType) throws -> CGEvent {
            guard
                let e = NSEvent.mouseEvent(
                    with: kind, location: local, modifierFlags: [],
                    timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: selected.id,
                    context: nil, eventNumber: 0, clickCount: event.clickState,
                    pressure: event.kind == .mouseUp ? 0 : 1)?.cgEvent
            else { throw Failure("Cannot create window event") }
            return e
        }
        let right = event.button == .right
        let kind: NSEvent.EventType
        switch event.kind {
        case .mouseMove: kind = .mouseMoved
        case .mouseDown:
            kind = right ? .rightMouseDown : .leftMouseDown
            release = try mouse(right ? .rightMouseUp : .leftMouseUp)
        case .mouseUp: kind = right ? .rightMouseUp : .leftMouseUp
        case .mouseDrag:
            if speed != "instant", !NSWorkspace.shared.accessibilityDisplayShouldReduceMotion {
                pointer.setFrameTopLeftPoint(
                    NSPoint(x: gx - hotSpot.x, y: CGDisplayBounds(CGMainDisplayID()).height - gy + hotSpot.y))
            }
            kind = .leftMouseDragged
        default: throw Failure("Unsupported mouse event")
        }
        try mouse(kind).postToPid(pid)
        if event.kind == .mouseUp { release = nil }
    }
    invalidate()
    return nil
}

func controls(_ win: AXNode, secure: ((AXNode) -> Void)? = nil) throws -> [(String, String, AXNode)] {
    try scanAX(win, secure: secure).map { ($0.role, $0.name, $0.node) }
}

typealias Control = (String, String, AXNode)
var cache: [Control]?
var cachedAt = 0.0
var observer: AXObserver?
var references: [String: Control] = [:]
let prefix = "@" + UUID().uuidString.prefix(8) + "."
var serial = 0

func invalidate() {
    cache = nil
    clearLocalTree()
}

func observeControls() {
    guard AXObserverCreate(pid, { _, element, notification, _ in
        cache = nil
        localTreeChanged(element, notification as String)
    }, &observer) == .success, let observer else {
        return
    }
    for event in [
        "AXValueChanged", "AXLayoutChanged", "AXCreated", "AXUIElementDestroyed",
        "AXFocusedUIElementChanged", "AXTitleChanged", "AXSelectedChildrenChanged",
    ] {
        AXObserverAddNotification(observer, owner.element, event as CFString, nil)
    }
    CFRunLoopAddSource(CFRunLoopGetMain(), AXObserverGetRunLoopSource(observer), .commonModes)
}

func readControls(_ win: AXNode, fresh: Bool = false) throws -> [Control] {
    if !fresh, let cache, CACurrentMediaTime() - cachedAt < 0.15 { return cache }
    let items = try controls(win)
    cache = items
    cachedAt = CACurrentMediaTime()
    return items
}

func makeRefs(_ items: [Control]) -> [[String]] {
    var next: [String: Control] = [:]
    let rows = items.prefix(48).map { item -> [String] in
        let old = references.first { _, v in
            v.0 == item.0 && v.1 == item.1 && CFEqual(v.2.element, item.2.element)
        }
        if old == nil { serial += 1 }
        let key = old?.key ?? prefix + String(serial)
        next[key] = item
        return [key, item.0, item.1]
    }
    references = next
    return rows
}

@MainActor
func lookup(_ key: String, _ win: AXNode, wait: Bool) async throws -> Control {
    let deadline = CACurrentMediaTime() + 2
    repeat {
        try checkStop()
        if key.hasPrefix("@"), let ref = references[key] {
            let node = ref.2
            guard node.pid == pid, node.role == ref.0, !node.isSecure, label(node) == ref.1,
                let parent = node.attr("AXWindow"), CFEqual(parent, win.element)
            else { throw Failure("Stale control reference") }
            return ref
        }
        let matches = try readControls(win, fresh: true).filter { $0.1 == key }
        if matches.count > 1 { throw Failure("Ambiguous control") }
        if let one = matches.first { return one }
        if !wait { throw Failure("Missing control") }
        try await Task.sleep(nanoseconds: 30_000_000)
        _ = try window()
    } while CACurrentMediaTime() < deadline
    throw Failure("Wait timed out")
}

let clock = SessionClock()
var capture: ScreenCapturer?
var endFrames: AsyncStream<CapturedFrame>.Continuation?
var latest: CapturedFrame?
var watching = false
var stopped = false
var idle: Timer?
var lastSeen: UInt32?
var lastBox: [Int]?

func stopCapture(clear: Bool) {
    idle?.invalidate()
    if !busy && pointerWindow == nil { removeListeners() }
    let old = capture
    capture = nil
    endFrames?.finish()
    endFrames = nil
    old?.stop()
    watching = false
    latest = nil
    lastSeen = nil
    lastBox = nil
    if clear {
        for name in ["before.jpg", "current.jpg"] {
            try? FileManager.default.removeItem(atPath: folder + "/" + name)
        }
    }
}

func checkStop() throws {
    if stopped { throw Failure("Stopped by Escape") }
}

func cancel() {
    stopped = busy
    hidePointer()
    annotation.orderOut(nil)
    stopCapture(clear: true)
}

@MainActor
func beginCapture() async throws {
    if capture != nil { return }
    guard ScreenCapturer.hasPermission else { throw Failure("Screen Recording permission required") }
    var options = CaptureOptions()
    options.mode = .app
    options.targetApp = String(pid)
    options.maxFPS = 20
    options.heartbeat = 0.05
    let (frames, continuation) = AsyncStream<CapturedFrame>.makeStream(bufferingPolicy: .bufferingNewest(1))
    let stream = ScreenCapturer(options: options, clock: clock) { continuation.yield($0) }
    stream.onError = { _ in continuation.finish() }
    capture = stream
    endFrames = continuation
    try await stream.start()
    try checkStop()
    Task { @MainActor [weak stream] in
        for await frame in frames {
            guard let stream, capture === stream else { return }
            if let rect = frame.changedRect, !rect.isEmpty { lastBox = rect }
            if frame.windows != 1 && (try? window(captured: frame.windows ?? 0)) == nil {
                latest = nil
                continue
            }
            latest = frame
        }
        if let stream, capture === stream { stopCapture(clear: true) }
    }
}

@MainActor
func freshFrame(after: Double) async throws -> CapturedFrame {
    let deadline = clock.now() + 2
    while clock.now() < deadline {
        try checkStop()
        guard capture != nil else { throw Failure("Freefall capture stopped") }
        if let frame = latest, let time = frame.captured, time >= after {
            _ = try window(captured: frame.windows ?? 0)
            lastSeen = frame.seq
            lastBox = nil
            return frame
        }
        try await Task.sleep(nanoseconds: 8_000_000)
    }
    throw Failure("Frame wait timed out")
}

struct SavedTarget: Codable {
    let x: Int
    let y: Int
    let fingerprint: Data
}

func fingerprint(_ image: CGImage, x: Int, y: Int) throws -> Data {
    guard x >= 0, y >= 0, x < image.width, y < image.height,
        let region = image.cropping(to: CGRect(x: x - 24, y: y - 12, width: 48, height: 24)),
        let ctx = CGContext(
            data: nil, width: 48, height: 24, bitsPerComponent: 8, bytesPerRow: 48,
            space: CGColorSpaceCreateDeviceGray(), bitmapInfo: CGImageAlphaInfo.none.rawValue)
    else { throw Failure("Invalid control region") }
    ctx.draw(region, in: CGRect(x: 0, y: 0, width: 48, height: 24))
    guard let bytes = ctx.data else { throw Failure("Control unavailable") }
    let pixels = Data(bytes: bytes, count: 48 * 24)
    guard Int(pixels.max()!) - Int(pixels.min()!) >= 20 else { throw Failure("No distinct control") }
    return Data(SHA256.hash(data: pixels))
}

func targetFolder(_ win: AXNode) throws -> URL {
    guard let bundle = target?.bundleURL.flatMap({ Bundle(url: $0) }), let id = bundle.bundleIdentifier,
        let size = selected?.size
    else { throw Failure("Select a bundled application window") }
    let version = bundle.object(forInfoDictionaryKey: "CFBundleVersion") as? String ?? ""
    let scope = [id, version, win.string("AXSubrole") ?? "", String(Int(size.width)), String(Int(size.height))]
        .joined(separator: "|")
    let key = SHA256.hash(data: Data(scope.utf8)).map { String(format: "%02x", $0) }.joined()
    return FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent(
        ".local/share/cgrx/targets/" + key)
}

// Audio callbacks and finalization share the main queue.
final class AppAudio: NSObject, SCStreamOutput {
    var continuity = AudioContinuity()
    var file: AVAudioFile?
    var failure: String?
    var frames = 0
    func stream(_ stream: SCStream, didOutputSampleBuffer sample: CMSampleBuffer, of type: SCStreamOutputType) {
        guard type == .audio, let file, sample.numSamples > 0 else { return }
        let count = AVAudioFrameCount(sample.numSamples)
        guard let format = sample.formatDescription?.audioStreamBasicDescription,
            format.mSampleRate == 48000, format.mChannelsPerFrame == 2, format.mFormatID == kAudioFormatLinearPCM,
            format.mBitsPerChannel == 32, format.mFormatFlags & kAudioFormatFlagIsFloat != 0,
            let buffer = AVAudioPCMBuffer(pcmFormat: file.processingFormat, frameCapacity: count)
        else { failure = "Unexpected audio format"; return }
        buffer.frameLength = count
        let status = CMSampleBufferCopyPCMDataIntoAudioBufferList(sample, at: 0, frameCount: Int32(count),
            into: buffer.mutableAudioBufferList)
        guard status == noErr else { failure = "Audio copy failed: \(status)"; return }
        do {
            try file.write(from: buffer)
            continuity.add(start: sample.presentationTimeStamp.seconds, frames: Int(count))
            frames += Int(count)
        } catch { failure = "Audio write failed" }
    }
}

@MainActor
func listen(_ ms: Int, destination: URL? = nil, output: AppAudio = AppAudio()) async throws -> String {
    guard let selected, ScreenCapturer.hasPermission else { throw Failure("Select window and allow screen recording") }
    let content = try await SCShareableContent.excludingDesktopWindows(true, onScreenWindowsOnly: true)
    guard let display = content.displays.first,
        let source = content.windows.first(where: { Int($0.windowID) == selected.id })?.owningApplication,
        source.processID == pid else { throw Failure("Audio target unavailable") }
    _ = try window()
    let config = SCStreamConfiguration()
    config.width = 2
    config.height = 2
    config.capturesAudio = true
    config.sampleRate = 48000
    config.channelCount = 2
    let filter = SCContentFilter(display: display, including: [source], exceptingWindows: [])
    let stream = SCStream(filter: filter, configuration: config, delegate: nil)
    let url = destination ?? URL(fileURLWithPath: folder).appendingPathComponent("current.wav")
    let settings: [String: Any] = [AVFormatIDKey: kAudioFormatLinearPCM, AVSampleRateKey: 48000,
        AVNumberOfChannelsKey: 2, AVLinearPCMBitDepthKey: 24]
    output.file = try AVAudioFile(forWriting: url, settings: settings)
    defer { output.file = nil }
    try stream.addStreamOutput(output, type: .audio, sampleHandlerQueue: .main)
    try await stream.startCapture()
    do {
        let deadline = clock.now() + Double(ms) / 1000
        repeat {
            try await Task.sleep(nanoseconds: 50_000_000)
            try checkStop()
            _ = try window()
        } while clock.now() < deadline
    } catch {
        try? await stream.stopCapture()
        throw error
    }
    try await stream.stopCapture()
    if let failure = output.failure { throw Failure(failure) }
    guard output.frames > 0 else { throw Failure("No app audio received") }
    return url.path
}

@MainActor
func run(_ line: String) async throws -> [String: Any] {
    guard let args = try JSONSerialization.jsonObject(with: Data(line.utf8)) as? [String: Any],
        Set(args.keys).isSubset(of: ["steps", "delta", "frame", "watch", "speed"]),
        let steps = args["steps"] as? [[String]], (1...32).contains(steps.count),
        ["delta", "frame", "watch"].allSatisfy({
            CFGetTypeID((args[$0] ?? false) as CFTypeRef) == CFBooleanGetTypeID()
        })
    else { throw Failure("Invalid computer batch") }
    let delta = args["delta"] as? Bool == true
    let frame = args["frame"] as? Bool == true
    let speed = args["speed"] as? String ?? "fast"
    guard args["speed"] == nil || args["speed"] is String, ["fast", "demo", "instant"].contains(speed) else {
        throw Failure("Invalid speed")
    }
    let named = ["chooseSaved": 2, "remember": 4, "forget": 2, "moveSaved": 2, "clickSaved": 2]
    let counts = [
        "targets": 1, "waitTitle": 2, "listen": 2, "local": 2,
        "text": 2, "waitMs": 2, "move": 3, "rightAt": 3, "drag": 5, "scrollAt": 5, "inspect": 3, "windows": 1,
        "window": 2, "focus": 1, "key": 2, "clickAt": 3, "doubleAt": 3, "list": 1, "refs": 1, "next": 1, "mark": 3,
        "wait": 3, "point": 2, "click": 2, "type": 3, "set": 3, "expect": 3, "scroll": 3,
    ]
    for step in steps {
        guard let op = step.first, (counts[op] ?? named[op]) == step.count || (op == "wait" && step.count == 2),
            named[op] == nil || step[1].range(of: "^[A-Za-z0-9_-]{1,60}$", options: .regularExpression) != nil,
            op != "key"
                || [
                    "save", "cmd+a", "cmd+s", "cmd+shift+s", "up", "down", "left", "right", "return", "tab",
                    "home", "end", "space", "delete", "f3", "f7",
                ].contains(step[1]),
            op != "mark" || step[2].count <= 80,
            step.allSatisfy({ $0.utf8.count <= 4096 }),
            op != "scroll" || ["up", "down"].contains(step[2])
        else {
            throw Failure("Invalid computer step")
        }
    }
    var reply: [String: Any] = ["done": steps.count]
    let local = steps.contains { $0[0] == "local" }
    if local {
        guard steps[0][0] == "window", steps.dropFirst().allSatisfy({ $0[0] == "local" }),
              steps.count <= 17, !frame, !delta, args["watch"] == nil else { throw Failure("Invalid local batch") }
    }
    try checkStop()
    if steps == [["windows"]] {
        guard !frame, !delta, args["watch"] == nil else { throw Failure("List windows without capture") }
        reply["windows"] = try available().compactMap { win, id -> [String: Any]? in
            guard let box = win.frame else { return nil }
            return [
                "focused": win.attr("AXFocused") as? Bool == true, "id": id,
                "title": String((win.string("AXTitle") ?? "").prefix(120)),
                "width": Int(box.width), "height": Int(box.height), "role": win.string("AXSubrole") ?? "",
            ]
        }
        return reply
    }
    guard !steps.contains(where: { $0[0] == "windows" }),
        !steps.dropLast().contains(where: { $0[0] == "listen" }),
        !steps.dropLast().contains(where: { $0[0] == "waitTitle" }),
        !steps.dropFirst().contains(where: { $0[0] == "window" })
    else { throw Failure("Select window first") }
    if steps[0][0] == "window" {
        stopCapture(clear: true)
        cache = nil
        if !local { clearLocalTree() }
        references.removeAll()
        let previous = selected
        selected = nil
        guard let id = Int(steps[0][1]) else { throw Failure("Unknown window") }
        var candidate = try available(only: id).first
        if candidate == nil, local, let previous, previous.id == id {
            recordWindowRetry()
            try await Task.sleep(nanoseconds: 12_000_000)
            try checkStop()
            if let retry = try available(only:id).first, CFEqual(retry.0.element,previous.node.element),
               retry.0.frame?.size == previous.size { candidate = retry }
        }
        guard let match = candidate,
            let size = match.0.frame?.size
        else { throw Failure("Unknown window") }
        selected = (match.0, id, size)
        if !local, let bounds = match.0.frame {
            pointer.level = NSWindow.Level(rawValue: try surfaces().first { $0.id == id }?.level ?? 0)
            trackPointer(id, in: bounds)
        }
    }
    if selected != nil && args["watch"] as? Bool == true { throw Failure("Use frame for selected windows") }
    idle?.invalidate()
    if let watch = args["watch"] as? Bool {
        if !watch { stopCapture(clear: true) }
        watching = watch
        reply["watching"] = watch
    }
    defer {
        if watching {
            idle = Timer.scheduledTimer(withTimeInterval: 30, repeats: false) { _ in stopCapture(clear: true) }
        } else if capture != nil {
            stopCapture(clear: false)
        }
    }
    // Freefall scans nonfocused password fields asynchronously. Wait before starting the encoder.
    func checkMask() async throws {
        var fields = [AXNode]()
        _ = try controls(window()) { fields.append($0) }
        if !fields.isEmpty {
            let deadline = clock.now() + 1
            while true {
                if case .mask(let masks) = SecureFieldMask.shared.verdict(.app(pid)),
                    fields.allSatisfy({ field in
                        guard let rect = field.frame else { return false }
                        return masks.contains { $0.contains(rect) }
                    })
                {
                    break
                }
                guard clock.now() < deadline else { throw Failure("Secure field mask unavailable") }
                try await Task.sleep(nanoseconds: 20_000_000)
            }
        }
    }
    func selectedImage() async throws -> CGImage {
        guard let selected else { throw Failure("Select window first") }
        var sensitive = false
        _ = try controls(window()) { _ in sensitive = true }
        guard !sensitive else { throw Failure("Selected window contains secure fields") }
        let content = try await SCShareableContent.excludingDesktopWindows(true, onScreenWindowsOnly: true)
        guard
            let source = content.windows.first(where: {
                Int($0.windowID) == selected.id && $0.owningApplication?.processID == pid
            })
        else { throw Failure("Window unavailable") }
        let filter = SCContentFilter(desktopIndependentWindow: source)
        let config = SCStreamConfiguration()
        config.width = Int(selected.size.width)
        config.height = Int(selected.size.height)
        config.showsCursor = false
        config.ignoreShadowsSingleWindow = true
        let image = try await SCScreenshotManager.captureImage(contentFilter: filter, configuration: config)
        var secure = false
        _ = try controls(window()) { _ in secure = true }
        guard !secure else { throw Failure("Selected window contains secure fields") }
        try checkStop()
        return image
    }
    func save(_ name: String) async throws {
        if selected != nil {
            let image = try await selectedImage()
            guard
                let jpeg = NSBitmapImageRep(cgImage: image).representation(
                    using: .jpeg, properties: [.compressionFactor: 0.87])
            else { throw Failure("Selected capture unavailable or secure") }
            try jpeg.write(to: URL(fileURLWithPath: folder).appendingPathComponent(name), options: .atomic)
            return
        }
        let frame = try await freshFrame(after: clock.now())
        try frame.jpeg.write(to: URL(fileURLWithPath: folder).appendingPathComponent(name), options: .atomic)
        if watching { reply["seq"] = frame.seq }
    }
    if frame || delta || (watching && capture == nil) {
        try await checkMask()
        if selected == nil { try await beginCapture() }
        if delta { try await save("before.jpg") }
    }
    if local {
        reply["local"] = try await localBatch(Array(steps.dropFirst()), image: selectedImage)
        if let active = recentTransport() { reply["logicTransportActive"] = active }
        return reply
    }
    var referenceImage: CGImage?
    for (index, step) in steps.enumerated() {
        do {
            try await Task.sleep(nanoseconds: 100_000)
            try checkStop()
            let op = step[0]
            if op == "listen" {
                guard let ms = Int(step[1]), (1...10000).contains(ms) else { throw Failure("Invalid audio duration") }
                reply["audio"] = try await listen(ms)
                continue
            }
            if op == "waitTitle" {
                guard let current = selected, !step[1].isEmpty else { throw Failure("Select window and specify title") }
                let deadline = clock.now() + 1
                var previous: CGRect?
                while true {
                    try checkStop()
                    let match = try available().first { $0.1 == current.id && CFEqual($0.0.element, current.node.element) }
                    let box = match?.0.string("AXTitle") == step[1] ? match?.0.frame : nil
                    if let box, box == previous { break }
                    previous = box
                    guard clock.now() < deadline else { throw Failure("Window title not confirmed") }
                    try await Task.sleep(nanoseconds: 20_000_000)
                }
                reply["title"] = step[1]
                continue
            }
            let win = try window()
            if op == "window" { continue }
            if op == "chooseSaved" {
                guard selected != nil, win.attr("AXFocused") as? Bool == true, executor.targetPID(at: nil) == pid,
                    owner.focused?.isSecure != true, CGEventPoster.canPost
                else { throw Failure("Focus selected window first") }
                guard let id = selected?.id,
                    try surfaces().contains(where: {
                        $0.id == id && $0.level == NSWindow.Level.modalPanel.rawValue
                    })
                else { throw Failure("Select a popup first") }
            }
            if op == "targets" || named[op] != nil {
                let directory = try targetFolder(win)
                let fm = FileManager.default
                if op == "forget" {
                    try fm.removeItem(at: directory.appendingPathComponent(step[1]))
                    continue
                }
                if referenceImage == nil { referenceImage = try await selectedImage() }
                guard let image = referenceImage else { throw Failure("Missing reference") }
                func verified(_ name: String) -> SavedTarget? {
                    guard let data = try? Data(contentsOf: directory.appendingPathComponent(name)),
                        let item = try? JSONDecoder().decode(SavedTarget.self, from: data),
                        let digest = try? fingerprint(image, x: item.x, y: item.y), digest == item.fingerprint
                    else { return nil }
                    return item
                }
                if op == "targets" {
                    let names = (try? fm.contentsOfDirectory(atPath: directory.path)) ?? []
                    reply["targets"] = names.sorted().filter { verified($0) != nil }.prefix(64).map { $0 }
                } else if op == "remember" {
                    guard let x = Int(step[2]), let y = Int(step[3]) else { throw Failure("Expected coordinates") }
                    let item = SavedTarget(x: x, y: y, fingerprint: try fingerprint(image, x: x, y: y))
                    try fm.createDirectory(
                        at: directory, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
                    try JSONEncoder().encode(item).write(
                        to: directory.appendingPathComponent(step[1]), options: .atomic)
                } else {
                    guard let item = verified(step[1]) else {
                        throw Failure("Missing or changed target; request a fresh frame")
                    }
                    if op == "chooseSaved", let id = selected?.id {
                        guard step[1].hasSuffix("-focus"), try window().attr("AXFocused") as? Bool == true
                        else { throw Failure("Expected a verified highlighted row named *-focus") }
                        let result = executor.execute(.press(keys: ["return"]), mapping: nil)
                        guard result.ok else { throw Failure(result.error ?? "Selection rejected") }
                        invalidate()
                        for _ in 0..<20 {
                            try await Task.sleep(nanoseconds: 50_000_000)
                            try checkStop()
                            if try !surfaces().contains(where: { $0.id == id }) { break }
                        }
                        if try surfaces().contains(where: { $0.id == id }) {
                            throw Failure("Selection sent but popup still open")
                        }
                    } else {
                        _ = try await coordinateAction(
                            [op == "clickSaved" ? "clickAt" : "move", String(item.x), String(item.y)], win: win,
                            speed: speed)
                    }
                    referenceImage = nil
                }
                continue
            }
            referenceImage = nil
            if op == "focus" {
                guard selected != nil, let target else { throw Failure("Select window first") }
                if !target.isActive { _ = owner.set(kAXFrontmostAttribute, kCFBooleanTrue) }
                AXUIElementPerformAction(win.element, kAXRaiseAction as CFString)
                for _ in 0..<20 {
                    try await Task.sleep(nanoseconds: 50_000_000)
                    try checkStop()
                    if target.isActive && (try? window().attr("AXFocused") as? Bool) == true { break }
                }
                guard target.isActive, try window().attr("AXFocused") as? Bool == true else {
                    throw Failure("Window not focused")
                }
                continue
            }
            if op == "waitMs" {
                guard let ms = Int(step[1]), (0...1000).contains(ms) else { throw Failure("Invalid wait") }
                try await Task.sleep(nanoseconds: UInt64(ms) * 1_000_000)
                continue
            }
            if op == "key" || op == "text" {
                guard selected != nil, win.attr("AXFocused") as? Bool == true, executor.targetPID(at: nil) == pid,
                    owner.focused?.isSecure != true, CGEventPoster.canPost
                else { throw Failure("Focus selected window first") }
                let keys = step[1] == "save" ? ["cmd", "s"] : step[1].components(separatedBy: "+")
                let command: FreefallCore.Command = op == "text" ? .type(text: step[1]) : .press(keys: keys)
                let result = executor.execute(command, mapping: nil)
                guard result.ok else { throw Failure(result.error ?? "Key rejected") }
                invalidate()
                continue
            }
            if ["clickAt", "doubleAt", "move", "rightAt", "scrollAt", "drag", "inspect"].contains(op) {
                if let info = try await coordinateAction(step, win: win, speed: speed) { reply["inspect"] = info }
                continue
            }
            if op == "next" {
                guard watching else { throw Failure("Start watch first") }
                let deadline = clock.now() + 2
                while latest == nil || (lastSeen != nil && lastBox == nil) {
                    try checkStop()
                    guard capture != nil else { throw Failure("Freefall capture stopped") }
                    if clock.now() >= deadline { break }
                    try await Task.sleep(nanoseconds: 12_000_000)
                }
                if let observation = latest, lastSeen == nil || lastBox != nil {
                    _ = try window(captured: observation.windows ?? 0)
                    reply["seq"] = observation.seq
                    if let rect = lastBox { reply["box"] = rect }
                    lastSeen = observation.seq
                    lastBox = nil
                } else {
                    reply["changed"] = false
                }
                continue
            }
            if op == "list" || op == "refs" {
                let items = try readControls(win)
                if op == "list" {
                    reply["controls"] = items.prefix(48).map { [$0.0, $0.1] }
                } else {
                    reply["refs"] = makeRefs(items)
                }
                if items.count > 48 { reply["truncated"] = true }
                continue
            }
            let (role, name, element) = try await lookup(step[1], win, wait: op == "wait")
            if op == "wait" {
                let deadline = CACurrentMediaTime() + 2
                while step.count == 3 && element.string(kAXValueAttribute) != step[2] {
                    guard CACurrentMediaTime() < deadline else { throw Failure("Wait timed out") }
                    try await Task.sleep(nanoseconds: 25_000_000)
                    try checkStop()
                    _ = try window()
                    guard !element.isSecure, label(element) == name else { throw Failure("Target changed") }
                }
                continue
            }
            if step[0] == "expect" {
                guard element.string(kAXValueAttribute) == step[2] else { throw Failure("Value mismatch") }
                continue
            }
            guard element.enabled else { throw Failure("Disabled control") }
            let position = try await point(element, in: window(), speed: speed)
            try checkStop()
            guard !element.isSecure, label(element) == name else { throw Failure("Target changed") }
            if op == "mark" { try mark(step[2], at: position, in: win) }
            if op != "mark" && op != "point" { invalidate() }
            switch step[0] {
            case "click", "type":
                guard let snapshot = ElementReader.snapshot(element),
                    step[0] == "click" ? element.isPressable : element.isText
                else {
                    throw Failure("Unsupported element")
                }
                let command: FreefallCore.Command =
                    step[0] == "click"
                    ? .pressElement(n: 1) : .typeElement(n: 1, text: step[2])
                let outcome = executor.executeElement(
                    command, node: element, expected: snapshot,
                    mapping: nil, axOnly: true)
                guard outcome.ok else { throw Failure(outcome.error ?? "Freefall action failed") }
            case "set":
                guard ["AXTextField", "AXTextArea"].contains(role),
                    element.isSettable(kAXValueAttribute), element.set(kAXValueAttribute, step[2] as CFString)
                else { throw Failure("Text replacement unsupported") }
            case "scroll":
                guard role == "AXScrollArea", let raw = element.attr(kAXVerticalScrollBarAttribute),
                    CFGetTypeID(raw) == AXUIElementGetTypeID()
                else { throw Failure("Missing scrollbar") }
                let bar = AXNode(raw as! AXUIElement)
                guard bar.pid == pid, let before = bar.string(kAXValueAttribute), let value = Double(before)
                else { throw Failure("Scroll unsupported") }
                let up = step[2] == "up"
                if bar.isSettable(kAXValueAttribute) {
                    let next = min(1, max(0, value + (up ? -0.15 : 0.15)))
                    guard bar.set(kAXValueAttribute, NSNumber(value: next)) else {
                        throw Failure("Scroll rejected")
                    }
                } else {
                    guard CGEventPoster.canPost else { throw Failure("Scroll unsupported") }
                    try executor.poster.post(
                        OSEvent(.scroll, x: position.x, y: position.y, dy: up ? 3 : -3),
                        to: .process(pid))
                }
                for _ in 0..<20 {
                    try await Task.sleep(nanoseconds: 10_000_000)
                    try checkStop()
                    if bar.string(kAXValueAttribute) != before { break }
                }
                guard let after = bar.string(kAXValueAttribute), after != before else {
                    throw Failure("Scroll not confirmed")
                }
            default: break
            }
        } catch let error as Failure {
            throw Failure("Step \(index + 1): \(error.message)")
        }
    }
    if frame || delta {
        do {
            try await checkMask()
            try await save("current.jpg")
        } catch { throw Failure("Actions completed but final window capture failed") }
    }
    return reply
}

app.finishLaunching()
observeControls()
var busy = false
// Direct app events can bypass AppKit's global monitor. Neither listener consumes input.
var escapeMonitor: Any?
var targetTap: CFMachPort?
func listenForEscape() {
    guard escapeMonitor == nil && targetTap == nil else { return }
    escapeMonitor = NSEvent.addGlobalMonitorForEvents(matching: .keyDown) { event in
        if event.keyCode == 53 && (busy || watching || pointerWindow != nil) { cancel() }
    }
    targetTap = CGEvent.tapCreateForPid(
        pid: pid, place: .headInsertEventTap, options: .listenOnly,
        eventsOfInterest: 1 << CGEventType.keyDown.rawValue,
        callback: { _, kind, event, _ in
            if kind == .keyDown && event.getIntegerValueField(.keyboardEventKeycode) == 53 {
                DispatchQueue.main.async { if busy || watching || pointerWindow != nil { cancel() } }
            }
            return Unmanaged.passUnretained(event)
        }, userInfo: nil)
    if let targetTap {
        CFRunLoopAddSource(CFRunLoopGetMain(), CFMachPortCreateRunLoopSource(nil, targetTap, 0), .commonModes)
    }
}

func removeListeners() {
    if let escapeMonitor { NSEvent.removeMonitor(escapeMonitor) }
    if let targetTap { CFMachPortInvalidate(targetTap) }
    escapeMonitor = nil
    targetTap = nil
}
@MainActor
func serve() async throws {
    for try await line in FileHandle.standardInput.bytes.lines {
        busy = true
        listenForEscape()
        alarm(15)
        defer {
            alarm(0)
            busy = false
            if !watching && pointerWindow == nil { removeListeners() }
        }
        let reply: [String: Any]
        do { reply = try await run(line) } catch let failure as Failure {
            reply = ["error": failure.message]
        } catch { reply = ["error": "Window request failed"] }
        if reply["error"] != nil { stopCapture(clear: true) }
        let data = try JSONSerialization.data(withJSONObject: reply)
        print(String(decoding: data, as: UTF8.self))
        fflush(stdout)
    }
}
Task { @MainActor in
    do {
        try await serve()
        exit(0)
    } catch { exit(1) }
}
app.run()
