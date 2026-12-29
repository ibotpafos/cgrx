"""Unix socket integration. Set CGRX_TEST_BINARY to a freshly built executable."""
import json
import os
import signal
import shutil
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
        self.env = dict(os.environ, CGRX_MCP_MODE="classic", CGRX_USAGE_LOG=str(self.root / "usage"),
                        CGRX_MEMORY_EMBEDDINGS="off", CGRX_RESOURCE_DIR=str(self.root / "leases"))
        self.env.pop("CGRX_TOOLSET", None)

    def start(self, *options):
        proc = sp.Popen([self.exe, "daemon", self.sock, "--toolset", "full","--response-profile","full", *options],
                        env=self.env, stdout=sp.PIPE, text=True, start_new_session=True)
        self.addCleanup(self.stop, proc)
        self.assertEqual(proc.stdout.readline().strip(), "ready")
        return proc

    @staticmethod
    def stop(proc):
        if proc.poll() is None:
            # Stop index workers before the fixture removes their managed cache.
            try:
                os.killpg(proc.pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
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

    @unittest.skipUnless(sys.platform == "darwin", "macOS only")
    def test_computer_opt_in(self):
        self.env.update(CGRX_MCP_MODE="code", CGRX_COMPUTER_PYTHON=sys.executable)
        self.start()
        repo = self.repo("mac")
        def execute(code):
            return self.request(repo, "execute", code=code)["result"]["structuredContent"]
        result = execute("await cgrx.status({brief:true}); return typeof cgrx.computer")
        self.assertEqual(result["result"], "function", result)
        self.assertFalse(result["partial"])
        features = execute("return [typeof cgrx.workflow.run,typeof cgrx.desktop.app('Fixture').window(1).map,cgrx.workflow.tokens('hello')]")
        self.assertEqual(features.get("result"), ["function","function",1],features)
        measured = execute("return (await cgrx.workflow.measure('status',{brief:true})).resultTokens")
        self.assertGreater(measured.get("result",0),0,measured)
        refused = execute("await cgrx.workflow.run('vocal-check',{id:1})")
        self.assertIn("audio authorization",str(refused))
        bad = execute("await cgrx.workflow.run('unknown',{})")
        self.assertIn("Unknown workflow",str(bad))
        checkpoint = execute("return await cgrx.workflow.run('checkpoint',{task_id:'fixture',fact:'test',source_kind:'agent',source_ref:'test',confidence:900,confirm:true})")
        self.assertTrue(checkpoint.get("result",{}).get("verified"),checkpoint)
        invalid = execute("await cgrx.computer({pid:0,steps:[['list']]})")
        self.assertIn("positive PID", str(invalid))
        desktop = execute("return typeof cgrx.desktop.app('Calculator').run")
        self.assertEqual(desktop.get("result"), "function", desktop)
        local = execute("const w=cgrx.desktop.app('Fixture').window(1);return [typeof w.inspect,typeof w.analyzeAudio,typeof w.batch]")
        self.assertEqual(local.get("result"), ["function"] * 3, local)
        adjust = execute("return typeof cgrx.desktop.app('Fixture').adjust")
        self.assertEqual(adjust.get("result"), "function", adjust)
        invalid_group = execute("await cgrx.desktop.app('Fixture').adjust('X',{Gain:NaN})")
        self.assertIn("numeric parameters", str(invalid_group))
        invalid_window = execute("return cgrx.desktop.app('Fixture').window(0).inspect()")
        self.assertIn("window ID", str(invalid_window))
        invalid_batch = execute("return cgrx.desktop.app('Fixture').window(1).batch([{op:'clickAt'}])")
        self.assertIn("local operation", str(invalid_batch))
        logic = execute("return typeof cgrx.logic.bind")
        self.assertEqual(logic.get("result"), "function", logic)
        invalid = execute("await cgrx.logic.bind(0, 'Test').mixer.open()")
        self.assertIn("Logic window", str(invalid))
        plan = execute("return typeof cgrx.logic.bind(42, 'Fixture').run")
        self.assertEqual(plan.get("result"), "function", plan)
        bad = execute("await cgrx.desktop.app(0).run([['list']])")
        self.assertIn("positive PID", str(bad))

    @unittest.skipUnless(sys.platform == "darwin", "macOS only")
    def test_logic_plan(self):
        # Isolate the executable so this test cannot load the live AX adapter.
        self.exe = shutil.copy2(self.exe, self.root / "cgrx")
        scripts = Path(__file__).resolve().parent
        sp.run(["swiftc", "-parse-as-library", scripts / "logic.swift", scripts / "test_logic.swift",
                "-o", self.root / "cgrx-logic"], check=True)
        self.env.update(CGRX_MCP_MODE="code", CGRX_COMPUTER_PYTHON=sys.executable)
        self.start()
        repo = self.repo("logic")

        def execute(expr, title="Fixture"):
            code = f"return await cgrx.logic.bind(42, '{title}').{expr}"
            return self.request(repo, "execute", code=code)["result"]["structuredContent"]

        self.assertIs(execute("status()")["result"]["mixer"], False)
        self.assertEqual(execute("track.select('Track 2 “Test”')")["result"]["changed"], 1)
        result = execute("run({mixer:true, track:'Track 1 “Test”', volume:-6})")
        self.assertEqual(result.get("result"), {"done": 3, "changed": 2}, result)
        self.assertEqual(result["calls"], 1)
        self.assertEqual(execute("mixer.close()")["result"]["changed"], 0)
        self.assertEqual(execute("track.volume(-3)")["result"]["changed"], 0)
        self.assertEqual(execute("analyze()")["result"]["selected"], ["Track 1 “Test”"])
        self.assertIn("Window changed", str(execute("mixer.open()", "Different")))
        self.assertIn("found 2", str(execute("track.select('Other')")))
        self.assertIn("2 track", str(execute("run({mixer:true,track:'Missing'})")))
        self.assertIn("validate", str(execute("run({mixer:true,volume:9})")))
        self.assertIn("validate", str(execute("track.volume(false)")))
        self.assertIn("validate", str(execute("run({click:true})")))
        self.assertIn("plug-in button", str(execute("plugin.open('Missing')")))

    @unittest.skipUnless(sys.platform == "darwin", "macOS only")
    def test_browser_opt_in(self):
        self.env.update(CGRX_MCP_MODE="code", CGRX_BROWSER_PYTHON=sys.executable, CGRX_BROWSER_ORIGINS="https://example.org")
        self.env.pop("CGRX_COMPUTER_PYTHON", None)
        self.start()
        repo = self.repo("browser")
        def execute(code):
            return self.request(repo, "execute", code=code)["result"]["structuredContent"]
        kinds = execute("return [typeof cgrx.browser,typeof cgrx.computer]")
        self.assertEqual(execute("return typeof cgrx.logic")["result"], "undefined")
        self.assertEqual(kinds["result"], ["function", "undefined"])
        self.assertEqual(execute("await cgrx.browser({steps:[['close']]})")["result"], {"done": 1})

    @unittest.skipUnless(sys.platform == "darwin", "macOS only")
    def test_browser_read_only(self):
        self.env.update(CGRX_MCP_MODE="code", CGRX_BROWSER_PYTHON=sys.executable,
                        CGRX_BROWSER_ORIGINS="https://example.org", CGRX_READ_ONLY="1")
        self.start()
        response = self.request(self.repo("readonly"), "execute", code="return typeof cgrx.browser")
        self.assertEqual(response["result"]["structuredContent"]["result"], "undefined")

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

    def core(self):
        req = dict(jsonrpc="2.0", id=2, method="cgrx/core", params={})
        out = sp.check_output([self.exe, "connect", self.sock],
                              text=True, input=json.dumps(req)+"\n", timeout=15)
        return json.loads(out)["result"]

    def test_working_checkpoint_without_graph(self):
        a = self.repo("checkpoint")
        self.start()
        data = dict(task_id="task", memory_kind="working")
        record = dict(data, fact="verified local fixture", confidence=900,
                      source_kind="agent", source_ref="test")
        for duplicate in (False, True):
            reply = self.request(a, "memory_record", **record)["result"]["structuredContent"]
            self.assertEqual(reply["duplicate"], duplicate)
        for _ in range(2):
            reply = self.request(a, "memory_recall", include_code=False, **data)
            self.assertIn(record["fact"], str(reply))
        self.assertFalse((a/".git/cgrx/managed/.cgrx/CURRENT").exists())

    def test_watch_without_foreground_lookup(self):
        a = self.repo("a")
        registry = self.root / "projects.json"
        registry.write_text(json.dumps([str(a),str(a)+"/."]))
        self.start("--registry",str(registry))
        def wait(count):
            end = time.monotonic()+12
            while time.monotonic()<end:
                state = self.core()
                self.assertEqual(len(state["projects"]),1)
                project = state["projects"][0]
                if project["completed"]>=count:
                    return project
                time.sleep(.1)
            self.fail(str(project))
        start = wait(1)
        self.assertGreater(start["resident_bytes"], 0)
        self.assertIn("last_eviction", start)
        self.assertIn("recommendation", start)
        self.assertIn("memory_store_bytes", start)
        health = json.loads(sp.check_output([self.exe, "doctor", self.sock, "--json"], timeout=10))
        self.assertEqual(health["projects"][0]["root"], str(a))
        self.assertEqual(len(health["workers"]),1)
        self.assertGreater(health["workers"][0]["resident_bytes"],0)
        self.assertGreaterEqual(health["footprint_bytes"], start["resident_bytes"] // 2)
        self.assertNotEqual(sp.run([self.exe,"doctor",str(a),"--json"],capture_output=True).returncode,0)
        for i in range(10):
            (a/"main.rs").write_text(f"fn Edited{i}() {{}}")
        changed = wait(2)
        self.assertNotEqual(start["snapshot"],changed["snapshot"])
        self.assertEqual(changed["failed"],0)
        self.assertEqual(changed["completed"],2)
        self.assertIn(changed["pressure"], ["normal", "cpu", "memory"])
        self.assertIn("load_per_cpu",changed)
        self.assertTrue(changed["resident"])
        self.assertEqual(changed["watch_errors"],0)
        self.assertEqual(self.request(a,"search_graph",query="Edited9")["result"]["structuredContent"]["matches"][0]["symbol"],"Edited9")
        (a/"main.rs").unlink()
        wait(3)
        self.assertEqual(self.request(a,"search_graph",query="Edited9")["result"]["structuredContent"]["matches"],[])
        (a/"main.rs").write_text("fn Immediate() {}")
        self.assertTrue(self.request(a,"search_graph",query="Immediate")["result"]["structuredContent"]["matches"])

    def test_registered_graphs_are_independent(self):
        self.check_graphs_are_independent(registered=True)

    def test_unregistered_graphs_are_independent(self):
        self.check_graphs_are_independent(registered=False)

    def check_graphs_are_independent(self, registered):
        import shutil
        import concurrent.futures
        a,b = self.repo("a"), self.repo("b")
        file = self.root / "projects.json"
        file.write_text(json.dumps([str(a),str(b)]))
        wrapper = self.root / "slow-git"
        wrapper.write_text("""#!/bin/sh
if [ "$PWD" = "$SLOW_ROOT" ] && [ -f "$COUNT" ]; then
    case " $* " in *" status "*) echo status >> "$COUNT";; esac
fi
if [ "$PWD" = "$SLOW_ROOT" ] && [ -f "$PAUSE" ] && [ "$1" != rev-parse ]; then
    touch "$ENTERED"
    i=0
    while test -f "$PAUSE" && test "$i" -lt 100; do sleep .05; i=$((i+1)); done
fi
exec "$REAL_GIT" "$@"
""")
        wrapper.chmod(0o700)
        pause = self.root/"pause"
        entered = self.root/"entered"
        counter = self.root/"count"
        self.env.update(CGRX_GIT=str(wrapper), REAL_GIT=shutil.which("git"), COUNT=str(counter),
                        SLOW_ROOT=str(a), PAUSE=str(pause), ENTERED=str(entered))
        deadline=time.monotonic()+15
        if registered:
            self.start("--registry",str(file))
            while not all(p["completed"] for p in self.core()["projects"]):
                self.assertLess(time.monotonic(),deadline)
                time.sleep(.05)
        else:
            self.start("--max-repos","2")
            for repo in (a,b):
                self.assertFalse(self.request(repo)["result"].get("isError", False))
        pause.touch()
        with concurrent.futures.ThreadPoolExecutor(6) as pool:
            slow=pool.submit(self.request,a)
            try:
                while not entered.exists():
                    self.assertLess(time.monotonic(),deadline)
                    time.sleep(.02)
                handshake = json.dumps(dict(jsonrpc="2.0",id=4,method="tools/list"))+"\n"
                tools = sp.check_output([self.exe,"connect",self.sock],input=handshake,text=True,timeout=2)
                self.assertIn("tools",json.loads(tools)["result"])
                self.assertFalse(pool.submit(self.request,b,brief=True).result(timeout=2)["result"].get("isError", False))
                recall = pool.submit(self.request,a,"memory_recall",task_id="paused",
                                     memory_kind="working",include_code=False)
                self.assertIn("result",recall.result(timeout=2))
                brief=pool.submit(self.request,a,brief=True)
                queued = [pool.submit(self.request,a,brief=True) for _ in range(3)]
                with self.assertRaises(concurrent.futures.TimeoutError):
                    brief.result(timeout=.35)
                self.assertFalse(slow.done())
                counter.touch()
            finally:
                pause.unlink()
            self.assertIn("result",slow.result(timeout=5))
            self.assertIn("result",brief.result(timeout=5))
            for other in queued:
                self.assertIn("result",other.result(timeout=5))
            calls = counter.read_text().splitlines()
            self.assertEqual(len(calls),1)
            self.request(a,brief=True)
            self.assertEqual(len(counter.read_text().splitlines()),2)
        if not registered:
            return
        (b/"main.rs").write_text("fn Fresh() {}")
        status=self.request(b)["result"]["structuredContent"]
        self.assertTrue(status["similarity_index"]["on_demand"])
        self.assertFalse(status["similarity_index"]["building"])
        self.assertFalse(status["similarity_index"]["ready"])
        result=self.request(b,"suggest_refactors",scope="main.rs",language="rust")
        self.assertIn("result",result)
        deadline=time.monotonic()+5
        while not self.request(b)["result"]["structuredContent"]["similarity_index"]["ready"]:
            self.assertLess(time.monotonic(),deadline)
            time.sleep(.05)

    def test_idle_registry_capacity_is_shared(self):
        self.check_shared_capacity(warm=True)

    def test_initial_warmup_does_not_displace_borrowers(self):
        self.check_shared_capacity(warm=False)

    def check_shared_capacity(self, warm):
        a,b,c,d = (self.repo(n) for n in ("watched","one","two","three"))
        registry=self.root/"projects.json"
        registry.write_text(json.dumps([str(a)]))
        self.start("--registry",str(registry),"--max-repos","3")
        if warm:
            end = time.monotonic() + 12
            while not self.core()["projects"][0]["completed"]:
                self.assertLess(time.monotonic(), end)
                time.sleep(.05)
        for root in (b,c,d,b,c,d):
            self.assertIn("structuredContent",self.request(root)["result"])
        rows = (self.root/"usage").read_text().splitlines()
        self.assertEqual([json.loads(r)["cache"] for r in rows[-3:]], ["hit"]*3)
        self.assertIn("structuredContent",self.request(a)["result"])
        self.assertTrue(self.core()["projects"][0]["resident"])

    def test_registered_graph_survives_spare_slot_turnover(self):
        a,b,c = (self.repo(n) for n in ("tracked","one","two"))
        registry=self.root/"projects.json"
        registry.write_text(json.dumps([str(a)]))
        self.start("--registry",str(registry),"--max-repos","2")
        for root in (a,b,c):
            self.assertIn("result",self.request(root))
        self.assertTrue(self.core()["projects"][0]["resident"])

    def test_parallel_usage_rows(self):
        import concurrent.futures
        a,b = self.repo("a"), self.repo("b")
        registry=self.root/"projects.json"
        registry.write_text(json.dumps([str(a),str(b)]))
        self.start("--registry",str(registry))
        with concurrent.futures.ThreadPoolExecutor(6) as pool:
            for result in pool.map(self.request,[a,b]*16):
                self.assertIn("result",result)
        rows=(self.root/"usage").read_text().splitlines()
        self.assertEqual(len(rows),32)
        self.assertTrue(all(json.loads(row)["ok"] for row in rows))

    def test_memory_pressure_delays_but_does_not_skip_foreground(self):
        a = self.repo("a")
        registry=self.root/"projects.json"
        registry.write_text(json.dumps([str(a)]))
        self.start("--registry",str(registry),"--memory-budget-mib","1")
        end=time.monotonic()+12
        while not self.core()["projects"][0]["completed"]:
            self.assertLess(time.monotonic(),end)
            time.sleep(.05)
        (a/"main.rs").write_text("fn UnderPressure() {}")
        while True:
            p=self.core()["projects"][0]
            if p["throttled"]:
                break
            self.assertLess(time.monotonic(),end)
            time.sleep(.05)
        self.assertEqual(p["pressure"],"memory")
        self.assertEqual(p["last_eviction"],"memory_budget")
        self.assertFalse(p["resident"])
        r=self.request(a,"search_graph",query="UnderPressure")
        self.assertEqual(r["result"]["structuredContent"]["matches"][0]["symbol"],"UnderPressure")

    def test_usage_report_identifies_slow_phases(self):
        events = []
        for field in ("admission_us","index_open_us","reclaim_us"):
            events.append(dict(event="tool_call",client="test",tool="status",ok=True,
                               timestamp_ms=1,session="s",latency_us=800000,
                               request_bytes=10,response_bytes=10,**{field:600000}))
        log = self.root/"events.jsonl"
        log.write_text("".join(json.dumps(row)+"\n" for row in events))
        report=json.loads(sp.check_output([self.exe,"usage-report","--json","--log",log]))
        self.assertEqual(report["slow_calls"]["by_phase"],{"admission":1,"index_open":1,"reclaim":1})

    def test_isolated_watches(self):
        a,b = self.repo("one"),self.repo("two")
        registry = self.root / "projects.json"
        registry.write_text(json.dumps([str(a),str(b)]))
        self.start("--registry",str(registry))
        def wait(count):
            end=time.monotonic()+12
            while time.monotonic()<end:
                state=self.core()["projects"]
                if all(p["completed"] for p in state) and state[1]["completed"]>=count:
                    return state
                time.sleep(.1)
            self.fail(str(state))
        first=wait(1)
        (a/"target").mkdir()
        (a/"target"/"ignored.rs").write_text("fn Generated() {}")
        (b/"next.rs").write_text("fn Added() {}")
        (b/"next.rs").replace(b/"main.rs")
        updated=wait(2)
        self.assertEqual(first[0]["completed"],updated[0]["completed"])
        self.assertNotEqual(first[1]["snapshot"],updated[1]["snapshot"])
        self.assertTrue(self.request(b,"search_graph",query="Added")["result"]["structuredContent"]["matches"])

    def test_reject_bad_registry(self):
        registry = self.root / "projects.json"
        for invalid in [["relative"],[str(self.root)],["/missing"],{"paths":[]}]:
            registry.write_text(json.dumps(invalid))
            self.assertNotEqual(sp.run([self.exe,"daemon",self.sock,"--registry",str(registry)],timeout=5).returncode,0)
        registry.write_text(json.dumps([str(self.repo("a")), str(self.repo("b"))]))
        self.assertNotEqual(sp.run([self.exe,"daemon",self.sock,"--max-repos","1",
                                   "--registry",str(registry)],timeout=5).returncode,0)
        registry.write_text("[]" + " " * (1024*1024))
        self.assertNotEqual(sp.run([self.exe,"daemon",self.sock,"--registry",str(registry)],timeout=5).returncode,0)

    def test_budget_then_idle(self):
        import fcntl
        a = self.repo("a")
        registry = self.root / "projects.json"
        registry.write_text(json.dumps([str(a)]))
        leases = Path(self.env["CGRX_RESOURCE_DIR"])
        leases.mkdir()
        def wait(predicate):
            end = time.monotonic()+8
            while time.monotonic()<end:
                status = self.core()["projects"][0]
                if predicate(status):
                    return status
                time.sleep(.1)
            self.fail(str(status))
        with (leases/"active-0.lock").open("w+") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            self.start("--registry",str(registry),"--max-active-requests","1","--idle-seconds","1")
            self.assertEqual(wait(lambda row:row["deferred"]>0)["completed"],0)
        wait(lambda row:row["completed"]==1)
        wait(lambda row:not row["resident"])
        (a/"main.rs").write_text("fn Newer() {}")
        self.assertFalse(wait(lambda row:row["events"]>0 and not row["pending"])["resident"])
        self.assertTrue(self.request(a,"search_graph",query="Newer")["result"]["structuredContent"]["matches"])

    def test_unregistered_brief_status_burst_refreshes_each_worktree(self):
        import concurrent.futures

        repos = [self.repo(name) for name in ("burst-a", "burst-b")]
        self.start("--max-repos", "2")
        before = {
            repo: self.request(repo, brief=True)["result"]["structuredContent"]["snapshot"]
            for repo in repos
        }
        for repo in repos:
            (repo / "main.rs").write_text(f"fn Updated_{repo.name[-1]}() {{}}")

        with concurrent.futures.ThreadPoolExecutor(max_workers=12) as pool:
            burst = [(repo, pool.submit(self.request, repo, brief=True)) for repo in repos * 6]
            for repo, pending in burst:
                status = pending.result()["result"]["structuredContent"]
                self.assertNotEqual(status["snapshot"], before[repo])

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
