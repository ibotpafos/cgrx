import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest

SCRIPT = Path(__file__).with_name("code_assist.py")


class Assist(unittest.TestCase):
    def call(self, *args, data="", code=0):
        r = subprocess.run([sys.executable, "-I", SCRIPT, *args], input=data, text=True,
                           capture_output=True, timeout=35)
        self.assertEqual(r.returncode, code, r.stderr)
        return json.loads(r.stdout)

    def test_no_model(self):
        self.assertEqual(self.call("local", "summarize", data="test")["status"], "unavailable")

    def test_route_without_remote_submission(self):
        simple = self.call("local", "route", data="Fix typo in button label")
        self.assertEqual(simple["route"], "sol")
        self.assertFalse(simple["submitted"])
        self.assertNotIn("button", json.dumps(simple))
        complex_task = self.call("local", "route", data="Проверь миграцию базы данных")
        self.assertEqual(complex_task["route"], "astra")
        self.assertIn("error", self.call("local", "route", data="   ", code=2))

    def test_auto_fallback(self):
        result = self.call("local", "auto", "--purpose", "diagnose", data="ValueError: bad input")
        self.assertEqual(result["status"], "unavailable")
        self.assertEqual(result["route"], "sol")
        self.assertFalse(result["submitted"])

    def test_wrong_extension(self):
        self.assertIn("error", self.call("lsp", str(SCRIPT.with_suffix(".txt")), code=2))

    @unittest.skipUnless(shutil.which("sourcekit-lsp") and os.getenv("CGRX_TEST_BINARY"), "requires SourceKit and CGRX")
    def test_linked_symbol_cache(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d).resolve()
            main, linked = root / "main", root / "branch"
            main.mkdir()
            (main/"main.swift").write_text("struct Engine { func start() {} }\n")
            for args in [["init","-q"],["add","."],["-c","user.name=Test","-c","user.email=t@example.invalid",
                    "commit","-qm","fixture"],["worktree","add","--quiet","--detach",str(linked),"HEAD"]]:
                subprocess.run(["git",*args],cwd=main,check=True)
            def symbols(repo):
                return json.loads(subprocess.check_output([os.environ["CGRX_TEST_BINARY"],"lsp",
                    str(repo/"main.swift"),"--root",str(repo),"--cache-symbols"],timeout=35))
            self.assertEqual(symbols(main)["cache"],"stored")
            self.assertEqual(symbols(linked)["cache"],"hit")
            (linked/"main.swift").write_text("struct Mixer {}\n")
            result=symbols(linked)
            self.assertEqual(result["cache"],"stored")
            self.assertIn("Mixer",str(result["items"]))

    @unittest.skipUnless(shutil.which("sourcekit-lsp"), "SourceKit unavailable")
    def test_symbols(self):
        with tempfile.TemporaryDirectory() as d:
            f = Path(d, "main.swift")
            f.write_text("struct Engine { func start() {} }\n")
            result = self.call("lsp", str(f), "--root", d)
            self.assertIn("Engine", str(result["items"]))
            self.assertFalse(result["truncated"])


if __name__ == "__main__":
    unittest.main()
