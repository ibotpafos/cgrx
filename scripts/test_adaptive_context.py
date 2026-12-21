import unittest
import tempfile
from pathlib import Path
from unittest.mock import patch

from cgrx_context import delta, inventory, rank, section_titles


class ContextTests(unittest.TestCase):
    def test_refresh_reuses_unchanged_files_and_removes_disabled_entries(self):
        from cgrx_context import index
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            path = root / "index.json"
            for name in ("one", "two"):
                (root / name).mkdir()
                (root / name / "SKILL.md").write_text("# Title\n## Test\nTest procedure")
            names = ["one", "two"]

            def fake_run(cmd, data=None, cwd=None):
                if cmd[0] == "codex":
                    text = "\n".join(f"- {name}: (file: {root}/{name}/SKILL.md)" for name in names)
                    return [{"role": "developer", "content": [{"text": text}]}]
                if cmd[2] == "search":
                    return {"matches": [{"version": "v1"}]}
                return {"outline": ["Title", "Test"]}

            with patch("cgrx_context.run", fake_run), patch(
                "cgrx_context.embed", lambda _, texts, kind: ("m", [[1, 0]] * len(texts))
            ):
                self.assertEqual(index("test", root, path, {})["updated"], 2)
                self.assertEqual(index("test", root, path, {})["updated"], 0)
                names.pop()
                (root / "one" / "SKILL.md").write_text("# Title\n## Test\nChanged")
                report = index("test", root, path, {})
                self.assertEqual((report["updated"], report["removed"]), (1, 1))

    def test_select_rules_for_correct_worktree_and_skill(self):
        from cgrx_context import rule_ids
        routes = [{"repo": "/a", "id": "test", "skills": ["unit"]},
                  {"repo": "@global", "id": "ci", "terms": ["release"]}]
        self.assertEqual(rule_ids(routes, "/a", "unit", "release"), [("/a", "test"), ("@global", "ci")])
        self.assertEqual(rule_ids(routes, "/b", "unit", "tests"), [])

    def test_inventory_preserves_plugin_identity(self):
        source = "- `r0` = `/skills`\n- demo:build: (file: r0/build/SKILL.md)\n"
        self.assertEqual(inventory(source), {"demo:build": "/skills/build/SKILL.md"})

    def test_delta_scopes_and_removals(self):
        data = {"rows": ["x" * 800], "old": True, "partial": False}
        first = delta(data, "a", None)
        changed = delta({"rows": data["rows"], "partial": True}, "a", first["receipt"])
        self.assertEqual(changed["changed"], {"partial": True})
        self.assertEqual(changed["removed"], ["old"])
        self.assertEqual(delta(data, "b", first["receipt"])["full"], data)
        self.assertIn("full", delta({"error": "failed"}, "a", first["receipt"]))

    def test_rank_and_sections(self):
        entries = [{"id": "test-kit", "description": "unit tests", "vector": [1, 0]},
                   {"id": "deploy", "description": "shipping", "vector": [0, 1]}]
        self.assertEqual(rank(entries, "deploy", [1, 0])[0][1]["id"], "deploy")
        self.assertEqual(rank(entries, "проверка", [1, 0])[0][1]["id"], "test-kit")
        self.assertEqual(section_titles("test", [
            {"title": "Testing", "vector": [1, 0]},
            {"title": "Release", "vector": [0, 1]}], [1, 0]), ["Testing"])
        self.assertIn("Run", section_titles("точечный запуск", [
            {"title": "Write", "vector": [0, 1]},
            {"title": "Run", "vector": [0, 1]}], [1, 0]))
