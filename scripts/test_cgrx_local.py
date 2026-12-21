import json
import os
import shutil
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

CLI = Path(__file__).with_name("cgrx_local.py").resolve()


class Local(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.home = self.root / "isolated-home"
        self.home.mkdir()
        (self.home / ".codex").mkdir()
        executable = os.environ.get("CGRX_TEST_BIN") or shutil.which("cgrx-mcp")
        if executable:
            (self.home / ".codex/config.toml").write_text(
                f"[mcp_servers.cgrx]\ncommand = {json.dumps(str(Path(executable).resolve()))}\n"
                'args = ["serve", "--multi-repo", "--toolset", "full", "--response-profile", "token-efficient"]\n')
        self.git("init", "-q")
        (self.root / "a.py").write_text("def example():\n    return 'evidence'\n")
        (self.root / "b.py").write_text("def other():\n    return example()\n")
        self.git("add", ".")
        self.git("-c", "user.name=test", "-c", "user.email=t@example.org", "commit", "-qm", "base")

    def git(self, *args):
        subprocess.run(["git", *args], cwd=self.root, check=True, capture_output=True)

    def cli(self, op, data=None, code=0):
        proc = subprocess.run([sys.executable, CLI, op], cwd=self.root, text=True, env=os.environ | {"HOME": str(self.home)},
                              input=json.dumps(data or {}), capture_output=True, timeout=60)
        self.assertEqual(proc.returncode, code, proc.stderr + proc.stdout[:300])
        return json.loads(proc.stderr if code == 2 else proc.stdout)

    def test_workspace(self):
        a = self.root / "a.py"
        a.write_text("changed\n")
        self.git("add", "a.py")
        (self.root / "new file").write_text("new")
        first = self.cli("workspace_delta")
        self.assertEqual(len(first["changes"]), 2)
        again = self.cli("workspace_delta", {"previous": first["snapshot"]})
        self.assertFalse(again["changes"])
        a.write_text("second\n")
        (self.root / "new file").unlink()
        next_report = self.cli("workspace_delta", {"previous": first["snapshot"]})
        self.assertEqual(set(next_report["changes"]), {"a.py", "new file"})
        self.assertNotEqual(next_report["snapshot"], first["snapshot"])

    def test_context(self):
        d = {"items": {"a": "original", "b": "unchanged"}}
        first = self.cli("context_delta", d)
        d["items"]["a"] = "modified"
        d["previous"] = first["snapshot"]
        self.assertEqual(self.cli("context_delta", d)["changes"], {"a": "modified"})
        d.pop("previous")
        self.assertEqual(len(self.cli("context_delta", d)["changes"]), 2)

    def view(self, *args, code=0):
        p = subprocess.run([sys.executable, CLI, "workspace_delta", "--model-view", *args],
                           input="{}", cwd=self.root, text=True, capture_output=True, timeout=15)
        self.assertEqual(p.returncode, code, p.stderr)
        return p.stdout

    def test_toon_workspace(self):
        for i in range(7):
            (self.root / f"new-{i}.py").write_text(str(i))
        normal = self.cli("workspace_delta")
        self.assertIn("snapshot", normal)
        out = self.view()
        self.assertTrue(out.startswith("changes[7:]{index,mode,sha256,status}:\n"))
        for name, row in normal["changes"].items():
            self.assertIn(f'  {name}: {row["index"]},{row["mode"]},{row["sha256"]},??\n', out)
        self.assertNotIn("snapshot", out)
        self.assertIn("check_exit: 0", out)
        self.assertTrue(json.loads(self.view("--max-bytes", "300", code=1))["partial"])

    def test_model_fallback(self):
        self.assertEqual(json.loads(self.view())["changes"], {})
        for i in range(7):
            (self.root / f"new-{i}.py").write_text(str(i))
        (self.root / "a.py").unlink()
        self.assertIn("a.py", json.loads(self.view())["changes"])
        (self.root / "a.py").write_text("bad  \n")
        self.assertIn("diagnostics", json.loads(self.view(code=1)))
        (self.root / "a.py").write_text("clean\n")
        (self.root / "odd\nfile").write_text("x")
        self.assertIn("odd\nfile", json.loads(self.view())["changes"])

    def test_summary(self):
        for log in [
            {"testResults": [{"assertionResults": [{"status": "failed", "fullName": "x",
                                                     "failureMessages": ["broken"]}]}]},
            [{"filePath": "a", "messages": [{"severity": 2, "message": "broken"}]}],
            {"suites": [{"specs": [{"title": "a", "tests": [{"results": [
                {"status": "failed", "error": {"message": "broken"}}]}]}]}]},
            '{"Action":"fail","Test":"broken","Package":"example"}\n',
            "src/a.ts(2,1): error TS123: broken\n",
        ]:
            r = self.cli("test_summary", {"exit": 1, "log": log}, 1)
            self.assertIn("broken", str(r["failures"]))
        self.assertTrue(self.cli("test_summary", {"exit": 2, "log": "unknown"}, 1)["partial"])
        self.assertTrue(self.cli("test_summary", {"exit": 0, "log": "unknown"}, 1)["partial"])
        self.cli("test_summary", {"log": "ok"}, 2)

    def test_ci(self):
        item = {"id": 13, "name": "build", "conclusion": "failure", "detailsUrl": "https://example.test"}
        self.assertIn("build", str(self.cli("ci_summary", {"checks": [item]}, 1)["failures"]))
        self.cli("ci_summary", {"checks": []}, 1)
        self.cli("ci_summary", {"checks": [{"name": "x", "status": "in_progress"}]}, 1)

    def test_jobs(self):
        d = {"events": [{"id": 7, "status": "running"}] * 5 + [{"id": 7, "status": "success"}]}
        self.assertEqual(len(self.cli("job_summary", d)["transitions"]), 2)
        self.cli("job_summary", {"events": d["events"][:1]}, 1)

    def test_follow(self):
        events = '{"id":7,"status":"running"}\n' * 40 + '{"id":7,"status":"success"}\n'
        proc = subprocess.run([sys.executable, CLI, "job_summary", "--follow"],
                              text=True, input=events, capture_output=True, timeout=5)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(len(json.loads(proc.stdout)["transitions"]), 2)

    def test_incomplete(self):
        self.cli("test_summary", {"exit": 0, "log": {"suites": [{"specs": [
            {"title": "first", "tests": [{"results": [{"status": "passed"}]}]},
            {"title": "lost", "tests": [{"results": []}]}]}]}}, 1)
        self.cli("test_summary", {"exit": 0, "log": {"testResults": [
            {"status": "failed", "assertionResults": [{"status": "passed", "fullName": "x"}]}]}}, 1)
        self.cli("ci_summary", {"checks": [{"id": 8, "status": "success"}], "truncated": True}, 1)
        self.cli("ci_summary", {"checks": [{"id": 8, "status": "success"}],
                                "threads": [{"isResolved": False}]}, 1)
        self.cli("context_delta", {"items": {"long": "x"*17000}}, 1)

    def test_compact(self):
        r = self.cli("status", {"at": "a", "freshness": "WATCHED", "gaps": ["x"] * 500})
        self.assertLess(len(str(r)), 500)
        self.assertTrue(r["more"])
        self.assertEqual(r["at"], "a")

    def test_batch_guard(self):
        self.cli("batch", {"calls": [{"name": "memory_record"}]}, 2)
        self.cli("batch", {"calls": [{"name": "status", "arguments": {"repo": "/"}}]}, 2)

    def test_search(self):
        r = self.cli("search_bundle", {"query": "example"})
        self.assertIn("a.py", str(r["results"]))
        self.assertIn("example", str(r["results"]))
        self.assertGreaterEqual(r["metrics"]["calls"], 3)
        self.assertIn("status", r)
        again = self.cli("search_bundle", {"query": "example", "previous": r["snapshot"]})
        self.assertIn("unchanged", again)

    def test_stats(self):
        proc = subprocess.run([sys.executable, CLI, "status", "--stats"], input='{"gaps":[]}',
                              text=True, capture_output=True, timeout=5)
        self.assertEqual(proc.returncode, 0)
        self.assertEqual(json.loads(proc.stderr)["returned_bytes"], len(proc.stdout.encode()))

    def test_status_categories(self):
        d = self.cli("status", {"gaps": [{"code": "a"}]*6 + [{"code":"b"}]})
        self.assertEqual(d["sample_counts"], {"a": 6, "b": 1})

    def test_batch(self):
        call = {"name": "get_outline", "arguments": {"path": "a.py"}}
        result = self.cli("batch", {"calls": [call, call]})
        self.assertEqual(len(result["results"]), 2)
        self.assertEqual(result["metrics"]["calls"], 2)
        self.assertEqual(result["results"][0], result["results"][1])

    def test_go_incomplete(self):
        self.cli("test_summary", {"exit": 0, "log":
            '{"Action":"pass","Test":"ok"}\n{"Action":"run","Test":"unfinished"}'}, 1)

    def test_dirty_check(self):
        (self.root / "a.py").write_text("trailing   \n")
        self.assertNotEqual(self.cli("workspace_delta", {}, 1)["check_exit"], 0)

    def test_bad_arguments(self):
        self.cli("batch", {"calls": [{"name": "get_outline", "arguments": {}}]}, 1)
        self.cli("test_summary", {"exit": 0, "log": [
            {"filePath": "a", "errorCount": 1, "messages": []}]}, 1)

    def test_skill(self):
        skill = CLI.parents[1] / "crates/cgrx-cli/assets/cgrx-code-discovery/SKILL.md"
        text = skill.read_text()
        for word in ["cgrx-local", "workspace_delta", "context_delta", "test_summary", "ci_summary",
                     "job_summary", "search_bundle", "batch", "compaction", "--model-view"]:
            self.assertIn(word, text, word)


if __name__ == "__main__":
    unittest.main()
