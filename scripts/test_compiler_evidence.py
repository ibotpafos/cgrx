import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest

SCRIPT = Path(__file__).with_name("compiler_evidence.py")


class CompilerEvidence(unittest.TestCase):
    def test_native_source_sets(self):
        for tool, entry, source, dep, good, bad in [
            ("clang++", "a.cpp", '#include "b.hpp"\nint f(){return g();}', "b.hpp", "int g();", "void g();"),
            ("rustc", "lib.rs", "mod b; fn f()->i32 { b::g() }", "b.rs", "pub fn g()->i32 {1}", "pub fn g() {}"),
            ("swiftc", "a.swift", "func f()->Int { g() }", "b.swift", "func g()->Int {1}", "func g() {}"),
        ]:
            with self.subTest(tool=tool), tempfile.TemporaryDirectory() as d:
                if not shutil.which(tool):
                    self.skipTest(tool)
                root = Path(d)
                (root / entry).write_text(source)
                for content, passed in [(good, True), (bad, False)]:
                    (root / dep).write_text(content)
                    result = subprocess.run(
                        [sys.executable, "-I", "-B", str(SCRIPT), entry, "--root", d, "--query", "check", "--source", dep],
                        cwd=d, capture_output=True, text=True, timeout=35)
                    self.assertEqual(result.returncode, 0, result.stderr)
                    report = json.loads(result.stdout)
                    self.assertEqual(report["passed"], passed, report)
                    self.assertEqual(report["files"], 2)
                    self.assertEqual(sorted(p.name for p in root.iterdir()), sorted([entry, dep]))

    @unittest.skipUnless(shutil.which("tsc") and shutil.which("node"), "TypeScript unavailable")
    def test_batch_calls_follow_only_indexed_local_imports(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            sources = {
                "a.ts": 'import {A as Alias} from "./api"; import {Hidden} from "./hidden";\n'
                        'export function a() { Alias.run(); new Alias().work(); Hidden.run(); }',
                "b.tsx": 'import {A} from "./impl"; export function b() { A.run(); }',
                "api.ts": 'export {A} from "./impl";',
                "impl.ts": 'export class A { static run() {} work() {} }',
                "hidden.ts": 'export class Hidden { static run() {} }',
            }
            for path, source in sources.items():
                (root / path).write_text(source)
            result = subprocess.run(
                [sys.executable, "-I", "-B", str(SCRIPT), "--root", directory, "--batch-calls"],
                input=json.dumps({"files": sorted(set(sources) - {"hidden.ts"}),
                                  "queries": ["a.ts", "b.tsx"]}),
                capture_output=True, text=True, timeout=8,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            report = json.loads(result.stdout)
            self.assertEqual(set(report["sources"]), set(sources) - {"hidden.ts"})
            self.assertEqual([(i["path"], i["definition_path"], i["name"]) for i in report["items"]],
                             [("a.ts", "impl.ts", "run"), ("a.ts", "impl.ts", "work"),
                              ("b.tsx", "impl.ts", "run")])

    @unittest.skipUnless(shutil.which("tsc") and shutil.which("node"), "TypeScript unavailable")
    def test_exact_calls(self):
        source = """class A { static run() {} work() {} }
class B { static run() {} }
function call(a: A) { A.run(); new A().work(); a.work(); }
function shadow(A: typeof B) { A.run(); }"""
        result = self.run_file("test.ts", source, "--query", "calls")
        self.assertEqual([x["name"] for x in result["items"]], ["run", "work"])
        self.assertTrue(all(x["definition"]["start"]["line"] == 0 for x in result["items"]))

    def run_file(self, name, source, *args):
        with tempfile.TemporaryDirectory() as directory:
            file = Path(directory, name)
            file.write_text(source)
            result = subprocess.run(
                [sys.executable, "-I", "-B", str(SCRIPT), str(file), "--root", directory, *args],
                capture_output=True, text=True, timeout=30,
            )
            self.assertEqual(result.returncode, 0, result.stderr or result.stdout)
            return json.loads(result.stdout)

    @unittest.skipUnless(shutil.which("clangd"), "clangd unavailable")
    def test_clangd_symbols_and_diagnostics(self):
        result = self.run_file("test.c", "int evidence(void) { return missing; }", "--query", "symbols")
        self.assertEqual(result["status"], "observed")
        self.assertEqual(result["items"][0]["name"], "evidence")
        self.assertEqual(result["path"], "test.c")
        result = self.run_file("test.c", "int evidence(void) { return missing; }", "--query", "diagnostics")
        self.assertEqual(result["status"], "observed")
        self.assertTrue(any("missing" in item["message"] for item in result["items"]))

    @unittest.skipUnless(shutil.which("tsc") and shutil.which("node"), "TypeScript unavailable")
    def test_typescript_symbols_and_diagnostics(self):
        source = 'export const evidence: number = "wrong";'
        symbols = self.run_file("test.ts", source)
        self.assertEqual(symbols["status"], "observed")
        self.assertEqual(symbols["items"][0]["name"], "evidence")
        diagnostics = self.run_file("test.ts", source, "--query", "diagnostics")
        self.assertEqual(diagnostics["status"], "observed")
        self.assertTrue(any(item["code"] == 2322 for item in diagnostics["items"]))

    @unittest.skipUnless(shutil.which("rust-analyzer"), "rust-analyzer unavailable")
    def test_rust_analyzer_symbols(self):
        symbols = self.run_file("test.rs", "fn evidence() {}")
        if symbols["status"] == "unavailable":
            self.skipTest(symbols["reason"])
        self.assertEqual(symbols["status"], "observed")
        self.assertEqual(symbols["items"][0]["name"], "evidence")

    def test_missing_backend_and_relative_path_entry(self):
        with tempfile.TemporaryDirectory() as directory:
            fake = Path(directory, "clangd")
            fake.write_text("#!/bin/sh\nexit 99\n")
            fake.chmod(0o755)
            Path(directory, "test.c").write_text("int evidence(void);")
            result = subprocess.run(
                [sys.executable, "-I", "-B", str(SCRIPT), "test.c"],
                cwd=directory, env=dict(os.environ, PATH=f".{os.pathsep}{directory}"),
                capture_output=True, text=True, timeout=5, check=True,
            )
            self.assertEqual(json.loads(result.stdout)["status"], "unavailable")

    @unittest.skipUnless(shutil.which("sourcekit-lsp"), "SourceKit unavailable")
    def test_sourcekit_symbols(self):
        result = self.run_file("test.swift", "struct CompilerEvidence {}")
        self.assertEqual(result["status"], "observed")
        self.assertEqual(result["items"][0]["name"], "CompilerEvidence")


if __name__ == "__main__":
    unittest.main()
