"""Unix socket integration. Set CGRX_TEST_BINARY to a freshly built executable."""
import json
import os
from pathlib import Path
import subprocess as sp
import tempfile
import sys
import time
import unittest


@unittest.skipUnless(os.name == "posix" and os.getenv("CGRX_TEST_BINARY"), "requires Unix CGRX binary")
class Daemon(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory(dir="/tmp")
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.sock = str(self.root / "graph.sock")
        self.exe = os.environ["CGRX_TEST_BINARY"]
        self.env = dict(os.environ, CGRX_USAGE_LOG=str(self.root / "usage"),
                        CGRX_MEMORY_EMBEDDINGS="off", CGRX_RESOURCE_DIR=str(self.root / "leases"))
        self.env.pop("CGRX_TOOLSET", None)

    def start(self, *options):
        proc = sp.Popen([self.exe, "daemon", self.sock, "--toolset", "full","--response-profile","full", *options],
                        env=self.env, stdout=sp.PIPE, text=True)
        self.addCleanup(self.stop, proc)
        self.assertEqual(proc.stdout.readline().strip(), "ready")
        return proc

    @staticmethod
    def stop(proc):
        if proc.poll() is None:
            proc.terminate()
            proc.wait(timeout=10)
        proc.stdout.close()

    def repo(self, name):
        p = self.root / name
        p.mkdir()
        (p / "main.rs").write_text("fn Same() {}\nfn caller() { Same(); }")
        for args in (["init","-q"],["add","."],["-c","user.name=Test","-c","user.email=test@example.invalid","commit","-qm","test"]):
            sp.run(["git",*args],cwd=p,check=True)
        return p

    def request(self, repo, name="status", **args):
        req = dict(jsonrpc="2.0", id=1, method="tools/call",
                   params=dict(name=name, arguments=dict(repo=str(repo), **args)))
        result = sp.run([self.exe, "connect", self.sock], input=json.dumps(req)+"\n",
                        stdout=sp.PIPE, text=True, timeout=30, check=True)
        return json.loads(result.stdout)

    def test_share_and_refresh(self):
        a,b = self.repo("a"),self.repo("b")
        owner = self.start()
        import socket
        with socket.socket(socket.AF_UNIX) as idle:
            idle.connect(self.sock)
            first = self.request(a)["result"]["structuredContent"]
            self.assertEqual(first["server"]["pid"],owner.pid)
            self.request(b)
            again = self.request(a)["result"]["structuredContent"]
            self.assertEqual(first["snapshot"],again["snapshot"])
            self.assertEqual([json.loads(l)["cache"] for l in (self.root/"usage").read_text().splitlines()],["miss","miss","hit"])
            handle = self.request(a,"orient",task="Same",budget=1,mode="PRECISE",
                scope=dict(include=["main.rs"],exclude=[],relation_kinds=["CALLS"],max_depth=1))["result"]["structuredContent"]["next_handles"][0]
            self.assertEqual(self.request(a,"expand",handle=handle,budget=800)["error"]["data"]["code"],"cgrx.handle_not_found")
            (a/"main.rs").write_text("fn Updated() {}")
            hit = self.request(a,"search_graph",query="Updated")["result"]["structuredContent"]
            self.assertEqual(hit["matches"][0]["symbol"],"Updated")
            self.assertNotEqual(first["snapshot"],hit["snapshot"])
            self.assertEqual(self.request(b,"search_graph",query="Updated")["result"]["structuredContent"]["matches"],[])
        self.stop(owner)
        replacement = self.start()
        self.assertEqual(self.request(a)["result"]["structuredContent"]["server"]["pid"],replacement.pid)

    def test_private_endpoint(self):
        Path(self.sock).write_text("keep")
        def refused():
            self.assertNotEqual(sp.run([self.exe,"daemon",self.sock],timeout=5).returncode,0)
        refused()
        self.assertEqual(Path(self.sock).read_text(),"keep")
        Path(self.sock).unlink()
        self.root.chmod(0o755)
        refused()
        self.root.chmod(0o700)
        self.start()
        refused()

    def test_idle_expiry_and_concurrent_clients(self):
        import concurrent.futures
        a = self.repo("a")
        owner = self.start("--idle-seconds", "1")
        with concurrent.futures.ThreadPoolExecutor(max_workers=4) as pool:
            results = list(pool.map(self.request, [a]*4))
        for r in results:
            self.assertEqual(r["result"]["structuredContent"]["server"]["pid"],owner.pid)
        time.sleep(1.25)
        self.request(a)
        events = [json.loads(l)["cache"] for l in (self.root/"usage").read_text().splitlines()]
        self.assertEqual(events, ["miss","hit","hit","hit","miss"])

    def test_bundle_reuses_graph_and_keeps_deltas_private(self):
        a = self.repo("a")
        self.env.update(CGRX_BUNDLE_PYTHON=sys.executable,
                        CGRX_BUNDLE_READS="status,search_graph,prepare_task_context")
        self.start()
        self.request(a)
        bundle = self.request(a,"batch",calls=[dict(name="search_graph",arguments=dict(query="Same"))])
        self.assertIn("Same",str(bundle["result"]))
        self.assertEqual(json.loads((self.root/"usage").read_text().splitlines()[-1])["cache"],"hit")
        for _ in range(2):
            data = self.request(a,"context_delta",items=dict(message="hello"),scope="test")
            self.assertEqual(data["result"]["structuredContent"]["changes"],dict(message="hello"))


if __name__ == "__main__":
    unittest.main()
