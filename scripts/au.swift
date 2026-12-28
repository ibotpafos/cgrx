import AVFoundation

typealias Fields = [String: Any]
struct Failure: Error, CustomStringConvertible {
  let description: String
  init(_ message: String) { description = message }
}

private struct Edit: Decodable {
  let address: UInt64
  let value: Float
  let frame: Int?
}

private struct Request: Decodable {
  let effect, input, reference, output: String?
  let edits, automation: [Edit]?
}

private typealias Change = (parameter: AUParameter, edit: Edit)

private func validate(_ edits: [Edit], tree: AUParameterTree, length: Int? = nil) throws -> [Change]
{
  guard edits.count <= 4096 else { throw Failure("Too many changes") }
  var seen = Set<UInt64>()
  var previous = -1
  return try edits.map { e in
    guard let p = tree.parameter(withAddress: e.address),
      p.flags.contains([.flag_IsReadable, .flag_IsWritable]),
      e.value.isFinite, e.value >= p.minValue, e.value <= p.maxValue
    else { throw Failure("Unknown, inaccessible or out-of-range parameter \(e.address)") }
    if let length {
      guard let frame = e.frame, frame >= previous, frame >= 0, frame < length,
        !p.flags.contains(.flag_NonRealTime)
      else { throw Failure("Invalid frame order, offset or non-realtime parameter") }
      if frame != previous { seen.removeAll() }
      previous = frame
    } else if e.frame != nil {
      throw Failure("Frames belong in automation")
    }
    guard seen.insert(e.address).inserted else { throw Failure("Duplicate parameter \(e.address)") }
    return (p, e)
  }
}

private func apply(_ changes: [Change]) throws {
  for (p, e) in changes { p.value = e.value }
  try verify(changes)
}

private func verify(_ changes: [Change]) throws {
  for (p, e) in changes {
    guard abs(p.value - e.value) <= max(1e-6, e.value.ulp * 8) else {
      throw Failure("Readback mismatch for \(e.address): \(p.value) vs \(e.value)")
    }
  }
}

private func report(_ tree: AUParameterTree) -> Fields {
  var snapshot = [Fields]()
  let parameters = tree.allParameters.map { p -> Fields in
    var item: Fields = [
      "address": p.address, "name": p.displayName, "identifier": p.identifier,
      "min": p.minValue, "max": p.maxValue, "unit": p.unit.rawValue,
      "writable": p.flags.contains(.flag_IsWritable),
      "nonRealtime": p.flags.contains(.flag_NonRealTime),
    ]
    if p.flags.contains(.flag_IsReadable) {
      let value = p.value
      item["value"] = value
      if p.flags.contains(.flag_IsWritable), value >= p.minValue, value <= p.maxValue {
        snapshot.append(["address": p.address, "value": value])
      }
    }
    return item
  }
  return ["parameters": parameters, "snapshot": snapshot]
}

private func render(_ unit: AVAudioUnit, _ clip: StereoSamples, _ events: [Change], to url: URL)
  throws
{
  let format = AVAudioFormat(standardFormatWithSampleRate: 48000, channels: 2)!
  let engine = AVAudioEngine()
  let player = AVAudioPlayerNode()
  try engine.enableManualRenderingMode(.offline, format: format, maximumFrameCount: 512)
  engine.attach(player)
  engine.attach(unit)
  engine.connect(player, to: unit, format: format)
  engine.connect(unit, to: engine.mainMixerNode, format: format)
  let length = UInt32(clip.0.count)
  guard let buffer = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: 512),
    let source = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: length),
    let samples = source.floatChannelData
  else { throw Failure("Cannot allocate render buffer") }
  source.frameLength = length
  for i in clip.0.indices {
    samples[0][i] = Float(clip.0[i])
    samples[1][i] = Float(clip.1[i])
  }
  var settings = format.settings
  settings[AVLinearPCMIsNonInterleaved] = false
  let file = try AVAudioFile(forWriting: url, settings: settings)
  player.scheduleBuffer(source)
  try engine.start()
  defer { engine.stop() }
  player.play()
  var index = 0
  var frame = 0
  while frame < clip.0.count {
    let start = index
    while index < events.count && events[index].edit.frame == frame { index += 1 }
    if index > start { try apply(Array(events[start..<index])) }
    let next = index < events.count ? events[index].edit.frame! : clip.0.count
    let count = UInt32(min(512, next - frame))
    guard try engine.renderOffline(count, to: buffer) == .success, buffer.frameLength == count
    else { throw Failure("Incomplete offline render") }
    try file.write(from: buffer)
    frame += Int(buffer.frameLength)
  }
}

private func execute(_ request: Request) throws -> Fields {
  let edits = request.edits ?? []
  let automation = request.automation ?? []
  let input = request.input.map { URL(fileURLWithPath: $0) }
  guard request.effect != nil || (edits.isEmpty && automation.isEmpty && request.output == nil)
  else { throw Failure("Specify an effect") }
  if let input, request.effect == nil {
    if let ref = request.reference { return try analyzePair(input, URL(fileURLWithPath: ref)) }
    return try measure(input)
  }
  guard request.reference == nil, (input == nil) == (request.output == nil),
    input != nil || automation.isEmpty
  else { throw Failure("Expected input and output for render") }
  let effects = AVAudioUnitComponentManager.shared().components(
    matching: AudioComponentDescription()
  ).filter {
    let type = $0.audioComponentDescription.componentType
    return type == kAudioUnitType_Effect || type == kAudioUnitType_MusicEffect
  }
  guard let name = request.effect else {
    return ["effects": effects.map { ["name": $0.name, "version": $0.versionString] }]
  }
  let matches = effects.filter { $0.name == name }
  guard matches.count == 1 else { throw Failure("Expected one exact effect name") }
  var loaded: Result<AVAudioUnit, Error>?
  AVAudioUnit.instantiate(with: matches[0].audioComponentDescription, options: [.loadInProcess]) {
    unit, error in
    DispatchQueue.main.async {
      if let unit {
        loaded = .success(unit)
      } else {
        loaded = .failure(error ?? Failure("Cannot load effect"))
      }
    }
  }
  let deadline = Date().addingTimeInterval(15)
  while loaded == nil && Date() < deadline {
    RunLoop.main.run(until: Date().addingTimeInterval(0.01))
  }
  guard let loaded else { throw Failure("Effect load timeout") }
  let unit = try loaded.get()
  let au = unit.auAudioUnit
  guard let tree = au.parameterTree else { throw Failure("No parameter tree") }
  let changes = try validate(edits, tree: tree)
  let clip = try input.map(readClip)
  let events = try validate(automation, tree: tree, length: clip?.0.count)
  let final = Array(
    Dictionary(
      (changes + events).map { ($0.edit.address, $0) },
      uniquingKeysWith: { _, last in last }
    ).values)
  let original = final.isEmpty ? nil : au.fullState
  let restore: [Change] = final.map {
    ($0.parameter, Edit(address: $0.edit.address, value: $0.parameter.value, frame: nil))
  }
  do {
    try apply(changes)
    var result: Fields = ["effect": name, "version": matches[0].versionString]
    if let clip, let path = request.output {
      let out = URL(fileURLWithPath: path)
      guard out.pathExtension.lowercased() == "wav", !FileManager.default.fileExists(atPath: path),
        au.inputBusses.count > 0, au.outputBusses.count > 0
      else { throw Failure("Need a new .wav path and effect with audio I/O") }
      let tmp = FileManager.default.temporaryDirectory.appendingPathComponent(
        UUID().uuidString + ".wav")
      defer { try? FileManager.default.removeItem(at: tmp) }
      try render(unit, clip, events, to: tmp)
      try verify(final)
      let wet = try readClip(tmp)
      guard wet.0.count == clip.0.count else { throw Failure("Incomplete render") }
      result["frames"] = wet.0.count
      result.merge(report(tree)) { _, new in new }
      guard JSONSerialization.isValidJSONObject(result) else { throw Failure("Invalid AU values") }
      try Data(contentsOf: tmp).write(to: out, options: .withoutOverwriting)
    } else {
      result.merge(report(tree)) { _, new in new }
    }
    return result
  } catch {
    if let original { au.fullState = original }
    do { try apply(restore) } catch {
      throw Failure("Rollback verification failed, instance discarded: \(error)")
    }
    throw Failure("\(error), rollback verified, instance discarded")
  }
}

@main struct OfflineAU {
  static func main() {
    // Some in-process Audio Units print diagnostics to stdout during initialization.
    let fd = dup(STDOUT_FILENO)
    guard fd >= 0, dup2(STDERR_FILENO, STDOUT_FILENO) >= 0 else { exit(1) }
    let reply = FileHandle(fileDescriptor: fd, closeOnDealloc: true)
    do {
      var data = Data()
      while data.count <= 1_048_576,
        let chunk = try FileHandle.standardInput.read(upToCount: 1_048_577 - data.count)
      {
        data.append(chunk)
      }
      guard data.count <= 1_048_576 else { throw Failure("Request too large") }
      let request = try JSONDecoder().decode(Request.self, from: data)
      let result = try execute(request)
      reply.write(try JSONSerialization.data(withJSONObject: result))
    } catch {
      reply.write(
        try! JSONSerialization.data(withJSONObject: ["error": "\(error)"]))
      exit(1)
    }
  }
}
