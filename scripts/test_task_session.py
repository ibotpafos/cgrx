"""Verify Code Mode task state across independent MCP processes in a temporary Git repository."""
from contextlib import closing
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

from test_mcp_resources import Client


class Session(unittest.TestCase):
    def test_import_evidence_survives_both_profiles(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            repos = [root / name for name in ("consumer", "provider")]
            for repo, source in zip(repos, ['import { ping } from "@demo/service";\n', 'export function ping() {}\n']):
                repo.mkdir()
                (repo / "main.ts").write_text(source)
                for args in [["init","-q"],["add","."],["-c","user.name=Test","-c","user.email=t@example.invalid","commit","-qm","base"]]:
                    subprocess.run(["git",*args],cwd=repo,check=True)
            for profile in ("full","token-efficient"):
                with closing(Client(root, ["--toolset","full","--response-profile",profile],
                                    extra_env={"CGRX_MCP_MODE":"code"})) as client:
                    graph = client.tool("execute", repos[0], input=list(map(str,repos)), code="""
                        return await cgrx.crossRepoGraph({repos:input, modules:[
                          {repo:input[1], language:"typescript", specifier:"@demo/service"}
                        ]});
                    """)["result"]
                    self.assertEqual(len(graph["edges"]),1,(profile,graph))
                    edge = graph["edges"][0]
                    self.assertEqual(edge["consumer_repo"],str(repos[0]))
                    self.assertEqual(edge["provider_repo"],str(repos[1]))
                    self.assertEqual(edge["evidence"]["path"],"main.ts")
                    self.assertTrue(edge.get("snapshot") or edge.get("at"),profile)

    def test_edit_verified_by_configured_checks(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            repo = root / "repo"
            repo.mkdir()
            src = repo / "main.ts"
            original = "export function check(n: number) { return n < 1 }\n"
            src.write_text(original)
            (repo/"test.py").write_text('from pathlib import Path\nassert "n < 2" in Path("main.ts").read_text()\n')
            for args in [["init","-q"],["add","."],["-c","user.name=Test","-c","user.email=t@example.invalid","commit","-qm","base"]]:
                subprocess.run(["git",*args],cwd=repo,check=True)

            def config(files, args):
                return json.dumps({str(repo):{"main.ts":{"files":files,"argv":[sys.executable,"-I",*args]}}})

            env = dict(CGRX_MCP_MODE="code", CGRX_QUALITY_TOOLS="1",
                       CGRX_QUALITY_CHECKS=config(["main.ts","test.py"],["test.py"]),
                       CGRX_INDEPENDENT_CHECKS=config(["main.ts"],["-c",'assert " < 2" in open("main.ts").read()']))
            for profile in ["full","token-efficient"]:
                src.write_text(original)
                with closing(Client(root,["--toolset","full","--response-profile",profile],extra_env=env)) as cli:
                    index = original.index("1")
                    preview = cli.tool("execute",repo,code="return await cgrx.edit_preview(input);",
                        input=dict(path="main.ts",operation="replace_node",start_byte=index,
                                   end_byte=index+1,node_kind="number",replacement="2"))["result"]
                    grant = dict(id=preview["id"],action="apply-and-rollback")
                    result = cli.tool("execute",repo,input=dict(repo=str(repo),edit_authorization=grant),code="""
                        const job = cgrx.at(input.repo).task.prepare({intent:"update threshold"});
                        return await job.run({editId:input.edit_authorization.id,stages:["verify"],run:true,confirm:true});
                    """)["result"]
                    self.assertEqual(result["status"],"verified",(profile,result))
                    self.assertEqual(result["edit"]["state"],"applied")
                    self.assertEqual(src.read_text(), original.replace("1","2"))

    def test_resume_and_correction(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            repo = root / "repo"
            repo.mkdir()
            src = repo / "tool.py"
            src.write_text("def run(): return 1\n")
            for args in [["init", "-q"], ["add", "tool.py"],
                         ["-c", "user.name=Test", "-c", "user.email=t@example.invalid", "commit", "-qm", "base"]]:
                subprocess.run(["git", *args], cwd=repo, check=True)

            def execute(code, profile="full"):
                with closing(Client(root, ["--toolset", "full", "--response-profile", profile],
                                    extra_env={"CGRX_MCP_MODE": "code"})) as client:
                    result = client.tool("execute", repo, input=str(repo), code="""
                        const job = cgrx.at(input).task.prepare({intent:"inspect tool",paths:["tool.py"]});
                        const lesson = {path:"tool.py",fact:"Check the run result",confirm:true};
                    """ + code)
                    return result["result"]

            saved = execute('await job.test(); return await job.save({key:"case",confirm:true});')
            self.assertTrue(saved["verified"], saved)
            restored = execute('return await job.restore({key:"case"});', "token-efficient")
            self.assertEqual(restored["status"], "restored", restored)
            self.assertEqual(restored["steps"], 1)
            self.assertTrue(execute("return await job.learn({...lesson,helpful:true});")["verified"])
            query = 'return (await cgrx.prepare_task_context({task:"Check the run result",include_memory:true})).memory;'
            self.assertIn("Check the run result", str(execute(query)))
            change = execute("return await job.learn({...lesson,helpful:false});", "token-efficient")
            self.assertTrue(change["verified"], change)
            self.assertEqual(change["version"], 2)
            self.assertNotIn("Check the run result", str(execute(query)))
            src.write_text("def run(): return 2\n")
            self.assertEqual(execute('return await job.restore({key:"case"});')["status"], "stale")
            self.assertEqual(execute("""
                const r=await cgrx.memory.recall({path:"tool.py",memory_kind:"semantic",include_code:false});
                return (r.rows??r.results).length;
            """), 0)

            # A second unindexed file blocks verification after a real AST edit.
            (repo / "untracked.binary").write_bytes(b"\x00")
            with closing(Client(root, ["--toolset", "full"], extra_env={"CGRX_MCP_MODE":"code"})) as client:
                before = src.read_bytes()
                index = before.index(b"2")
                preview = client.tool("execute", repo, code="return await cgrx.edit_preview(input);",
                                      input=dict(path="tool.py", operation="replace_node", start_byte=index,
                                                 end_byte=index+1, node_kind="integer", replacement="42"))["result"]
                grant = dict(id=preview["id"], action="apply-and-rollback")
                result = client.tool("execute", repo, input=dict(repo=str(repo),edit_authorization=grant), code="""
                    const job=cgrx.at(input.repo).task.prepare({intent:"update fixture"});
                    return await job.run({editId:input.edit_authorization.id,stages:["verify"],run:true,confirm:true});
                """)["result"]
                self.assertEqual(result["status"], "partial", result)
                self.assertEqual(result["edit"]["state"], "rolled_back")
                self.assertEqual(src.read_bytes(), before)


if __name__ == "__main__":
    unittest.main()
