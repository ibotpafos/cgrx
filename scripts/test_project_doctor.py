import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

from project_doctor import npm_range, python_range


SCRIPT = Path(__file__).with_name('project_doctor.py').resolve()


class ProjectDoctorTests(unittest.TestCase):
    def test_supported_version_boundaries(self):
        npm_cases = [
            ('0.2.9', '^0.2.0', True), ('0.3.0', '^0.2.0', False),
            ('1.2.9', '1.2 - 1.3', True), ('1.4.0', '1.2 - 1.3', False),
            ('2.2.0', '<1 || >= 2 < 3', True), ('1.2.3', '1.2.x', True),
            ('1.2.3-beta.1', '^1.2.3', None), ('1.2.3', 'workspace:*', None),
        ]
        for actual, required, expected in npm_cases:
            with self.subTest(actual=actual, required=required):
                self.assertIs(npm_range(actual, required), expected)
        self.assertIs(python_range('3.11.9', '~=3.11.0,!=3.11.1'), True)
        self.assertIs(python_range('3.12.0', '~=3.11.0'), False)
        self.assertIs(python_range('3.12.2', '==3.12.*'), True)

    def test_local_versions_unused_code_and_packages_cycles_and_docs(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            files = {
                'package.json': json.dumps({'dependencies': {'used': '^2.0.0', 'idle': '~1.2.0', 'peer': '~1.2.0',
                                                              'unknown': 'workspace:*'},
                                            'scripts': {'build': 'bundler build'},
                                            'devDependencies': {'bundler': '>=1.0.0 <2.0.0'}}),
                'node_modules/used/package.json': json.dumps({'version': '1.0.0',
                                                               'peerDependencies': {'peer': '^2.0.0'}}),
                'node_modules/idle/package.json': json.dumps({'version': '1.2.9'}),
                'node_modules/peer/package.json': json.dumps({'version': '1.2.9'}),
                'node_modules/bundler/package.json': json.dumps({'version': '1.4.0'}),
                'index.js': "// import 'idle';\nimport 'used/subpath';\nimport './other.js';\n",
                'other.js': "export { item } from './index.js';\n",
                'one.py': 'import two\n\ndef _unused():\n    pass\n\ndef _used():\n    pass\n\n_used()\n',
                'two.py': 'import one\n',
                'README.md': '[Present](one.py#L2)\n[Stale](two.py#L20)\n[Gone](gone.md)\n'
                             '[External](https://example.com/gone.md)\n'
                             '# Good Heading\n[Same page](#good-heading)\n[Lost](#lost)\n'
                             '\n```md\n[Example](fake.md)\n```\n',
            }
            for name, body in files.items():
                path = root / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(body)
            result = subprocess.run([sys.executable, str(SCRIPT), '--root', directory],
                                    capture_output=True, text=True, timeout=30)
            self.assertEqual(result.returncode, 0, result.stderr)
            report = json.loads(result.stdout)
            self.assertEqual({row['package'] for row in report['version_conflicts']}, {'used', 'peer'})
            self.assertEqual([row['package'] for row in report['unassessed_versions']], ['unknown'])
            self.assertEqual(report['unused_packages'], ['idle'])
            self.assertEqual([row['symbol'] for row in report['unused_code']], ['_unused'])
            self.assertEqual(report['cycles'], [['index.js', 'other.js'], ['one.py', 'two.py']])
            self.assertEqual({row['target'] for row in report['stale_docs']}, {'two.py#L20', 'gone.md', '#lost'})


if __name__ == '__main__':
    unittest.main()
