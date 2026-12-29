"""Black-box checks for quality tools and isolated trusted verification."""
import json
import os
from pathlib import Path
import subprocess as sp
import sys
import tempfile
import unittest


@unittest.skipUnless(os.getenv("CGRX_TEST_BINARY"), "requires CGRX_TEST_BINARY")
class Quality(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.file = self.root / "example.ts"
        self.original = 'export function transform() { return "good" }\n'
        self.file.write_text(self.original)
        (self.root/"test.py").write_text(
            'from pathlib import Path\nPath("marker").touch()\n'
            'assert Path("example.ts").read_text().count(\'"good"\') == 1\n')
        for args in (["init","-q"],["add","."],["-c","user.name=Test","-c","user.email=test@example.invalid","commit","-qm","test"]):
            sp.run(["git",*args],cwd=self.root,check=True)
        self.cfg = {str(self.root):{"example.ts":{"files":["example.ts","test.py"],
                    "argv":[sys.executable,"-I","test.py"],"timeout_seconds":10}}}
        self.change = dict(kind="string",before='"good"',after='"bad"',count=1)
        self.require = dict(required=['"good"'],forbidden=['"bad"'])

    def start(self, enabled=True, memory=False, independent=None):
        self.p = sp.Popen([os.environ["CGRX_TEST_BINARY"],"serve","--multi-repo","--toolset","full"],
            stdin=-1,stdout=-1,text=True,env=os.environ|{"CGRX_MEMORY_EMBEDDINGS":"off",
                "CGRX_QUALITY_TOOLS":str(int(enabled)),"CGRX_QUALITY_MEMORY":str(int(memory)),
                "CGRX_QUALITY_CHECKS":json.dumps(self.cfg),
                "CGRX_INDEPENDENT_CHECKS":json.dumps(independent or {})})
        self.addCleanup(self.close,self.p)

    def close(self,p):
        p.stdin.close()
        self.assertEqual(p.wait(timeout=20),0)
        p.stdout.close()

    def call(self,name,error=False,**args):
        data={"path":"example.ts","symbol":"transform","repo":str(self.root)}|args
        print(json.dumps(dict(id=1,jsonrpc="2.0",method="tools/call",params=dict(name=name,arguments=data))),
              file=self.p.stdin,flush=True)
        r=json.loads(self.p.stdout.readline())
        if error:
            self.assertIn("error",r)
            return
        self.assertNotIn("error",r)
        return r["result"]["structuredContent"]

    def test_optimizer_session(self):
        from contextlib import closing
        from test_mcp_resources import Client
        with tempfile.TemporaryDirectory() as state, closing(Client(Path(state),["--toolset","full"],
                extra_env={"CGRX_MCP_MODE":"code"})) as c:
            got=c.tool("execute",self.root,input=str(self.root),code="""
                const project=cgrx.at(input);
                const session=project.task.prepare({intent:"inspect"});
                const data={items:Array.from({length:50},(_,i)=>({source_path:"a/"+i,symbol_name:"z"+i}))};
                const first=session.emit(data);
                const other=project.task.prepare({intent:"worker",known:session.known()});
                const ref=other.emit(data);
                return [first.tables?.length,session.read(ref.peer).items.length,other.summary().optimizer.saved];
            """)["result"]
            self.assertEqual(got[:2],[1,50])
            self.assertGreater(got[2],0)
            self.assertEqual(c.tool("execute",self.root,code="""
                const second=session.emit(data);
                return session.read(second.same).items.length
            """)["result"],50)
            self.assertEqual(c.tool("execute",self.root,code="""
                const compactJob=project.task.prepare({intent:"inspect"});
                const found=await compactJob.call("search",{query:"transform",limit:5});
                let blocked=false;
                try { await compactJob.call("memory_record",{}); } catch { blocked=true; }
                return [!!found,blocked,compactJob.summary().steps.length,compactJob.summary().optimizer.sent>0]
            """)["result"],[True,True,1,True])

    def test_native_verify_refreshes_snapshot_and_rejects_gaps(self):
        from contextlib import closing
        from test_mcp_resources import Client
        self.file.write_text(self.original.replace("good", "broken"))
        sp.run(["git","-c","user.name=Test","-c","user.email=test@example.invalid",
                "commit","-qam","broken baseline"],cwd=self.root,check=True)
        self.file.write_text(self.original)
        env = {"CGRX_MCP_MODE":"code", "CGRX_QUALITY_TOOLS":"1",
               "CGRX_QUALITY_CHECKS":json.dumps(self.cfg),
               "CGRX_INDEPENDENT_CHECKS":json.dumps(self.cfg)}
        with tempfile.TemporaryDirectory() as state, closing(Client(Path(state),["--toolset","full"],extra_env=env)) as c:
            code = 'return await cgrx.workflow.run("verify",{base:"HEAD",run:true})'
            verified = c.tool("execute",self.root,code=code)["result"]
            self.assertEqual(verified["status"],"verified",verified)
            learned = c.tool("execute", self.root, input=str(self.root), code="""
                const job = cgrx.at(input).task.prepare({intent:"fix transform",base:"HEAD"});
                const report = await job.verify({run:true,confirm:true,remember:true});
                const page = await cgrx.memory.recall({memory_kind:"episodic",include_code:false});
                return [report.status,report.memory?.id,page.results?.[0]?.id,job.summary().steps[0].status]
            """)["result"]
            self.assertTrue(learned[1])
            self.assertEqual(learned, ["verified",learned[1],learned[1],"verified"])
            self.assertFalse((self.root/"marker").exists())
            (self.root/"unindexed.bin").write_bytes(b"\x00")
            partial = c.tool("execute",self.root,code=code)["result"]
            self.assertEqual(partial["status"],"partial",partial)
            self.assertFalse(partial["executed"])

    def test_edge_cases_independent_and_mutations(self):
        source = 'export function transform(s: string) { return Number(s) >= 1 && s !== "0"; }\n'
        self.file.write_text(source)
        (self.root/"test.py").write_text(
            'from pathlib import Path\nassert ">=" in Path("example.ts").read_text()\n')
        (self.root/"oracle.py").write_text(
            'from pathlib import Path\nassert "Number(s)" in Path("example.ts").read_text()\n')
        oracle = {str(self.root):{"example.ts":{"files":["example.ts"],
                  "argv":[sys.executable,"-I",str(self.root/"oracle.py")]}}}
        self.start(independent=oracle)
        cases = self.call("find_edge_cases")
        self.assertIn("numeric_coercion", [c["kind"] for c in cases["cases"]])
        self.call("find_edge_cases", run=True, error=True)
        self.call("mutation_check", change=self.change, error=True)
        self.assertFalse(self.call("verify_patch_independently")["executed"])
        self.assertEqual(self.call("verify_patch_independently",run=True)["status"], "verified")
        preview = self.call("mutation_check")
        self.assertFalse(preview["executed"])
        self.assertEqual(len(preview["mutants"]), 2)
        tested = self.call("mutation_check", run=True)
        self.assertEqual(tested["status"], "survivors")
        self.assertEqual([m["status"] for m in tested["mutants"]], ["killed","survived"])
        self.assertEqual(self.file.read_text(), source)
        (self.root/"test.py").write_text("raise SystemExit(2)")
        self.assertEqual(self.call("mutation_check",run=True)["status"], "inconclusive")

    def test_independent_configuration_is_required(self):
        self.start()
        self.call("verify_patch_independently",run=True,error=True)
        self.call("verify_change",run=True,error=True)

    def test_verify_change_is_compact_adaptive_and_scoped(self):
        self.file.write_text('export function transform(n: number) { return Number(n) >= 1 && n !== 2 }\n')
        test = self.root / "test.py"
        test.write_text('from pathlib import Path\nassert ">=" in Path("example.ts").read_text()\n')
        oracle = self.root / "independent.py"
        oracle.write_text('from pathlib import Path\nassert "Number(n)" in Path("example.ts").read_text()\n')
        self.cfg[str(self.root)]["example.ts"]["cache_revision"] = "tests-1"
        self.start(independent={str(self.root):{"example.ts":{"files":["example.ts"],
            "argv":[sys.executable,"-I",str(oracle)],"cache_revision":"oracle-1"}}})
        preview = self.call("verify_change")
        self.assertFalse(preview["executed"])
        self.assertIn("numeric_coercion", [case["kind"] for case in preview["cases"]])
        self.assertEqual(preview["depth"], 4)
        self.call("verify_change",change=self.change,error=True)
        report = self.call("verify_change",run=True)
        self.assertEqual(report["status"],"survivors")
        self.assertEqual(report["independent"],"verified")
        self.assertEqual(report["killed"],1)
        self.assertEqual(len(report["issues"]),1)
        self.assertNotIn("mutants",report)
        self.assertNotIn("cases",report)
        repeat = self.call("verify_change",run=True)
        self.assertEqual(repeat["status"],"survivors")
        self.assertEqual(repeat["reused_mutants"],1)
        self.assertEqual(repeat["tested_mutants"],1)
        test.write_text('from pathlib import Path\ns=Path("example.ts").read_text()\nassert ">=" in s and "!==" in s\n')
        fixed = self.call("verify_change",run=True)
        self.assertEqual(fixed["status"],"verified")
        self.assertEqual(fixed["reused_mutants"],0)
        self.assertEqual(fixed["cached"],["independent"])
        again = self.call("verify_change",run=True)
        self.assertEqual(again["cached"],["independent","mutation"])
        self.assertFalse(again["executed"])
        oracle.write_text("raise SystemExit(2)")
        stale = self.call("verify_change",run=True)
        self.assertEqual(stale["status"],"inconclusive")
        self.assertEqual(stale["cached"],["mutation"])
        self.file.write_text("export function transform(n: number) { return n < 1 }\n")
        self.assertEqual(self.call("verify_change")["depth"],1)
        self.assertEqual(self.call("verify_change",run=True)["cached"],[])

    def test_batch_verification(self):
        self.start()
        targets = [{"path":"example.ts","symbol":"transform"},
                   {"path":"other.ts","symbol":"other"}]
        (self.root/"other.ts").write_text("export function other(n:number){return n>1}")
        def batch(rows, **extra):
            req = dict(id=1,jsonrpc="2.0",method="tools/call",
                       params=dict(name="verify_change",arguments=dict(
                           repo=str(self.root),targets=rows,**extra)))
            print(json.dumps(req),file=self.p.stdin,flush=True)
            return json.loads(self.p.stdout.readline())
        report=batch(targets)["result"]["structuredContent"]
        self.assertEqual([r["symbol"] for r in report["results"]], ["transform","other"])
        self.assertEqual(report["status"],"preview")
        targets[1]["symbol"]="missing"
        failed=batch(targets)["result"]["structuredContent"]
        self.assertEqual(failed["status"],"incomplete")
        self.assertEqual(failed["results"][0]["status"],"preview")
        self.assertEqual(failed["results"][1]["status"],"error")
        for rows in ([], targets*5, targets[:1]*2, [{"path":"../bad","symbol":"bad"}]):
            self.assertIn("error",batch(rows))
        self.assertIn("error",batch(targets,symbol="bad"))
        self.assertIn("error",batch(targets,targets_override=True))

    def test_quality_verdicts_and_truncation(self):
        oracle = {str(self.root):{"example.ts":{"files":["example.ts"],
                  "argv":[sys.executable,"-I",str(self.root/"test.py")]}}}
        self.start(independent=oracle)
        name = "verify_patch_independently"
        self.assertEqual(self.call(name,run=True)["status"], "no_change")
        self.assertEqual(self.call("mutation_check")["status"], "no_mutants")
        self.file.write_text('export function transform() { return "good" } // >= and !=\n')
        self.assertEqual(self.call("mutation_check")["status"], "no_mutants")
        self.assertEqual(self.call(name,run=True)["status"], "not_reproduced")
        self.file.write_text('export function transform(n: number) { return n<1 || n>2 || n===3 || n!==4 || n>=5 }\n')
        self.assertEqual(self.call(name,run=True)["status"], "regression")
        report = self.call("mutation_check",run=True)
        self.assertEqual(report["status"], "baseline_failed")
        self.assertTrue(report["truncated"])
        self.assertEqual(len(report["mutants"]), 4)
        self.assertTrue(all("check" not in row for row in report["mutants"]))
        (self.root/"test.py").write_text("raise SystemExit(1)")
        self.assertEqual(self.call(name,run=True)["status"], "still_failing")
        (self.root/"test.py").write_text("raise SystemExit(2)")
        self.assertEqual(self.call(name,run=True)["status"], "inconclusive")

    def test_control_regression_and_repair(self):
        self.start()
        self.assertEqual(self.call("verify_intent",**self.require)["status"],"matched")
        self.assertEqual(self.call("verify_intent",run=True,**self.require)["status"],"verified")
        self.assertEqual(self.call("self_healing",run=True)["status"],"no_candidate")
        bad=self.call("predict_breakage",change=self.change,run=True)
        self.assertEqual(bad["status"],"regression")
        self.assertEqual(self.file.read_text(),self.original)
        self.file.write_text(self.original.replace("good","bad"))
        self.assertEqual(self.call("verify_intent",run=True,**self.require)["status"],"failed")
        proposed=self.call("self_healing")
        self.assertFalse(proposed["executed"])
        self.assertEqual(proposed["status"],"proposed")
        fixed=self.call("self_healing",run=True)
        self.assertEqual(fixed["status"],"verified_candidate")
        self.assertFalse(fixed["applied"])
        self.assertEqual(fixed["patch"]["after"].strip(),self.original.strip())
        self.assertIn("bad",self.file.read_text())
        self.assertFalse((self.root/"marker").exists())
        self.file.write_text(self.original.replace("good","bad")+"// unrelated\n")
        self.assertEqual(self.call("self_healing",run=True)["status"],"no_candidate")
        reverse=dict(self.change,before='"bad"',after='"good"')
        scoped=self.call("self_healing",change=reverse,run=True)
        self.assertEqual(scoped["status"],"verified_candidate")
        self.assertEqual(scoped["basis"],"ast")
        self.assertIn("// unrelated",self.file.read_text())
        self.file.write_text(self.original.replace("export ",""))
        self.assertEqual(self.call("self_healing")["status"],"no_candidate")

    def test_run_task(self):
        self.start()
        dry=self.call("run_task",**self.require)
        self.assertFalse(dry["executed"])
        self.assertIn("plan",dry)
        self.assertEqual(dry["status"],"matched")
        self.call("run_task",run=True,remember=True,error=True,**self.require)
        self.call("run_task",run=True,error=True)
        self.call("run_task",apply=True,error=True,**self.require)
        control=self.call("run_task",run=True,**self.require)
        self.assertEqual(control["status"],"verified")
        rejected=self.call("run_task",run=True,change=self.change,**self.require)
        self.assertEqual(rejected["status"],"regression")
        self.assertNotIn("replacements",rejected)
        self.assertFalse(rejected["candidate_criteria"][0])
        benign=dict(self.change,after='"good" + ""')
        self.call("run_task",run=True,change=benign,error=True,**self.require)
        self.file.write_text(self.original.replace("good","bad"))
        repair=self.call("run_task",run=True,**self.require)
        self.assertEqual(repair["status"],"verified_candidate")
        self.assertEqual(repair["control"]["status"],"failed")
        self.assertEqual(repair["candidate"]["status"],"passed")
        self.assertEqual(repair["patch"]["after"].strip(),self.original.strip())
        self.assertFalse(repair["applied"])
        self.assertIn("bad",self.file.read_text())
        mismatch=self.call("run_task",run=True,required=["impossible"])
        self.assertEqual(mismatch["status"],"intent_failed")
        self.assertNotIn("patch",mismatch)

    def test_task_memory_and_explicit_change(self):
        self.start(memory=True)
        self.call("run_task",error=True,remember=True,**self.require)
        self.file.write_text(self.original.replace("good","bad"))
        reverse=dict(self.change,before='"bad"',after='"good"')
        ok=self.call("run_task",run=True,remember=True,change=reverse,**self.require)
        self.assertEqual(ok["status"],"verified_candidate")
        self.assertEqual(ok["memory"]["status"],"recorded")
        self.assertTrue(ok["memory"]["id"])
        print(json.dumps(dict(id=2,jsonrpc="2.0",method="tools/call",
            params=dict(name="memory_recall",arguments=dict(repo=str(self.root),
                id=ok["memory"]["id"],include_code=False)))),file=self.p.stdin,flush=True)
        recall=json.loads(self.p.stdout.readline())["result"]["structuredContent"]
        rows=recall.get("results") or [dict(zip(recall["cols"],r)) for r in recall["rows"]]
        self.assertIn(ok["candidate_blake3"],rows[0]["fact"])
        self.assertIn("No patch applied",rows[0]["fact"])
        self.assertNotIn('"bad"',rows[0]["fact"])
        self.assertEqual(len(ok["replacements"]),1)
        self.assertIn("bad",self.file.read_text())
        self.file.write_text(self.original)
        rejected=self.call("run_task",run=True,remember=True,change=self.change,**self.require)
        self.assertEqual(rejected["memory"]["status"],"skipped")
        self.assertNotIn("replacements",rejected)

    def test_permissions(self):
        self.start(False)
        self.call("verify_intent",error=True,**self.require)
        self.cfg={}
        self.start()
        self.call("verify_intent",run=True,error=True,**self.require)
        self.call("verify_intent",error=True)
        self.call("self_healing",argv=["echo"],error=True)
        self.call("predict_breakage",change=self.change,path="../example.ts",error=True)
        self.call("predict_breakage",change=dict(self.change,count=2),error=True)

    def test_isolation_and_timeout(self):
        check=self.cfg[str(self.root)]["example.ts"]
        check["argv"]=[sys.executable,"-I","-c","import time;time.sleep(5)"]
        check["timeout_seconds"]=1
        self.start()
        report=self.call("verify_intent",run=True,**self.require)
        self.assertEqual(report["status"],"inconclusive")
        self.assertEqual(report["control"]["status"],"timeout")
        (self.root/"alias.ts").symlink_to(self.file)
        check["files"].append("alias.ts")
        self.start()
        self.call("verify_intent",run=True,error=True,**self.require)

    def test_failed_control_cannot_prove_repair(self):
        self.cfg[str(self.root)]["example.ts"]["argv"]=[sys.executable,"-I","-c","raise SystemExit(1)"]
        self.start()
        self.assertEqual(self.call("predict_breakage",change=self.change,run=True)["status"],"baseline_failed")
        self.file.write_text(self.original.replace("good","bad"))
        self.assertEqual(self.call("self_healing",run=True)["status"],"unverified")


if __name__=="__main__":
    unittest.main()
