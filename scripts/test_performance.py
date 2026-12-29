import json
import shutil
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

SCRIPT = Path(__file__).with_name("performance.py")


def cli(*args):
    return subprocess.run(
        [sys.executable, "-I", "-B", "-c", SCRIPT.read_text(), *args],
        capture_output=True, text=True, timeout=5,
    )


class PerformanceTests(unittest.TestCase):
    @unittest.skipUnless(sys.platform in ("darwin", "linux"), "requires macOS or Linux")
    def test_command_requires_opt_in_and_suppresses_output(self):
        command = ("--", sys.executable, "-c", "print('private')")
        self.assertEqual(cli("run", *command).returncode, 2)
        result = cli("run", "--allow-command", *command)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotIn("private", result.stdout + result.stderr)
        metrics = json.loads(result.stdout)["metrics"]
        for metric in ("wall_ms", "cpu_ms", "peak_rss_bytes"):
            self.assertGreater(metrics[metric], 0)

    @unittest.skipUnless(sys.platform in ("darwin", "linux"), "requires macOS or Linux")
    def test_timeout_and_child_failure(self):
        prefix = ("run", "--allow-command", "--timeout", "0.1",
                  "--", sys.executable, "-c")
        result = cli(*prefix, "import time; time.sleep(20)")
        self.assertEqual(result.returncode, 124, result.stderr)
        self.assertTrue(json.loads(result.stdout)["timed_out"])
        result = cli(*prefix, "raise SystemExit(7)")
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertEqual(json.loads(result.stdout)["exit_code"], 7)

    def test_summaries_and_regression(self):
        cases = [
            ("react", [{"actualDuration": 12, "id": "private"}], "total_ms", 12),
            ("react", {"dataForRoots": [{"commitData": [
                {"duration": 12}, {"duration": 4}
            ]}]}, "total_ms", 16),
            ("har", {"log": {"entries": [{"time": 12, "request": {
                "url": "private"}, "response": {"bodySize": -1}}]}}, "total_ms", 12),
            ("sql", [{"duration_ms": 12, "query": "private"}], "total_ms", 12),
        ]
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "private.json"
            for kind, data, metric, expected in cases:
                with self.subTest(kind=kind, data=data):
                    path.write_text(json.dumps(data))
                    result = cli(kind, str(path))
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertNotIn("private", result.stdout + result.stderr)
                    self.assertEqual(json.loads(result.stdout)["metrics"][metric], expected)
            path.write_bytes(b"123")
            baseline = Path(directory) / "baseline.json"
            baseline.write_text(cli("bundle", str(path)).stdout)
            path.write_bytes(b"1234")
            result = cli("bundle", "--baseline", str(baseline), str(path))
            self.assertEqual(result.returncode, 3, result.stderr)
            self.assertEqual(json.loads(result.stdout)["regressions"], ["total_bytes", "max_bytes"])

    @unittest.skipUnless(sys.platform in ("darwin", "linux"), "requires macOS or Linux")
    def test_profiles_python_and_samples_child_memory(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "main.py"
            path.write_text("""import subprocess
import sys
import time

def hotspot():
    return sum(range(1_000_000))

child = subprocess.Popen([sys.executable, '-c',
                          'import time; data = bytearray(48 * 1024**2); time.sleep(.4)'])
try:
    hotspot()
    time.sleep(.25)
finally:
    child.wait()
""")
            args = ("profile", "--project", directory)
            self.assertEqual(cli(*args).returncode, 2)
            result = cli(*args, "--allow-command", "--include-labels")
            self.assertEqual(result.returncode, 0, result.stderr)
            report = json.loads(result.stdout)
            self.assertEqual(report["runtime"], "python")
            self.assertGreaterEqual(report["process_tree"]["max_processes"], 2)
            self.assertGreater(report["metrics"]["peak_tree_rss_bytes"], 48 * 1024**2)
            self.assertTrue(any(row.get("function") == "hotspot" and row.get("path") == "main.py"
                                for row in report["project_hotspots"]))

    @unittest.skipUnless(sys.platform in ("darwin", "linux") and shutil.which("node"),
                         "requires Node.js on macOS or Linux")
    def test_profiles_node_entry_from_package_json(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "package.json").write_text('{"main":"entry.cjs"}')
            (root / "entry.cjs").write_text("""function busy() {
    const deadline = Date.now() + 150;
    while (Date.now() < deadline) {}
}
if (process.argv[2] !== 'workload') process.exit(1);
busy();
""")
            result = cli("profile", "--allow-command", "--project", directory,
                         "--include-labels", "--", "workload")
            self.assertEqual(result.returncode, 0, result.stderr)
            report = json.loads(result.stdout)
            self.assertEqual(report["runtime"], "node")
            self.assertTrue(any(row.get("function") == "busy" and row.get("path") == "entry.cjs"
                                for row in report["project_hotspots"]))
            self.assertNotIn(directory, result.stdout)

    def test_react_redundant_render_evidence_is_redacted(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "react.json"
            path.write_text(json.dumps([
                {"id": "private", "phase": "mount", "inputFingerprint": "secret", "actualDuration": 1},
                {"id": "private", "phase": "update", "inputFingerprint": "secret", "actualDuration": 4},
                {"id": "private", "phase": "update", "actualDuration": 3},
                {"id": "private", "phase": "update", "inputFingerprint": "secret", "actualDuration": 2},
            ]))
            result = cli("react", str(path))
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertNotIn("private", result.stdout)
            self.assertNotIn("secret", result.stdout)
            report = json.loads(result.stdout)
            self.assertEqual(report["render_evidence"], {"compared_updates": 1, "candidates": 1})
            self.assertEqual(report["metrics"]["candidate_render_ms"], 4)

    def test_invalid_input_is_redacted(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "private.json"
            path.write_text('[{"duration_ms": NaN, "query": "private"}]')
            result = cli("sql", str(path))
            self.assertEqual(result.returncode, 2)
            self.assertNotIn("private", result.stdout + result.stderr)


if __name__ == "__main__":
    unittest.main()
