import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


SCRIPT = Path(__file__).with_name('git_intelligence.py').resolve()


class GitIntelligenceTests(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)
        self.git('init', '-q', '--initial-branch=main')
        self.git('config', 'user.name', 'Fixture')
        self.git('config', 'user.email', 'fixture@example.com')
        self.git('config', 'commit.gpgsign', 'false')

    def git(self, *args):
        return subprocess.check_output(['git', *args], cwd=self.root, text=True).strip()

    def commit(self, path, source):
        (self.root / path).write_text(source)
        self.git('add', '--', path)
        self.git('commit', '-qm', path)
        return self.git('rev-parse', 'HEAD')

    def cli(self, *args):
        return subprocess.run([sys.executable, str(SCRIPT), *args], cwd=self.root,
                              capture_output=True, text=True, timeout=30)

    def test_semantic_diff_explains_same_symbol_and_changed_caller(self):
        self.commit('service.py', 'def charge(amount):\n    return amount\n')
        self.commit('app.py', 'from service import charge\n\ndef run():\n    return charge(1)\n')
        self.git('branch', 'feature')
        self.commit('service.py', 'def charge(amount, currency):\n    return amount\n')
        self.git('switch', '-q', 'feature')
        self.commit('service.py', 'def charge(amount):\n    return amount * 2\n')
        self.commit('app.py', 'from service import charge as pay\n\ndef run():\n    return pay(2)\n')
        (self.root / 'service.py').write_text('dirty checkout')

        result = self.cli('diff', 'main', 'feature')
        self.assertEqual(result.returncode, 0, result.stderr)
        report = json.loads(result.stdout)
        self.assertEqual({row['kind'] for row in report['logical_conflicts']},
                         {'divergent_symbol', 'changed_contract_used'})
        self.assertEqual(report['base_changes'][0]['symbol'], 'charge')
        self.assertEqual(report['base_changes'][0]['changes'], ['signature'])
        self.assertEqual((self.root / 'service.py').read_text(), 'dirty checkout')

    def test_formatting_does_not_change_symbols_and_lists_unsupported_files(self):
        base = self.commit('service.py', 'def charge(amount):\n    return amount\n')
        self.commit('service.py', 'def charge( amount ):  # formatting\n    return (amount)\n')
        head = self.commit('app.ts', 'export const flag = 1;\n')
        result = self.cli('diff', base, head)
        self.assertEqual(result.returncode, 0, result.stderr)
        report = json.loads(result.stdout)
        self.assertEqual(report['head_changes'], [])
        self.assertEqual(report['coverage']['head']['unsupported_files'], ['app.ts'])

    @unittest.skipUnless(sys.platform in ('darwin', 'linux'), 'requires process groups')
    def test_bisect_finds_first_bad_and_preserves_a_dirty_checkout(self):
        good = self.commit('score.txt', '1')
        self.commit('score.txt', '2')
        first_bad = self.commit('score.txt', '8')
        bad = self.commit('score.txt', '9')
        path = self.root / 'score.txt'
        path.write_text('staged')
        self.git('add', 'score.txt')
        path.write_text('dirty')
        (self.root / 'untracked').write_text('keep')
        before = self.git('status', '--porcelain=v1')
        command = ('--', sys.executable, '-c',
                   'from pathlib import Path; import subprocess; '
                   'assert not subprocess.check_output(["git", "remote"]); p = Path("score.txt"); '
                   'v = int(p.read_text()); p.write_text("scratch"); '
                   'Path("untracked").write_text("scratch"); raise SystemExit(v > 3)')
        self.assertEqual(self.cli('bisect', good, bad, *command).returncode, 2)
        result = self.cli('bisect', good, bad, '--allow-command', *command)
        self.assertEqual(result.returncode, 0, result.stderr)
        report = json.loads(result.stdout)
        self.assertEqual(report['first_bad'], first_bad)
        self.assertEqual(self.git('status', '--porcelain=v1'), before)
        self.assertEqual(self.git('rev-parse', 'HEAD'), bad)
        self.assertEqual(self.git('show', ':score.txt'), 'staged')
        self.assertEqual(path.read_text(), 'dirty')
        self.assertEqual((self.root / 'untracked').read_text(), 'keep')
        self.assertFalse(any((self.root / self.git('rev-parse', '--git-dir')).glob('BISECT_*')))

    @unittest.skipUnless(sys.platform in ('darwin', 'linux'), 'requires process groups')
    def test_classifier_timeout_aborts_bisect(self):
        good = self.commit('score.txt', '1')
        bad = self.commit('score.txt', '9')
        result = self.cli('bisect', good, bad, '--allow-command', '--timeout', '0.1',
                          '--', sys.executable, '-c', 'import time; time.sleep(20)')
        self.assertEqual(result.returncode, 2, result.stderr)
        self.assertIn(f'timed out at {good}', result.stderr)
        self.assertEqual(self.git('rev-parse', 'HEAD'), bad)
        self.assertEqual(self.git('worktree', 'list', '--porcelain').count('worktree '), 1)


if __name__ == '__main__':
    unittest.main()
