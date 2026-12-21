"""Exercise the actual CGRX stdio endpoint without a network or model."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

from test_mcp_resources import BINARY, Client

ROOT = Path(__file__).resolve().parents[1]
CLI = ROOT / "scripts/cgrx_local.py"
LOCAL = {"batch", "search_bundle", "workspace_delta", "context_delta",
         "test_summary", "job_summary", "ci_summary"}


class Bundles(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.repo = self.root / "example"
        self.repo.mkdir()
        (self.repo / "example.py").write_text("def entry():\n    return 'sample'\n")
        for args in (["init", "-q"], ["add", "."], ["-c", "user.name=Test", "-c",
                     "user.email=t@example.org", "commit", "-qm", "base"]):
            subprocess.run(["git", *args], cwd=self.repo, capture_output=True, check=True)
        self.log = self.root / "events.jsonl"
        self.env = {"CGRX_BUNDLE_PYTHON": sys.executable, "CGRX_USAGE_LOG": str(self.log),
                    "CGRX_BUNDLE_READS": "status,search_graph,prepare_task_context,get_outline,memory_recall"}
        self.client = self.connect("full")

    def connect(self, preset):
        c = Client(self.root, ("--toolset", preset), extra_env=self.env)
        self.addCleanup(c.close)
        return c

    def test_registration(self):
        def names(c):
            return {t["name"] for t in c.rpc("tools/list", {})["result"]["tools"]}
        self.assertTrue(LOCAL <= names(self.client))
        self.assertFalse(LOCAL & names(self.connect("minimal")))

    def test_search(self):
        result = self.client.tool("search_bundle", self.repo, query="entry")
        self.assertEqual(result["mode"], "search")
        self.assertIn("entry", str(result["results"]))
        full = self.client.tool("search_bundle", self.repo, query="entry function")
        self.assertEqual(full["mode"], "bundle")
        self.assertEqual(len(full["results"]), 2)

    def test_batch(self):
        call = {"name": "get_outline", "arguments": {"path": "example.py"}}
        result = self.client.tool("batch", self.repo, calls=[call, call, {
            "name": "memory_recall", "arguments": {"query": "example", "include_code": False}}])
        self.assertEqual(result["deduplicated"], 1)
        self.assertEqual(result["results"][0], result["results"][1])
        self.assertEqual(result["errors"], [])
        self.assertIn("entry", str(result))
        partial = self.client.tool("batch", self.repo, calls=[call, {"name": "get_outline"}])
        self.assertTrue(partial["partial"])
        self.assertIn("entry", str(partial["results"][0]))
        self.assertTrue(partial["errors"])

    def test_guard(self):
        for call in [{"name": "batch"}, {"name": "memory_record"}, {"name": "review_change"},
                     {"name": "get_outline", "arguments": {"repo": "/"}}]:
            self.assertIn("error", self.client.raw_tool("batch", self.repo, calls=[call]))
        self.assertIn("error", self.client.raw_tool("workspace_delta", "@shared"))
        self.assertIn("error", self.client.raw_tool("workspace_delta", self.root))
        self.assertIn("error", self.client.raw_tool("test_summary", self.repo, command="false"))
        self.assertIn("error", self.client.raw_tool("batch", self.repo, calls=[{"name":"status"}]*9))

    def test_workspace_and_cli(self):
        (self.repo / "new.py").write_text("untracked")
        result = self.client.tool("workspace_delta", self.repo)
        self.assertIn("new.py", result["changes"])
        p = subprocess.run([sys.executable, CLI, "workspace_delta"], cwd=self.repo,
                           text=True, input="", capture_output=True)
        self.assertEqual(p.returncode, 0, p.stderr)
        self.assertEqual(json.loads(p.stdout)["changes"], result["changes"])

    def test_deltas(self):
        data = {"a": "x"*600, "b": "y"}
        r = self.client.tool("context_delta", self.repo, items=data)
        self.assertEqual(r["changes"], data)
        data["b"] = "z"
        r2 = self.client.tool("context_delta", self.repo, items=data, previous=r["handle"])
        self.assertEqual(r2["changes"], {"b": "z"})
        r3 = self.client.tool("context_delta", self.repo, items=data, previous="bad-handle")
        self.assertEqual(r3["changes"], data)
        self.assertTrue(r3["reset"])

    def test_summaries_and_metrics(self):
        ci = self.client.tool("ci_summary", self.repo, checks=[{"id": 4, "status": "failure"}])
        self.assertTrue(ci["failures"])
        job = self.client.tool("job_summary", self.repo, events=[{"id": 9, "status": "running"}]*50)
        self.assertTrue(job["partial"])
        r = self.client.tool("test_summary", self.repo, log="bad.ts(2,1): error TS123: secretMarker", exit=1)
        self.assertEqual(r["exit"], 1)
        self.assertIn("secretMarker", str(r["failures"]))
        events = self.log.read_text()
        self.assertNotIn("secretMarker", events)
        self.assertNotIn(str(self.repo), events)
        event = next(json.loads(l) for l in events.splitlines() if json.loads(l)["tool"] == "job_summary")
        self.assertGreater(event["baseline_tokens"], event["returned_tokens"])

    def test_cli_pipeline(self):
        p = subprocess.run([sys.executable, CLI, "check", "--", sys.executable, "-c",
                            "print('x.ts(1,1): error TS123: broken');raise SystemExit(7)"],
                           cwd=self.repo, capture_output=True, text=True,
                           env=os.environ | {"HOME": str(self.root), "TMPDIR": str(self.root)})
        self.assertEqual(p.returncode, 7, p.stderr)
        self.assertIn("broken", str(json.loads(p.stdout)["failures"]))
        self.assertIn("broken", Path(json.loads(p.stdout)["local_log"]).read_text())
        (self.root / ".codex").mkdir(exist_ok=True)
        (self.root / ".codex/config.toml").write_text('[mcp_servers.cgrx]\nenabled_tools=["status"]\n')
        q = subprocess.run([sys.executable, CLI, "batch"], input='{"calls":[{"name":"memory_record"}]}',
                           cwd=self.repo, capture_output=True, text=True, env=os.environ | {"HOME": str(self.root)})
        self.assertNotEqual(q.returncode, 0)
        self.assertIn("read", q.stderr.lower())

    def test_check_counter(self):
        state = self.root / ".local/state/cgrx-savings"
        state.mkdir(mode=0o700,parents=True)
        p = subprocess.run([sys.executable, CLI, "check", "--", sys.executable, "-c",
                            "print('ok  example  0.1s')"], cwd=self.repo, text=True,
                           env=os.environ | {"HOME": str(self.root), "TMPDIR": str(self.root)}, capture_output=True)
        self.assertEqual(p.returncode, 0)
        self.assertFalse(json.loads(p.stdout)["partial"])
        metadata = (state / "checks.jsonl").read_text()
        self.assertNotIn("example", metadata)
        self.assertGreater(json.loads(metadata)["source_bytes"],0)

    def test_status_and_view(self):
        for i in range(7):
            (self.repo / f"new-{i}.py").write_text("new")
        r = self.client.raw_tool("workspace_delta", self.repo, model_view=True)["result"]
        self.assertIn("changes[7:]", r["content"][0]["text"])
        self.assertEqual(len(r["structuredContent"]["changes"]),7)
        self.assertIn("error",self.client.raw_tool("search_bundle",self.repo,query="x",budget=0))
        self.assertIn("error",self.client.raw_tool("context_delta",self.repo,items={},previous=123))

    def test_count_text(self):
        p = subprocess.run([BINARY, "count-text"], input='"hello world"\n""\n',
                           capture_output=True, text=True, check=True)
        self.assertEqual(p.stdout.split(), ["2","0"])

    def test_auto(self):
        def ws(**kw):
            return self.client.tool("workspace_delta", self.repo, scope="task", compact=True, **kw)
        path=self.repo/"example.py"
        path.write_text("changed\n")
        self.assertIn("example.py",ws()["changes"])
        self.assertEqual(ws()["changes"],{})
        self.assertIn("example.py",ws(reset=True)["changes"])
        def read(name="example.py"):
            return self.client.tool("context_delta",self.repo,scope="task",
                                    ranges=[dict(path=name,start=1,end=1)])
        self.assertIn("changed",str(read()["changes"]))
        self.assertEqual(read()["unchanged"],1)
        path.write_text("again\n")
        self.assertIn("again",str(read()["changes"]))
        for bad in ["../example.py",".git/config","other.py"]:
            self.assertIn("error",self.client.raw_tool("context_delta",self.repo,
                ranges=[dict(path=bad,start=1,end=1)]))
        path.unlink()
        path.symlink_to(self.repo/".git/config")
        self.assertIn("error",self.client.raw_tool("context_delta",self.repo,
            ranges=[dict(path="example.py",start=1,end=1)]))

    def test_expand(self):
        r=self.client.tool("search_bundle",self.repo,query="missingSymbolXYZ")
        self.assertEqual(len(r["results"]),2)
        self.assertTrue(r["expanded"])
        for i in range(9):
            (self.repo/f"file{i}.py").write_text(f"def entry{i}():\n    pass\n")
        page=self.client.tool("search_bundle",self.repo,query="entry")
        self.assertTrue(page["expanded"],str(page)[:250])
        self.assertGreater(len(page["results"][0]["matches"]),5)

    def test_ci_check(self):
        p=subprocess.run([sys.executable,CLI,"check","--",sys.executable,"-c",
            "import json;print(json.dumps({'jobs':[{'id':1,'conclusion':'success'}]}))"],
            cwd=self.repo,capture_output=True,text=True,env=os.environ|{"HOME":str(self.root),"TMPDIR":str(self.root)})
        self.assertEqual(json.loads(p.stdout)["transitions"],[["1","success"]])

    def test_compact_git_view(self):
        for i in range(10):
            (self.repo/f"repeated directory with spaces {i}.py").write_text("before\n")
        subprocess.run(["git","add","."],cwd=self.repo,check=True)
        subprocess.run(["git","-c","user.name=Test","-c","user.email=t@example.org",
                        "commit","-qm","files"],cwd=self.repo,check=True)
        for i in range(10):
            (self.repo/f"repeated directory with spaces {i}.py").write_text("after\n")
        (self.repo/"untracked.py").write_text("new")
        def view(scope, **kw):
            return self.client.raw_tool("workspace_delta",self.repo,scope=scope,
                                        compact=True,model_view=True,**kw)["result"]
        r=view("one")
        v=r["structuredContent"]
        lines=r["content"][0]["text"].splitlines()
        self.assertEqual(lines[0],"check_exit: 0")
        rows=[json.loads(line) for line in lines if line.startswith("[")]
        self.assertEqual({p:s for p,s,a,d in rows},v["changes"])
        self.assertEqual("".join(f"{a}\t{d}\t{p}\n" for p,s,a,d in rows if a is not None),v["stat"])
        self.assertLess(r["_meta"]["returned_tokens"],r["_meta"]["baseline_tokens"])
        self.assertEqual(view("one")["structuredContent"]["unchanged"],11)
        self.assertEqual(view("two")["structuredContent"]["changes"],v["changes"])
        self.assertEqual(view("one",reset=True)["structuredContent"]["changes"],v["changes"])
        (self.repo/"example.py").write_text("bad  \n")
        failed=view("three")
        self.assertNotEqual(failed["structuredContent"]["check_exit"],0)
        self.assertIn("trailing whitespace",failed["content"][0]["text"])

    def test_skill_prefers_mcp(self):
        self.assertIn("compact=true, model_view=true",(ROOT/"crates/cgrx-cli/assets/cgrx-code-discovery/SKILL.md").read_text())
        text=(ROOT/"crates/cgrx-cli/assets/cgrx-code-discovery/SKILL.md").read_text()
        for word in ("MCP first", "cgrx-local check", "cgrx-savings", "memory_recall","ranges","compact","reset"):
            self.assertIn(word,text,word)


if __name__ == "__main__":
    unittest.main()
