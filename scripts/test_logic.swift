// Stand-in for logic_ax.swift. This executable cannot connect to another app.
import Foundation

final class Node {
    var values: [String: Any]
    var children: [Node]
    init(_ role: String, _ title: String, _ children: [Node] = []) {
        values = ["AXRole": role, "AXTitle": title, "AXEnabled": true]
        if role == "AXRow" || role == "AXLayoutItem" { values["AXSelected"] = false }
        self.children = children
    }
    func get(_ key: String) -> Any? { values[key] }
    func set(_ key: String, _ value: Any) -> Bool {
        values[key] = value
        if key == "AXValue" { values["AXValueDescription"] = "\(value) dB" }
        return true
    }
    func press() -> Bool {
        values["AXValue"] = !(values["AXValue"] as? Bool ?? false)
        return true
    }
}
struct Logic {
    let window: Node
    init(_ id: UInt32, _ title: String) {
        guard id == 42, title == "Fixture" else { fail("Window changed") }
        let slider = Node("AXSlider", "Volume")
        slider.values.merge(["AXMinValue": -90.0, "AXMaxValue": 6.0,
                             "AXValue": -3.0, "AXValueDescription": "-3 dB"]) { _, v in v }
        let track = Node("AXLayoutItem", "Track 1 “Test”", [slider])
        track.values["AXSelected"] = true
        let mixer = Node("AXCheckBox", "Mixer")
        mixer.values["AXValue"] = false
        let toolbar = Node("AXToolbar", "Control Bar", [Node("AXGroup", "", [mixer])])
        let header = Node("AXGroup", "Tracks header", [track, Node("AXLayoutItem", "Track 2 “Test”", [slider]),
            Node("AXRow", "Other", [slider]), Node("AXRow", "Other", [slider]), Node("AXRow", "Test")])
        // A large mixer is unrelated to track selection.
        let mixerContents = Node("AXGroup", "Mixer", Array(repeating: slider, count: 33000))
        window = Node("AXWindow", title, [toolbar, mixerContents, Node("AXGroup", "Tracks", [header])])
    }
    func check() {}
    func selectTrack(_ row: Node) -> Bool { row.set("AXSelected", true) }
    func hasPlugin(_ name: String) -> Bool { false }
}
