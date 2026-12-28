"""Opt-in real Chrome test. No network except a disposable loopback HTTP server."""
import json
import os
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path


class Site(BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200)
        self.send_header("Content-Type", "text/html")
        self.end_headers()
        if self.path == "/slow":
            self.wfile.write(b"<html><head><title>Loading</title>" + b" " * 2048)
            self.wfile.flush()
            time.sleep(0.35)
            self.wfile.write(b"</head><body><h1>Ready</h1></body></html>")
            return
        self.wfile.write(b"""<title>Demo</title>
          <button onclick="document.querySelector('output').innerText='OK'">Apply</button>
          <input aria-label="Name"><output></output>
          <button>Same</button><button>Same</button>
          <button id="probe">Probe</button><span id="report"></span>
          <script>
          let positions = new Set();
          function sample() {
            const pointer = document.querySelector('[data-cgrx-pointer]');
            if (pointer) positions.add(Math.round(pointer.getBoundingClientRect().x));
            requestAnimationFrame(sample);
          }
          sample();
          probe.onclick = () => {
            const pointer = document.querySelector('[data-cgrx-pointer]');
            const box = probe.getBoundingClientRect();
            const p = pointer?.getBoundingClientRect();
            const hit = p && Math.abs(p.x + 5 - box.x - box.width/2) < 2;
            report.textContent = !hit ? 'miss' : positions.size > 2 ? 'smooth' : 'jump';
            probe.style.marginLeft = probe.style.marginLeft ? '' : '300px';
            positions.clear();
            setTimeout(() => {
              if (pointer?.isConnected) report.textContent = 'still visible';
            }, 950);
          };
          </script>
          <a href="/slow">Next</a><button hidden>Secret</button>
          <details><summary><span>Question</span></summary>Answer here</details>
          """ + b"<div>line</div>"*620 + b"<button>Bottom</button>")

    def log_message(self, *_):
        pass


@unittest.skipUnless(os.getenv("CGRX_BROWSER_TEST"), "requires Chrome and Playwright")
class Browser(unittest.TestCase):
    def test_code_mode(self):
        self.exercise(False)

    def test_any_site(self):
        self.exercise(True)

    def exercise(self, unrestricted):
        with ThreadingHTTPServer(("127.0.0.1", 0), Site) as site, tempfile.TemporaryDirectory(dir="/tmp") as tmp:
            threading.Thread(target=site.serve_forever, daemon=True).start()
            self.addCleanup(site.shutdown)
            url = "http://127.0.0.1:" + str(site.server_port)
            exe = os.environ["CGRX_TEST_BINARY"]
            sock = str(Path(tmp).resolve()/"graph.sock")
            env = dict(os.environ, CGRX_MCP_MODE="code", CGRX_BROWSER_PYTHON=sys.executable,
                       CGRX_BROWSER_ORIGINS="*" if unrestricted else url)
            with subprocess.Popen([exe,"daemon",sock,"--toolset","full"], env=env,
                                  stdout=subprocess.PIPE,text=True) as daemon:
                try:
                    self.assertEqual(daemon.stdout.readline().strip(), "ready")
                    with subprocess.Popen([exe,"connect",sock],stdin=subprocess.PIPE,
                                          stdout=subprocess.PIPE,text=True) as client:
                        def call(*steps, **options):
                            args = dict(repo=os.getcwd(), code="await cgrx.browser(input)", input=dict(steps=steps, **options))
                            print(json.dumps(dict(jsonrpc="2.0",id=1,method="tools/call",
                                                  params=dict(name="execute",arguments=args))),
                                  file=client.stdin,flush=True)
                            r = json.loads(client.stdout.readline())["result"]["structuredContent"]
                            return r.get("result",r)
                        self.assertIn("error",call(["open","file:///tmp"]))
                        self.assertIn("error",call(["open","https://user@example.org"]))
                        other = url.replace("127.0.0.1", "localhost")
                        if unrestricted:
                            self.assertEqual(call(["open",other],["wait","Apply"]), {"done":2})
                        else:
                            self.assertIn("error",call(["open",other]))
                        first = call(["open",url],["list"])
                        self.assertIn("Apply",str(first))
                        self.assertNotIn("Bottom",str(first))
                        self.assertNotIn("Secret",str(first))
                        self.assertIn(["summary","Question"],first["controls"])
                        self.assertIn("error",call(["click","button","Probe"],speed="bad"))
                        for mode, expected in [("demo","smooth"), ("instant","jump")]:
                            self.assertEqual(call(["click","button","Probe"],["wait",expected],speed=mode), {"done":2})
                        self.assertEqual(call(["wait","still visible"]), {"done":1})
                        self.assertIn("error",call(["verify","Answer"]))
                        self.assertEqual(call(["click","summary","Question"],["verify","Answer"]),{"done":2})
                        self.assertIn("error",call(["click","button","Same"]))
                        self.assertIn("error",call(["click","button","Apply"],["eval","1"]))
                        self.assertEqual(call(["fill","Name","demo"],["click","button","Apply"],
                                              ["wait","OK"]), {"done":3})
                        self.assertEqual(call(["click","button","Bottom"]), {"done":1})
                        self.assertIn("Bottom",str(call(["list"])))
                        self.assertEqual(call(["scroll","top"]), {"done":1})
                        self.assertNotIn("Bottom",str(call(["list"])))
                        self.assertIn("error",call(["scroll","sideways"]))
                        self.assertEqual(len(call(["new",url],["tabs"])["tabs"]),2)
                        self.assertEqual(call(["tab","1"],["closeTab"]),{"done":2})
                        self.assertEqual(call(["click","link","Next"],["verify","Ready"]), {"done":2})
                        self.assertEqual(call(["close"]),{"done":1})
                        client.stdin.close()
                finally:
                    daemon.terminate()


if __name__ == "__main__":
    unittest.main()
