import AppKit
import FreefallClient

typealias Fields = [String: Any]
struct Item {
  let node: AXNode
  let role, name, id, parent: String
  var parameter: Bool {
    [
      "AXSlider", "AXValueIndicator", "AXCheckBox", "AXRadioButton", "AXIncrementor",
      "AXPopUpButton",
    ].contains(role)
  }
}

// One cross-process request per node. Never ask for a text field's contents.
func scanAX(_ root: AXNode, secure: ((AXNode) -> Void)? = nil,
            visit: ((CFHashCode) -> Void)? = nil) throws -> [Item] {
  var queue = [(root, "")]
  var items = [Item]()
  var count = 0
  let keys =
    ["AXRole", "AXSubrole", "AXChildren", "AXDescription", "AXTitle", "AXIdentifier"] as CFArray
  while let (node, parent) = queue.popLast() {
    visit?(CFHash(node.element))
    count += 1
    guard count <= 32768 else { throw Failure("Window exceeds 32768 elements") }
    if count % 64 == 0 { try checkStop() }
    var values: CFArray?
    guard node.pid == pid else {
      if secure != nil { throw Failure("Cannot check embedded process for secure fields") }
      continue
    }
    let status = AXUIElementCopyMultipleAttributeValues(node.element, keys, [], &values)
    guard status == .success, let attrs = values as? [Any], attrs.count == 6,
      let role = attrs[0] as? String
    else { throw Failure("Incomplete AX scan") }
    var subrole = attrs[1] as? String
    if role == "AXTextField" && subrole == nil {
      // Plain AppKit fields can legitimately have no subrole. Treat transport errors as unknown.
      var value: CFTypeRef?
      let state = AXUIElementCopyAttributeValue(node.element, "AXSubrole" as CFString, &value)
      guard state == .noValue || state == .attributeUnsupported ||
        (state == .success && value is String) else { throw Failure("Cannot verify text field protection") }
      subrole = value as? String
    }
    if role == "AXSecureTextField" || subrole == "AXSecureTextField" {
      secure?(node)
      continue
    }
    var next = parent
    if count > 1,
      let name = attrs[3...5].compactMap({ $0 as? String }).first(where: {
        !$0.isEmpty && $0.utf8.count <= 120
      })
    {
      let id = String(CFHash(node.element), radix: 36)
      items.append(Item(node: node, role: role, name: name, id: id, parent: parent))
      next = id
    }
    if let children = attrs[2] as? [AXUIElement] {
      guard children.count + queue.count + count <= 32768 else {
        throw Failure("Window exceeds 32768 elements")
      }
      for child in children.reversed() { queue.append((AXNode(child), next)) }
    } else if secure != nil, CFGetTypeID(attrs[2] as CFTypeRef) == AXValueGetTypeID() {
      let errorValue = attrs[2] as! AXValue
      var error = AXError.success
      guard AXValueGetValue(errorValue, .axError, &error),
        [.attributeUnsupported, .noValue].contains(error)
      else { throw Failure("Incomplete secure field check") }
    }
  }
  return items
}

struct Request: Decodable {
  let op: String
  let scope: String?
  let names: [String]?
  let name, kind, plugin, version, reference: String?
  let region, anchor: [Int]?
  let samples: [[Double]]?
  let value, tolerance, scale, movement: Double?
  let limit, offset, ms: Int?
  let delta, fresh: Bool?
  let playback, profile: Bool?
  let map: Bool?
  let query: String?
  let values: [String: Double]?
  let windowTitle: String?
  var cap: Int { min(64, max(1, limit ?? 16)) }
}

private struct LastEdit {
  let window: AXUIElement
  let control: AXUIElement
  let title: String?
  let name: String
  let before, after: Double
}
private var edits = [LastEdit]()
private var snapshot = [String: String]()
private var previousWindow: AXUIElement?
private struct NamedSnapshot {
  let window, root: AXUIElement
  let values: [String: NSObject]
}
private var namedSnapshot: NamedSnapshot?

// Bounded aggregate diagnostics only. Never retain labels, control values or images.
private struct UIStats {
  var samples = [String: [Double]]()
  var reasons = [String: Int]()
  var hits = 0, retries = 0, patches = 0
  mutating func record(_ op: String, _ start: TimeInterval) {
    let ms = (ProcessInfo.processInfo.systemUptime - start) * 1000
    if samples[op]?.count == 128 { samples[op]?.removeFirst() }
    samples[op, default: []].append(ms)
  }
  func report() -> Fields {
    var usage = rusage()
    getrusage(RUSAGE_SELF, &usage)
    func ms(_ t: timeval) -> Double { Double(t.tv_sec)*1000 + Double(t.tv_usec)/1000 }
    let operations = samples.mapValues { times -> Fields in
      let sorted = times.sorted()
      func p(_ q: Double) -> Double { sorted[Int(ceil(Double(sorted.count)*q))-1] }
      var report: Fields = ["n":times.count, "p50Ms":p(0.5), "p95Ms":p(0.95), "p99Ms":p(0.99),
              "over25ms":times.filter { $0 > 25 }.count]
      if times.count >= 40 {
        let prior = times.dropLast(20).suffix(20).sorted()[18]
        let recent = times.suffix(20).sorted()[18]
        report["regression"] = recent > max(25, prior * 2)
      }
      return report
    }
    return ["operations": operations, "cacheHits":hits, "scans":reasons.values.reduce(0,+),
            "reasons":reasons, "windowRetries":retries, "patched":patches,
            "cpuMs": ms(usage.ru_utime)+ms(usage.ru_stime), "peakRSSBytes":usage.ru_maxrss]
  }
}
private var stats = UIStats()
private var observedTransport: (active:Bool, time:TimeInterval)?
func recentTransport() -> Bool? {
  guard let state = observedTransport,
    ProcessInfo.processInfo.systemUptime - state.time < 3 else { return nil }
  return state.active
}

private let mapAliases = ["громкость":"volume","уровень":"level","панорама":"pan","баланс":"balance",
    "частота":"frequency","freq":"frequency","усиление":"gain","дорожка":"track",
    "воспроизведение":"play","запись":"record","выход":"output","микшер":"mixer",
    "заглушить":"mute","соло":"solo","плагин":"plugin"]
private func mapKey(_ label: String) -> String {
  return label.lowercased().split { !$0.isLetter && !$0.isNumber }
    .map { mapAliases[String($0)] ?? String($0) }.joined(separator:" ")
}

private func mapPage(_ items: [Item], _ request: Request) throws -> Fields {
  let key = mapKey(request.query ?? "")
  guard key.utf8.count <= 120, key != "" || (request.query ?? "").isEmpty else {
    throw Failure("Invalid control query")
  }
  var exact = [Item](), related = [Item]()
  for item in items {
    if key.isEmpty { exact.append(item); continue }
    let text = mapKey(item.name)
    if text == key { exact.append(item) }
    else if (" " + text + " ").contains(" " + key + " ") { related.append(item) }
  }
  let hits = exact.isEmpty ? related : exact
  let page = try hits.dropFirst(max(0,request.offset ?? 0)).prefix(request.cap).map { item -> Fields in
    guard item.node.pid == pid, !item.node.isSecure, item.node.role == item.role,
          label(item.node) == item.name else {
      clearLocalTree()
      throw Failure("Map changed. Refresh before use")
    }
    return ["id":item.id,"parent":item.parent,"name":item.name,"role":String(item.role.dropFirst(2)),
            "next":item.parameter ? "readParameters" : "findControl"]
  }
  return ["items":page,"total":hits.count,"match":key.isEmpty ? "all" : exact.isEmpty ? "words" : "alias"]
}
func recordWindowRetry() { stats.retries += 1 }

// Keep short bursts of metadata only. Writes and secure mask scans always start fresh.
private struct LocalTree {
  let window: AXUIElement
  let size: CGSize
  let title: String?
  var items: [Item]
  let members: Set<CFHashCode>
  var destroyed = Set<CFHashCode>()
  var focusChanged = false
  let created: TimeInterval
  var used: TimeInterval
}
private var trees = [LocalTree]()
private var localTree: LocalTree? { trees.last }

func clearLocalTree() { trees.removeAll() }

func localTreeChanged(_ element: AXUIElement, _ event: String) {
  guard !trees.isEmpty, event != "AXValueChanged" else { return }
  let key = CFHash(element)
  let node = AXNode(element)
  if event == "AXCreated", node.role == "AXWindow" { return }
  let known = trees.contains { $0.members.contains(key) }
  for i in trees.indices.reversed() {
    if event == "AXFocusedUIElementChanged" {
      trees[i].focusChanged = true
      continue
    }
    if known && !trees[i].members.contains(key) { continue }
    if event == "AXUIElementDestroyed", !CFEqual(element, trees[i].window) {
      if known { trees[i].destroyed.insert(key) }
      continue
    }
    if event == "AXTitleChanged",
      let j = trees[i].items.firstIndex(where: { CFEqual($0.node.element,element) }),
      node.pid == pid, !node.isSecure, node.role == trees[i].items[j].role,
      let name = label(node) {
      let old = trees[i].items[j]
      trees[i].items[j] = Item(node:node, role:old.role, name:name, id:old.id, parent:old.parent)
      stats.patches += 1
      continue
    }
    trees.remove(at:i)
  }
}

private func readTree(_ win: AXNode, _ size: CGSize, fresh: Bool, named: Bool = false,
                      toolbar: Bool = false, playback: Bool = false) throws -> (items: [Item], reused: Bool) {
  let now = ProcessInfo.processInfo.systemUptime
  var reason = fresh ? "fresh" : "cold"
  if let i = trees.firstIndex(where: { CFEqual($0.window,win.element) }) {
    var tree = trees.remove(at:i)
    if !fresh {
      if now - tree.used >= 0.75 || (!named && now - tree.created >= 5) { reason = "expired" }
      else if tree.size != size || tree.title != win.string("AXTitle") { reason = "geometryOrTitle" }
      else if !named && (tree.focusChanged || !tree.destroyed.isEmpty) { reason = "structure" }
      else {
        tree.used = now
        trees.append(tree)
        stats.hits += 1
        return (tree.items, true)
      }
    }
  }
  if playback && !toolbar { throw Failure("Playback requires a warm index") }
  stats.reasons[reason,default:0] += 1
  var members = Set<CFHashCode>()
  let items = try scanAX(win, visit: { members.insert($0) })
  if toolbar || named || items.count >= 128 {
    let end = ProcessInfo.processInfo.systemUptime
    if trees.count == 4 { trees.removeFirst() }
    trees.append(LocalTree(window: win.element, size: size, title: win.string("AXTitle"),
                          items: items, members: members, created: end, used: end))
  }
  return (items, false)
}

private func describe(_ item: Item, bounds: CGRect, full: Bool) throws -> Fields {
  let node = item.node
  guard !node.isSecure, node.pid == pid else { throw Failure("Control changed") }
  var data: Fields = [
    "id": item.id, "name": item.name, "role": String(item.role.dropFirst(2)), "confidence": 1,
  ]
  if full {
    data["parent"] = item.parent
    data["enabled"] = node.enabled
    if let box = node.frame {
      data["box"] = [
        Int(box.minX - bounds.minX), Int(box.minY - bounds.minY), Int(box.width), Int(box.height),
      ]
    }
  }
  if item.parameter {
    let keys = ["AXValue","AXMinValue","AXMaxValue","AXValueDescription"] as CFArray
    var raw: CFArray?
    guard AXUIElementCopyMultipleAttributeValues(node.element,keys,[],&raw) == .success,
          let values = raw as? [Any], values.count == 4 else { throw Failure("Parameter unavailable") }
    for (index, key) in ["value", "min", "max"].enumerated() {
      if let number = values[index] as? NSNumber, number.doubleValue.isFinite {
        data[key] = number
      }
    }
    if let display = values[3] as? String ?? values[0] as? String {
      data["display"] = String(display.prefix(64))
    }
  }
  return data
}

@MainActor
private func adjust(_ req: Request, _ items: [Item], _ win: AXNode,
                    target: (String,Double)? = nil, dry: Bool = false,
                    restoring: Bool = false) async throws -> Fields {
  let undo = restoring || req.op == "undoParameter"
  let edit = edits.last
  let matches = items.filter { candidate in
    if let target { return candidate.name == target.0 }
    return undo
      ? edit.map { last in CFEqual(last.control, candidate.node.element) } == true
      : (candidate.name == req.name || candidate.id == req.name)
  }
  guard matches.count == 1, let item = matches.first, item.parameter else {
    throw Failure("Expected one parameter")
  }
  let node = item.node
  guard node.pid == pid, !node.isSecure, label(node) == item.name,
    let raw = node.attr("AXValue") as? NSNumber, raw.doubleValue.isFinite,
    let wanted = undo ? edit?.before : (target?.1 ?? req.value), wanted.isFinite
  else { throw Failure("Numeric AX value required") }
  let current = raw.doubleValue
  let eps = undo ? 0 : (req.tolerance ?? 0.00001)
  guard eps.isFinite, eps >= 0 else { throw Failure("Invalid tolerance") }
  if undo {
    guard let last = edit, CFEqual(win.element, last.window), last.after == current,
      item.name == last.name, last.title == nil || win.string("AXTitle") == last.title else {
      throw Failure("Stale undo")
    }
  }
  var result: Fields = ["id": item.id, "value": current, "confidence": 1]
  if req.op == "verify" {
    result["verified"] = abs(current - wanted) <= eps
    return result
  }
  if abs(current - wanted) <= eps {
    result["changed"] = false
    return result
  }
  guard ["AXSlider", "AXIncrementor"].contains(item.role), node.role == item.role, node.enabled,
    let low = node.attr("AXMinValue") as? NSNumber, let high = node.attr("AXMaxValue") as? NSNumber,
    wanted >= low.doubleValue, wanted <= high.doubleValue, node.isSettable("AXValue"),
    owner.focused?.isSecure != true, CFEqual(try window().element, win.element),
    let owning = node.attr("AXWindow"), CFEqual(owning, win.element),
    !node.isSecure, label(node) == item.name, node.attr("AXValue") as? NSNumber == raw
  else { throw Failure("Parameter not writable, stale or out of range") }
  if dry { return result }
  try checkStop()
  guard node.set("AXValue", NSNumber(value: wanted)) else { throw Failure("AX write rejected") }
  invalidate()
  for _ in 0..<12 {
    try await Task.sleep(nanoseconds: 12_000_000)
    try checkStop()
    guard CFEqual(try window().element, win.element), !node.isSecure, label(node) == item.name
    else { break }
    if let value = node.attr("AXValue") as? NSNumber, abs(value.doubleValue - wanted) <= eps {
      if undo { edits.removeLast() }
      else {
        if target == nil { edits.removeAll() }
        edits.append(LastEdit(window: win.element, control: node.element, title:req.windowTitle, name:item.name,
                              before: current, after: value.doubleValue))
      }
      result["value"] = value
      result["changed"] = true
      return result
    }
  }
  throw Failure("Write sent but unconfirmed. Inspect before retrying")
}

@MainActor
private func restore(_ req: Request, _ win: AXNode) async throws -> Fields {
  let count = edits.count
  guard count > 0 else { throw Failure("Nothing to restore") }
  var result = Fields()
  while !edits.isEmpty {
    result = try await adjust(req, scanAX(win), win, restoring:true)
  }
  result["restored"] = count
  return result
}

@MainActor
private func applyGroup(_ req: Request, _ values: [String:Double], _ win: AXNode) async throws -> Fields {
  guard let title = req.windowTitle, !title.isEmpty, win.string("AXTitle") == title else {
    throw Failure("Expected exact window title")
  }
  let items = try scanAX(win)
  var plan = [(String, Double, Item, Double)]()
  for (name,value) in values.sorted(by: { $0.key < $1.key }) {
    let state = try await adjust(req, items, win, target:(name,value), dry:true)
    guard let item = items.first(where: { $0.name == name }),
          let before = state["value"] as? Double else { throw Failure("Missing target") }
    plan.append((name,value,item,before))
  }
  let previous = edits
  edits.removeAll()
  do {
    for (name,value,item,before) in plan {
      guard win.string("AXTitle") == title,
        (item.node.attr("AXValue") as? NSNumber)?.doubleValue == before
      else { throw Failure("Parameter changed during adjustment") }
      _ = try await adjust(req, [item], win, target:(name,value))
    }
    let final = try scanAX(win)
    for (name,value,item,_) in plan {
      let matches = final.filter { $0.name == name }
      guard win.string("AXTitle") == title, matches.count == 1,
        CFEqual(matches[0].node.element,item.node.element), !item.node.isSecure,
        let actual = item.node.attr("AXValue") as? NSNumber,
        abs(actual.doubleValue-value) <= (req.tolerance ?? 0.00001)
      else { throw Failure("Group verification failed") }
    }
    let count = edits.count
    return ["verified":true,"changed":count]
  } catch {
    if !edits.isEmpty {
      guard win.string("AXTitle") == title, (try? await restore(req,win)) != nil else {
        throw Failure("Rollback incomplete. Inspect remaining changes before retrying")
      }
    }
    edits = previous
    throw error
  }
}

@MainActor
func localBatch(_ steps: [[String]], image: () async throws -> CGImage) async throws -> [Fields] {
  let requests = try steps.map { step -> Request in
    let r = try JSONDecoder().decode(Request.self, from: Data(step[1].utf8))
    guard
      [
        "inspect", "findControl", "verify", "readParameters", "setParameter", "undoParameter",
        "diff",
        "learnWindow", "analyzeRegion", "analyzeAudio",
      ].contains(r.op)
    else { throw Failure("Unknown local operation") }
    if r.map == true || r.query != nil {
      guard r.op == "inspect", r.map == true, r.plugin == nil, r.profile != true else {
        throw Failure("Expected a read-only map query")
      }
    }
    if r.values != nil || r.windowTitle != nil {
      guard r.op == "setParameter", let values = r.values, (1...8).contains(values.count),
        r.name == nil, r.value == nil, r.plugin == nil, r.tolerance == nil,
        values.keys.allSatisfy({ !$0.isEmpty && $0.utf8.count <= 120 })
      else { throw Failure("Expected 1-8 named parameters") }
    }
    if r.playback == true && (r.names == nil || r.fresh == true) {
      throw Failure("Playback requires a named read without fresh")
    }
    if r.profile == true && r.op != "inspect" { throw Failure("Use inspect for profiling") }
    if r.scope != nil || r.names != nil {
      guard (r.op == "readParameters" || r.op == "diff"), r.plugin == nil,
        r.scope == nil || r.scope == "toolbar",
        let names = r.names, (1...16).contains(names.count), r.name == nil,
        Set(names).count == names.count, names.allSatisfy({ !$0.isEmpty && $0.utf8.count <= 120 })
      else { throw Failure("Expected a read-only parameter request with unique names") }
    }
    return r
  }
  guard !requests.contains(where: { $0.op == "analyzeAudio" }) || requests.count == 1
  else { throw Failure("Analyze audio separately") }
  var out = [Fields]()
  // The dispatcher just validated the selected window. Recheck once after a read-only batch.
  let reading = requests.allSatisfy { ($0.op == "readParameters" || $0.op == "diff") && $0.plugin == nil }
  var pending = namedSnapshot
  let readWindow = reading ? selected?.node : nil
  var tree: [Item]?
  var frame: CGImage?
  for r in requests {
    do {
      let start = ProcessInfo.processInfo.systemUptime
      defer { if r.profile != true { stats.record(r.op,start) } }
      try checkStop()
      let win = try readWindow ?? window()
      if r.profile == true { out.append(stats.report()); continue }
      guard let box = win.frame else { throw Failure("Window unavailable") }
      if recentTransport() == true && (r.op == "analyzeRegion" || r.op == "learnWindow" || r.plugin != nil) {
        throw Failure("Visual analysis deferred during Logic transport")
      }
      if r.map == true {
        tree = nil
        let index = try readTree(win,box.size,fresh:r.fresh == true,playback:recentTransport() == true)
        out.append(try mapPage(index.items,r))
        continue
      }
      if let names = r.names {
        let toolbar = r.scope == "toolbar"
        var root = win
        if toolbar {
          let bars = win.children.filter { $0.role == "AXToolbar" && $0.pid == pid }
          guard bars.count == 1 else { throw Failure("Expected one toolbar") }
          root = bars[0]
        }
        tree = nil
        let wanted = Set(names)
        func namedControls(fresh: Bool) throws -> [Item] {
          let index = try readTree(root, box.size, fresh: fresh, named: true, toolbar: toolbar,
                                   playback:r.playback == true || (recentTransport() == true && r.fresh != true))
          let items = index.items.filter { wanted.contains($0.name) && $0.parameter }
          guard items.count == names.count, items.allSatisfy({
            $0.node.pid == pid && !$0.node.isSecure && $0.node.role == $0.role && label($0.node) == $0.name
          }) else {
            trees.removeAll { CFEqual($0.window,root.element) }
            if index.reused { return try namedControls(fresh: true) }
            throw Failure("Layout changed or control unavailable")
          }
          return items
        }
        var values = [String: NSObject]()
        for item in try namedControls(fresh: r.fresh == true) {
          let data = try describe(item, bounds: box, full: false)
          guard values[item.name] == nil, let value = (data["value"] ?? data["display"]) as? NSObject else {
            throw Failure("Ambiguous or unreadable control")
          }
          values[item.name] = value
        }
        if toolbar, target?.bundleIdentifier == "com.apple.logic10",
           let play = (values["Play"] ?? values["Воспроизведение"]) as? NSNumber,
           let record = (values["Record"] ?? values["Запись"]) as? NSNumber {
          observedTransport = (play.boolValue || record.boolValue, ProcessInfo.processInfo.systemUptime)
        }
        if r.op == "diff", r.fresh != true, let prior = pending,
          CFEqual(prior.window, win.element), CFEqual(prior.root, root.element),
          prior.values.keys == values.keys {
          out.append(values.filter { !($0.value.isEqual(prior.values[$0.key])) })
        } else {
          out.append(values)
        }
        pending = NamedSnapshot(window: win.element, root: root.element, values: values)
        continue
      }
      if r.op == "analyzeAudio" {
        let ms = r.ms ?? 2000
        guard (400...10000).contains(ms) else { throw Failure("Expected 400-10000 ms") }
        guard r.reference == nil || ["before", "after"].contains(r.reference!) else {
          throw Failure("Unknown audio reference")
        }
        let file = URL(fileURLWithPath: folder).appendingPathComponent(UUID().uuidString + ".wav")
        defer { try? FileManager.default.removeItem(at: file) }
        let capture = AppAudio()
        _ = try await listen(ms, destination: file, output: capture)
        var metrics = try await Task.detached(priority: .utility) { try measure(file) }.value
        metrics["capture"] = capture.continuity.report
        try checkStop()
        out.append(try compareAudio(metrics, r.reference, win.element))
        continue
      }
      if ["analyzeRegion", "learnWindow"].contains(r.op) || r.plugin != nil {
        if r.op == "analyzeRegion" {
          if frame == nil { frame = try await image() }
          guard let captured = frame else { throw Failure("No selected image") }
          out.append(try await visionRequest(r, win, { captured }))
        } else {
          frame = nil
          out.append(try await visionRequest(r, win, image))
          tree = nil
        }
        continue
      }
      if ["setParameter", "undoParameter"].contains(r.op) {
        clearLocalTree()
        if let values = r.values { out.append(try await applyGroup(r,values,win)) }
        else if r.op == "undoParameter" { out.append(try await restore(r,win)) }
        else { out.append(try await adjust(r, scanAX(win), win)) }
        tree = nil
        frame = nil
        continue
      }
      // Only exact reads may reuse the index after a focus change or sibling removal.
      let exact = r.op == "readParameters" && r.name != nil
      let refresh = r.fresh == true || (!exact && tree != nil &&
        (localTree?.focusChanged == true || localTree?.destroyed.isEmpty == false))
      var reused = tree != nil
      if tree == nil || refresh {
        let index = try readTree(win, box.size, fresh: refresh, named: exact)
        tree = index.items
        reused = index.reused
      }
      let parametersOnly = r.op == "readParameters" || r.op == "diff"
      func matches(_ item: Item) -> Bool {
        if let name = r.name, item.name != name && item.id != name { return false }
        return !parametersOnly || item.parameter
      }
      guard r.op != "findControl" || r.name != nil else { throw Failure("Missing name") }
      let offset = max(0, r.offset ?? 0)
      var filtered = (tree ?? []).filter(matches)
      if let cached = localTree, CFEqual(cached.window,win.element), (filtered.isEmpty && reused) ||
        (!cached.destroyed.isEmpty && filtered.contains { cached.destroyed.contains(CFHash($0.node.element)) }) ||
        filtered.dropFirst(offset).prefix(r.cap).contains(where: {
        $0.node.pid != pid || $0.node.isSecure || $0.node.role != $0.role || label($0.node) != $0.name
      }) {
        tree = try readTree(win, box.size, fresh: true).items
        filtered = (tree ?? []).filter(matches)
      }
      if r.op == "verify" {
        out.append(try await adjust(r, filtered, win))
        continue
      }
      let rows = try filtered.dropFirst(offset).prefix(r.cap).map {
        try describe($0, bounds: box, full: r.op == "inspect" || r.op == "findControl")
      }
      var result: Fields = ["total": filtered.count, "items": rows]
      if r.op == "inspect", let title = win.string("AXTitle") {
        result["window"] = String(title.prefix(120))
      }
      if r.op == "diff" || r.op == "readParameters" {
        let scope = "\(offset):\(r.cap):\(r.name ?? ""):"
        var next = [String: String]()
        var changed = [Fields]()
        for row in rows {
          let key = scope + (row["id"] as! String)
          next[key] = String(
            decoding: try JSONSerialization.data(withJSONObject: row, options: .sortedKeys),
            as: UTF8.self)
          if previousWindow == nil || !CFEqual(previousWindow!, win.element)
            || snapshot[key] != next[key]
          {
            changed.append(row)
          }
        }
        if r.op == "diff" {
          result["items"] = changed
          if let previousWindow, CFEqual(previousWindow, win.element) {
            result["removed"] = snapshot.keys.filter { $0.hasPrefix(scope) && next[$0] == nil }.map
            { String($0.dropFirst(scope.count)) }
          }
        }
        previousWindow = win.element
        snapshot = next
      }
      out.append(result)
    } catch let error as Failure { throw Failure("Local step \(out.count+1): \(error.message)") }
  }
  if let readWindow, !CFEqual(try window().element, readWindow.element) {
    throw Failure("Window changed during batch")
  }
  // Only advance the baseline when the caller can receive the entire batch.
  namedSnapshot = pending
  return out
}
