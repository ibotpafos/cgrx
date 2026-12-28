"""Opt-in disposable AppKit tests plus optional Calculator capture by PID."""
import json
import os
import plistlib
import shutil
from pathlib import Path
import statistics
import subprocess
import sys
import tempfile
import time
import unittest

APP = """
import AppKit
let app = NSApplication.shared
app.setActivationPolicy(.accessory)
if CommandLine.arguments.count == 2 {
    let cover = NSWindow(contentRect: NSRect(x: 60,y: 60,width: 400,height: 290),
                         styleMask: [.borderless], backing: .buffered, defer: false)
    cover.backgroundColor = .systemIndigo
    cover.level = .floating
    cover.ignoresMouseEvents = true
    app.finishLaunching()
    cover.orderFrontRegardless()
    cover.display()
    RunLoop.main.run(until: Date(timeIntervalSinceNow: 0.2))
    let windows = CGWindowListCopyWindowInfo(.optionOnScreenOnly, kCGNullWindowID) as! [[String:Any]]
    guard let front = windows.firstIndex(where: { $0["kCGWindowNumber"] as? Int == cover.windowNumber }),
          let back = windows.firstIndex(where: { $0["kCGWindowNumber"] as? Int == Int(CommandLine.arguments[1]) })
    else { print("test window missing"); exit(1) }
    func bounds(_ i: Int) -> CGRect {
        CGRect(dictionaryRepresentation: windows[i]["kCGWindowBounds"] as! NSDictionary)!
    }
    print(front < back && bounds(front).contains(bounds(back)) ? "covered" : "uncovered")
    fflush(stdout)
    RunLoop.main.run()
}
let window = NSPanel(contentRect: NSRect(x: 80,y: 90,width: 360,height: 210),
                     styleMask: [.titled, .nonactivatingPanel], backing: .buffered, defer: false)
window.hidesOnDeactivate = false
window.title = "CGRX control test"
let field = NSTextField(frame: NSRect(x: 18,y: 150,width: 300,height: 28))
field.setAccessibilityLabel("Name")
let secure = NSSecureTextField(frame: NSRect(x: 18,y: 135,width: 130,height: 14))
secure.setAccessibilityLabel("Private")
window.contentView!.addSubview(secure)
let result = NSTextField(labelWithString: "Idle")
result.frame = NSRect(x: 18,y: 20,width: 310,height: 26)
result.setAccessibilityLabel("Result")
var front = NSWorkspace.shared.frontmostApplication?.processIdentifier
var mouse = NSEvent.mouseLocation
var sampled = ProcessInfo.processInfo.systemUptime
class Handler: NSObject {
    @objc func submit() {
        result.stringValue = field.stringValue
        let current = NSWorkspace.shared.frontmostApplication?.processIdentifier
        let elapsed = ProcessInfo.processInfo.systemUptime - sampled
        let moves: [CGEventType] = [.mouseMoved, .leftMouseDragged, .rightMouseDragged, .otherMouseDragged]
        let idle = moves.map { CGEventSource.secondsSinceLastEventType(.hidSystemState, eventType: $0) }.min()!
        print("pressed", app.isActive || current == getpid(), front == current, idle > elapsed, mouse == NSEvent.mouseLocation,
              front == getpid(), current == getpid())
        fflush(stdout)
    }
}
let dialog = NSPanel(contentRect: NSRect(x:390,y:160,width:300,height:180),
                     styleMask:[.titled,.nonactivatingPanel], backing:.buffered,defer:false)
dialog.title = "Second panel"
dialog.level = .modalPanel
let slider = NSSlider(value:0,minValue:0,maxValue:100,target:nil,action:nil)
slider.frame = NSRect(x:10,y:15,width:250,height:30)
dialog.contentView!.addSubview(slider)
dialog.hidesOnDeactivate = false
let toggle = NSButton(checkboxWithTitle:"Toggle",target:nil,action:nil)
toggle.frame = NSRect(x:12,y:66,width:160,height:40)
dialog.contentView!.addSubview(toggle)
let handler = Handler()
let button = NSButton(title: "Apply", target: handler, action: #selector(Handler.submit))
button.frame = NSRect(x: 18,y: 96,width: 120,height: 32)
let scroll = NSScrollView(frame: NSRect(x: 165,y: 58,width: 150,height: 80))
scroll.setAccessibilityLabel("Log")
scroll.hasVerticalScroller = true
scroll.scrollerStyle = .legacy
scroll.autohidesScrollers = false
scroll.documentView = NSView(frame: NSRect(x: 0,y: 0,width: 120,height: 600))
scroll.contentView.scroll(to: NSPoint(x: 0,y: 300))
window.contentView!.addSubview(scroll)
for x in [18, 83] {
    let duplicate = NSButton(title: "Same", target: handler, action: #selector(Handler.submit))
    duplicate.frame = NSRect(x: x,y: 60,width: 65,height: 26)
    window.contentView!.addSubview(duplicate)
}
for view in [field, result, button] { window.contentView!.addSubview(view) }
app.finishLaunching()
window.orderFrontRegardless()
DispatchQueue.main.asyncAfter(deadline: .now()+0.3) {
    if app.isActive {
        app.hide(nil)
        DispatchQueue.main.asyncAfter(deadline: .now()+0.3) {
            app.unhideWithoutActivation()
            window.orderFrontRegardless()
        }
    }
}
DispatchQueue.main.asyncAfter(deadline: .now()+0.9) {
    print(window.windowNumber)
    fflush(stdout)
}
DispatchQueue.global().async {
    while let command = readLine() {
        if let pid = Int(command) {
            var positions = Set<Int>()
            print("tracking")
            fflush(stdout)
            for _ in 0..<50 {
                let windows = CGWindowListCopyWindowInfo(.optionOnScreenOnly, kCGNullWindowID) as? [[String:Any]]
                for row in windows ?? [] where row["kCGWindowOwnerPID"] as? Int == pid {
                    if let box = row["kCGWindowBounds"] as? [String:CGFloat], let x = box["X"] {
                        positions.insert(Int(x))
                    }
                }
                usleep(10000)
            }
            print(NSWorkspace.shared.accessibilityDisplayShouldReduceMotion ? -1 : positions.count)
            fflush(stdout)
            continue
        }
        DispatchQueue.main.sync {
            sampled = ProcessInfo.processInfo.systemUptime
            mouse = NSEvent.mouseLocation
            front = NSWorkspace.shared.frontmostApplication?.processIdentifier
            if command == "show" { dialog.orderFrontRegardless() }
            if command == "float" { dialog.level = .floating }
            if command == "resize" {
                DispatchQueue.main.asyncAfter(deadline: .now() + 0.1) {
                    dialog.setContentSize(NSSize(width: 320, height: 180))
                    dialog.title = "Resized"
                }
            }
            if command == "reset" {
                dialog.setContentSize(NSSize(width: 300, height: 180))
                dialog.title = "Second panel"
            }
            if command == "hide" { dialog.orderOut(nil) }
            if command == "slider" { print(slider.intValue); fflush(stdout); return }
            if command == "read" { print(toggle.state.rawValue); fflush(stdout); return }
            if command == "focus" {
                print(front == getpid() || app.isActive ? "active" : "background")
                fflush(stdout)
                return
            }
            print(command == "scroll" ? String(describing: scroll.contentView.bounds.origin.y) : "sample")
            fflush(stdout)
        }
    }
}
app.run()
"""


@unittest.skipUnless(sys.platform == "darwin" and os.getenv("CGRX_UI_TEST"), "optional macOS UI")
class Computer(unittest.TestCase):
    @unittest.skipUnless(os.getenv("CGRX_CALCULATOR_PID"), "requires a disposable Calculator window")
    def test_sharing_indicator(self):
        helper = Path(os.environ["CGRX_TEST_BINARY"]).with_name("cgrx-freefall")
        with tempfile.TemporaryDirectory() as folder:
            request = json.dumps({"steps": [["list"]], "frame": True}) + "\n"
            result = subprocess.run([helper, os.environ["CGRX_CALCULATOR_PID"], folder],
                                    input=request * 2, capture_output=True, text=True,
                                    check=True, timeout=35)
            replies = [json.loads(line) for line in result.stdout.splitlines()]
            self.assertEqual(len(replies), 2)
            for reply in replies:
                self.assertEqual(reply.get("done"), 1, reply.get("error"))
                self.assertIn(["AXButton", "7"], reply["controls"])
            self.assertGreater((Path(folder) / "current.jpg").stat().st_size, 0)

    def test_read_only(self):
        result = subprocess.run([os.environ["CGRX_TEST_BINARY"], "computer", str(os.getpid()), sys.executable],
                                env=dict(os.environ, CGRX_READ_ONLY="1"), capture_output=True, timeout=5)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(b"read-only", result.stderr)

    def test_background_batch(self):
        with tempfile.TemporaryDirectory() as folder:
            contents = Path(folder) / "Fixture.app" / "Contents"
            (contents / "MacOS").mkdir(parents=True)
            (contents / "Info.plist").write_bytes(plistlib.dumps(dict(
                CFBundleExecutable="fixture", CFBundleIdentifier="local.cgrx.test.fixture",
                CFBundlePackageType="APPL", LSUIElement=True)))
            exe = str(contents / "MacOS" / "fixture")
            subprocess.run(["swiftc", "-o", exe, "-"], input=APP, text=True, check=True)
            with subprocess.Popen([exe], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                  start_new_session=True, text=True) as app:
                try:
                    window_id = int(app.stdout.readline())
                    background_samples = 0
                    for _ in range(60):
                        print("focus", file=app.stdin, flush=True)
                        if app.stdout.readline().strip() == "background":
                            background_samples += 1
                            if background_samples >= 6:
                                break
                        else:
                            background_samples = 0
                        time.sleep(.05)
                    else:
                        self.fail("Fixture took focus before CGRX started")
                    helper = Path(os.environ["CGRX_TEST_BINARY"]).with_name("cgrx-freefall")
                    saved_main = "fixture-label-" + str(app.pid)
                    def fixture(action):
                        print(action, file=app.stdin, flush=True)
                        return app.stdout.readline().strip()
                    with subprocess.Popen([helper,str(app.pid),folder],stdin=subprocess.PIPE,
                                           stdout=subprocess.PIPE,text=True) as first:
                        print(json.dumps({"steps":[["window",str(window_id)],["remember",saved_main,"57","120"]]}),
                              file=first.stdin,flush=True)
                        self.assertIn("secure",json.loads(first.stdout.readline())["error"].lower())
                        def request(steps):
                            print(json.dumps({"steps": steps}), file=first.stdin, flush=True)
                            return json.loads(first.stdout.readline())
                        fixture("show")
                        time.sleep(.25)
                        panel = next(w for w in request([["windows"]])["windows"] if w["title"] == "Second panel")
                        self.assertEqual(request([["window",str(panel["id"])]])["done"], 1)
                        fixture("resize")
                        self.assertEqual(request([["waitTitle","Resized"]])["title"], "Resized")
                        self.assertIn("not confirmed", request([["waitTitle","Second panel"]])["error"])
                        self.assertIn("Invalid audio duration", request([["listen","10001"]])["error"])
                        self.assertIn("Invalid audio duration", request([["listen","0"]])["error"])
                        fixture("hide")
                        fixture("reset")
                        first.stdin.close()
                    cmd = [os.environ["CGRX_TEST_BINARY"], "computer", str(app.pid), sys.executable]
                    with subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as cli:
                        def rpc(method, params):
                            req = dict(jsonrpc="2.0", id=1, method=method, params=params)
                            print(json.dumps(req), file=cli.stdin, flush=True)
                            line = cli.stdout.readline()
                            self.assertTrue(line, "computer server exited")
                            return json.loads(line)["result"]

                        init = rpc("initialize", dict(protocolVersion="2025-06-18", capabilities={},
                                                      clientInfo=dict(name="window-test", version="1")))
                        self.assertIn("cgrx.computer", init["instructions"])
                        print(json.dumps(dict(jsonrpc="2.0", method="notifications/initialized")),
                              file=cli.stdin, flush=True)

                        def call(name, args):
                            return rpc("tools/call", dict(name=name, arguments=args))["structuredContent"]

                        def run(steps, **options):
                            payload = call("execute", dict(code="await cgrx.computer(input)",
                                                           input=dict(steps=steps, **options)))
                            self.assertEqual(payload.get("calls"), 1, payload)
                            self.assertFalse(payload["partial"], payload)
                            return payload

                        methods = call("search", {"query": ""})["methods"]
                        self.assertEqual([m["method"] for m in methods], ["cgrx.computer"])
                        self.assertTrue(call("describe", {"method": "computer"})["effect"])
                        self.assertIn("Freefall", call("describe", {"method": "computer"})["description"])
                        self.assertEqual(len(run([["windows"]])["result"]["windows"]),1)
                        controls = run([["list"]])["result"]["controls"]
                        self.assertIn("Apply", [item[1] for item in controls])
                        self.assertIn("Log", [item[1] for item in controls], controls)
                        self.assertNotIn("Private", [item[1] for item in controls])
                        def assert_background():
                            print("focus", file=app.stdin, flush=True)
                            self.assertEqual(app.stdout.readline().strip(), "background")

                        assert_background()
                        refs = run([["refs"]])["result"]["refs"]
                        ref = next(x[0] for x in refs if x[2] == "Apply")
                        self.assertEqual(run([["point", ref], ["mark", ref, "Here"],
                                              ["wait", "Result", "Idle"]], speed="instant")["result"]["done"], 3)
                        assert_background()
                        watch = run([["next"]], watch=True, frame=True)["result"]
                        self.assertTrue(watch["watching"])
                        later = run([["list"]], frame=True)["result"]
                        self.assertGreater(later["seq"], watch["seq"])
                        self.assertEqual(run([["refs"]], watch=False)["result"]["refs"], refs)
                        self.assertFalse(Path(watch["frame"]).exists())
                        assert_background()
                        batch = [["set", "Name", "Привет"], ["click", "Apply"],
                                 ["expect", "Result", "Привет"]]
                        initial = run([["list"]], watch=True, frame=True)["result"]["frame"]
                        self.assertEqual(Path(initial).suffix, ".jpg")
                        before = Path(initial).read_bytes()
                        cover_exe = shutil.copy(exe, Path(folder) / "cover")
                        cover = subprocess.Popen([cover_exe, str(window_id)], stdout=subprocess.PIPE, text=True)
                        self.addCleanup(cover.stdout.close)
                        self.addCleanup(cover.wait, timeout=5)
                        self.addCleanup(cover.terminate)
                        self.assertEqual(cover.stdout.readline().strip(), "covered")
                        start = time.perf_counter()
                        covered = run([["list"]], frame=True)["result"]["frame"]
                        print("covered window capture ms", round((time.perf_counter()-start)*1000, 1))
                        from PIL import Image, ImageChops
                        from io import BytesIO
                        with Image.open(BytesIO(before)) as expected, Image.open(covered) as actual:
                            self.assertEqual(expected.size, actual.size)
                            # The secure field sits just below Name. Freefall must mask it on the first frame.
                            for shot in (expected, actual):
                                self.assertLess(max(shot.convert("RGB").getpixel((shot.width // 4, int(shot.height * .42)))), 8)
                            diff = ImageChops.difference(expected.convert("RGB"), actual.convert("RGB"))
                            self.assertIsNone(diff.getbbox(), (expected.size, diff.getextrema()))
                        run([["list"]], watch=False)
                        assert_background()
                        run([["point", "Apply"], ["type", "Name", "Hello"], ["expect", "Name", "Hello"]])
                        assert_background()
                        print("sample", file=app.stdin, flush=True)
                        self.assertEqual(app.stdout.readline().strip(), "sample")
                        observed = run(batch, delta=True, frame=True)["result"]
                        self.assertTrue(observed["delta"]["changed"], observed)
                        self.assertTrue(Path(observed["frame"]).is_file())
                        def check_pointer():
                            report = app.stdout.readline().split()
                            self.assertEqual(report[:2], ["pressed", "false"], report)
                            if report[3] == "true":
                                self.assertEqual(report[4], "true", report)
                            return report[2:5] == ["true", "true", "true"]

                        stable = check_pointer()
                        print("scroll", file=app.stdin, flush=True)
                        start_y = app.stdout.readline()
                        scrolling = call("execute", dict(code='await cgrx.computer({steps:[["scroll","Log","down"]]})'))
                        print("scroll", file=app.stdin, flush=True)
                        self.assertNotEqual(app.stdout.readline(), start_y, scrolling)
                        self.assertEqual(scrolling.get("result"), {"done": 1}, scrolling)
                        times = []
                        for i in range(5):
                            batch[0][2] = batch[2][2] = str(i)
                            print("sample", file=app.stdin, flush=True)
                            self.assertEqual(app.stdout.readline().strip(), "sample")
                            start = time.perf_counter()
                            reply = run(batch)
                            times.append((time.perf_counter() - start) * 1000)
                            self.assertEqual(reply["result"], {"done": 3})
                            stable |= check_pointer()
                        self.assertTrue(stable, "No idle interval to verify unchanged mouse and focus")
                        body = json.dumps(reply, separators=(",", ":"))
                        count = subprocess.check_output([cmd[0], "count-text"], text=True,
                                                        input=json.dumps(body) + "\n")
                        print("warm median ms", round(statistics.median(times), 1),
                              "JSON bytes", len(body.encode()), "o200k tokens", count.strip())
                        failure = call("execute", dict(code='await cgrx.computer({steps:[["click","Missing"],["set","Name","wrong"]]})'))
                        self.assertIn("missing", json.dumps(failure).lower())
                        ambiguous = call("execute", dict(code='await cgrx.computer({steps:[["click","Same"]]})'))
                        self.assertIn("ambiguous", json.dumps(ambiguous).lower())
                        run([["expect", "Name", "4"]])
                        invalid = call("execute", dict(code='await cgrx.computer({steps:[["list"]],frame:1})'))
                        self.assertIn("Invalid computer batch", invalid.get("error", ""))
                        invalid = call("execute", dict(code='await cgrx.computer({steps:[["set","Name","wrong"],["invalid"]]})'))
                        self.assertIn("Invalid computer step", invalid["error"])
                        run([["expect", "Name", "4"]])
                        with subprocess.Popen([helper, str(app.pid), folder], stdin=subprocess.PIPE,
                                              stdout=subprocess.PIPE, text=True) as pointer:
                            def point(label):
                                print(json.dumps({"steps": [["point", label]]}), file=pointer.stdin, flush=True)
                                self.assertEqual(json.loads(pointer.stdout.readline()), {"done": 1})
                            point("Apply")
                            time.sleep(1)
                            print(pointer.pid, file=app.stdin, flush=True)
                            self.assertEqual(app.stdout.readline().strip(), "tracking")
                            self.assertGreaterEqual(abs(int(app.stdout.readline())),1)
                            print(pointer.pid, file=app.stdin, flush=True)
                            self.assertEqual(app.stdout.readline().strip(), "tracking")
                            point("Log")
                            positions = int(app.stdout.readline())
                            print("distinct pointer x positions", positions)
                            self.assertTrue(positions == -1 or positions >= 5, positions)
                        fixture("show")
                        time.sleep(.25)
                        windows = run([["windows"]])["result"]["windows"]
                        panel = next(w for w in windows if w["title"] == "Second panel")
                        select = ["window", str(panel["id"])]
                        run([select])
                        fixture("float")
                        self.assertIn(panel["id"], [w["id"] for w in run([["windows"]])["result"]["windows"]])
                        blocked = call("execute", dict(code="await cgrx.computer(input)", input=dict(
                            steps=[["window",str(window_id)],["clickAt","340","85"]])))
                        self.assertIn("Window moved or blocked", blocked["error"])
                        selected = run([select],frame=True)["result"]
                        self.assertTrue(Path(selected["frame"]).is_file())
                        def rejected(step):
                            self.assertIn("error",call("execute",dict(code="await cgrx.computer(input)",input=dict(steps=[step]))))
                        for command in [["chooseSaved","test-focus"]]:
                            error = call("execute",dict(code="await cgrx.computer(input)",input=dict(steps=[command])))
                            self.assertIn("Focus selected window first",error["error"])
                        rejected(["key","save"])
                        rejected(["key","invalid"])
                        rejected(["drag","20","75","310","75"])
                        rejected(["scrollAt","20","75","0","99999"])
                        run([["move","20","75"],["waitMs","20"],["inspect","20","75"]])
                        rejected(["clickAt","-1","12"])
                        rejected(["clickAt","300","12"])
                        saved = "test-toggle-" + str(app.pid)
                        run([["remember",saved,"25",str(panel["height"]-86)]])
                        self.assertIn(saved,run([["targets"]])["result"]["targets"])
                        run([["clickSaved",saved]])
                        time.sleep(.25)
                        self.assertEqual(fixture("read"),"1")
                        rejected(["clickSaved",saved])
                        run([["remember",saved,"25",str(panel["height"]-86)]])
                        run([["forget",saved]])
                        rejected(["clickSaved",saved])
                        y = str(panel["height"]-30)
                        run([["drag","21",y,"219",y]],speed="demo")
                        time.sleep(.2)
                        self.assertGreater(int(fixture("slider")),60)
                        fixture("hide")
                        time.sleep(.15)
                        rejected(["clickAt","25","100"])
                        fixture("show")
                        self.assertEqual(fixture("read"),"1")
                        for _ in range(20):
                            visible = run([["windows"]])["result"]["windows"]
                            if any(w["title"] == "Second panel" for w in visible):
                                break
                            time.sleep(.05)
                        panel = next(w for w in visible if w["title"] == "Second panel")
                        select = ["window", str(panel["id"])]
                        run([select,["remember",saved,"25",str(panel["height"]-86)]])
                        cli.stdin.close()
                        cli.wait(timeout=8)
                    with subprocess.Popen([helper,str(app.pid),folder],stdin=subprocess.PIPE,
                                           stdout=subprocess.PIPE,text=True) as second:
                        print(json.dumps({"steps":[select,["targets"],["forget",saved]]}),file=second.stdin,flush=True)
                        self.assertIn(saved,json.loads(second.stdout.readline())["targets"])
                        app.terminate()
                        app.wait(timeout=5)
                        print(json.dumps({"steps":[["list"]]}),file=second.stdin,flush=True)
                        self.assertIn("Application unavailable",json.loads(second.stdout.readline())["error"])
                        second.stdin.close()
                    self.assertFalse(Path(observed["frame"]).exists())
                finally:
                    app.terminate()


if __name__ == "__main__":
    unittest.main()
