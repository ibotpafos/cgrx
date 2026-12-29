import tempfile
import os
import json
import subprocess
import sys
from unittest.mock import patch
import unittest
from pathlib import Path

from verify_session import inputs, remap, serve


class VerifySessionTests(unittest.TestCase):
    @unittest.skipUnless(os.getenv("CGRX_TEST_BINARY"), "requires built CGRX")
    def test_scoped_retry_uses_the_same_process_and_refreshes_tests(self):
        with tempfile.TemporaryDirectory() as work:
            root = Path(work).resolve()
            source = root / "main.ts"
            source.write_text("export function check(n: number) { return n < 1 }")
            for args in (["init", "-q"], ["add", "."],
                         ["-c", "user.name=Test", "-c", "user.email=t@example.invalid",
                          "commit", "-qm", "base"]):
                subprocess.run(["git", *args], cwd=root, check=True)
            source.write_text("export function check(n: number) { return n > 1 }")
            test = root / "test.py"
            test.write_text("assert True")
            oracle = "from pathlib import Path; assert ' > ' in Path('main.ts').read_text()"

            def config(files, args):
                return json.dumps({str(root): {"main.ts": {
                    "files": files, "argv": [sys.executable, "-I", *args],
                    "cache_revision": "one",
                }}})

            def requests():
                yield "preview"
                yield "run"
                test.write_text(oracle)
                yield "run"
                yield "run"

            with patch.dict(os.environ, {
                "CGRX_INDEPENDENT_CHECKS": config(["main.ts"], ["-c", oracle]),
                "CGRX_QUALITY_CHECKS": config(["main.ts", "test.py"], ["test.py"]),
                "CGRX_MEMORY_EMBEDDINGS": "off",
            }):
                reports = list(serve(Path(os.environ["CGRX_TEST_BINARY"]).resolve(), root,
                                     [{"path": "main.ts", "symbol": "check"}], requests()))
            self.assertEqual([r["status"] for r in reports],
                             ["preview", "incomplete", "verified", "verified"])
            self.assertEqual(reports[2]["results"][0]["cached"], ["independent"])
            self.assertFalse(reports[3]["results"][0]["executed"])

    def test_only_exact_workspace_and_approved_files(self):
        with tempfile.TemporaryDirectory() as work:
            root = Path(work).resolve()
            copy = root / "snapshot"
            config = {str(root): {"x": {"files": ["x", "test"]}}, "/other": {}}
            self.assertEqual(remap(config, root, copy), {str(copy): config[str(root)]})
            with self.assertRaises(ValueError):
                remap(config, root / "wrong", copy)
            (root / "x").write_text("one")
            self.assertEqual(inputs(root, ["x"]), {"x": b"one"})
            (root / "alias").symlink_to(root / "x")
            for path in ["alias", "../x", ".git/config", "/etc/passwd"]:
                with self.assertRaises(ValueError):
                    inputs(root, [path])


if __name__ == "__main__":
    unittest.main()
