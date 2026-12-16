import unittest
from subprocess import CompletedProcess
from unittest.mock import patch
import await_release_gates as gates
from await_release_gates import ready, gpu_context
class Gates(unittest.TestCase):
    def test_cli_only_still_requires_both_workflows_and_exact_sha(self):
        runs = [dict(name=name, head_sha='release', conclusion='success')
                for name in ('CI', 'PHP validation')]
        def passes(rows):
            return ready(rows, [], 'release', 'v0.1.0-alpha.29', cli_only=True)
        self.assertTrue(passes(runs))
        self.assertFalse(passes(runs[:1]))
        self.assertFalse(passes(runs[1:]))
        self.assertFalse(passes([dict(runs[0], head_sha='other'), runs[1]]))
        self.assertFalse(passes([dict(runs[0], conclusion='failure'), runs[1]]))

    @patch('await_release_gates.subprocess.run')
    @patch('await_release_gates.subprocess.check_output')
    def test_cli_only_requires_source_and_binary_evidence(self, output, run):
        def check(paths='', grep=1, code=2, message='cgrx: unknown command visualize\n'):
            output.side_effect = ['release\n', paths]
            run.side_effect = [CompletedProcess([], grep), CompletedProcess([], code, '', message)]
            return gates.cli_only('release', './cgrx')
        self.assertTrue(check())
        self.assertFalse(check(paths='crates/cgrx-cli/web/app.js\n'))
        self.assertFalse(check(grep=0))
        self.assertFalse(check(grep=128))
        self.assertFalse(check(code=0))
        self.assertFalse(check(message='unrelated failure'))
        output.side_effect = ['wrong\n']
        with self.assertRaises(ValueError):
            gates.cli_only('release', './cgrx')

    def test_exact_sha_and_newest_status(self):
        runs = [{'name': n, 'head_sha': 'candidate', 'conclusion': 'success'} for n in ['CI', 'PHP validation']]
        status = [{'context': 'alpha16/real-gpu', 'state': 'success'}]
        version = 'v0.1.0-alpha.16'
        self.assertTrue(ready(runs, status, 'candidate', version))
        self.assertFalse(ready(runs, status, 'other', version))
        self.assertFalse(ready(runs[:1], status, 'candidate', version))
        self.assertFalse(ready(runs, [], 'candidate', version))
        self.assertFalse(ready(runs, [{'context': 'alpha16/real-gpu', 'state': 'pending'}] + status, 'candidate', version))
        self.assertFalse(ready(runs, [{'context': 'alpha15/real-gpu', 'state': 'success'}], 'candidate', version))

    def test_context_is_derived_from_exact_release_version(self):
        self.assertEqual(gpu_context('v0.1.0-alpha.15'), 'alpha15/real-gpu')
        self.assertEqual(gpu_context('v0.1.0-alpha.16'), 'alpha16/real-gpu')
        with self.assertRaises(ValueError):
            gpu_context('v0.1.0')
