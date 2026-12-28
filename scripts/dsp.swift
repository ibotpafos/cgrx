import AVFoundation
import Accelerate
import ApplicationServices

// ScreenCaptureKit timestamps describe the captured stream, not the hardware render callback.
struct AudioContinuity {
  private var end: Double?
  private(set) var gaps = 0, missingFrames = 0, overlaps = 0, blocks = 0, invalid = 0
  mutating func add(start: Double, frames: Int) {
    blocks += 1
    guard start.isFinite else { invalid += 1; end = nil; return }
    if let end {
      let delta = ((start - end) * 48000).rounded()
      if abs(delta) > 48_000_000 { invalid += 1 }
      else if delta > 1 { gaps += 1; missingFrames += Int(delta) }
      else if delta < -1 { overlaps += 1 }
    }
    end = start + Double(frames) / 48000
  }
  var report: Fields {
    ["blocks":blocks, "gaps":gaps, "missingFrames":missingFrames, "overlaps":overlaps, "invalid":invalid]
  }
}

private func db(_ power: Double) -> Double { 10 * log10(max(power, 1e-14)) }
private func rounded(_ value: Double) -> Double { (value * 100).rounded() / 100 }
private func energy(_ x: [Double]) -> Double { vDSP.sumOfSquares(x) / Double(x.count) }

// 48 kHz stereo only, supplied by the existing app capture pipeline.
private func weighted(_ signal: [Double]) -> [Double] {
  var x = signal
  for b in [
    [1.53512485958697, -2.69169618940638, 1.19839281085285, -1.69065929318241, 0.73248077421585],
    [1.0, -2.0, 1.0, -1.99004745483398, 0.99007225036621],
  ] {
    var z1 = 0.0
    var z2 = 0.0
    for i in x.indices {
      let input = x[i]
      let y = b[0] * input + z1
      z1 = b[1] * input - b[3] * y + z2
      z2 = b[2] * input - b[4] * y
      x[i] = y
    }
  }
  return x
}

private func loudness(_ l: [Double], _ r: [Double]) -> Fields {
  let a = weighted(l)
  let b = weighted(r)
  var blocks = [Double]()
  for start in stride(from: 0, through: l.count - 4800, by: 4800) {
    var sum = 0.0
    for i in start..<(start + 4800) { sum += a[i] * a[i] + b[i] * b[i] }
    blocks.append(sum / 4800)
  }
  guard blocks.count >= 4 else { return [:] }
  let windows = (3..<blocks.count).map { blocks[$0 - 3...$0].reduce(0, +) / 4 }
  let valid = windows.filter { db($0) - 0.691 >= -70 }
  guard !valid.isEmpty else { return [:] }
  let gate = vDSP.mean(valid) / 10
  let gated = valid.filter { $0 >= gate }
  var out: Fields = ["lufs": rounded(db(vDSP.mean(gated)) - 0.691)]
  let levels = windows.map { db($0) - 0.691 }.sorted()
  out["dynamicDB"] = rounded(
    levels[Int(Double(levels.count - 1) * 0.95)] - levels[levels.count / 10])
  return out
}

// Three fractional phases plus the original samples. Hann-windowed sinc, 32 taps per phase.
private func truePeak(_ x: [Double]) -> Double {
  var best = vDSP.maximumMagnitude(x)
  let padded = [Double](repeating: 0, count: 15) + x + [Double](repeating: 0, count: 16)
  var y = [Double](repeating: 0, count: x.count)
  for phase in 1...3 {
    var taps = (-15...16).map { k -> Double in
      let a = Double.pi * (Double(k) - Double(phase) / 4)
      return sin(a) / a * (0.5 + 0.5 * cos(a / 16))
    }
    let norm = taps.reduce(0, +)
    for i in taps.indices { taps[i] /= norm }
    vDSP_desampD(padded, 1, taps, &y, vDSP_Length(x.count), 32)
    best = max(best, vDSP.maximumMagnitude(y))
  }
  return best
}

private func pitch(_ signal: [Double]) -> Fields {
  let n = 4096
  var best = 0
  var power = 0.0
  for start in stride(from: 0, through: signal.count - n, by: n) {
    let p = signal[start..<start + n].reduce(0) { $0 + $1 * $1 }
    if p > power {
      best = start
      power = p
    }
  }
  guard power > 1e-6 else { return [:] }
  var x = Array(signal[best..<best + n])
  let mean = vDSP.mean(x)
  for i in x.indices { x[i] -= mean }
  var scores = [Double](repeating: 0, count: 802)
  x.withUnsafeBufferPointer { ptr in
    let p = ptr.baseAddress!
    for lag in 30...801 {
      var dot = 0.0
      var left = 0.0
      var right = 0.0
      let length = vDSP_Length(n - lag)
      vDSP_dotprD(p, 1, p + lag, 1, &dot, length)
      vDSP_svesqD(p, 1, &left, length)
      vDSP_svesqD(p + lag, 1, &right, length)
      scores[lag] = dot / sqrt(max(1e-20, left * right))
    }
  }
  let threshold = max(0.65, vDSP.maximum(scores) * 0.93)
  for i in 31...800
  where scores[i] >= threshold && scores[i] > scores[i - 1] && scores[i] >= scores[i + 1] {
    let delta =
      0.5 * (scores[i - 1] - scores[i + 1]) / (scores[i - 1] - 2 * scores[i] + scores[i + 1])
    return ["pitchHz": rounded(48000 / (Double(i) + delta)), "pitchConfidence": rounded(scores[i])]
  }
  return [:]
}

private func spectrum(_ l: [Double], _ r: [Double], frames: (([Double]) -> Void)?) throws -> Fields {
  let n = 4096
  let half = n / 2
  guard let setup = vDSP_create_fftsetupD(12, FFTRadix(kFFTRadix2)) else {
    throw Failure("FFT unavailable")
  }
  defer { vDSP_destroy_fftsetupD(setup) }
  var sum = [Double](repeating: 0, count: half)
  var re = sum
  var im = sum
  var power = sum
  var window = [Double](repeating: 0, count: n)
  vDSP_hann_windowD(&window, vDSP_Length(n), Int32(vDSP_HANN_DENORM))
  for start in stride(from: 0, through: l.count - n, by: half) {
    var stereo = [Double]()
    for channel in [l, r] {
      for j in 0..<half {
        re[j] = channel[start + 2 * j] * window[2 * j]
        im[j] = channel[start + 2 * j + 1] * window[2 * j + 1]
      }
      re.withUnsafeMutableBufferPointer { real in
        im.withUnsafeMutableBufferPointer { imag in
          var z = DSPDoubleSplitComplex(realp: real.baseAddress!, imagp: imag.baseAddress!)
          vDSP_fft_zripD(setup, &z, 1, 12, FFTDirection(FFT_FORWARD))
          vDSP_zvmagsD(&z, 1, &power, 1, vDSP_Length(half))
        }
      }
      vDSP_vaddD(power, 1, sum, 1, &sum, 1, vDSP_Length(half))
      if frames != nil {
        stereo = stereo.isEmpty ? power : vDSP.add(stereo, power)
      }
    }
    frames?(stereo)
  }
  let hz = 48000.0 / Double(n)
  func band(_ lo: Int, _ hi: Int) -> Double {
    sum[Int(ceil(Double(lo) / hz))..<Int(ceil(Double(hi) / hz))].reduce(0, +)
  }
  let total = band(20, 20000)
  guard total > 1e-12 else { return [:] }
  let edges = [20, 80, 250, 1000, 4000, 8000, 20000]
  var output: Fields = [
    "bandsDB": zip(edges, edges.dropFirst()).map { rounded(db(band($0, $1) / total)) },
    "sibilanceDB": rounded(db(band(5000, 10000) / total)),
  ]
  var peaks = [Int]()
  var envelope = [Double](repeating: 0, count: half)
  for i in 12..<1700 {
    let local = sum[(i - 10)...(i + 10)].reduce(0, +)
    envelope[i] = local
    if sum[i] > 0.0001 * total && sum[i] > sum[i - 1] && sum[i] > sum[i + 1] && sum[i] * 5 > local {
      peaks.append(i)
    }
  }
  output["resonanceHz"] = peaks.sorted { sum[$0] > sum[$1] }.prefix(5).map {
    Int((Double($0) * hz).rounded())
  }
  var formants = [Int]()
  for i in 20..<420
  where envelope[i] > total * 0.005 && envelope[i] > envelope[i - 1]
    && envelope[i] >= envelope[i + 1]
  {
    if i - (formants.last ?? -100) > 24 { formants.append(i) }
  }
  if formants.count >= 2 {
    output["formantCandidatesHz"] = formants.prefix(3).map { Int(Double($0) * hz) }
  }
  return output
}

typealias StereoSamples = ([Double], [Double])

func readClip(_ url: URL) throws -> StereoSamples {
  let file = try AVAudioFile(forReading: url)
  let format = file.processingFormat
  guard format.sampleRate == 48000, format.channelCount == 2, (4096...528000).contains(file.length),
    let buffer = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: AVAudioFrameCount(file.length))
  else { throw Failure("Expected short 48 kHz stereo capture") }
  try file.read(into: buffer)
  guard let samples = buffer.floatChannelData, buffer.frameLength >= 4096 else {
    throw Failure("Missing samples")
  }
  let count = Int(buffer.frameLength)
  let l = UnsafeBufferPointer(start: samples[0], count: count).map(Double.init)
  let r = UnsafeBufferPointer(start: samples[1], count: count).map(Double.init)
  guard l.allSatisfy({ $0.isFinite }), r.allSatisfy({ $0.isFinite }) else {
    throw Failure("Invalid samples")
  }
  return (l, r)
}

func measure(_ url: URL) throws -> Fields {
  try measure(readClip(url), frames: nil)
}

private func measure(_ clip: StereoSamples, frames: (([Double]) -> Void)?) throws -> Fields {
  let (l, r) = clip
  let count = l.count
  let a = energy(l)
  let b = energy(r)
  let rms = db((a + b) / 2)
  var out: Fields = ["ms": count / 48, "rmsDBFS": rounded(rms)]
  guard rms > -120 else {
    out["silent"] = true
    return out
  }
  let peak = 2 * db(max(truePeak(l), truePeak(r)))
  out["truePeakDBTP"] = rounded(peak)
  out["crestDB"] = rounded(peak - rms)
  var attacks = [Int]()
  var previous: Double?
  for start in stride(from: 0, through: count - 480, by: 480) {
    let range = start..<start + 480
    let level = db((vDSP.sumOfSquares(l[range]) + vDSP.sumOfSquares(r[range])) / 960)
    if let previous, level > previous + 9, level > rms - 12,
      start / 48 - (attacks.last ?? -50) >= 50 {
      attacks.append(start / 48)
    }
    previous = level
  }
  out["transientCount"] = attacks.count
  out["transientMS"] = attacks
  if a * b > 1e-24 {
    let corr = vDSP.dot(l, r) / (Double(count) * sqrt(a * b))
    out["correlation"] = rounded(corr)
    out["phaseRisk"] = corr < -0.15
  }
  out.merge(loudness(l, r)) { _, new in new }
  out.merge(pitch(a >= b ? l : r)) { _, new in new }
  out.merge(try spectrum(l, r, frames: frames)) { _, new in new }
  return out
}

func analyzePair(_ first: URL, _ second: URL) throws -> Fields {
  try analyzePair(readClip(first), readClip(second))
}

func analyzePair(_ first: StereoSamples, _ second: StereoSamples) throws -> Fields {
  var a = [[Double]](), b = [[Double]]()
  let x = try measure(first) { a.append($0) }
  let y = try measure(second) { b.append($0) }
  var result: Fields = ["first": x, "second": y]
  if let delta = matchedDelta(x, y) { result["matchedDelta"] = delta }
  guard !a.isEmpty, !b.isEmpty else { return result }
  // Compare aligned time-frequency power. Normalize each stem separately for overlap.
  func compare(_ bins: Range<Int>, _ overlap: String, _ margin: String) {
    let pairs = zip(a, b)
    let p = pairs.reduce(0.0) { $0 + $1.0[bins].reduce(0, +) }
    let q = pairs.reduce(0.0) { $0 + $1.1[bins].reduce(0, +) }
    guard max(p, q) > 1e-10 else { return }
    result[margin] = rounded(db(p) - db(q))
    guard min(p, q) > 1e-10 else { return }
    var common = 0.0
    for (left, right) in pairs {
      for i in bins { common += min(left[i] / p, right[i] / q) }
    }
    result[overlap] = rounded(common)
  }
  compare(2..<1707, "maskingOverlap", "levelMarginDB")
  compare(2..<11, "lowOverlap", "lowMarginDB")
  compare(86..<342, "presenceOverlap", "presenceMarginDB")
  result["alignedFrames"] = min(a.count, b.count)
  return result
}

private var baseline: (AXUIElement, Fields)?
func compareAudio(_ m: Fields, _ reference: String?, _ window: AXUIElement) throws -> Fields {
  guard let reference else { return m }
  guard m["lufs"] != nil else { throw Failure("Need non-silent loudness blocks") }
  if reference == "before" {
    baseline = (window, m)
    return m
  }
  guard reference == "after", let (win, prior) = baseline, CFEqual(win, window),
    let delta = matchedDelta(m, prior)
  else { throw Failure("Missing baseline for this window") }
  var out = m
  out["matchedDelta"] = delta
  return out
}

private func matchedDelta(_ m: Fields, _ prior: Fields) -> Fields? {
  guard let original = prior["lufs"] as? Double, let level = m["lufs"] as? Double else { return nil }
  let gain = original - level
  var delta: Fields = ["matchGainDB": rounded(gain)]
  for key in ["rmsDBFS", "truePeakDBTP", "dynamicDB", "crestDB", "correlation", "sibilanceDB"] {
    if let a = prior[key] as? Double, let b = m[key] as? Double {
      delta[key] = rounded(b - a + (["rmsDBFS", "truePeakDBTP"].contains(key) ? gain : 0))
    }
  }
  if let a = prior["bandsDB"] as? [Double], let b = m["bandsDB"] as? [Double] {
    delta["bandsDB"] = zip(a, b).map { rounded($1 - $0) }
  }
  return delta
}
