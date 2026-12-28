import AVFoundation
// Isolated test host. No audio engine, file access to projects or foreground activation.
import AppKit
import CoreAudioKit

let app = NSApplication.shared
app.setActivationPolicy(.accessory)
var windows = [NSWindow]()
var unit: AVAudioUnit?
var editor: NSViewController?
var factory: NSObject?
func cocoaView(_ unit: AVAudioUnit) -> NSView? {
  let au = unit.audioUnit
  let key = kAudioUnitProperty_CocoaUI
  var size: UInt32 = 0
  guard AudioUnitGetPropertyInfo(au, key, kAudioUnitScope_Global, 0, &size, nil) == noErr,
    size >= MemoryLayout<AudioUnitCocoaViewInfo>.size
  else { return nil }
  let memory = UnsafeMutableRawPointer.allocate(byteCount: Int(size), alignment: 8)
  defer { memory.deallocate() }
  guard AudioUnitGetProperty(au, key, kAudioUnitScope_Global, 0, memory, &size) == noErr else {
    return nil
  }
  let info = memory.load(as: AudioUnitCocoaViewInfo.self)
  let url = info.mCocoaAUViewBundleLocation.takeRetainedValue() as URL
  let className = info.mCocoaAUViewClass.takeRetainedValue() as String
  guard let bundle = Bundle(url: url), bundle.load(),
    let type = bundle.classNamed(className) as? NSObject.Type
  else { return nil }
  factory = type.init()
  return CGRXEditor(factory, au)
}
let name = CommandLine.arguments[1]
func show(_ view: NSView, title: String, y: CGFloat = 110) {
  let win = NSWindow(
    contentRect: CGRect(origin: CGPoint(x: 24, y: y), size: view.frame.size),
    styleMask: [.titled, .closable], backing: .buffered, defer: false)
  win.title = title
  win.contentView = view
  windows.append(win)
  win.orderFrontRegardless()
  print("READY", win.windowNumber, Int(view.frame.width), Int(view.frame.height), title)
  fflush(stdout)
}
final class Parameter: NSSlider {
  var parameter: AUParameter?
  @objc func write() { parameter?.value = floatValue }
  override func setAccessibilityValue(_ value: Any?) {
    super.setAccessibilityValue(value)
    write()
    if let parameter { floatValue = parameter.value }
  }
}
func parameters(_ params: [AUParameter]) {
  let view = NSView(frame: NSRect(x: 0, y: 0, width: 440, height: 310))
  let label = NSTextField(labelWithString: "Gain  -6.0 dB      440 Hz      75%")
  label.font = .systemFont(ofSize: 22)
  label.frame = NSRect(x: 10, y: 258, width: 425, height: 35)
  view.addSubview(label)
  if name == "secure" {
    view.addSubview(NSSecureTextField(frame: NSRect(x: 0, y: 0, width: 90, height: 20)))
  }
  if name == "large" {
    view.setAccessibilityElement(true)
    view.setAccessibilityRole(.group)
    let nodes: [NSAccessibilityElement] = (0..<8250).map { index in
      let node = NSAccessibilityElement()
      node.setAccessibilityParent(view)
      node.setAccessibilityRole(.slider)
      node.setAccessibilityLabel("Gain \(index)")
      node.setAccessibilityValue(index)
      return node
    }
    view.setAccessibilityChildren(nodes)
    show(view, title: "Parameters", y: 22)
    if CommandLine.arguments.contains("--meter") {
      var tick = 0
      var previous = ProcessInfo.processInfo.systemUptime
      var worst = 0.0
      var stalls = 0
      Timer.scheduledTimer(withTimeInterval: 1.0 / 60, repeats: true) { _ in
        let now = ProcessInfo.processInfo.systemUptime
        let gap = (now - previous) * 1000
        previous = now
        worst = max(worst, gap)
        if gap > 25 { stalls += 1 }
        tick += 1
        nodes[0].setAccessibilityValue(tick)
        NSAccessibility.post(element: nodes[0], notification: .valueChanged)
        if tick % 60 == 0 {
          // Logic also sends focus changes during playback without rebuilding its controls.
          NSAccessibility.post(element: nodes[1], notification: .focusedUIElementChanged)
          // A transient sibling disappears while a different parameter is being queried.
          NSAccessibility.post(element: nodes[8249], notification: .uiElementDestroyed)
        }
      }
      FileHandle.standardInput.readabilityHandler = { handle in
        guard !handle.availableData.isEmpty else { return }
        DispatchQueue.main.async {
          print("timer",tick,"max gap ms",Int(worst.rounded()),"over 25ms",stalls)
          fflush(stdout)
          worst = 0
          stalls = 0
        }
      }
    }
    return
  }
  for i in 0..<min(10, max(params.count, 1)) {
    let slider = Parameter(frame: NSRect(x: 15, y: 225 - (i % 10) * 22, width: 380, height: 20))
    var title = "Gain \(i)"
    slider.minValue = -60
    slider.maxValue = 12
    slider.doubleValue = -6
    if !params.isEmpty {
      let p = params[i]
      slider.parameter = p
      slider.minValue = Double(p.minValue)
      slider.maxValue = Double(p.maxValue)
      slider.floatValue = p.value
      slider.target = slider
      slider.action = #selector(Parameter.write)
      title = p.displayName
    }
    slider.setAccessibilityLabel(title)
    view.addSubview(slider)
  }
  show(view, title: "Parameters", y: 22)
}
final class Geometry: NSView {
  override func draw(_ dirtyRect: NSRect) {
    NSColor.black.setFill()
    bounds.fill()
    NSColor.white.setFill()
    NSRect(x: 49, y: 51, width: 3, height: 43).fill()
    NSRect(x: 100, y: 74, width: 100, height: 3).fill()
    NSRect(x: 200, y: 0, width: 100, height: 100).fill()
    NSColor.red.setFill()
    NSRect(x: 400, y: 48, width: 100, height: 3).fill()
  }
}
if name == "geometry" {
  show(Geometry(frame: NSRect(x: 0, y: 0, width: 500, height: 100)), title: "Geometry")
} else if ["large", "secure", "fixture"].contains(name) {
  parameters([])
} else {
  let manager = AVAudioUnitComponentManager.shared()
  let components = manager.components(matching: AudioComponentDescription())
  guard
    let component = components.first(where: { $0.name == name || $0.name.hasSuffix(": " + name) })
  else {
    print("Not registered", name)
    exit(2)
  }
  AVAudioUnit.instantiate(with: component.audioComponentDescription, options: [.loadInProcess]) {
    au, error in
    DispatchQueue.main.async {
      guard let au else {
        print("Unavailable", error?.localizedDescription ?? "")
        exit(3)
      }
      unit = au
      if name == "MetaPitch" { print("Initialize", AudioUnitInitialize(au.audioUnit)) }
      let params =
        au.auAudioUnit.parameterTree?.allParameters.filter {
          $0.flags.contains(.flag_IsWritable) && $0.flags.contains(.flag_IsReadable)
            && $0.minValue < $0.maxValue
        } ?? []
      print("AU", name, component.versionString, params.count)
      if !params.isEmpty { parameters(params) }
      if name == "MetaPitch", let view = cocoaView(au) {
        show(view, title: name, y: 350)
        return
      }
      au.auAudioUnit.requestViewController { vc in
        DispatchQueue.main.async {
          guard let vc else {
            if let view = cocoaView(au) {
              show(view, title: name, y: 350)
            } else {
              print("No custom editor")
              fflush(stdout)
            }
            return
          }
          editor = vc
          show(vc.view, title: name, y: 350)
        }
      }
    }
  }
}
app.run()
