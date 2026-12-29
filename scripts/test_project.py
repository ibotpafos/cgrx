"""Exercise the built binary, including two linked worktrees."""
import json
import os
import shutil
import struct
import zlib
from contextlib import closing
from pathlib import Path
import subprocess
import tempfile
import sys
import unittest

BIN = Path(os.environ.get("CGRX_TEST_BINARY", "target/debug/cgrx")).resolve()


class Project(unittest.TestCase):
    def test_rank_limits_and_offline(self):
        for data, expected in [({"query":"x","items":[]},2),({"query":"x","items":["y"]},0)]:
            p = subprocess.run([BIN, "rank"], input=json.dumps(data), text=True, capture_output=True,
                               env=dict(os.environ,CGRX_MEMORY_EMBEDDINGS="off"))
            self.assertEqual(p.returncode, expected,p.stderr)
            if not expected:
                self.assertEqual(json.loads(p.stdout)["status"],"unavailable")

    def test_semantic(self):
        p = subprocess.run([BIN,"semantic"],text=True,capture_output=True)
        self.assertEqual(p.returncode,0,p.stderr)
        self.assertIn("rename",json.loads(p.stdout)["usage"])
        p = subprocess.run([BIN,"semantic-review","--bad"],text=True,capture_output=True)
        self.assertNotEqual(p.returncode,0)
        self.assertIn("--project",p.stderr)

    def test_project(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp, "repo")
            peer = Path(tmp, "peer")
            repo.mkdir()

            def run(*cmd, cwd=repo, code=0):
                r = subprocess.run(cmd, cwd=cwd, text=True, capture_output=True)
                self.assertEqual(r.returncode, code, r.stderr)
                return r.stdout

            def project(*args, **kw):
                return json.loads(run(BIN, "project", *args, **kw))

            self.assertIn("SOCKET", run(BIN, "doctor", "--help"))
            run("git", "init", "-q")
            (repo / "src").mkdir()
            (repo / "src/main.py").write_text("print(1)\n")
            run("git", "add", ".")
            run("git", "-c", "user.name=Test", "-c", "user.email=t@example.org", "commit", "-qm", "test")
            run("git", "worktree", "add", "--detach", str(peer))
            self.assertTrue(project("doctor")["clean"])
            self.assertEqual(project("tests","--runner","node","--run",code=1)["status"],"no-tests")
            self.assertEqual(len(project("history", "src/main.py")["commits"]), 1)
            token = project("claim", "src")["token"]
            self.assertTrue(project("claim", "src/main.py", cwd=peer, code=1)["conflicts"])
            self.assertFalse(project("release", "wrong", code=1)["released"])
            self.assertTrue(project("release", token)["released"])
            self.assertEqual(project("claims", cwd=peer)["claims"], [])
            run(BIN, "project", "claim", "../outside", code=2)
            (repo / "test_foo.py").write_text("import unittest\nclass Case(unittest.TestCase):\n def test_example(self): pass\n")
            self.assertFalse(project("tests","--runner","unittest")["executed"])
            self.assertEqual(project("tests","--runner","unittest","--run")["status"],"passed")
            (repo / "src/main.py").write_text("print(2)\n")
            self.assertEqual(project("tests","--runner","unittest")["selection"],"full")
            (repo / "test_foo.py").write_text("raise ValueError('bad')\n")
            self.assertEqual(project("tests","--runner","unittest","--run",code=1)["status"],"failed")
            self.assertFalse(project("doctor")["clean"])
            self.assertTrue(project("history","src/main.py")["commits"])


class ProjectScript(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.env = dict(os.environ, HOME=tmp.name, CGRX_BINARY=str(self.root / "review"))
        self.git("init", "-q")
        self.write("app.py", "def target():\n    return 1\n")
        self.write("package.json", '{"dependencies":{"vitest":"*","missing-package":"*"}}')
        self.git("add", ".")
        self.git("-c", "user.name=Test", "-c", "user.email=t@example.org", "commit", "-qm", "initial")

    def git(self, *args):
        return subprocess.check_output(["git", *args], cwd=self.root, env=self.env, text=True).strip()

    def write(self, name, content, executable=False):
        path = self.root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content)
        if executable:
            path.chmod(0o700)

    def cli(self, *args, cwd=None, code=0):
        script = Path(__file__).with_name("cgrx_project.py").resolve()
        result = subprocess.run([sys.executable, "-I", "-B", "-c", script.read_text(), *args],
                                cwd=cwd or self.root,
                                env=self.env, text=True, capture_output=True, timeout=15)
        self.assertEqual(result.returncode, code, result.stdout + result.stderr)
        return json.loads(result.stdout)

    def commit(self, message):
        self.git("add", ".")
        self.git("-c", "user.name=Test", "-c", "user.email=t@example.org", "commit", "-qm", message)
        return self.git("rev-parse", "HEAD")

    def test_preflight_leaves_checkout_and_object_store_unchanged(self):
        initial = self.git("rev-parse", "HEAD")
        self.git("switch", "-qc", "incoming")
        self.write("app.py", "def target():\n    return 2\n")
        incoming = self.commit("incoming")
        self.git("switch", "-qc", "current", initial)
        self.write("app.py", "def target():\n    return 3\n")
        self.commit("current")
        self.write("app.py", "staged")
        self.git("add", "app.py")
        self.write("app.py", "dirty")
        index = (self.root / ".git/index").read_bytes()
        objects = set((self.root / ".git/objects").rglob("*"))

        self.assertEqual(self.cli("preflight", "incoming", code=1)["conflicts"], ["app.py"])
        self.assertEqual(self.cli("preflight", initial, "--base", incoming)["conflicts"], [])
        self.assertEqual(self.git("branch", "--show-current"), "current")
        self.assertEqual((self.root / "app.py").read_text(), "dirty")
        self.assertEqual((self.root / ".git/index").read_bytes(), index)
        self.assertEqual(set((self.root / ".git/objects").rglob("*")), objects)

    def test_blame_summary_and_related_fixes(self):
        initial = self.git("rev-parse", "HEAD")
        self.write("app.py", "def target() -> int:\n    return 123456789012345678901234567890\n")
        fix = self.commit("Fix target return")
        self.write("copied.py", "def target() -> int:\n    return  123456789012345678901234567890\n")
        copied = self.commit("Copy target")
        self.write("app.py", "def target_extra():\n    return 2\n" + (self.root / "app.py").read_text())
        self.commit("Fix another function")
        self.write("app.py", "dirty")
        blamed = self.cli("blame", "copied.py", "--symbol", "target")["lines"]
        self.assertEqual(blamed[1]["commit"], fix)
        self.assertEqual(blamed[1]["path"], "app.py")
        summary = self.cli("pr-summary", initial, "--head", copied)
        self.assertEqual(summary["head"], copied)
        self.assertEqual(summary["mergeBase"], initial)
        self.assertIn("2 files changed", summary["stat"])
        fixes = self.cli("related-fixes", "target")["commits"]
        self.assertEqual(fixes, [[fix, self.git("show", "-s", "--format=%cs", fix), "Fix target return"]])

    def review(self, selected=("one.test.ts",), incomplete=False):
        report = dict(root=str(self.root), base=self.git("rev-parse", "HEAD"),
                      project="tsconfig.json", incomplete=incomplete,
                      tests=dict(selected=list(selected), discovered=list(selected),
                                 recommendation="full" if incomplete else "selected"))
        self.write("review", "#!" + sys.executable + "\nimport sys\n"
                   "assert sys.argv[1:3] == ['semantic-review', '--root']\n"
                   "print(" + repr(json.dumps(report)) + ")\n", True)

    def runner(self, name, body):
        self.write("node_modules/.bin/" + name, "#!" + sys.executable + "\n" + body, True)

    def test_legacy_unittest_selection(self):
        self.write("test_app.py", "import unittest\nclass Case(unittest.TestCase):\n"
                   "    def test_app(self): pass\n")
        preview = self.cli("tests", "--runner", "unittest")
        self.assertEqual(preview["selection"], "changed-tests")
        self.assertEqual(self.cli("tests", "--runner", "unittest", "--run")["status"], "passed")
        self.write("app.py", "def target():\n    return 2\n")
        self.assertEqual(self.cli("tests", "--runner", "unittest")["selection"], "full")

    def test_semantic_selection_and_fallback(self):
        self.write("one.test.ts", "")
        for runner, filename in (("vitest", "one.test.ts"), ("jest", "one.test.ts"),
                                 ("playwright", "one.spec.ts")):
            with self.subTest(runner=runner):
                self.write(filename, "")
                self.review((filename,))
                report = self.cli("tests", "--runner", runner)
                self.assertEqual(report["selection"], "semantic-review")
                self.assertEqual(report["paths"], [filename])
                self.assertFalse(report["executed"])
                self.review((filename,), incomplete=True)
                self.assertEqual(self.cli("tests", "--runner", runner)["selection"], "full")
        for selected in ((), ("../outside.test.ts",), ("missing.test.ts",)):
            self.review(selected)
            self.assertEqual(self.cli("tests", "--runner", "vitest")["selection"], "full")

    def test_retry_history_and_first_error(self):
        self.write("one.test.ts", "")
        self.write("two.test.ts", "")
        self.review(("one.test.ts", "two.test.ts"))
        self.runner("vitest", """import json, sys
from contextlib import closing
from pathlib import Path
first = not Path('ran').exists()
if not first:
    assert sys.argv[-1].endswith('/one.test.ts'), sys.argv
Path('ran').touch()
Path(sys.argv[sys.argv.index('--outputFile') + 1]).write_text(json.dumps({
    'numTotalTests': 1 if not first else 2,
    'testResults': [
        {'name': str(Path('one.test.ts').resolve()), 'status': 'failed' if first else 'passed'},
        *([{'name': str(Path('two.test.ts').resolve()), 'status': 'passed'}] if first else []),
    ],
}))
if first:
    print('AssertionError: original problem')
    print('x' * 8192)
sys.exit(int(first))
""")
        result = self.cli("tests", "--runner", "vitest", "--run", "--retries", "1")
        self.assertEqual(result["status"], "flaky")
        self.assertIn("original problem", result["primaryError"])
        preview = self.cli("tests", "--runner", "vitest")
        self.assertIn("one.test.ts", preview["history"]["flakyFiles"])
        self.assertGreater(preview["history"]["runs"], 0)

    def test_timeout_and_zero_tests_fallback(self):
        self.write("one.test.ts", "")
        self.review()
        self.runner("jest", """import sys
from contextlib import closing
from pathlib import Path
target = Path(sys.argv[sys.argv.index('--outputFile') + 1])
target.write_text('{"numTotalTests": 0}' if '--runTestsByPath' in sys.argv
                  else '{"numTotalTests": 2}')
sys.exit(int('--runTestsByPath' in sys.argv))
""")
        report = self.cli("tests", "--runner", "jest", "--run")
        self.assertEqual((report["status"], report["selection"], len(report["attempts"])),
                         ("passed", "full", 2))
        self.runner("vitest", "import time\nprint('Error: before timeout', flush=True)\ntime.sleep(10)\n")
        result = self.cli("tests", "--runner", "vitest", "--run", "--timeout", "1", code=124)
        # Review and runner share the deadline.
        self.assertEqual(result["status"], "timeout")
        self.assertIn("before timeout", result["primaryError"])

    def test_partial_report_falls_back(self):
        self.write("one.test.ts", "")
        self.write("two.test.ts", "")
        self.review(("one.test.ts", "two.test.ts"))
        self.runner("vitest", """import json, sys
from contextlib import closing
from pathlib import Path
Path(sys.argv[sys.argv.index('--outputFile') + 1]).write_text(json.dumps({
    'numTotalTests': 1,
    'testResults': [{'name': str(Path('one.test.ts').resolve()), 'status': 'passed'}],
}))
""")
        result = self.cli("tests", "--runner", "vitest", "--run")
        self.assertEqual(result["selection"], "full")
        self.assertEqual([a["status"] for a in result["attempts"]], ["unverified", "passed"])

    def test_playwright_native_flake(self):
        self.write("one.spec.ts", "")
        self.review(("one.spec.ts",))
        self.runner("playwright", """import json, os, sys
from contextlib import closing
from pathlib import Path
assert sys.argv[1:3] == ['test', '--reporter=json']
assert sys.argv[3].endswith(r'/one\\.spec\\.ts$')
Path(os.environ['PLAYWRIGHT_JSON_OUTPUT_FILE']).write_text(json.dumps({
    'stats': {'expected': 0, 'unexpected': 0, 'flaky': 1, 'skipped': 0},
    'suites': [{'specs': [{'file': 'one.spec.ts', 'tests': [{'status': 'flaky'}]}]}],
}))
""")
        result = self.cli("tests", "--runner", "playwright", "--run")
        self.assertEqual(result["status"], "flaky")
        self.assertEqual(result["attempts"][0]["tests"], 1)
        self.assertEqual(self.cli("tests", "--runner", "playwright")["history"]["flakyFiles"],
                         ["one.spec.ts"])

    def test_cache_invalidates_for_ignored_dependency_and_environment(self):
        cache_home = tempfile.TemporaryDirectory()
        self.addCleanup(cache_home.cleanup)
        self.env["HOME"] = cache_home.name
        self.write(".gitignore", "dep.txt\n")
        self.write("dep.txt", "1")
        self.write("test_app.py", """from pathlib import Path
import unittest

class AppTest(unittest.TestCase):
    def test_dependency(self):
        self.assertEqual(Path('dep.txt').read_text(), '1')
""")
        self.commit("tests")
        args = ("tests", "--runner", "unittest", "--cache", "--run")
        stored = self.cli(*args)["cache"]
        self.assertEqual(stored["status"], "stored", stored)
        hit = self.cli(*args)
        self.assertEqual(hit["cache"]["status"], "hit")
        self.assertFalse(hit["executed"])
        self.env["CGRX_TEST_INPUT"] = "changed"
        self.assertEqual(self.cli(*args)["cache"]["status"], "stored")
        self.write("dep.txt", "2")
        failed = self.cli(*args, code=1)
        self.assertEqual(failed["status"], "failed")
        self.assertTrue(failed["executed"])
        self.assertEqual(self.cli(*args, code=1)["cache"]["status"], "miss")

    def test_incremental_verify_uses_observations_and_requires_full_pass(self):
        with tempfile.TemporaryDirectory() as cache_home:
            self.env["HOME"] = cache_home
            self.write("test_app.py", """import unittest
from app import target
class AppTest(unittest.TestCase):
    def test_target(self):
        self.assertGreater(target(), 0)
""")
            self.write("test_other.py", """import unittest
from app import target
class OtherTest(unittest.TestCase):
    def test_other(self):
        self.assertLess(target(), 3)
""")
            self.commit("tests")
            self.cli("tests", "--runner", "unittest", "--test", "test_app.py",
                     "--measure-coverage", "--run")
            self.write("app.py", "def target():\n    return 2\n")
            args = ("verify", "--runner", "unittest", "--cache", "--run")
            report = self.cli(*args)
            self.assertEqual([attempt["paths"] for attempt in report["attempts"]],
                             [["test_app.py"], []])
            self.assertEqual(self.cli(*args)["cache"]["status"], "hit")
            self.write("app.py", "def target():\n    return 3\n")
            failure = self.cli(*args, code=1)
            self.assertEqual([attempt["status"] for attempt in failure["attempts"]], ["passed", "failed"])
            self.write("app.py", "def target():\n    return 2\n")
            self.write("unrelated.txt", "unknown input")
            report = self.cli(*args)
            self.assertEqual([attempt["paths"] for attempt in report["attempts"]], [[]])

    def test_coverage_import_and_measurement_broaden_focused_scope(self):
        self.write("test_app.py", """import unittest
from app import target
class AppTest(unittest.TestCase):
    def test_target(self):
        self.assertEqual(target(), 2)
""")
        self.commit("tests")
        self.write("app.py", "def target():\n    return 2\n\ndef unexercised():\n    return 3\n")
        self.write("coverage.json", json.dumps({"files": {"app.py": {
            "executed_lines": [2], "missing_lines": [4, 5], "excluded_lines": [],
        }}}))
        imported = self.cli("tests", "--runner", "unittest", "--coverage-report", "coverage.json")
        self.assertEqual(imported["coverage"]["source"], "imported")
        self.assertEqual(imported["coverage"]["files"]["app.py"]["covered"], [2])
        self.assertEqual(imported["coverage"]["files"]["app.py"]["missed"], [4, 5])
        self.write("coverage.info", "SF:./app.py\nDA:2,1\nDA:4,0\nDA:5,0\nend_of_record\n")
        istanbul = {str(self.root / "app.py"): {
            "statementMap": {str(n): {"start": {"line": n}} for n in (2, 4, 5)},
            "s": {"2": 1, "4": 0, "5": 0},
        }}
        self.write("istanbul.json", json.dumps(istanbul))
        for filename in ("coverage.info", "istanbul.json"):
            with self.subTest(filename=filename):
                report = self.cli("tests", "--runner", "unittest", "--coverage-report", filename)
                self.assertEqual(report["coverage"]["files"]["app.py"],
                                 imported["coverage"]["files"]["app.py"])
        result = self.cli("verify", "--runner", "unittest", "--test", "test_app.py",
                          "--measure-coverage", "--run", code=1)
        self.assertEqual(result["status"], "partial")
        self.assertEqual([a["paths"] for a in result["attempts"]], [["test_app.py"], []])
        self.assertEqual(result["coverage"]["source"], "measured")
        self.assertEqual(result["coverage"]["files"]["app.py"]["covered"], [2, 4])
        self.assertIn(5, result["coverage"]["files"]["app.py"]["unknown"])

    def test_failure_reproduction_prediction_and_fix_check(self):
        self.write("test_app.py", """import unittest
from app import target
class AppTest(unittest.TestCase):
    def test_a(self):
        self.assertEqual(target(), 2)
    def test_b(self):
        self.assertEqual(target(), 2)
""")
        args = ("tests", "--runner", "unittest", "--test", "test_app.py")
        failure = self.cli(*args, "--run", "--reproduce", code=1)
        self.assertEqual(failure["reproduction"]["status"], "reproduced")
        self.assertEqual(failure["diagnosis"]["groups"][0]["occurrences"], 2)
        self.assertEqual(self.cli(*args, "--predict")["prediction"]["failedRuns"], 1)
        self.write("failure.json", json.dumps(failure))
        self.write("app.py", "def target():\n    return 2\n")
        fixed = self.cli("verify", "--runner", "unittest", "--check-fix", "failure.json", "--run")
        self.assertEqual(fixed["fixCheck"]["status"], "passed")
        self.assertEqual(fixed["attempts"][0]["paths"], ["test_app.py"])

    def test_jest_replay_preserves_distinct_assertion_diagnostics(self):
        self.write("one.test.ts", "")
        self.runner("jest", """import json, sys
from pathlib import Path
failed = not Path('fixed.txt').exists()
result = Path(sys.argv[sys.argv.index('--outputFile') + 1])
status = 'failed' if failed else 'passed'
assertions = [
    dict(status=status, fullName=name, failureMessages=[message] if failed else [])
    for name, message in (
        ('first', 'Error: expect(received).toBe(expected)\\nExpected: 2\\nReceived: 1'),
        ('second', 'Error: expect(received).toBe(expected)\\nExpected: 3\\nReceived: 1'),
    )
]
result.write_text(json.dumps(dict(numTotalTests=2, numFailedTests=2 if failed else 0,
    testResults=[dict(name=str(Path('one.test.ts').resolve()), status=status,
                      assertionResults=assertions)])))
sys.exit(int(failed))
""")
        failure = self.cli("tests", "--runner", "jest", "--test", "one.test.ts", "--run", code=1)
        self.assertEqual(len(failure["diagnosis"]["groups"]), 2)
        self.write("failure.json", json.dumps(failure))
        self.write("fixed.txt", "")
        fixed = self.cli("verify", "--runner", "jest", "--check-fix", "failure.json", "--run")
        self.assertEqual(fixed["fixCheck"]["status"], "passed")

    def test_fix_check_stays_partial_when_original_case_is_removed(self):
        self.write("test_app.py", """import unittest
class AppTest(unittest.TestCase):
    def test_original(self): self.fail("old bug")
""")
        failure = self.cli("tests", "--runner", "unittest", "--test", "test_app.py", "--run", code=1)
        self.write("failure.json", json.dumps(failure))
        self.write("test_app.py", """import unittest
class AppTest(unittest.TestCase):
    def test_replacement(self): pass
""")
        report = self.cli("verify", "--runner", "unittest", "--check-fix", "failure.json", "--run", code=1)
        self.assertEqual(report["status"], "partial")
        self.assertEqual(report["fixCheck"]["status"], "unverified")
        self.assertTrue(report["fixCheck"]["unobservedCases"])

    def test_reports_exception_chain_without_grouping_unrelated_failures(self):
        self.write("test_app.py", """import unittest
class AppTest(unittest.TestCase):
    def test_chain(self):
        try:
            raise ValueError("invalid input")
        except ValueError as err:
            raise RuntimeError("request failed") from err
    def test_distinct(self):
        self.fail("unrelated failure")
""")
        report = self.cli("tests", "--runner", "unittest", "--run", code=1)
        groups = report["diagnosis"]["groups"]
        self.assertEqual([g["signature"] for g in groups],
                         ["ValueError: invalid input", "AssertionError: unrelated failure"])
        self.assertEqual(groups[0]["consequences"], ["RuntimeError: request failed"])

    @unittest.skipUnless(shutil.which("node"), "Node is required for JavaScript regression tests")
    def test_generated_node_regression_preserves_json_inputs(self):
        self.write("api.mjs", "export function lookup(value) { return null; }")
        result = self.cli("regression", "--runner", "node", "--target", "api.mjs",
                          "--function", "lookup", "--args", '[{"__proto__":9}]',
                          "--expected", "9", "--output", "regression.test.mjs")
        args = ("tests", "--runner", "node", "--test", result["path"], "--run")
        self.assertEqual(self.cli(*args, code=1)["status"], "failed")
        self.write("api.mjs", "export function lookup(value) { return value.__proto__; }")
        self.assertEqual(self.cli(*args)["status"], "passed")

    def test_generated_regression_reproduces_and_passes_after_fix(self):
        result = self.cli("regression", "--runner", "unittest", "--target", "app",
                          "--function", "target", "--expected", "2", "--output", "test_regression.py")
        self.assertEqual(result["path"], "test_regression.py")
        args = ("tests", "--runner", "unittest", "--test", result["path"], "--run")
        self.assertEqual(self.cli(*args, code=1)["status"], "failed")
        self.write("app.py", "def target():\n    return 2\n")
        self.assertEqual(self.cli(*args)["status"], "passed")

    def test_verify_runs_project_integration_and_ui_suites(self):
        self.write("test_app.py", "import unittest\nclass Test(unittest.TestCase):\n"
                   "    def test_pass(self): self.assertTrue(True)\n")
        self.runner("playwright", """import json, os
from pathlib import Path
Path(os.environ['PLAYWRIGHT_JSON_OUTPUT_FILE']).write_text(json.dumps({
    'stats': {'expected': 1, 'unexpected': 0, 'flaky': 0, 'skipped': 0},
}))
""")
        result = self.cli("verify", "--runner", "unittest", "--integration", "unittest", "--ui", "--run")
        self.assertEqual(result["status"], "passed")
        self.assertEqual([(c["kind"], c["runner"], c["status"]) for c in result["checks"]],
                         [("integration", "unittest", "passed"), ("ui", "playwright", "passed")])

    def test_partial_verification_adds_configured_ui_check(self):
        self.write("test_app.py", "import unittest\nclass Test(unittest.TestCase):\n"
                   "    def test_pass(self): self.assertTrue(True)\n")
        self.write("playwright.config.ts", "export default {}")
        self.runner("playwright", """import json, os
from pathlib import Path
Path(os.environ['PLAYWRIGHT_JSON_OUTPUT_FILE']).write_text(json.dumps({
    'stats': {'expected': 1, 'unexpected': 0, 'flaky': 0, 'skipped': 0},
}))
""")
        args = ("verify", "--runner", "unittest", "--partial")
        preview = self.cli(*args)
        self.assertEqual(preview["checks"][0]["status"], "preview")
        result = self.cli(*args, "--run", code=1)
        self.assertEqual(result["status"], "partial")
        self.assertEqual(result["checks"][0]["runner"], "playwright")
        self.assertEqual(result["checks"][0]["status"], "passed")

    @unittest.skipUnless(shutil.which("ffmpeg"), "ffmpeg is required for PNG pixel comparison")
    def test_visual_verification_compares_pixels(self):
        def png(pixel, comment=None):
            def chunk(kind, data):
                return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))

            header = struct.pack(">IIBBBBB", 1, 1, 8, 6, 0, 0, 0)
            return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", header)
                    + (chunk(b"tEXt", b"Comment\0" + comment) if comment else b"")
                    + chunk(b"IDAT", zlib.compress(b"\0" + pixel)) + chunk(b"IEND", b""))

        self.write("test_app.py", "import unittest\nclass Test(unittest.TestCase):\n"
                   "    def test_pass(self): self.assertTrue(True)\n")
        pixel = b"\x00\x10\x20\xff"
        self.root.joinpath("baseline.png").write_bytes(png(pixel))
        self.root.joinpath("actual.png").write_bytes(png(pixel, b"different encoding metadata"))
        args = ("verify", "--runner", "unittest", "--visual", "baseline.png", "actual.png", "--run")
        self.assertEqual(self.cli(*args)["checks"][0]["changedPixels"], 0)
        self.root.joinpath("actual.png").write_bytes(png(b"\x00\x10\x21\xff"))
        mismatch = self.cli(*args, code=1)
        self.assertEqual(mismatch["status"], "failed")
        self.assertEqual(mismatch["checks"][0]["changedPixels"], 1)
        with tempfile.TemporaryDirectory() as cache_home:
            self.env["HOME"] = cache_home
            args = (*args, "--cache", "--visual", "baseline.png", "baseline.png")
            first = self.cli(*args, code=1)
            self.assertEqual([check["status"] for check in first["checks"]], ["failed", "passed"])
            self.root.joinpath("actual.png").write_bytes(png(b"\x00\x10\x20\xff"))
            second = self.cli(*args)
            self.assertEqual([check["cache"]["status"] for check in second["checks"]], ["stored", "hit"])

    def test_doctor_and_symbol_history(self):
        report = self.cli("doctor")
        self.assertIn("python3", report["tools"])
        self.assertIn("missing-package", report["dependencies"]["missing"])
        self.write("app.py", "def target():\n    return 2\n")
        self.git("-c", "user.name=Test", "-c", "user.email=t@example.org", "commit", "-qam", "modify target")
        self.assertEqual(len(self.cli("history", "app.py", "--symbol", "target")["commits"]), 2)

    def test_task_queue(self):
        peer = self.root / "peer"
        self.git("worktree", "add", "--detach", str(peer))
        claim = self.cli("claim", "src")["token"]
        self.cli("enqueue", "fix", "src/app.py")
        self.cli("enqueue", "fix", "other.py", code=1)
        self.cli("enqueue", "unknown", "other.py", "--after", "missing", code=2)
        self.cli("enqueue", "review", "src", "--after", "fix", "--high-risk")
        self.cli("next", "--role", "astra", code=1)
        self.cli("next", code=1)
        self.cli("release", claim)
        task = self.cli("next", cwd=peer)
        self.assertEqual(task["id"], "fix")
        self.cli("claim", "src", code=1)
        self.cli("release", task["token"], cwd=peer, code=1)
        self.cli("handoff", task["token"], code=1)
        self.cli("finish", task["token"], "--result", "fixed", code=1)
        self.cli("finish", task["token"], "--result", "fixed", cwd=peer)
        self.cli("next", code=1)
        review = self.cli("next", "--role", "astra")
        self.assertEqual(review["id"], "review")
        self.assertNotIn(review["token"], json.dumps(self.cli("status", cwd=peer)))
        self.cli("finish", review["token"], "--result", "checked", "--failed")
        self.cli("enqueue", "publish", "out", "--after", "review")
        self.cli("next", code=1)
        tasks = {task["id"]: task for task in self.cli("status")["tasks"]}
        self.assertEqual(tasks["fix"]["result"], "fixed")
        self.assertEqual(tasks["review"]["state"], "failed")
        self.assertEqual(tasks["publish"]["state"], "blocked")

    def test_task_expiry_and_concurrent_next(self):
        import sqlite3
        self.cli("enqueue", "one", "src")
        self.cli("enqueue", "two", "src/app.py")
        cmd = [sys.executable, Path(__file__).with_name("cgrx_project.py").resolve(), "next"]
        workers = [subprocess.Popen(cmd, cwd=self.root, env=self.env, stdout=subprocess.PIPE,
                                    stderr=subprocess.PIPE, text=True) for _ in range(2)]
        results = [worker.communicate(timeout=10) for worker in workers]
        self.assertEqual(sorted(worker.returncode for worker in workers), [0, 1], results)
        first = next(json.loads(out) for out, _ in results if "token" in out)
        self.assertEqual(first["id"], "one")
        db = next(self.root.glob(".local/share/cgrx/leases/*.sqlite"))
        for attempt in (2, 3, 4):
            with closing(sqlite3.connect(db)) as con, con:
                con.execute("UPDATE leases SET expires=0")
            self.cli("finish", first["token"], "--result", "stale", code=1)
            task = self.cli("next")
            self.assertEqual(task["id"], "one" if attempt < 4 else "two")
        self.assertEqual(self.cli("status")["tasks"][0]["state"], "failed")

    def test_lease_handoff(self):
        # A second owner is simulated inside the fixture. The existing binary test covers linked Git worktrees.
        import sqlite3
        token = self.cli("claim", "app.py", "--task", "repair")["token"]
        db = next(self.root.glob(".local/share/cgrx/leases/*.sqlite"))
        with closing(sqlite3.connect(db)) as con, con:
            con.execute("UPDATE leases SET owner=?", (str(self.root / "previous"),))
        self.assertEqual(self.cli("claims")["claims"][0]["task"], "repair")
        self.cli("handoff", "invalid", code=1)
        result = self.cli("handoff", token)
        self.assertEqual(result["paths"], ["app.py"])
        self.cli("release", token, code=1)
        self.assertTrue(self.cli("release", result["token"])["released"])


if __name__ == "__main__":
    unittest.main()
