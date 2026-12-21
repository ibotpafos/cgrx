"""Opt-in task context and structural edit checks through multi-repo stdio."""
import json
import os
from pathlib import Path
import subprocess as sp
import tempfile
import time
import unittest


@unittest.skipUnless(os.getenv("CGRX_TEST_BINARY"), "requires CGRX_TEST_BINARY")
class Intelligence(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.path = self.root / "example.ts"
        self.path.write_text('export function entry() { const n = 2; return helper(n) } // n\n'
                             'export function helper(x: number) { return x }\n'
                             'export function other() { const n = 3; return "n" }\n')
        (self.root / "example.test.ts").write_text("entry();")
        for cmd in (["init","-q"],["add","."],["-c","user.name=Test","-c","user.email=test@example.invalid","commit","-qm","test"]):
            sp.run(["git",*cmd],cwd=self.root,check=True)
        self.start()

    def start(self):
        self.p = sp.Popen([os.environ["CGRX_TEST_BINARY"],"serve","--multi-repo","--toolset","full"],
            stdin=-1,stdout=-1,text=True,env=os.environ|{"CGRX_MEMORY_EMBEDDINGS":"off","CGRX_RESPONSE_PROFILE":"token-efficient"})
        self.addCleanup(self.close,self.p)

    def close(self,p):
        p.stdin.close()
        self.assertEqual(p.wait(timeout=20),0)
        p.stdout.close()

    def call(self, tool="prepare_task_context", error=False, **args):
        req=dict(id=1,jsonrpc="2.0",method="tools/call",
                 params=dict(name=tool,arguments=dict(repo=str(self.root),include_memory=False,**args)))
        print(json.dumps(req),file=self.p.stdin,flush=True)
        r=json.loads(self.p.stdout.readline())
        if error:
            self.assertIn("error",r)
            return
        self.assertNotIn("error",r)
        if args.get("intelligence") or args.get("edits"):
            result=r["result"]["structuredContent"]
            self.assertEqual(result,json.loads(r["result"]["content"][0]["text"]))
            self.assertIn("at",result)
            self.assertIn("working_tree_digest",result)
            self.assertNotIn("repo_id",result)
        return r["result"]["structuredContent"]

    def test_prediction_brain_and_refresh(self):
        first=self.call(task="entry",intelligence=True)
        self.assertFalse(first["brain"]["known"])
        self.assertIn("helper",first["predictions"])
        self.assertTrue(first["brain"]["stored"])
        time.sleep(.25)
        self.assertEqual(self.call(task="helper",intelligence=True)["context_cache"],"predicted")
        self.assertEqual(self.call(task="entry",intelligence=True)["context_cache"],"hit")
        self.assertEqual(self.call(task="entry",paths=["else.ts"],intelligence=True)["definitions"],[])
        self.close(self.p)
        self.start()
        remembered=self.call(task="entry",intelligence=True)["brain"]
        self.assertTrue(remembered["known"])
        self.assertGreaterEqual(remembered["symbols"][0]["visits"],3)
        self.assertGreaterEqual(remembered["symbols"][0]["links"],1)
        db=self.root/".git/cgrx/managed/.cgrx/project-brain-v1.json"
        self.assertNotIn("const n",db.read_text())
        self.assertNotIn("return helper",db.read_text())
        self.path.write_text(self.path.read_text().replace("n = 2","n = 5"))
        changed=self.call(task="entry",intelligence=True)
        self.assertFalse(changed["brain"]["known"])
        self.assertEqual(changed["context_cache"],"miss")
        self.assertIn("n = 5",changed["definitions"][0]["source"])
        self.assertNotIn("brain",self.call(task="entry"))
        db.write_text("invalid")
        fallback=self.call(task="entry",intelligence=True)
        self.assertTrue(fallback["brain"]["unavailable"])
        self.assertTrue(fallback["definitions"])
        self.assertEqual(db.read_text(),"invalid")

    def test_multiple_files_and_scope(self):
        extra=self.root/"second.ts"
        extra.write_text("export function more(){return 42}")
        edits=[]
        for path,fn,n in [("example.ts","entry","2"),("second.ts","more","42")]:
            d=self.call(task=fn,intelligence=True)["definitions"][0]
            edits.append(dict(path=path,symbol=fn,file_blake3=d["file_blake3"],
                             kind="number",before=n,after="88",count=1))
        result=self.call("prepare_edit_bundle",task="update",edits=edits)
        self.assertEqual(len(result["files"]),2)
        self.assertEqual(len(result["replacements"]),2)
        self.call("prepare_edit_bundle",task="update",edits=edits,paths=["second.ts"],error=True)
        self.assertIn("42",extra.read_text())

    def test_structural_batch(self):
        d=self.call(task="entry",intelligence=True)["definitions"][0]
        op=dict(path="example.ts",symbol="entry",file_blake3=d["file_blake3"],
                kind="identifier",before="n",after="count",count=2)
        def preview(ops, error=False):
            return self.call("prepare_edit_bundle",task="entry",edits=ops,error=error)
        second=dict(op,kind="number",before="2",after="11",count=1)
        original=self.path.read_bytes()
        result=preview([op,second])
        self.assertFalse(result["applied"])
        self.assertEqual(len(result["replacements"]),3)
        data=original
        for row in result["replacements"]:
            data=data[:row["start"]]+row["after"].encode()+data[row["end"]:]
        self.assertEqual(data,original.replace(b"const n = 2",b"const count = 11").replace(b"helper(n)",b"helper(count)"))
        self.assertEqual(original,self.path.read_bytes())
        for bad in (dict(op,count=1),dict(op,path="../example.ts"),dict(op,after="helper"),
                    dict(op,after="n)"),dict(op,symbol="absent"),dict(op,file_blake3="0"*64)):
            preview([second,bad],True)
        preview([op,op],True)
        self.path.write_bytes(data)
        preview([op],True)


if __name__=="__main__":
    unittest.main()
