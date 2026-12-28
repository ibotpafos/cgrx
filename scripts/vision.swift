import Accelerate
import AppKit
import CryptoKit
import FreefallClient
import Vision

private func rect(_ a: [Int]?, _ img: CGImage) throws -> CGRect {
  let v = a ?? [0, 0, img.width, img.height]
  guard v.count == 4, v.allSatisfy({ (0...16384).contains($0) }),
    v[2] >= 6, v[3] >= 6, v[0] + v[2] <= img.width, v[1] + v[3] <= img.height,
    v[2] * v[3] <= 12_000_000
  else { throw Failure("Invalid or oversized region") }
  return CGRect(x: v[0], y: v[1], width: v[2], height: v[3])
}

private func box(_ r: CGRect) -> [Int] {
  [Int(r.minX), Int(r.minY), Int(r.width), Int(r.height)]
}

private struct Raster {
  let w, h: Int
  var pixels: [UInt8]
  init(_ image: CGImage) throws {
    w = image.width
    h = image.height
    guard
      let ctx = CGContext(
        data: nil, width: w, height: h, bitsPerComponent: 8, bytesPerRow: w * 4,
        space: CGColorSpaceCreateDeviceRGB(), bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue),
      let pointer = ctx.data
    else { throw Failure("Region allocation failed") }
    ctx.draw(image, in: CGRect(x: 0, y: 0, width: w, height: h))
    pixels = Array(
      UnsafeBufferPointer(start: pointer.assumingMemoryBound(to: UInt8.self), count: w * h * 4))
  }
  func light(_ x: Int, _ y: Int) -> Double {
    let i = (y * w + x) * 4
    return Double(Int(pixels[i]) + Int(pixels[i + 1]) + Int(pixels[i + 2])) / 3
  }
  func chroma(_ x: Int, _ y: Int) -> Int {
    let i = (y * w + x) * 4
    let r = pixels[i]
    let g = pixels[i + 1]
    let b = pixels[i + 2]
    return Int(max(r, g, b) - min(r, g, b))
  }
  func changes(_ old: Raster?) -> CGRect {
    guard let old, old.w == w, old.h == h else { return CGRect(x: 0, y: 0, width: w, height: h) }
    var x0 = w
    var y0 = h
    var x1 = -1
    var y1 = -1
    pixels.withUnsafeBytes { a in
      old.pixels.withUnsafeBytes { b in
        for y in 0..<h {
          let i = y * w * 4
          if memcmp(a.baseAddress! + i, b.baseAddress! + i, w * 4) == 0 { continue }
          for x in 0..<w {
            let j = i + x * 4
            if a[j] != b[j] || a[j + 1] != b[j + 1] || a[j + 2] != b[j + 2] {
              x0 = min(x0, x)
              x1 = max(x1, x)
              y0 = min(y0, y)
              y1 = max(y1, y)
            }
          }
        }
      }
    }
    if x1 < 0 { return .null }
    return CGRect(x: x0, y: y0, width: x1 - x0 + 1, height: y1 - y0 + 1)
  }
  // Geometric estimates on a tightly cropped control, never used as a write target.
  func feature(_ kind: String) throws -> Fields {
    var scores = [Double]()
    switch kind {
    case "knob":
      for angle in stride(from: 0, to: 360, by: 3) {
        let a = Double(angle) * Double.pi / 180
        var score = 0.0
        for d in 18...43 {
          let r = Double(min(w, h) * d) / 100
          let x = Int(Double(w) / 2 + sin(a) * r)
          let y = Int(Double(h) / 2 - cos(a) * r)
          score += light(x, y) / 26
        }
        scores.append(score)
      }
    case "fader", "switch":
      let vertical = h >= w
      for i in 0..<(vertical ? h : w) {
        let n = vertical ? w : h
        var sum = 0.0
        for j in 0..<n { sum += vertical ? light(j, i) : light(i, j) }
        scores.append(sum / Double(n))
      }
    case "button", "indicator":
      var lit = 0
      for y in 0..<h {
        for x in 0..<w {
          if chroma(x, y) > 75 || light(x, y) > 200 { lit += 1 }
        }
      }
      let fraction = Double(lit) / Double(w * h)
      return [
        "lit": fraction > 0.35, "fraction": fraction,
        "confidence": min(0.85, abs(fraction - 0.35) * 2),
      ]
    case "eq":
      var curve = [Int]()
      for i in 0..<min(w, 32) {
        let x = w * i / min(w, 32)
        var best = 50
        var pos = -1
        for y in 0..<h {
          let c = chroma(x, y)
          if c > best {
            best = c
            pos = y
          }
        }
        curve.append(pos)
      }
      return [
        "y": curve,
        "confidence": 0.65 * Double(curve.filter { $0 >= 0 }.count) / Double(curve.count),
      ]
    default: throw Failure("Unknown visual control type")
    }
    let avg = vDSP.mean(scores)
    let contrast = scores.map { abs($0 - avg) }
    let best = contrast.max() ?? 0
    let index = contrast.firstIndex(of: best) ?? 0
    let rival =
      contrast.indices.filter {
        let d = abs($0 - index)
        return min(d, kind == "knob" ? contrast.count - d : d) > max(2, contrast.count / 10)
      }.map { contrast[$0] }.max() ?? 0
    return [
      kind == "knob" ? "degrees" : "position": kind == "knob"
        ? Double(index * 3) : Double(index) / Double(scores.count - 1),
      "confidence": min(0.9, max(0, (best - rival) / 64)),
    ]
  }
}

private struct Word {
  let text: String
  let confidence: Float
  let bounds: CGRect
  var fields: Fields {
    var result: Fields = [
      "text": text, "confidence": Double(Int(confidence * 100)) / 100, "box": box(bounds),
    ]
    let numbers = measurements(text)
    if !numbers.isEmpty { result["measurements"] = numbers }
    return result
  }
}

private let pattern = try! NSRegularExpression(
  pattern:
    #"(?i)(?<![\w.])([+-]?\d+(?:[.,]\d+)?)\s*(kHz|Hz|dBTP|dBFS|dB|LUFS|LU|ms|µs|s|%|oct|st|BPM|cent[s]?)?(?!\w)"#
)
private func measurements(_ text: String) -> [Fields] {
  // Vision may split the percent glyph into two circles and a slash.
  let normalized = text.replacingOccurrences(of: "−", with: "-")
    .replacingOccurrences(of: #"(?<=\d)[0Oo]/[0Oo](?!\w)"#, with: "%", options: .regularExpression)
  let string = normalized as NSString
  return pattern.matches(in: string as String, range: NSRange(location: 0, length: string.length))
    .compactMap { m in
      guard
        let number = Double(
          string.substring(with: m.range(at: 1)).replacingOccurrences(of: ",", with: ".")),
        number.isFinite
      else { return nil }
      var result: Fields = [
        "value": number,
        "unit": m.range(at: 2).location == NSNotFound ? "" : string.substring(with: m.range(at: 2)),
      ]
      if normalized != text.replacingOccurrences(of: "−", with: "-") { result["inferred"] = true }
      return result
    }
}

private func recognize(_ img: CGImage, _ area: CGRect, zoom: Int = 1) throws -> [Word] {
  guard let crop = img.cropping(to: area) else { throw Failure("Invalid OCR crop") }
  var source = crop
  if zoom > 1, crop.width * crop.height <= 1_000_000,
    let context = CGContext(
      data: nil, width: crop.width * zoom, height: crop.height * zoom, bitsPerComponent: 8,
      bytesPerRow: 0, space: CGColorSpaceCreateDeviceRGB(),
      bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue)
  {
    context.interpolationQuality = .high
    context.draw(crop, in: CGRect(x: 0, y: 0, width: context.width, height: context.height))
    source = context.makeImage() ?? crop
  }
  let request = VNRecognizeTextRequest()
  // The accurate recognizer can exceed the worker deadline compiling its model.
  request.recognitionLevel = .fast
  request.usesLanguageCorrection = false
  request.recognitionLanguages = ["en-US"]
  request.minimumTextHeight = 0.005
  request.preferBackgroundProcessing = true
  try VNImageRequestHandler(cgImage: source, options: [:]).perform([request])
  return (request.results ?? []).prefix(512).compactMap { observation in
    guard let candidate = observation.topCandidates(1).first else { return nil }
    let b = observation.boundingBox
    let region = CGRect(
      x: area.minX + b.minX * area.width, y: area.minY + (1 - b.maxY) * area.height,
      width: b.width * area.width, height: b.height * area.height
    ).integral
    return Word(
      text: String(candidate.string.prefix(120)), confidence: candidate.confidence, bounds: region)
  }
}

private struct LastRegion {
  let key: String
  let pixels: Raster
  let words: [Word]
}
private var cacheRegion: LastRegion?

private func analyze(_ req: Request, _ img: CGImage, _ key: String) async throws -> Fields {
  let area = try rect(req.region, img)
  guard let crop = img.cropping(to: area) else { throw Failure("Missing region") }
  let cacheKey = key + "\(area):\(req.kind ?? "ocr")"
  let old = cacheRegion?.key == cacheKey ? cacheRegion : nil
  let pixels = try Raster(crop)
  let change = pixels.changes(old?.pixels)
  var words = old?.words ?? []
  var result: Fields = ["changed": !change.isNull, "region": box(area)]
  if change.isNull && req.delta == true { return result }
  if let kind = req.kind, kind != "ocr" {
    result["feature"] = try pixels.feature(kind)
  } else {
    if !change.isNull {
      var dirty = change.offsetBy(dx: area.minX, dy: area.minY).insetBy(dx: -32, dy: -16)
        .intersection(area)
      for word in words where dirty.intersects(word.bounds) {
        dirty = dirty.union(word.bounds).intersection(area)
      }
      words.removeAll { $0.bounds.intersects(dirty) }
      let scan = dirty
      words += try await Task.detached(priority: .utility) { try recognize(img, scan, zoom: 2) }
        .value
      result["scanned"] = box(dirty)
    }
    let dirty = change.offsetBy(dx: area.minX, dy: area.minY)
    let filtered = words.filter {
      (req.delta != true || $0.bounds.intersects(dirty))
        && (req.name == nil || $0.text.localizedCaseInsensitiveContains(req.name!))
    }
    result["total"] = filtered.count
    result["items"] = filtered.dropFirst(max(0, req.offset ?? 0)).prefix(req.cap).map { $0.fields }
  }
  cacheRegion = LastRegion(key: cacheKey, pixels: pixels, words: Array(words.prefix(512)))
  return result
}

private struct Profile: Codable {
  let area, anchor: [Int]
  let signature: Data
  let kind: String
  let points: [[Double]]
  let unit: String
  var slope: Double? {
    guard points.count >= 3, Set(points.map { $0[0] }).count == points.count else { return nil }
    let dx = points.last![0] - points[0][0]
    let dy = points.last![1] - points[0][1]
    guard abs(dx) > 1, abs(dy) > 0.00001 else { return nil }
    let m = dy / dx
    for p in points where abs(points[0][1] + m * (p[0] - points[0][0]) - p[1]) > abs(dy) * 0.02 {
      return nil
    }
    return m
  }
}

private func readNumber(_ image: CGImage, _ area: CGRect) async throws -> (Double, String, Float) {
  let words = try await Task.detached(priority: .utility) { try recognize(image, area, zoom: 2) }
    .value
  let matches = words.flatMap { word in measurements(word.text).map { ($0, word.confidence) } }
  guard matches.count == 1, matches[0].0["inferred"] == nil, matches[0].1 >= 0.5,
    let n = matches[0].0["value"] as? Double,
    let unit = matches[0].0["unit"] as? String
  else { throw Failure("Expected one reliable numeric readout") }
  guard area.width * area.height < 500_000 else { throw Failure("Use a smaller numeric readout") }
  let check = try await Task.detached(priority: .utility) { try recognize(image, area, zoom: 3) }
    .value
  let confirm = check.flatMap { measurements($0.text) }
  guard confirm.count == 1, confirm[0]["inferred"] == nil, confirm[0]["value"] as? Double == n,
    confirm[0]["unit"] as? String == unit
  else { throw Failure("OCR scales disagree") }
  return (n, unit, matches[0].1)
}

@MainActor
func visionRequest(_ r: Request, _ win: AXNode, _ capture: () async throws -> CGImage) async throws
  -> Fields
{
  guard let selected, let frame = win.frame else { throw Failure("Select window first") }
  let title = win.string("AXTitle") ?? ""
  let screen = NSScreen.screens.first {
    NSMouseInRect(
      CGPoint(x: frame.midX, y: CGDisplayBounds(CGMainDisplayID()).height - frame.midY), $0.frame,
      false)
  }
  let key = "\(selected.id):\(title):\(screen?.backingScaleFactor ?? 1)"
  let img = try await capture()
  guard img.width == Int(frame.width), img.height == Int(frame.height) else {
    throw Failure("Capture scale changed")
  }
  if r.op == "analyzeRegion" {
    let reply = try await analyze(r, img, key)
    try checkStop()
    return reply
  }
  guard let plugin = r.plugin, !plugin.isEmpty, let version = r.version, !version.isEmpty,
    let name = r.name, !name.isEmpty, let scale = r.scale, scale > 0,
    let screen, !title.isEmpty
  else { throw Failure("Expected plugin, version, scale, name and titled window") }
  let scope = try JSONEncoder().encode([
    plugin, version, name, String(scale), title, String(Double(screen.backingScaleFactor)),
  ])
  let hash = SHA256.hash(data: scope).map { String(format: "%02x", $0) }.joined()
  let dir = try targetFolder(win).appendingPathComponent(".profiles")
  let url = dir.appendingPathComponent(hash)
  if r.op == "learnWindow" {
    guard let region = r.region, let anchor = r.anchor, anchor.count == 2, let kind = r.kind,
      ["knob", "fader", "button", "switch", "indicator", "eq", "ocr"].contains(kind)
    else { throw Failure("Specify kind, region and stable anchor [x,y]") }
    let area = try rect(region, img)
    let digest = try fingerprint(img, x: anchor[0], y: anchor[1])
    var points = r.samples ?? []
    guard points.count <= 16,
      points.allSatisfy({ $0.count == 2 && abs($0[0]) <= 2000 && abs($0[1]) < 1e9 })
    else { throw Failure("Expected [upward pixels,value] calibration pairs") }
    var unit = ""
    if !points.isEmpty || r.movement != nil {
      let number = try await readNumber(img, area)
      unit = number.1
      if let movement = r.movement {
        guard abs(movement) <= 2000, r.samples == nil else {
          throw Failure("Expected one absolute displacement")
        }
        if FileManager.default.fileExists(atPath: url.path) {
          let old = try JSONDecoder().decode(Profile.self, from: Data(contentsOf: url))
          guard old.area == region, old.anchor == anchor, old.kind == kind,
            old.signature == digest, old.unit == unit
          else { throw Failure("Calibration target changed") }
          points = old.points.filter { $0[0] != movement }
        }
        points.append([movement, number.0])
        guard points.count <= 16 else { throw Failure("Too many calibration points") }
      }
      guard points.contains(where: { abs($0[1] - number.0) < 0.0001 }) else {
        throw Failure("Readout does not match calibration")
      }
      points.sort { $0[0] < $1[0] }
    }
    let profile = Profile(
      area: region, anchor: anchor, signature: digest, kind: kind, points: points, unit: unit)
    guard points.isEmpty || (r.movement != nil && points.count < 3) || profile.slope != nil
    else { throw Failure("Need three consistent linear samples") }
    try checkStop()
    try FileManager.default.createDirectory(
      at: dir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
    try JSONEncoder().encode(profile).write(to: url, options: .atomic)
    try FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: url.path)
    var reply: Fields = ["learned": true, "name": name, "samples": points.count]
    reply["perPixel"] = profile.slope
    return reply
  }
  guard let data = try? Data(contentsOf: url),
    let profile = try? JSONDecoder().decode(Profile.self, from: data),
    profile.anchor.count == 2, profile.points.allSatisfy({ $0.count == 2 }),
    try fingerprint(img, x: profile.anchor[0], y: profile.anchor[1]) == profile.signature
  else { throw Failure("Profile missing or changed") }
  let area = try rect(profile.area, img)
  if profile.points.isEmpty && profile.kind != "ocr" {
    guard r.op == "readParameters", let crop = img.cropping(to: area) else {
      throw Failure("Uncalibrated profile is read-only")
    }
    return try Raster(crop).feature(profile.kind)
  }
  let number = try await readNumber(img, area)
  guard profile.points.isEmpty || profile.unit == number.1 else {
    throw Failure("Calibrated unit changed")
  }
  var result: Fields = ["name": name, "value": number.0, "unit": number.1, "confidence": number.2]
  if r.op == "readParameters" { return result }
  let tolerance = r.tolerance ?? 0.001
  guard let value = r.value, tolerance >= 0 else { throw Failure("Expected target value") }
  if r.op == "verify" {
    result["verified"] = abs(number.0 - value) <= tolerance
    return result
  }
  guard r.op == "setParameter", let m = profile.slope, profile.unit == number.1,
    ["knob", "fader"].contains(profile.kind), number.2 >= 0.9,
    profile.points.map({ $0[1] }).min()! <= value, value <= profile.points.map({ $0[1] }).max()!,
    abs((value - number.0) / m) <= 120
  else { throw Failure("Unsafe or uncalibrated adjustment") }
  if abs(number.0 - value) <= tolerance {
    result["changed"] = false
    return result
  }
  let pixels = Int(((value - number.0) / m).rounded())
  let pair = profile.anchor
  let fresh = try await capture()
  let verified = try await readNumber(fresh, area)
  guard pixels != 0, verified.0 == number.0, verified.1 == number.1, verified.2 >= 0.9,
    CFEqual(try window().element, win.element), win.string("AXTitle") == title, win.frame == frame,
    owner.focused?.isSecure != true, win.attr("AXFocused") as? Bool == true,
    try fingerprint(fresh, x: pair[0], y: pair[1]) == profile.signature
  else { throw Failure("Drag target unavailable or changed") }
  try checkStop()
  _ = try await coordinateAction(
    ["drag", String(pair[0]), String(pair[1]), String(pair[0]), String(pair[1] - pixels)], win: win,
    speed: "instant")
  try await Task.sleep(nanoseconds: 120_000_000)
  try checkStop()
  let after = try await readNumber(capture(), area)
  guard after.1 == number.1, abs(after.0 - value) <= tolerance else {
    throw Failure("Drag unconfirmed. Do not retry")
  }
  result["value"] = after.0
  result["confidence"] = after.2
  result["changed"] = true
  return result
}
