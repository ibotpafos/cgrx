import AppKit
import ApplicationServices

@_silgen_name("_AXUIElementGetWindow")
private func windowID(_ element: AXUIElement, _ id: UnsafeMutablePointer<CGWindowID>) -> AXError

struct Node {
    let element: AXUIElement
    init(_ element: AXUIElement) { self.element = element }
    func get(_ key: String) -> Any? {
        var value: CFTypeRef?
        let result = AXUIElementCopyAttributeValue(element, key as CFString, &value)
        if result == .noValue || result == .attributeUnsupported { return nil }
        guard result == .success else { fail("Accessibility element unavailable") }
        return value
    }
    func child(_ key: String) -> Node {
        guard let value = get(key), CFGetTypeID(value as CFTypeRef) == AXUIElementGetTypeID()
        else { fail("Missing Accessibility element") }
        return Node(value as! AXUIElement)
    }
    func list(_ key: String) -> [Node] { (get(key) as? [AXUIElement] ?? []).map(Node.init) }
    var children: [Node] { list("AXChildren") }
    func set(_ key: String, _ value: Any) -> Bool {
        AXUIElementSetAttributeValue(element, key as CFString, value as CFTypeRef) == .success
    }
    func press() -> Bool { AXUIElementPerformAction(element, kAXPressAction as CFString) == .success }
    func point() -> CGPoint? {
        var pos = CGPoint.zero
        guard let raw = get("AXPosition"), CFGetTypeID(raw as CFTypeRef) == AXValueGetTypeID(),
              AXValueGetValue(raw as! AXValue,.cgPoint,&pos) else { return nil }
        return pos
    }
}

struct Logic {
    let app: Node
    let window: Node
    let id: UInt32
    let title: String

    init(_ id: UInt32, _ title: String) {
        guard AXIsProcessTrusted() else { fail("Accessibility permission required") }
        let apps = NSRunningApplication.runningApplications(withBundleIdentifier: "com.apple.logic10")
        guard apps.count == 1 else { fail("Expected one running Logic Pro") }
        self.id = id
        self.title = title
        app = Node(AXUIElementCreateApplication(apps[0].processIdentifier))
        AXUIElementSetMessagingTimeout(app.element, 0.3)
        window = app.child("AXFocusedWindow")
    }
    func check() {
        var current: UInt32 = 0
        guard app.get("AXFrontmost") as? Bool == true,
              CFEqual(app.child("AXFocusedWindow").element, window.element),
              windowID(window.element, &current) == .success, current == id,
              window.text("AXTitle") == title, window.text("AXSubrole") == "AXStandardWindow",
              window.get("AXModal") as? Bool != true, window.list("AXSheets").isEmpty
        else { fail("Expected the bound Logic project in front without dialogs") }
    }
    // Logic acknowledges AXPress on the focus radio without selecting the track.
    func selectTrack(_ row: Node) -> Bool {
        let header = row.child("AXParent")
        let radio = one(row.children.filter {
            $0.text("AXRole") == "AXRadioButton" && $0.name == "Has Focus"
        }, "track focus button")
        var size = CGSize.zero
        var pid: pid_t = 0
        guard header.name == "Tracks header", header.text("AXRole") == "AXGroup",
              let origin = window.point(), let pos = radio.point(), let raw = radio.get("AXSize"),
              CFGetTypeID(raw as CFTypeRef) == AXValueGetTypeID(),
              AXValueGetValue(raw as! AXValue,.cgSize,&size), size.width > 0, size.height > 8,
              AXUIElementGetPid(app.element,&pid) == .success, pid > 0, CGPreflightPostEventAccess()
        else { return false }
        let x = pos.x + size.width/2, y = pos.y + size.height/2
        let local = CGPoint(x:x-origin.x,y:CGDisplayBounds(CGMainDisplayID()).height-(y-origin.y))
        func event(_ type: NSEvent.EventType) -> CGEvent? {
            NSEvent.mouseEvent(with:type,location:local,modifierFlags:[],timestamp:ProcessInfo.processInfo.systemUptime,
                               windowNumber:Int(id),context:nil,eventNumber:0,clickCount:1,
                               pressure:type == .leftMouseDown ? 1 : 0)?.cgEvent
        }
        var hit: AXUIElement?
        check()
        guard let down = event(.leftMouseDown), let up = event(.leftMouseUp), window.point() == origin,
              AXUIElementCopyElementAtPosition(AXUIElementCreateSystemWide(),Float(x),Float(y),&hit) == .success,
              let hit, CFEqual(hit,radio.element) else { return false }
        down.postToPid(pid)
        up.postToPid(pid)
        return true
    }
    func hasPlugin(_ name: String) -> Bool {
        app.list("AXWindows").contains {
            !CFEqual($0.element, window.element) && $0.text("AXTitle") == name
        }
    }
}
