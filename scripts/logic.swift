import Foundation

func send(_ response: [String: Any]) {
    guard var data = try? JSONSerialization.data(withJSONObject: response) else { exit(1) }
    data.append(10)
    FileHandle.standardOutput.write(data)
}

private var step = "validate"
func fail(_ reason: String) -> Never {
    send(["error": "Logic \(step): \(reason)"])
    exit(1) // Discard all state on failure. Never replay a partial plan.
}

extension Node {
    func text(_ key: String) -> String { get(key) as? String ?? "" }
    var name: String {
        let title = text("AXTitle")
        return title.isEmpty ? text("AXDescription") : title
    }
    func descendants(rowsOnly: Bool = false) -> [Node] {
        var nodes = children
        var rows: [Node] = []
        var index = 0
        while index < nodes.count {
            guard nodes.count <= 32768 else { fail("UI too large to identify a unique target") }
            let node = nodes[index]
            index += 1
            let role = node.text("AXRole")
            if rowsOnly && (role == "AXRow" || (role == "AXLayoutItem" && node.name.hasPrefix("Track "))) {
                rows.append(node)
                continue
            }
            if !["AXSlider", "AXButton", "AXStaticText", "AXTextField", "AXCheckBox", "AXRadioButton"].contains(role) {
                nodes += node.children
            }
        }
        return rowsOnly ? rows : nodes
    }
}

func one(_ nodes: [Node], _ label: String) -> Node {
    guard nodes.count == 1 else { fail("Expected one \(label), found \(nodes.count)") }
    return nodes[0]
}

func verify(_ test: () -> Bool) {
    for attempt in 0...15 {
        if attempt > 0 { Thread.sleep(forTimeInterval: 0.04) }
        if test() { return }
    }
    fail("Action unconfirmed. Inspect before retrying")
}

extension Logic {
    // View menu titles stay stale until Logic opens the menu. Ignore duplicate hidden control bars.
    func panels() -> [String: Node] {
        let controls = window.children.filter { $0.text("AXRole") == "AXToolbar" }
            .flatMap { $0.descendants() }.filter { $0.text("AXRole") == "AXCheckBox" }
        return Dictionary(grouping: controls, by: { $0.name })
            .compactMapValues { $0.count == 1 ? $0.first : nil }
    }
    func trackRows() -> [Node] {
        // Restrict the search to the tracks pane on Logic 13. Avoid mixer strips and timeline regions.
        let panes = window.children.filter { $0.text("AXRole") == "AXGroup" && $0.name == "Tracks" }
        guard panes.count == 1 else { return window.descendants(rowsOnly: true) }
        var pending = panes
        var headers = [Node]()
        var scanned = 0
        while let node = pending.popLast() {
            scanned += 1
            guard scanned <= 32768 else { fail("Tracks hierarchy too large") }
            if node.text("AXRole") == "AXGroup" && node.name == "Tracks header" {
                headers.append(node)
                continue
            }
            pending += node.children.filter {
                ["AXGroup","AXSplitGroup","AXScrollArea"].contains($0.text("AXRole")) && $0.name != "Mixer"
            }
        }
        guard !headers.isEmpty else { return window.descendants(rowsOnly: true) }
        return one(headers, "tracks header").children.filter {
            let role = $0.text("AXRole")
            return role == "AXRow" || (role == "AXLayoutItem" && $0.name.hasPrefix("Track "))
        }
    }
    func show(_ name: String, _ visible: Bool) -> Bool {
        guard let item = panels()[name], let before = item.get("AXValue") as? Bool else { fail("Panel state unavailable") }
        if before == visible { return false }
        check()
        guard item.get("AXEnabled") as? Bool == true,
              item.get("AXValue") as? Bool == before,
              item.press() else { fail("Panel button unavailable") }
        verify { check(); return item.get("AXValue") as? Bool == visible }
        return true
    }
    func isTrack(_ row: Node) -> Bool {
        row.get("AXSelected") is Bool && !row.name.isEmpty &&
            row.descendants().contains { $0.text("AXRole") == "AXSlider" && $0.name == "Volume" }
    }
    func volume(_ track: Node, _ db: Double) -> Bool {
        let slider = one(track.descendants().filter {
            $0.text("AXRole") == "AXSlider" && $0.name == "Volume"
        }, "Volume slider")
        func level() -> Double? {
            let parts = slider.text("AXValueDescription").split(separator: " ")
            guard parts.count == 2, parts[1] == "dB", let shown = Double(parts[0]),
                  let raw = slider.get("AXValue") as? Double, abs(raw - shown) < 0.051 else { return nil }
            return raw
        }
        guard let current = level(), let low = slider.get("AXMinValue") as? Double,
              let high = slider.get("AXMaxValue") as? Double, low < 0, high > 0, low <= db, db <= high
        else { fail("No verified dB range") }
        if abs(current - db) < 0.051 { return false }
        check()
        guard track.get("AXSelected") as? Bool == true, slider.set("AXValue", db)
        else { fail("Volume not writable") }
        verify { check(); return level().map { abs($0 - db) < 0.051 } ?? false }
        return true
    }
}

@main
struct Worker {
    static func main() {
        while let line = readLine() {
            autoreleasepool { send(run(Data(line.utf8))) }
        }
    }
    static func run(_ data: Data) -> [String: Any] {
        step = "validate"
        guard let request = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              let id = request["id"] as? UInt32, id > 0, let title = request["title"] as? String,
              !title.isEmpty, let action = request["action"] as? String else { fail("Invalid request") }
        let value = request["value"]
        var plan: [String: Any] = [:]
        switch action {
        case "run":
            guard let input = value as? [String: Any], !input.isEmpty else { fail("Expected nonempty plan") }
            plan = input
        case "show", "hide":
            guard let panel = value as? String, ["Mixer", "Inspector"].contains(panel)
            else { fail("Unknown panel") }
            plan[panel.lowercased()] = action == "show"
        case "select", "volume", "plugin":
            guard let value else { fail("Missing argument") }
            plan[action == "select" ? "track" : action] = value
        case "status", "analyze": break
        default: fail("Unknown action")
        }
        for (key, value) in plan {
            let boolean = CFGetTypeID(value as CFTypeRef) == CFBooleanGetTypeID()
            switch key {
            case "mixer", "inspector": guard boolean else { fail("Expected boolean") }
            case "track", "plugin":
                guard let name = value as? String, !name.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
                      name.count <= 120 else { fail("Expected exact name") }
            case "volume":
                guard !boolean, let db = value as? Double, (-90...6).contains(db)
                else { fail("Expected -90 to +6 dB") }
            default: fail("Unknown plan field")
            }
        }
        step = "window"
        let ui = Logic(id, title)
        ui.check()
        if action == "status" {
            var result: [String: Any] = ["id": id]
            let buttons = ui.panels()
            for panel in ["Mixer", "Inspector"] {
                result[panel.lowercased()] = buttons[panel]?.get("AXValue") as? Bool
            }
            return result
        }
        if action == "analyze" {
            let rows = ui.trackRows().filter(ui.isTrack)
            return ["rows": rows.count, "selected": rows.filter { $0.get("AXSelected") as? Bool == true }.map { $0.name }]
        }
        // Reuse rows only inside one plan, after all layout changes.
        lazy var rows = ui.trackRows()
        var changes = 0
        var done = 0
        for key in ["inspector", "mixer", "track", "volume", "plugin"] {
            guard let value = plan[key] else { continue }
            done += 1
            step = "\(done) \(key)"
            switch key {
            case "inspector", "mixer":
                if ui.show(key.capitalized, value as! Bool) { changes += 1 }
            case "track":
                let row = one(rows.filter { $0.name == value as? String && ui.isTrack($0) }, "track row")
                ui.check()
                if row.get("AXSelected") as? Bool != true {
                    guard row.name == value as? String else { fail("Track changed") }
                    if row.text("AXRole") == "AXLayoutItem" {
                        ui.check()
                        guard row.name == value as? String, ui.selectTrack(row) else { fail("Track not selectable") }
                    } else {
                        guard row.set("AXSelected", true) else { fail("Track not selectable") }
                    }
                    verify { ui.check(); return row.get("AXSelected") as? Bool == true }
                    changes += 1
                }
            case "volume", "plugin":
                let row = one(rows.filter { $0.get("AXSelected") as? Bool == true && ui.isTrack($0) }, "selected row")
                guard plan["track"] == nil || row.name == plan["track"] as? String else { fail("Track changed") }
                if key == "volume" {
                    if ui.volume(row, value as! Double) { changes += 1 }
                } else {
                    let name = value as! String
                    let button = one(row.descendants().filter {
                        $0.text("AXRole") == "AXButton" && $0.name == name
                    }, "plug-in button")
                    guard !ui.hasPlugin(name) else { fail("Plug-in window already present") }
                    ui.check()
                    guard row.get("AXSelected") as? Bool == true, button.press() else { fail("Cannot open plug-in") }
                    verify { ui.hasPlugin(name) }
                    changes += 1
                }
            default: fail("Unknown step")
            }
        }
        return ["done": done, "changed": changes]
    }
}
