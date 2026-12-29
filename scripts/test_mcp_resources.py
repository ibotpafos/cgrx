"""MCP lifecycle regressions. CGRX_TEST_BINARY selects a built executable.

No network or model is needed by default. Set CGRX_RUN_SEMANTIC_RESOURCE_TEST=1
with an existing CGRX_MEMORY_MODEL_CACHE for the real inference-session case.
"""
import concurrent.futures
import json
import os
from pathlib import Path
import selectors
import shutil
import subprocess
import sys
import tempfile
import time
import unittest

BINARY = Path(os.environ.get("CGRX_TEST_BINARY", "target/debug/cgrx")).resolve()


def records(value):
    if "cols" in value:
        return [dict(zip(value["cols"], row)) for row in value["rows"]]
    return value.get("results", [])


class Client:
    def __init__(self, fixture, flags=(), semantic=False, extra_env=None, command=None):
        env = dict(os.environ, CGRX_MEMORY_EMBEDDINGS="on" if semantic else "off",
                   CGRX_RESOURCE_DIR=str(fixture / "slots"))
        env.pop("CGRX_USAGE_LOG", None)
        env.update(extra_env or {})
        self.child = subprocess.Popen(
            command or [str(BINARY), "serve", "--multi-repo", "--response-profile", "full", *flags],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
            text=True, env=env)
        self.selector = selectors.DefaultSelector()
        self.selector.register(self.child.stdout, selectors.EVENT_READ)
        self.serial = 0
        self.rpc("initialize", {})

    def rpc(self, method, params):
        self.serial += 1
        self.child.stdin.write(json.dumps({"jsonrpc": "2.0", "id": self.serial,
                                         "method": method, "params": params}) + "\n")
        self.child.stdin.flush()
        return self.receive()

    def receive(self):
        if not self.selector.select(timeout=120):
            raise AssertionError("MCP response timed out")
        line = self.child.stdout.readline()
        if not line:
            raise AssertionError("MCP connection unexpectedly closed")
        value = json.loads(line)
        assert value["id"] == self.serial, value
        return value

    def raw_tool(self, name, repo, **arguments):
        return self.rpc("tools/call", {"name": name, "arguments": {"repo": str(repo), **arguments}})

    def tool(self, name, repo, **arguments):
        value = self.raw_tool(name, repo, **arguments)
        assert "error" not in value, value
        value = value["result"]
        assert not value.get("isError"), value
        return value.get("structuredContent") or json.loads(value["content"][0]["text"])

    def close(self):
        if self.child.stdin:
            try:
                self.child.stdin.close()
            except BrokenPipeError:
                pass
        try:
            self.child.wait(timeout=5)
        except subprocess.TimeoutExpired:
            self.child.kill()  # Only this test's own process.
            self.child.wait(timeout=5)
        self.child.stdout.close()
        self.selector.close()


@unittest.skipUnless(BINARY.is_file(), "build CGRX or set CGRX_TEST_BINARY")
class ResourceTests(unittest.TestCase):
    @unittest.skipUnless(shutil.which("tsc") and shutil.which("node"), "TypeScript unavailable")
    def test_auto_compiler_recovers_local_calls_after_import_overflow(self):
        (self.a / "local.ts").write_text("class A { static run() {} }\nfunction use() { A.run(); }")
        (self.a / "entry.ts").write_text('import { B } from "./dep0"; export function f() { B.run(); }')
        for i in range(130):
            (self.a / f"dep{i}.ts").write_text(f'export {{ B }} from "./dep{i+1}";')
        (self.a / "dep130.ts").write_text('export class B { static run() {} }')
        c = self.client("--toolset", "full", extra_env={"CGRX_MCP_MODE":"classic","CGRX_AUTO_COMPILER":"1"})
        status = c.tool("status", self.a)["auto_compiler"]
        self.assertEqual((status["edges"], status["failed"]), (1, 1), status)

    @unittest.skipUnless(shutil.which("tsc") and shutil.which("node"), "TypeScript unavailable")
    def test_auto_compiler_batch(self):
        for i, ext in enumerate(["ts"] * 15 + ["tsx"]):
            (self.a / f"case{i}.{ext}").write_text(
                f"class A{i} {{ static run{i}() {{}} }}\nfunction use{i}() {{ A{i}.run{i}(); }}")
        c = self.client("--toolset", "full", extra_env={"CGRX_MCP_MODE":"classic","CGRX_AUTO_COMPILER":"1"})
        status = c.tool("status", self.a)["auto_compiler"]
        self.assertEqual((status["edges"], status["omitted"], status["failed"]), (16, 0, 0), status)

    @unittest.skipUnless(shutil.which("tsc") and shutil.which("node"), "TypeScript unavailable")
    def test_auto_compiler_calls(self):
        source = self.a / "sample.ts"
        for i in range(14):
            (self.a/f"decoy{i}.ts").write_text(
                f"class B{i} {{}}\nfunction make{i}(x: any) {{ new B{i}(); x.run(); x.run(); }}")
        source.write_text("class A { static run() {} }\nfunction use() { A.run(); }")
        c = self.client("--toolset", "full", extra_env={"CGRX_MCP_MODE":"classic","CGRX_AUTO_COMPILER":"1"})
        def trace():
            return c.tool("trace_path", self.a, symbol="use", path="sample.ts", direction="callees", depth=1,
                          scope={"relation_kinds":["CALLS"]}, limit=10)
        first = trace()
        self.assertIn("run", [n["symbol"] for n in first["nodes"]])
        self.assertEqual(first, trace())
        compact=self.client("--toolset","full","--response-profile","token-efficient",
                            extra_env={"CGRX_MCP_MODE":"classic","CGRX_AUTO_COMPILER":"1"})
        self.assertEqual(compact.tool("status",self.a)["auto_compiler"]["edges"],1)
        source.write_text("class A { static run() {} }\nfunction use(a: typeof A) { a.run(); }")
        self.assertNotIn("run", [n["symbol"] for n in trace()["nodes"]])
        source.write_text("class A { run() {} }\nfunction use() { new A().run(); }")
        self.assertIn("run", [n["symbol"] for n in trace()["nodes"]])
        source.unlink()
        self.assertEqual(c.tool("status", self.a)["auto_compiler"]["edges"], 0)

    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="cgrx-resource-tests-")
        self.fixture = Path(self.temporary.name).resolve()
        self.clients = []
        self.a = self.repo("A", 111)
        self.b = self.repo("B", 222)

    def tearDown(self):
        for client in self.clients:
            client.close()
        self.temporary.cleanup()

    def repo(self, name, number):
        path = self.fixture / name
        path.mkdir()
        subprocess.run(["git", "-C", str(path), "init", "-q"], check=True)
        (path / "main.rs").write_text(f"fn Same() -> u32 {{ {number} }}\n")
        subprocess.run(["git", "-C", str(path), "add", "."], check=True)
        subprocess.run(["git", "-C", str(path), "-c", "user.name=Test", "-c",
                        "user.email=test@example.invalid", "commit", "-qm", "fixture"], check=True)
        return path

    def client(self, *flags, **kwargs):
        client = Client(self.fixture, flags, **kwargs)
        self.clients.append(client)
        return client

    @staticmethod
    def save(client, repo, fact="Keep the native resource lifecycle bounded"):
        value = client.tool("memory_record", repo, fact=fact, confidence=1000,
                            memory_kind="semantic", source_kind="tool", source_ref="resource-regression")
        return value.get("record", value)

    @staticmethod
    def orient(client, repo, task="Same"):
        return client.tool("orient", repo, task=task, budget=1,
                           scope={"include": ["main.rs"], "relation_kinds": ["CALLS"], "max_depth": 1})

    @staticmethod
    def inference_children(client):
        listing = subprocess.check_output(["ps", "-axo", "pid=,ppid=,args="], text=True)
        rows = [line.strip().split(maxsplit=2) for line in listing.splitlines()]
        return [int(row[0]) for row in rows if len(row) == 3
                and int(row[1]) == client.child.pid and "__memory-embed" in row[2]]

    def wait_for_queue(self, count):
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            if len(list((self.fixture / "slots").glob("wait-*.lock"))) >= count:
                return
            time.sleep(.01)
        self.fail(f"expected {count} queued requests")

    def test_idle_keepalive_wake_memory_and_expired_handle(self):
        client = self.client("--idle-seconds", "0.15")
        saved = self.save(client, self.a)
        handle = self.orient(client, self.a)["next_handles"][0]
        deadline = time.monotonic() + .5
        while time.monotonic() < deadline:
            self.assertEqual(client.rpc("ping", {})["result"], {})
            client.rpc("tools/list", {})
            time.sleep(.03)
        expired = client.raw_tool("expand", self.a, handle=handle, budget=1000)
        self.assertEqual(expired["error"]["data"]["code"], "cgrx.handle_not_found")
        state = client.tool("status", self.a)["resource_control"]
        self.assertGreaterEqual(state["reclaimed_repos"], 1)
        self.assertEqual(records(client.tool("memory_recall", self.a, id=saved["id"]))[0]["version"], 1)
        updated = client.tool("memory_update", self.a, id=saved["id"], expected_version=1,
                              reason="after native idle", record={"fact": "Idle memory state is durable",
                              "confidence": 1000, "memory_kind": "semantic", "source_kind": "tool",
                              "source_ref": "resource-regression"})
        self.assertEqual(updated.get("record", updated)["version"], 2)
        time.sleep(.25)
        self.assertEqual(records(client.tool("memory_recall", self.a, id=saved["id"]))[0]["version"], 2)

    def test_lru_replacement_isolates_worktrees_and_recovers_sources(self):
        client = self.client("--max-repos", "1")
        saved = self.save(client, self.a)
        handle = self.orient(client, self.a)["next_handles"][0]
        self.assertIn("222", client.tool("get_code_snippet", self.b, symbol="Same")["source"])
        self.assertEqual(records(client.tool("memory_recall", self.b, id=saved["id"])), [])
        response = client.raw_tool("expand", self.a, handle=handle, budget=1000)
        self.assertEqual(response["error"]["data"]["code"], "cgrx.handle_not_found")
        self.assertIn("111", client.tool("get_code_snippet", self.a, symbol="Same")["source"])
        self.assertEqual(records(client.tool("memory_recall", self.a, id=saved["id"]))[0]["version"], 1)

    @unittest.skipUnless(os.name == "posix", "OS file leases")
    def test_admission_failure_has_no_write_and_recovers_after_unlock(self):
        import fcntl
        slots = self.fixture / "slots"
        slots.mkdir()
        locks = [(slots / f"active-{i}.lock").open("w+") for i in range(2)]
        try:
            for lock in locks:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            client = self.client("--resource-wait-seconds", "0.01")
            response = client.raw_tool("memory_record", self.a, fact="This must not be written", confidence=900,
                                       source_kind="tool", source_ref="resource-regression")
            self.assertEqual(response["error"]["data"]["code"], "cgrx.resource_busy")
            self.assertEqual(response["error"]["code"], -32020)
            self.assertFalse(response["error"]["data"]["request_started"])
            self.assertNotIn("result", response)
            self.assertNotIn("result", client.raw_tool("status", self.a))
            self.assertFalse((self.a / ".cgrx/memory").exists())
        finally:
            for lock in locks:
                lock.close()
        self.assertEqual(records(client.tool("memory_recall", self.a)), [])
        self.assertEqual(self.save(client, self.a)["version"], 1)

    @unittest.skipUnless(os.name == "posix", "OS file leases")
    def test_admission_fifo_preserves_ordered_memory_updates(self):
        import fcntl
        seed = self.client("--max-active-requests", "1")
        saved = self.save(seed, self.a)
        clients = [self.client("--max-active-requests", "1", "--resource-wait-seconds", "60") for _ in range(8)]
        lock = (self.fixture / "slots/active-0.lock").open("r+")
        fcntl.flock(lock, fcntl.LOCK_EX)
        with concurrent.futures.ThreadPoolExecutor(max_workers=8) as pool:
            responses = []
            try:
                for index, client in enumerate(clients):
                    responses.append(pool.submit(client.tool, "memory_update", self.a, id=saved["id"],
                        expected_version=index+1, reason="FIFO regression", record={
                            "fact": f"Ordered update {index}", "confidence": 1000,
                            "source_kind": "tool", "source_ref": "resource-regression"}))
                    self.wait_for_queue(index+1)
            finally:
                lock.close()
            results = [response.result(timeout=75) for response in responses]
        self.assertEqual([r.get("record", r)["version"] for r in results], list(range(2, 10)))
        self.assertEqual(records(seed.tool("memory_recall", self.a, id=saved["id"]))[0]["version"], 9)
        self.assertEqual(list((self.fixture / "slots").glob("wait-*.lock")), [])

    @unittest.skipUnless(os.name == "posix", "OS file leases")
    def test_crashed_waiter_does_not_block_the_next_request(self):
        import fcntl
        slots = self.fixture / "slots"
        slots.mkdir()
        lock = (slots / "active-0.lock").open("w+")
        fcntl.flock(lock, fcntl.LOCK_EX)
        first = self.client("--max-active-requests", "1")
        second = self.client("--max-active-requests", "1")
        with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
            try:
                lost = pool.submit(first.tool, "status", self.a)
                self.wait_for_queue(1)
                following = pool.submit(second.tool, "status", self.b)
                self.wait_for_queue(2)
                first.child.kill()  # Only this test's own waiting MCP process.
                first.child.wait(timeout=5)
                with self.assertRaises(AssertionError):
                    lost.result(timeout=5)
            finally:
                lock.close()
            self.assertIn("resource_control", following.result(timeout=10))
        self.assertEqual(list(slots.glob("wait-*.lock")), [])

    def test_continuations_bound_oldest_expire_latest_expands(self):
        client = self.client()
        handles = [self.orient(client, self.a, task=f"Same {i}")["next_handles"][0] for i in range(36)]
        response = client.raw_tool("expand", self.a, handle=handles[0], budget=1000)
        self.assertEqual(response["error"]["data"]["code"], "cgrx.handle_not_found")
        client.tool("expand", self.a, handle=handles[-1], budget=1000)
        response = client.raw_tool("expand", self.a, handle=handles[-1], budget=1000)
        self.assertEqual(response["error"]["data"]["code"], "cgrx.handle_not_found")

    @unittest.skipUnless(os.name == "posix", "OS file leases")
    def test_leases_are_released_when_holder_process_crashes(self):
        slots = self.fixture / "slots"
        slots.mkdir()
        script = ("import fcntl,sys,pathlib\n"
                  "files=[(pathlib.Path(sys.argv[1])/('active-%d.lock'%i)).open('w+') for i in range(2)]\n"
                  "for f in files: fcntl.flock(f,fcntl.LOCK_EX)\n"
                  "print('locked',flush=True)\nsys.stdin.read()\n")
        holder = subprocess.Popen([sys.executable, "-B", "-c", script, str(slots)],
                                  stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
        try:
            self.assertEqual(holder.stdout.readline().strip(), "locked")
            client = self.client("--resource-wait-seconds", "0.01")
            self.assertEqual(client.raw_tool("status", self.a)["error"]["data"]["code"], "cgrx.resource_busy")
            holder.kill()  # This test's own isolated lease holder, never a user helper.
            holder.wait(timeout=10)
            self.assertIn("resource_control", client.tool("status", self.a))
        finally:
            if holder.poll() is None:
                holder.kill()
            holder.wait(timeout=10)
            holder.stdin.close()
            holder.stdout.close()

    def test_write_completes_at_input_eof_and_is_read_by_new_process(self):
        client = self.client()
        client.serial += 1
        client.child.stdin.write(json.dumps({"jsonrpc": "2.0", "id": client.serial,
            "method": "tools/call", "params": {"name": "memory_record", "arguments": {
                "repo": str(self.a), "fact": "Commit before closing the connection", "confidence": 1000,
                "source_kind": "tool", "source_ref": "resource-regression"}}}) + "\n")
        client.child.stdin.close()
        client.child.stdin = None
        saved = client.receive()["result"]["structuredContent"]
        saved = saved.get("record", saved)
        self.assertEqual(client.child.wait(timeout=30), 0)
        other = self.client()
        self.assertEqual(records(other.tool("memory_recall", self.a, id=saved["id"]))[0]["version"], 1)

    @unittest.skipUnless(os.name == "posix", "executable Git wrapper")
    def test_idle_never_interrupts_a_long_active_request(self):
        wrapper = self.fixture / "slow-git"
        wrapper.write_text('#!/bin/sh\nif [ ! -f "$RESOURCE_READY" ]; then\n'
            '  : > "$RESOURCE_READY"\n  sleep 0.6\nfi\nexec "$RESOURCE_GIT" "$@"\n')
        wrapper.chmod(0o700)
        client = self.client("--idle-seconds", "0.1", extra_env={"CGRX_GIT": str(wrapper),
             "RESOURCE_READY": str(self.fixture / "ready"), "RESOURCE_GIT": shutil.which("git")})
        started = time.monotonic()
        value = client.tool("status", self.a)
        self.assertGreaterEqual(time.monotonic() - started, .6)
        self.assertEqual(value["resource_control"]["retained_repos"], 1)
        self.assertEqual(value["resource_control"]["reclaimed_repos"], 0)

    def test_twenty_four_sessions_idle_wake_and_close(self):
        clients = [self.client("--idle-seconds", "0.2") for _ in range(24)]
        clients[0].tool("status", self.a)  # Publish the common immutable index before parallel opens.
        with concurrent.futures.ThreadPoolExecutor(max_workers=8) as pool:
            values = list(pool.map(lambda c: c.tool("status", self.a), clients))
        self.assertTrue(all(v["resource_control"]["max_active_requests"] == 2 for v in values))
        time.sleep(.4)
        for client in clients:
            self.assertEqual(client.rpc("ping", {})["result"], {})
            state = client.tool("status", self.a)["resource_control"]
            self.assertGreaterEqual(state["reclaimed_repos"], 1)
            self.assertIn("111", client.tool("get_code_snippet", self.a, symbol="Same")["source"])

    def test_idle_starts_after_a_slow_reader_receives_the_response(self):
        (self.a / "main.rs").write_text("fn Same() -> u32 { /*" + "x"*1024*1024 + "*/ 111 }\n")
        client = self.client("--idle-seconds", "0.5")
        client.serial += 1
        client.child.stdin.write(json.dumps({"jsonrpc": "2.0", "id": client.serial,
            "method": "tools/call", "params": {"name": "get_code_snippet",
            "arguments": {"repo": str(self.a), "symbol": "Same"}}}) + "\n")
        client.child.stdin.flush()
        time.sleep(1.2)  # The response exceeds the pipe capacity.
        response = client.receive()
        self.assertNotIn("error", response)
        control = client.tool("status", self.a)["resource_control"]
        self.assertEqual(control["reclaimed_repos"], 0)

    @unittest.skipUnless(sys.platform in ("darwin", "linux"), "footprint accounting")
    def test_post_request_budget_reclaims_without_losing_committed_memory(self):
        client = self.client("--memory-budget-mib", "1")
        saved = self.save(client, self.a)
        control = client.tool("status", self.a)["resource_control"]
        self.assertEqual(control["retained_repos"], 0)
        self.assertGreater(control["reclaimed_repos"], 0)
        self.assertEqual(records(client.tool("memory_recall", self.a, id=saved["id"]))[0]["version"], 1)
        self.assertIn("111", client.tool("get_code_snippet", self.a, symbol="Same")["source"])
        handle = self.orient(client, self.a)["next_handles"][0]
        expired = client.raw_tool("expand", self.a, handle=handle, budget=1000)
        self.assertEqual(expired["error"]["data"]["code"], "cgrx.handle_not_found")

    def test_invalid_resource_options(self):
        for flag, value in [("--idle-seconds", "0"), ("--idle-seconds", "NaN"),
                            ("--memory-budget-mib", "0"), ("--max-active-requests", "0"),
                            ("--resource-wait-seconds", "-1")]:
            result = subprocess.run([str(BINARY), "serve", "--multi-repo", flag, value],
                                    input="", text=True, capture_output=True)
            self.assertEqual(result.returncode, 2, (flag, result))

    def test_duplicate_and_conflict_do_not_require_a_model(self):
        lexical = self.client()
        saved = self.save(lexical, self.a)
        # A fresh empty cache plus denied network makes accidental inference fail.
        cache = self.fixture / "no-model"
        semantic = self.client(semantic=True, extra_env={
            "CGRX_MEMORY_MODEL_CACHE": str(cache), "CGRX_NETWORK": "deny"})
        duplicate = self.save(semantic, self.a)
        self.assertEqual(duplicate["id"], saved["id"])
        self.assertEqual(duplicate["version"], 1)
        replacement = dict(fact="Keep the next checkpoint", confidence=1000,
                           memory_kind="semantic", source_kind="tool", source_ref="regression")
        conflict = semantic.raw_tool("memory_update", self.a, id=saved["id"],
                                     expected_version=2, reason="Stale caller", record=replacement)
        self.assertEqual(conflict["error"]["data"]["code"], "cgrx.memory_conflict")
        missing = semantic.raw_tool("memory_update", self.a, id="0" * 32,
                                    expected_version=1, reason="Missing record", record=replacement)
        self.assertEqual(missing["error"]["data"]["code"], "cgrx.memory_not_found")
        self.assertEqual(semantic.tool("status", self.a)["resource_control"]["model_releases"], 0)
        self.assertEqual(records(semantic.tool("memory_recall", self.a, id=saved["id"]))[0]["version"], 1)
        self.assertFalse(cache.exists())

    def test_prepare_fix_and_test_plan_refresh_without_running_checks(self):
        source = self.a / "handler.ts"
        source.write_text("export function check(status: number) { return status === '403' }")
        (self.a / "handler.test.ts").write_text("import { check } from './handler'")
        marker = self.a / "executed"
        config = {"cwd": ".", "tests": [sys.executable, "-c",
                  "from pathlib import Path; Path('executed').touch()"]}
        client = self.client(extra_env={"CGRX_VALIDATION": json.dumps({str(self.a): config})})
        log = "handler.ts(1,47): error TS2367: sensitive-log-value"
        fix = client.tool("prepare_fix", self.a, log=log, include_memory=False)
        self.assertEqual(fix["fix"]["kind"], "comparison")
        self.assertEqual(fix["memory_status"], "disabled")
        self.assertNotIn("sensitive-log-value", str(fix))
        plan = client.tool("generate_test_plan", self.a)
        self.assertEqual(plan["checks"]["tests"]["status"], "planned")
        self.assertTrue(any(c["symbol"] == "check" for c in plan["cases"]))
        self.assertFalse(marker.exists())
        source.write_text("export function changed(status: number) { return status === 403 }")
        updated = client.tool("prepare_fix", self.a, log=log, budget=512)
        self.assertNotEqual(updated["snapshot"], fix["snapshot"])
        self.assertEqual(updated["definitions"][0]["symbol"], "changed")
        self.assertTrue(any(c["symbol"] == "changed" and c["kind"] == "http_status"
                            and "403" in c["check"] for c in
                            client.tool("generate_test_plan", self.a)["cases"]))
        self.assertFalse(marker.exists())

    def test_review_change_pages_are_snapshot_bound(self):
        source = self.a / "more.rs"
        source.write_text("".join(f"fn added{i}() {{}}\n" for i in range(5)))
        client = self.client()
        first = client.tool("review_change", self.a, limit=2)
        self.assertEqual(first["total_changes"], 5)
        cursor = first["next_cursor"]
        invalid = client.raw_tool("review_change", self.a, cursor="wrong")
        self.assertTrue("error" in invalid or invalid["result"].get("isError"))
        other = client.raw_tool("review_change", self.b, cursor=cursor)
        self.assertTrue("error" in other or other["result"].get("isError"))
        second = client.tool("review_change", self.a, limit=2, cursor=cursor)
        last = client.tool("review_change", self.a, limit=2, cursor=second["next_cursor"])
        self.assertIsNone(last["next_cursor"])
        rows = first["changes"] + second["changes"] + last["changes"]
        self.assertEqual([r["symbol"] for r in rows], [f"added{i}" for i in range(5)])
        source.write_text("fn newer() {}\n")
        stale = client.raw_tool("review_change", self.a, cursor=cursor)
        self.assertTrue("error" in stale or stale["result"].get("isError"))

    def test_review_change_historical_scope_and_file_coverage(self):
        client = self.client()
        def commit():
            subprocess.run(["git","add","."],cwd=self.a,check=True)
            subprocess.run(["git","-c","user.name=Test","-c","user.email=test@example.invalid",
                            "commit","-qm","fixture"],cwd=self.a,check=True)
        (self.a / "guide.md").write_text("# Test\n")
        (self.a / "style.css").write_text(".demo {}\n")
        (self.a / "main.rs").write_text("fn Same() -> u32 { 112 }\n")
        commit()
        result = client.tool("review_change", self.a, base="HEAD~1")
        self.assertEqual(result["baseline_scope"], "changed_paths")
        wrong_base = client.tool("review_change", self.a)
        self.assertEqual(wrong_base["status"], "no_changes")
        self.assertEqual(result["changes"][0]["change"], "modified")
        self.assertEqual({f["path"] for f in result["file_changes"]}, {"guide.md", "style.css"})
        self.assertTrue(all(f["added"] == 1 for f in result["file_changes"]))
        self.assertEqual(result["unindexed_changed_paths"], [])
        self.assertEqual(set(result["changed_paths"]), {"guide.md", "style.css", "main.rs"})
        (self.a / "style.css").write_text(".demo { color: red }\n")
        live = client.tool("review_change", self.a)
        self.assertEqual(live["changed_paths"], ["style.css"])
        self.assertEqual(live["file_changes"][0]["deleted"], 1)
        (self.a / "style.css").unlink()
        deleted = client.tool("review_change", self.a)
        self.assertEqual(deleted["file_changes"][0]["deleted"], 1)
        self.assertIn("style.css", deleted["changed_paths"])
        (self.a / "main.rs").write_text("fn replacement() {}\n")
        result = client.tool("review_change", self.a, base="HEAD~1")
        self.assertEqual(result["baseline_scope"], "full")
        self.assertIn("removed", [r["change"] for r in result["changes"]])

    @unittest.skipUnless(shutil.which("tsc") and shutil.which("node"), "TypeScript unavailable")
    def test_auto_compiler_retry_syntax(self):
        source = self.a / "view.tsx"
        source.write_text('type Props = { items?: import("./types").Item[] };')
        def review(enabled):
            c = self.client("--toolset", "full", extra_env={"CGRX_MCP_MODE":"classic","CGRX_AUTO_COMPILER":enabled})
            return c.tool("review_change", self.a)
        self.assertTrue(review("0")["parser_error_ranges"])
        checked = review("1")
        self.assertEqual(checked["parser_error_ranges"], [])
        self.assertIn("view.tsx", checked["site_coverage"]["cleared_parser_paths"])
        source.write_text('type Props = { items?: import("./types").Item[ };')
        self.assertTrue(review("1")["parser_error_ranges"])

    def test_review_change_parser_gap_reports_ranges(self):
        (self.a / "broken.ts").write_text("export function broken( {\n")
        result = self.client().tool("review_change", self.a)
        self.assertEqual(result["parser_error_ranges"][0]["path"], "broken.ts")

    def test_review_change_reciprocal_calls_require_both_edges(self):
        (self.a / "a.ts").write_text(
            "import { second } from './b'; export function first() { second() }")
        other = self.a / "b.ts"
        other.write_text("import { first } from './a'; export function second() { first() }")
        client = self.client()

        def cycles():
            return [f for f in client.tool("review_change", self.a)["findings"]
                    if f["rule"] == "RECIPROCAL_CALL"]

        self.assertEqual(len(cycles()), 1)
        other.write_text("export function second() { return 1 }")
        self.assertEqual(cycles(), [])

    def test_examples_follow_edits_scope_and_exclude_tests(self):
        body = "export function makePreview(value: string) { return value.trim().toLowerCase(); }"
        (self.a / "a.ts").write_text(body)
        other = self.a / "b.ts"
        other.write_text(body.replace("makePreview", "makeThumbnail"))
        (self.a / "a.test.ts").write_text(body.replace("makePreview", "makeFixture"))
        client = self.client()

        def examples(**kwargs):
            return client.tool("find_implementation_examples", self.a, task="makePreview",
                               include_memory=False, **kwargs)["definitions"]

        self.assertEqual([d["symbol"] for d in examples()], ["makeThumbnail"])
        self.assertEqual(examples(paths=["a.ts"]), [])
        other.write_text("export function unrelated() { return 7 }")
        self.assertEqual(examples(), [])

    def test_review_change_tracks_static_tests_and_duplicate_candidates(self):
        source = self.a / "src/api/send/route.ts"
        source.parent.mkdir(parents=True)
        body = "export function submit(value: string) { return value.trim().toLowerCase(); }"
        source.write_text(body)
        (self.a / "wiring.test.mjs").write_text("const source = 'api/send/route.ts';")
        for args in [["add", "."], ["-c", "user.name=Test", "-c",
                                  "user.email=t@example.org", "commit", "-qm", "base"]]:
            subprocess.run(["git", "-C", str(self.a), *args], check=True)
        client = self.client()
        source.write_text(body + "\n" + body.replace("submit", "duplicate"))
        review = client.tool("review_change", self.a)
        self.assertTrue(any(f["rule"] == "SIMILAR_BODY" for f in review["findings"]), review)
        self.assertTrue(any(t["path"] == "wiring.test.mjs" and t["basis"] == "path_literal"
                            for t in review["tests"]), review)
        self.assertFalse(any(f["rule"] == "NO_TEST_HINT" for f in review["findings"]))
        (self.a / "wiring.test.mjs").write_text("")
        updated = client.tool("review_change", self.a)
        self.assertTrue(any(f["rule"] == "NO_TEST_HINT" for f in updated["findings"]))

    def test_diagnose_failure_refreshes_ignored_imports_and_source(self):
        (self.a / ".gitignore").write_text("ignored.ts\n")
        entry = self.a / "entry.ts"
        entry.write_text("import { run } from './ignored';\nexport function use() { run(1) }")
        client = self.client()

        def diagnose():
            return client.tool("diagnose_failure", self.a, log="entry.ts(2,29): error TS2345",
                               include_memory=False)

        before = diagnose()
        self.assertEqual(before["definitions"][0]["symbol"], "use")
        self.assertEqual(diagnose()["snapshot"], before["snapshot"])
        ignored = self.a / "ignored.ts"
        ignored.write_text("export function run() { return 1 }")
        added = diagnose()
        self.assertNotEqual(added["snapshot"], before["snapshot"])
        # First establish a stable inventory, then exercise its warm path.
        for _ in range(2):
            self.assertEqual(diagnose()["snapshot"], added["snapshot"])
        ignored.write_text("export function run() { return 2 }")
        self.assertNotEqual(diagnose()["snapshot"], added["snapshot"])
        ignored.unlink()
        self.assertEqual(diagnose()["snapshot"], before["snapshot"])
        entry.write_text(entry.read_text().replace("run(1)", "run(2)"))
        changed = diagnose()
        self.assertIn("run(2)", changed["failure"]["excerpt"])
        self.assertNotEqual(changed["definitions"][0]["file_blake3"],
                            before["definitions"][0]["file_blake3"])

    def test_validate_change_ignored_resolution_candidates(self):
        (self.a / ".gitignore").write_text("ignored.ts\n")
        (self.a / "entry.ts").write_text("import { fn } from './ignored'; export function use() { fn() }")
        for args in [["add", "."], ["-c", "user.name=Test", "-c", "user.email=t@example.org", "commit", "-qm", "base"]]:
            subprocess.run(["git", "-C", str(self.a), *args], check=True)
        client = self.client("--toolset", "full")
        before = client.tool("analyze_change_impact", self.a)
        (self.a / "ignored.ts").write_text("export function fn() {}")
        impact = client.tool("analyze_change_impact", self.a)
        self.assertNotEqual(before["snapshot"], impact["snapshot"])
        self.assertEqual(impact["changed_paths"], [])
        self.assertEqual(client.tool("status", self.a)["changed_paths"], [])
        self.assertEqual(client.tool("scan_risks", self.a)["changed_paths"], [])
        (self.a / "new").mkdir()
        (self.a / "new/file.ts").write_text("export function fresh() {}")
        self.assertEqual(client.tool("analyze_change_impact", self.a)["changed_paths"], ["new/file.ts"])

    def test_validate_change_graph_tests(self):
        test = self.a / "main.test.ts"
        test.write_text("import './bridge'; export function example() {}")
        (self.a / "bridge.ts").write_text("export * from './leaf';")
        leaf = self.a / "leaf.ts"
        leaf.write_text("export const answer = 1")
        other = self.a / "other.ts"
        other.write_text("export const n = 1")
        cmd = [sys.executable, "-c", "pass"]
        config = {"cwd": ".", "tests": cmd, "typecheck": cmd, "graph_tests": True}
        client = self.client(extra_env={"CGRX_VALIDATION": json.dumps({str(self.a.resolve()): config})})
        def run():
            return client.tool("validate_change", self.a, run=True, incremental=True)["checks"]
        self.assertFalse(run()["tests"]["cached"])
        other.write_text("export const n = 2")
        checks = run()
        self.assertTrue(checks["tests"]["cached"])
        self.assertFalse(checks["typecheck"]["cached"])
        (self.a / "vitest.setup.ts").write_text("export const setup = true")
        self.assertFalse(run()["tests"]["cached"])
        leaf.write_text("export const answer = 2")
        self.assertFalse(run()["tests"]["cached"])
        (self.a / "settings.json").write_text("{}")
        self.assertFalse(run()["tests"]["cached"])
        # A second resolution candidate invalidates the narrow graph key.
        conflict = self.a / "leaf.js"
        conflict.write_text("export const answer = 3")
        self.assertFalse(run()["tests"]["cached"])
        other.write_text("export const n = 3")
        self.assertFalse(run()["tests"]["cached"])
        conflict.unlink()
        for source in ["import('./leaf')", "import './missing'", "require('./leaf')"]:
            test.write_text(source)
            self.assertFalse(run()["tests"]["cached"])
            other.write_text(other.read_text() + "\n")
            self.assertFalse(run()["tests"]["cached"])

    def test_validate_change_incremental(self):
        test = self.a / "main.test.ts"
        test.write_text("export function example() {}")
        log = self.fixture / "runs"
        cmd = [sys.executable, "-c", f"open({str(log)!r},'a').write('x')"]
        config = {"cwd": ".", "tests": cmd, "typecheck": cmd,
                  "independent_files": {"typecheck": ["main.test.ts"]}}
        settings = self.a / "settings.json"
        settings.write_text("{}")
        client = self.client(extra_env={"CGRX_VALIDATION": json.dumps({str(self.a.resolve()): config})})
        def run(incremental=True):
            return client.tool("validate_change", self.a, run=True, incremental=incremental)
        self.assertTrue(run()["executed"])
        self.assertFalse(run()["executed"])
        self.assertEqual(log.read_text(), "xx")
        test.write_text("export function example() {return 2}")
        report = run()
        self.assertTrue(report["checks"]["typecheck"]["cached"])
        self.assertFalse(report["checks"]["tests"]["cached"])
        self.assertEqual(log.read_text(), "xxx")
        settings.write_text('{"a":1}')
        self.assertTrue(run()["executed"])
        self.assertEqual(log.read_text(), "xxxxx")
        self.assertTrue(run(False)["executed"])
        self.assertEqual(log.read_text(), "xxxxxxx")
        # An unrelated-looking new source must invalidate by default.
        run()
        (self.a / "lib.ts").write_text("export function dep() {}")
        self.assertFalse(run()["checks"]["typecheck"]["cached"])

    def test_validate_change_never_reuses_failure_or_stale_result(self):
        (self.a / "main.test.ts").write_text("export function check() {}")
        # A Git-visible file outside the graph changes while the command runs.
        config = {"cwd": ".", "tests": [sys.executable, "-c",
                  "from pathlib import Path; p=Path('env.txt'); "
                  "p.write_text('a') if not p.exists() else exit(1)"]}
        client = self.client(extra_env={"CGRX_VALIDATION": json.dumps({str(self.a.resolve()): config})})
        def run():
            return client.tool("validate_change", self.a, run=True, incremental=True)
        self.assertEqual(run()["status"], "stale")
        for _ in range(2):
            report = run()
            self.assertEqual(report["status"], "failed")
            self.assertTrue(report["executed"])

    def test_validate_change_execution_and_scope(self):
        test = self.a / "main.test.ts"
        test.write_text("export function check() {}")
        marker = self.fixture / "ran"
        config = {"cwd": ".", "tests": [sys.executable, "-c",
                  f"import pathlib,sys; pathlib.Path({str(marker)!r}).write_text(sys.argv[1])"],
                  "lint": [sys.executable, "-c", "import sys; sys.exit(0)"],
                  "typecheck": [sys.executable, "-c", "print('main.ts:3 invalid type'); exit(2)"]}
        client = self.client(extra_env={"CGRX_VALIDATION": json.dumps({str(self.a.resolve()): config})})
        def validate(repo, **kw):
            return client.tool("validate_change", repo, **kw)
        self.assertEqual(validate(self.a)["status"], "planned")
        self.assertEqual(validate(self.b, run=True)["status"], "unconfigured")
        self.assertFalse(marker.exists())
        report = validate(self.a, run=True)
        self.assertEqual(report["status"], "failed", report)
        self.assertEqual(marker.read_text(), "./main.test.ts")
        self.assertEqual(report["checks"]["tests"]["status"], "passed")
        self.assertEqual(report["checks"]["lint"]["status"], "passed")
        self.assertIn("main.ts:3", report["checks"]["typecheck"]["diagnostic"])
        test.unlink()
        self.assertEqual(validate(self.a, run=True)["status"], "no_changes")

    def test_validate_change_rejects_untrusted_paths(self):
        (self.a / "main.test.ts").write_text("export function check() {}")
        for cwd, cmd in [("..", sys.executable), (".", "python3")]:
            config = {"cwd": cwd, "tests": [cmd, "-c", "exit(0)"]}
            client = self.client(extra_env={"CGRX_VALIDATION": json.dumps({str(self.a.resolve()): config})})
            error = client.raw_tool("validate_change", self.a, run=True)
            self.assertEqual(error["error"]["data"]["code"], "cgrx.invalid_validation_config")

    def test_validate_change_freshness_timeout_and_missing_tests(self):
        def execute(code):
            config = {"cwd": ".", "timeout_seconds": 1,
                      "tests": [sys.executable, "-c", code]}
            client = self.client(extra_env={"CGRX_VALIDATION": json.dumps({str(self.a.resolve()): config})})
            return client.tool("validate_change", self.a, run=True)
        (self.a / "other.ts").write_text("export function work() {}")
        self.assertEqual(execute("exit(1)")["status"], "inconclusive")
        (self.a / "other.test.ts").write_text("export function check() {}")
        self.assertEqual(execute("exit(0)")["status"], "passed")
        self.assertEqual(execute("import time; time.sleep(10)")["checks"]["tests"]["status"], "timeout")
        self.assertEqual(execute("open('other.ts','w').write('export function changed() {}')")["status"], "stale")

    def test_change_impact_does_not_link_unrelated_handlers(self):
        for path in ["one.ts", "two.ts"]:
            (self.a / path).write_text("export function POST() { return 1; }")
        (self.a / "client.ts").write_text("import { POST } from './two';\n")
        (self.a / "other.ts").write_text("import { uniqueItem } from './one';\n")
        (self.a / "one.ts").write_text("export function POST() {}\nexport function uniqueItem() {}")
        result = self.client().tool("analyze_change_impact", self.a)
        self.assertTrue(any(x["basis"] == "import_name" and x["path"] == "other.ts"
                            for x in result["consumers"]), result)
        self.assertFalse(any(x["basis"] == "import_name" and x.get("symbol") == "POST"
                             for x in result["consumers"]), result)

    def test_analysis_cache_refresh_and_limits(self):
        source = self.a / "cache.ts"
        source.write_text("export function first() {}\nexport function second() {}")
        client = self.client()
        def request(tool="review_change", **args):
            return client.tool(tool, self.a, **args)
        first = request()
        self.assertFalse(first["analysis_cache_hit"])
        self.assertTrue(request("generate_test_plan")["analysis_cache_hit"])
        self.assertTrue(request("validate_change")["analysis_cache_hit"])
        small = request(limit=1)
        self.assertEqual(len(small["changes"]), 1)
        self.assertTrue(small["truncated"])
        self.assertEqual(request()["changes"], first["changes"])
        source.write_text("export function third() {}\nexport function fourth() {}")
        updated = request("generate_test_plan")
        self.assertFalse(updated["analysis_cache_hit"])
        self.assertEqual({c["symbol"] for c in updated["cases"]}, {"third", "fourth"})
        self.assertTrue(request()["analysis_cache_hit"])
        other = self.a / "other.xyz"
        other.write_text("not indexed")
        self.assertIn("other.xyz", request("validate_change")["unindexed_changed_paths"])
        other.unlink()
        source.unlink()
        self.assertFalse(request("validate_change")["analysis_cache_hit"])
        clean = request()
        self.assertTrue(clean["analysis_cache_hit"])
        self.assertEqual(clean["changes"], [])

    def test_change_impact_tracks_new_calls_without_import_guessing(self):
        source = self.a / "local.ts"
        source.write_text("function fresh(){return 1}\nfunction start(){return fresh()}")
        client = self.client()
        def callers():
            return [(c["caller"], c["target"]["symbol"]) for c in
                    client.tool("review_change", self.a)["consumers"] if c["basis"] == "call"]
        self.assertIn(("start", "fresh"), callers())
        source.write_text("function fresh(){return 1}\nfunction start(){return 2}")
        self.assertNotIn(("start", "fresh"), callers())

    def test_change_impact_refresh_and_evidence(self):
        source = self.a / "main.rs"
        caller = "fn caller() { target(); }\n"
        source.write_text("fn target() {}\n" + caller)
        (self.a / "main.test.rs").write_text("fn example() {}\n")
        (self.a / "main.boundary.test.ts").write_text("export function check() {}\n")
        for args in [["add", "."], ["-c", "user.name=Test", "-c",
                                  "user.email=test@example.invalid", "commit", "-qm", "calls"]]:
            subprocess.run(["git", "-C", str(self.a), *args], check=True)
        client = self.client("--toolset", "standard")
        def impact(**kw):
            return client.tool("analyze_change_impact", self.a, **kw)
        self.assertEqual(impact()["changes"], [])
        source.write_text("fn target(x: u32) {}\n" + caller)
        result = impact()
        self.assertEqual([(i["symbol"], i["change"]) for i in result["changes"]], [("target", "modified")])
        self.assertTrue(result["changes"][0]["review_contract"])
        self.assertTrue(any(i["caller"] == "caller" for i in result["consumers"]), result)
        self.assertTrue(any(i["path"] == "main.test.rs" for i in result["tests"]), result)
        self.assertIn("main.boundary.test.ts", [i["path"] for i in result["tests"]])
        source.write_text(caller)
        removed = impact()
        self.assertEqual(removed["changes"][0]["change"], "removed")
        self.assertEqual(removed["warnings"][0]["rule"], "REMOVED_TARGET_RETAINED_CALL")
        historical = impact(base="HEAD~1", limit=1)
        self.assertTrue(historical["partial"])
        self.assertFalse(historical["analysis_cache_hit"])
        self.assertEqual(impact()["changes"], removed["changes"])
        (self.a / "extra.xyz").write_text("unknown")
        self.assertIn("extra.xyz", impact()["unindexed_changed_paths"])

    def test_change_plan_import_hints_are_scoped(self):
        (self.a / "lib.ts").write_text("export function lookupItem() { return 1; }")
        for path in ["page.ts", "cart.test.ts"]:
            (self.a / path).write_text("import { lookupItem } from './barrel';\n")
        client = self.client()
        def steps(paths):
            result = client.tool("prepare_change_plan", self.a, task="lookupItem",
                                 paths=paths, include_memory=False)
            return result["candidates"][0]["steps"]
        rows = steps([])
        self.assertTrue(any(s["action"] == "inspect_import_hint" and s["path"] == "page.ts" for s in rows), rows)
        self.assertTrue(any(s["action"] == "inspect_test_hint" and s["path"] == "cart.test.ts" for s in rows), rows)
        self.assertFalse(any(s["action"] in ("review_caller", "run_test") for s in rows))
        self.assertNotIn("import_hint", str(steps(["lib.ts"])))
        (self.a / "cart.test.ts").unlink()
        (self.a / "cart-view.ts").write_text("import { lookupItem } from './barrel';\n")
        (self.a / "cart-view.test.ts").write_text("export function smoke() {}")
        rows = steps([])
        self.assertTrue(any(s.get("basis") == "importer_filename" and
                            s["path"] == "cart-view.test.ts" for s in rows), rows)
        self.assertNotIn("cart-view.test.ts", str(steps(["lib.ts", "cart-view.ts"])))

    def test_change_plan_refresh_and_evidence(self):
        source = self.a / "main.rs"
        source.write_text("fn helper() {}\nfn target() { helper(); }\nfn peer() { helper(); }\n"
                          "fn caller() { target(); }\nfn indirect() { caller(); }\n")
        (self.a / "main.test.rs").write_text("fn example() {}\n")
        client = self.client()
        def plan(**kwargs):
            return client.tool("prepare_change_plan", self.a, task="target", include_memory=False, **kwargs)
        first = plan()
        candidate = first["candidates"][0]
        self.assertEqual(candidate["symbol"], "target")
        steps = candidate["steps"]
        for action, symbol in [("review_dependency", "helper"), ("compare_usage", "peer"),
                               ("review_caller", "caller"), ("review_indirect_caller", "indirect")]:
            self.assertTrue(any(x["action"] == action and x["symbol"] == symbol for x in steps), steps)
        self.assertTrue(any(x["action"] == "inspect_test_hint" and x["path"] == "main.test.rs" for x in steps))
        scoped = plan(paths=["main.rs"])
        self.assertNotIn("main.test.rs", str(scoped))
        self.assertIn("add_regression_test", str(scoped))
        source.write_text("fn target() {}\n")
        updated = plan()
        self.assertNotEqual(first["snapshot"], updated["snapshot"])
        self.assertNotIn("review_caller", str(updated))
        self.assertNotIn("compare_usage", str(updated))

    @unittest.skipUnless(os.environ.get("CGRX_RUN_SEMANTIC_RESOURCE_TEST") == "1", "requires cached real model")
    def test_semantic_code_search_without_lexical_overlap(self):
        (self.a / "main.rs").write_text(
            "fn calculate_tax() {}\nfn archive_logs() {}\nfn select_font() {}\n"
            "fn reset_password() {}\nfn send_reset_email() { reset_password(); }\n")
        query = "Забыл секретную комбинацию для входа, как восстановить её?"
        offline = self.client()
        args = dict(task=query, include_memory=False)
        self.assertEqual(offline.tool("prepare_task_context", self.a, **args)["definitions"], [])
        client = self.client(semantic=True)
        result = client.tool("prepare_task_context", self.a, **args)
        self.assertEqual(result["semantic"], "e5")
        self.assertIn("reset_password", [d["symbol"] for d in result["definitions"]])
        self.assertEqual(result["memory_status"], "disabled")
        self.assertEqual(client.tool("prepare_task_context", self.a, paths=["missing/**"], **args)["definitions"], [])
        (self.a / "main.rs").write_text("fn calculate_tax() {}\n")
        updated = client.tool("prepare_task_context", self.a, **args)
        self.assertNotEqual(result["snapshot"], updated["snapshot"])
        self.assertNotIn("reset_password", str(updated))

    @unittest.skipUnless(os.environ.get("CGRX_RUN_SEMANTIC_RESOURCE_TEST") == "1", "requires cached real model")
    def test_semantic_code_aliases_do_not_double_count(self):
        source = self.a / "main.rs"
        common = "".join(f"fn archive_report_{i}() {{}}\n" for i in range(40))
        source.write_text(common + "fn DocumentViewer() {}\nfn CabinetDashboardViewModel() {}\n"
                          "fn buildCabinetDashboardViewModel() {}\nfn AdminDashboardView() {}\n")
        client = self.client(semantic=True)
        end = time.monotonic() + 30
        while True:
            data = client.tool("prepare_task_context", self.a,
                               task="Где в кабинете рисуют подпись при просмотре документа",
                               include_memory=False)
            if data["vector_index"]["phase"] == "ready":
                break
            self.assertLess(time.monotonic(), end)
            time.sleep(0.1)
        self.assertEqual(data["definitions"][0]["symbol"], "DocumentViewer")

    @unittest.skipUnless(os.environ.get("CGRX_RUN_SEMANTIC_RESOURCE_TEST") == "1", "requires cached real model")
    def test_semantic_code_project_terms(self):
        source = self.a / "main.rs"
        common = "".join(f"fn archive_report_{i}() {{}}\n" for i in range(40))
        source.write_text(common + "fn calculate_distance() {}\nfn calculate_speed() {}\n"
                          "fn satellite_speed() {}\nfn satellite_distance() {}\n")
        query = "Где рассчитывают расстояние до спутника"
        for _ in range(2):
            client = self.client(semantic=True)
            end = time.monotonic() + 30
            while True:
                data = client.tool("prepare_task_context", self.a, task=query, include_memory=False)
                state = data["vector_index"]
                if state["phase"] == "ready":
                    break
                self.assertEqual(state["phase"], "building")
                self.assertLess(time.monotonic(), end)
                time.sleep(0.1)
            self.assertGreater(state["terms"], 0)
            self.assertEqual(data["definitions"][0]["symbol"], "satellite_distance")
            self.clients.remove(client)
            client.close()

    @unittest.skipUnless(os.environ.get("CGRX_RUN_SEMANTIC_RESOURCE_TEST") == "1", "requires cached real model")
    def test_semantic_code_background_delta(self):
        source = self.a / "main.rs"
        common = "".join(f"fn draw_square_{i}() {{}}\n" for i in range(40))
        target = self.a / "travel.rs"
        source.write_text(common)
        target.write_text('fn third() { println!("airport flight departure timetable"); }\n')
        client = self.client(semantic=True)

        def ready():
            end = time.monotonic() + 30
            while True:
                data = client.tool("prepare_task_context", self.a,
                                   task="Во сколько вылетает самолёт из аэропорта?", include_memory=False)
                state = data["vector_index"]
                if state["phase"] == "ready":
                    self.assertEqual(state["ready"], state["total"])
                    return state, [d["symbol"] for d in data["definitions"]]
                self.assertEqual(state["phase"], "building")
                self.assertLess(time.monotonic(), end)
                time.sleep(0.1)

        first, names = ready()
        self.assertIn("third", names)
        self.assertEqual(first["computed"], 41)
        self.assertTrue(first["persisted"])

        def restart():
            nonlocal client
            self.clients.remove(client)
            client.close()
            client = self.client(semantic=True)

        restart()
        restored, hits = ready()
        self.assertEqual((restored["computed"], restored["reused"]), (0, 41))
        self.assertEqual(hits, names)
        cache = self.a / ".git/cgrx/managed/function-vectors-v1.bin"
        original = cache.read_bytes()
        self.assertNotIn(b"airport", original)
        if os.name == "posix":
            self.assertEqual(cache.stat().st_mode & 0o077, 0)
        restart()
        cache.write_bytes(original[:-1] + bytes([original[-1] ^ 1]))
        recovered, hits = ready()
        self.assertEqual(recovered["computed"], 41)
        self.assertEqual(hits, names)
        restart()
        scoped = client.tool("prepare_task_context", self.a, paths=["main.rs"],
                             task="Во сколько вылетает самолёт из аэропорта?", include_memory=False)
        self.assertNotIn("third", [d["symbol"] for d in scoped["definitions"]])
        restart()
        target.write_text('fn third() { println!("bread butter cheese"); }\n')
        changed, _ = ready()
        self.assertEqual((changed["computed"], changed["reused"]), (1, 40))
        target.unlink()
        deleted, names = ready()
        self.assertEqual((deleted["computed"], deleted["reused"]), (0, 40))
        self.assertNotIn("third", names)
        restart()
        restored, _ = ready()
        self.assertEqual((restored["computed"], restored["reused"]), (0, 40))
        self.assertEqual(cache.stat().st_size, len(original) - 32 - 384 * 4)
        source.write_text("fn added() {}\n" + common)
        added, _ = ready()
        self.assertEqual((added["computed"], added["reused"]), (1, 40))
        restart()
        cache.unlink()
        cache.mkdir()
        volatile, _ = ready()
        self.assertFalse(volatile["persisted"])
        self.assertEqual(volatile["computed"], 41)

    @unittest.skipUnless(os.environ.get("CGRX_RUN_SEMANTIC_RESOURCE_TEST") == "1", "requires cached real model")
    def test_semantic_code_uses_body_and_isolates_scopes(self):
        (self.a / "main.rs").write_text(
            'fn first() { println!("rain and sunshine weather forecast"); }\n'
            'fn second() { println!("bread butter cheese sandwich recipe"); }\n'
            'fn third() { println!("airport flight departure timetable"); }\n'
            'fn fourth() { println!("football match goals championship"); }\n')
        (self.a / "other.rs").write_text("fn departure() {}")
        query = "Во сколько вылетает самолёт из аэропорта?"
        client = self.client(semantic=True)
        for _ in range(2):
            result = client.tool("prepare_task_context", self.a, task=query, include_memory=False, paths=["main.rs"])
            self.assertEqual(result["definitions"][0]["symbol"], "third")
            self.assertTrue(all(d["path"] == "main.rs" for d in result["definitions"]))
        source = (self.a / "main.rs").read_text()
        (self.a / "main.rs").write_text(source.replace("third", "temp").replace("first", "third").replace("temp", "first"))
        changed = client.tool("prepare_task_context", self.a, task=query, include_memory=False, paths=["main.rs"])
        self.assertEqual(changed["definitions"][0]["symbol"], "first")
        self.assertEqual(client.tool("prepare_task_context", self.a, task="second", include_memory=False)["semantic"], "exact")
        cold = self.client(semantic=True, extra_env={"CGRX_MEMORY_MODEL_CACHE": str(self.fixture / "empty")})
        plain = cold.tool("prepare_task_context", self.a, task="bread butter sandwich", include_memory=False)
        self.assertEqual(plain["semantic"], "lexical")
        self.assertEqual(plain["vector_index"]["phase"], "idle")
        self.assertEqual(plain["definitions"][0]["symbol"], "second")
        self.assertFalse((self.fixture / "empty").exists())

    @unittest.skipUnless(os.environ.get("CGRX_RUN_SEMANTIC_RESOURCE_TEST") == "1", "requires cached real model")
    def test_semantic_model_reloads_and_persistent_versions_survive(self):
        offline = self.client()
        saved = self.save(offline, self.a, fact="Swift operators retain exact compiler identity")
        semantic = self.client("--idle-seconds", "0.2", semantic=True)
        for _ in range(2):
            found = records(semantic.tool("memory_recall", self.a, query="Swift оператор компилятор", budget=1600))
            self.assertTrue(any(r["id"] == saved["id"] and r["version"] == 1 for r in found))
            if os.name == "posix":
                self.assertEqual(self.inference_children(semantic), [])
            time.sleep(.4)
        control = semantic.tool("status", self.a)["resource_control"]
        self.assertGreaterEqual(control["model_releases"], 2)

    @unittest.skipUnless(os.name == "posix" and os.environ.get("CGRX_RUN_SEMANTIC_RESOURCE_TEST") == "1",
                         "requires cached real model and POSIX processes")
    def test_inference_child_crash_preserves_memory_and_next_call_recovers(self):
        import signal
        offline = self.client()
        saved = self.save(offline, self.a)
        semantic = self.client(semantic=True)
        with concurrent.futures.ThreadPoolExecutor(max_workers=1) as pool:
            response = pool.submit(semantic.raw_tool, "memory_recall", self.a, query="resource lifecycle")
            deadline = time.monotonic() + 10
            children = []
            while not response.done() and time.monotonic() < deadline:
                children = self.inference_children(semantic)
                if children:
                    break
                time.sleep(.01)
            self.assertTrue(children, "the request must start its inference child")
            os.kill(children[0], signal.SIGKILL)  # Only this client's own read-only child.
            failed = response.result(timeout=10)
        self.assertTrue("error" in failed or failed.get("result", {}).get("isError"), failed)
        self.assertEqual(self.inference_children(semantic), [])
        current = records(semantic.tool("memory_recall", self.a, id=saved["id"]))
        self.assertEqual(current[0]["version"], 1)
        found = records(semantic.tool("memory_recall", self.a, query="resource lifecycle"))
        self.assertTrue(any(record["id"] == saved["id"] for record in found))
        self.assertEqual(self.inference_children(semantic), [])

    @unittest.skipUnless(os.name == "posix" and os.environ.get("CGRX_RUN_SEMANTIC_RESOURCE_TEST") == "1",
                         "requires cached real model and POSIX processes")
    def test_client_crash_does_not_orphan_its_inference_child(self):
        offline = self.client()
        self.save(offline, self.a)
        semantic = self.client(semantic=True)
        with concurrent.futures.ThreadPoolExecutor(max_workers=1) as pool:
            response = pool.submit(semantic.raw_tool, "memory_recall", self.a, query="resource lifecycle")
            deadline = time.monotonic() + 10
            children = []
            while not response.done() and time.monotonic() < deadline:
                children = self.inference_children(semantic)
                if children:
                    break
                time.sleep(.01)
            self.assertTrue(children)
            semantic.child.kill()  # Only the test's own MCP parent.
            semantic.child.wait(timeout=5)
            with self.assertRaises(AssertionError):
                response.result(timeout=10)
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            state = subprocess.run(["ps", "-o", "state=", "-p", str(children[0])],
                                   text=True, capture_output=True).stdout.strip()
            if not state or state.startswith("Z"):
                break
            time.sleep(.05)
        self.assertTrue(not state or state.startswith("Z"), "inference child must exit after parent EOF")


if __name__ == "__main__":
    unittest.main()
