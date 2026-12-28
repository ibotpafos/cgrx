import AVFoundation
import ApplicationServices

typealias Fields = [String: Any]
struct Failure: Error {
  let message: String
  init(_ s: String) { message = s }
}
@main struct Test {
  static func main() throws {
    var continuity = AudioContinuity()
    continuity.add(start: 0, frames: 480)
    continuity.add(start: 0.010001, frames: 480)
    precondition(continuity.gaps == 0)
    continuity.add(start: 0.03, frames: 480)
    precondition(continuity.gaps == 1 && continuity.missingFrames == 480)
    continuity.add(start: 0.03, frames: 480)
    precondition(continuity.overlaps == 1)
    let url = URL(fileURLWithPath: CommandLine.arguments[1])
    let fmt = AVAudioFormat(standardFormatWithSampleRate: 48000, channels: 2)!
    let win = AXUIElementCreateApplication(getpid())
    var saved = false
    let ref = url.deletingLastPathComponent().appendingPathComponent(UUID().uuidString + ".wav")
    defer { try? FileManager.default.removeItem(at: ref) }
    for (freq, phase, gain) in [
      (1000.0, 1.0, 0.1), (440.0, -1.0, 0.05), (777.0, 1.0, 0.0), (1000.0, 1.0, 0.1),
    ] {
      let buffer = AVAudioPCMBuffer(pcmFormat: fmt, frameCapacity: 96000)!
      buffer.frameLength = 96000
      for i in 0..<96000 {
        let x = gain * sin(2 * Double.pi * freq * Double(i) / 48000)
        buffer.floatChannelData![0][i] = Float(x)
        buffer.floatChannelData![1][i] = Float(phase * x)
      }
      do {
        var settings = fmt.settings
        settings[AVLinearPCMIsNonInterleaved] = false
        let file = try AVAudioFile(forWriting: url, settings: settings)
        try file.write(from: buffer)
      }
      let m = try measure(url)
      print(m)
      if gain == 0 {
        precondition(m["lufs"] == nil)
        let silent = try analyzePair(url, ref)
        precondition(silent["maskingOverlap"] == nil)
        continue
      }
      if !saved { try FileManager.default.copyItem(at: url, to: ref) }
      let pair = try analyzePair(url, ref)
      precondition(pair["maskingOverlap"] as! Double == (freq == 1000 ? 1 : 0))
      precondition(pair["matchedDelta"] != nil)
      precondition(m["transientCount"] as? Int == 0)
      precondition(abs((m["correlation"] as! Double) - phase) < 0.001)
      precondition(abs((m["pitchHz"] as! Double) - freq) < 5)
      if freq == 1000 {
        if saved {
          let result = try compareAudio(m, "after", win)
          let delta = result["matchedDelta"] as! Fields
          precondition(delta["matchGainDB"] as? Double == 0)
          precondition(delta["truePeakDBTP"] as? Double == 0)
        } else {
          _ = try compareAudio(m, "before", win)
          saved = true
        }
        precondition(abs((m["lufs"] as! Double) + 20) < 0.15)
        precondition(abs((m["rmsDBFS"] as! Double) + 23.01) < 0.05)
        precondition(abs((m["truePeakDBTP"] as! Double) + 20) < 0.1)
      }
    }
    let pulse = (0..<96000).map { i in
      i >= 24000 && i < 48000 ? sin(Double(i) * Double.pi / 400) : 0
    }
    let metrics = try analyzePair((pulse, pulse), (pulse, pulse))
    precondition(metrics["lowOverlap"] as? Double == 1)
    precondition((metrics["first"] as! Fields)["transientCount"] as! Int > 0)
    let voice = (0..<96000).map { sin(Double($0) * Double.pi / 12) }
    let clarity = try analyzePair((voice, voice), (pulse, pulse))
    precondition(clarity["presenceMarginDB"] as! Double > 30)
  }
}
