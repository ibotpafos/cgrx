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

    def start(self, enabled=True, memory=False):
        self.p = sp.Popen([os.environ["CGRX_TEST_BINARY"],"serve","--multi-repo","--toolset","full"],
            stdin=-1,stdout=-1,text=True,env=os.environ|{"CGRX_MEMORY_EMBEDDINGS":"off",
                "CGRX_QUALITY_TOOLS":str(int(enabled)),"CGRX_QUALITY_MEMORY":str(int(memory)),
                "CGRX_QUALITY_CHECKS":json.dumps(self.cfg)})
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
