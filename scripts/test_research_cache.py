import json
import os
import time
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from concurrent.futures import ThreadPoolExecutor

SOURCE = Path(__file__).with_name("research_cache.py")
COMMAND = ([str(Path(os.environ["CGRX_TEST_BINARY"]).resolve()), "research"]
           if os.getenv("CGRX_TEST_BINARY") else [sys.executable, "-I", "-B", "-c", SOURCE.read_text()])


class ResearchCacheTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name) / "repo"
        self.root.mkdir()
        self.git("init", "-q")
        (self.root / "dep").write_text("original")
        self.git("add", "dep")
        self.git("-c", "user.name=Test", "-c", "user.email=test@example.com",
                 "commit", "-qm", "initial")

    def git(self, *args):
        return subprocess.check_output(["git", *args], cwd=self.root)

    def cli(self, action, key="question", path="dep", cwd=None, data='{"note":"fact"}'):
        return subprocess.run(
            [*COMMAND, action, key, "--paths", path],
            cwd=cwd or self.root, input=data, capture_output=True, text=True,
        )

    def test_shared_and_invalidated(self):
        linked = self.root.with_name("linked")
        self.git("worktree", "add", "-qd", str(linked))
        self.assertEqual(self.cli("get").returncode, 1)
        result = self.cli("put")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.cli("get", cwd=linked).stdout, '{"note":"fact"}\n')
        (linked / "dep").write_text("edited")
        self.assertEqual(self.cli("get", cwd=linked).returncode, 1)
        self.assertEqual(self.cli("get").returncode, 0)
        self.git("-c", "user.name=Test", "-c", "user.email=test@example.com",
                 "commit", "--allow-empty", "-qm", "new revision")
        self.assertEqual(self.cli("get").returncode, 1)

    def test_rejects_unsafe_inputs(self):
        (self.root / "link").symlink_to("dep")
        self.assertEqual(self.cli("put", path="link").returncode, 2)
        self.assertEqual(self.cli("put", path="../dep").returncode, 2)
        for data in ("[]", '{"number":NaN}', '{"note":"' + "x" * 17000 + '"}'):
            self.assertEqual(self.cli("put", data=data).returncode, 2)
        outside = self.root.with_name("outside")
        outside.mkdir()
        (self.root / ".git/cgrx-research-v1").symlink_to(outside)
        self.assertEqual(self.cli("put").returncode, 2)
        self.assertEqual(list(outside.iterdir()), [])

    def test_concurrent_puts(self):
        keys = [f"question-{i}" for i in range(12)]
        with ThreadPoolExecutor(max_workers=6) as pool:
            results = list(pool.map(lambda key: self.cli("put", key), keys))
        for key, result in zip(keys, results):
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(self.cli("get", key).returncode, 0)

    def test_evicts_oldest_entry(self):
        self.assertEqual(self.cli("put").returncode, 0)
        cache = self.root / ".git/cgrx-research-v1/entries.json"
        entries = json.loads(cache.read_text())
        next(iter(entries.values()))[0] = time.time() - 10
        entries.update({f"{index:064x}": [time.time(), "{}"] for index in range(63)})
        cache.write_text(json.dumps(entries))
        self.assertEqual(self.cli("put", key="new").returncode, 0)
        self.assertEqual(self.cli("get", key="new").returncode, 0)
        self.assertEqual(self.cli("get").returncode, 1)
        self.assertEqual(len(json.loads(cache.read_text())), 64)

    def test_expired_entry(self):
        self.assertEqual(self.cli("put").returncode, 0)
        cache = self.root / ".git/cgrx-research-v1/entries.json"
        entries = json.loads(cache.read_text())
        next(iter(entries.values()))[0] = 0
        cache.write_text(json.dumps(entries))
        self.assertEqual(self.cli("get").returncode, 1)


if __name__ == "__main__":
    unittest.main()
