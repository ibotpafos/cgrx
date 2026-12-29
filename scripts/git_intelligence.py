"""Read committed Python changes and bisect local history in a disposable clone."""

import argparse
import ast
from copy import copy
import json
import math
import os
from pathlib import Path, PurePosixPath
import re
import signal
import subprocess
import sys
import tempfile


class InputError(ValueError):
    pass


GIT_ENV = {key: value for key, value in os.environ.items() if not key.startswith('GIT_')}
GIT_ENV.update(LC_ALL='C', GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM='1',
               GIT_TERMINAL_PROMPT='0', GIT_NO_REPLACE_OBJECTS='1')


def git(root, *args):
    result = subprocess.run(
        ['git', '--no-optional-locks', '--literal-pathspecs', '-c',
         'core.hooksPath=' + os.devnull, '-c', 'init.templateDir=', *args],
        cwd=root, env=GIT_ENV, capture_output=True, timeout=120,
    )
    if result.returncode:
        raise InputError(f'Git {args[0]} failed (exit {result.returncode})')
    return result.stdout


def oid(root, revision):
    return git(root, 'rev-parse', '--verify', '--end-of-options', revision + '^{commit}').decode().strip()


def module_name(path):
    parts = PurePosixPath(path).with_suffix('').parts
    if parts[:1] == ('src',):
        parts = parts[1:]
    if parts[-1:] == ('__init__',):
        parts = parts[:-1]
    return '.'.join(parts)


def imports(tree, path):
    names = {}
    package = module_name(path).split('.')
    if PurePosixPath(path).name != '__init__.py':
        package = package[:-1]
    for node in tree.body:
        if isinstance(node, ast.Import):
            for alias in node.names:
                root = alias.name.split('.')[0]
                names[alias.asname or root] = alias.name if alias.asname else root
        elif isinstance(node, ast.ImportFrom):
            prefix = node.module or ''
            if node.level:
                if node.level > len(package):
                    continue
                prefix = '.'.join([*package[:len(package) + 1 - node.level], prefix]).rstrip('.')
            for alias in node.names:
                names[alias.asname or alias.name] = '.'.join(filter(None, (prefix, alias.name)))
    return names


def call_targets(nodes, bindings):
    result = set()
    for node in nodes:
        for item in ast.walk(node):
            if not isinstance(item, ast.Call):
                continue
            parts = []
            callee = item.func
            while isinstance(callee, ast.Attribute):
                parts.append(callee.attr)
                callee = callee.value
            if isinstance(callee, ast.Name) and callee.id in bindings:
                result.add('.'.join([bindings[callee.id], *reversed(parts)]))
    return result


def symbols(source, path):
    tree = ast.parse(source)
    module = module_name(path)
    bindings = {node.name: '.'.join(filter(None, (module, node.name)))
                for node in tree.body if isinstance(node, (ast.ClassDef, ast.FunctionDef, ast.AsyncFunctionDef))}
    bindings.update(imports(tree, path))
    result = {}

    def visit(nodes, parent=''):
        other = []
        for node in nodes:
            if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
                name = parent + node.name
                if isinstance(node, ast.ClassDef):
                    body = visit(node.body, name + '.')
                else:
                    body = node.body
                signature = copy(node)
                signature.body = []
                result[name] = (ast.dump(signature), tuple(map(ast.dump, body)),
                                call_targets(body, bindings), node.lineno)
            else:
                other.append(node)
        return other

    body = visit(tree.body)
    if body:
        result['<module>'] = ('', tuple(map(ast.dump, body)), call_targets(body, bindings), body[0].lineno)
    return result


def side_changes(root, ancestor, tip):
    output = git(root, 'diff', '--name-status', '-z', '--no-renames', '--no-ext-diff', ancestor, tip, '--')
    fields = iter(output.rstrip(b'\0').split(b'\0')) if output else iter(())
    changes = {}
    unsupported = []
    unparsed = []
    for status, raw in zip(fields, fields):
        path = os.fsdecode(raw)
        if not path.endswith('.py'):
            unsupported.append(path)
            continue
        try:
            prior = symbols(git(root, 'show', ancestor + ':' + path), path) if status != b'A' else {}
            after = symbols(git(root, 'show', tip + ':' + path), path) if status != b'D' else {}
        except (SyntaxError, UnicodeError, RecursionError, InputError):
            unparsed.append(path)
            continue
        for name in sorted(prior.keys() | after.keys()):
            before, current = prior.get(name), after.get(name)
            if before and current:
                kinds = [label for index, label in enumerate(('signature', 'body', 'call_targets'))
                         if before[index] != current[index]]
                if not kinds:
                    continue
            else:
                kinds = ['added' if current else 'removed']
            row = dict(path=path, symbol=name, line=(current or before)[3], changes=kinds)
            changes[path, name] = (row, current)
    return changes, dict(unsupported_files=unsupported, unparsed_files=unparsed)


def semantic_diff(root, base, head):
    ancestors = git(root, 'merge-base', '--all', base, head).decode().splitlines()
    if len(ancestors) != 1:
        raise InputError('branch comparison requires one merge base')
    ancestor = ancestors[0]
    base_changes, base_coverage = side_changes(root, ancestor, base)
    head_changes, head_coverage = side_changes(root, ancestor, head)
    conflicts = []
    for key in sorted(base_changes.keys() & head_changes.keys()):
        base_row, base_value = base_changes[key]
        head_row, head_value = head_changes[key]
        if (base_value and base_value[:3]) != (head_value and head_value[:3]):
            conflicts.append(dict(kind='divergent_symbol', base=base_row, head=head_row))
    for side, providers, consumers in (('base', base_changes, head_changes), ('head', head_changes, base_changes)):
        contracts = {'.'.join(filter(None, (module_name(path), name))): row
                     for (path, name), (row, _) in providers.items()
                     if name != '<module>' and {'signature', 'removed'} & set(row['changes'])}
        for row, current in consumers.values():
            if current:
                for target in sorted(contracts.keys() & current[2]):
                    conflicts.append(dict(kind='changed_contract_used', provider_side=side,
                                          provider=contracts[target], consumer=row))
    return dict(base=base, head=head, merge_base=ancestor,
                base_changes=[row for row, _ in base_changes.values()],
                head_changes=[row for row, _ in head_changes.values()], logical_conflicts=conflicts,
                coverage=dict(base=base_coverage, head=head_coverage))


def classify(command, repo, commit, timeout):
    git(repo, 'clean', '-ffdx', '--quiet')
    git(repo, 'checkout', '--quiet', '--detach', '--force', commit)
    with subprocess.Popen(command, cwd=repo, env=GIT_ENV, start_new_session=True,
                          stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                          stderr=subprocess.DEVNULL) as child:
        try:
            status = child.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            raise InputError(f'benchmark timed out at {commit}') from None
        finally:
            try:
                os.killpg(child.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
        if status not in (0, 1):
            raise InputError(f'benchmark returned unsupported status {status} at {commit}')
    return 'bad' if status else 'good'


def bisect(root, good, bad, args):
    if not args.allow_command or len(args.command) < 2 or args.command[0] != '--':
        raise InputError('bisect requires --allow-command and a command after --')
    if not math.isfinite(args.timeout) or args.timeout <= 0 or sys.platform not in ('darwin', 'linux'):
        raise InputError('bisect requires macOS or Linux and a finite positive timeout')
    if good == bad:
        raise InputError('good and bad must be different commits')
    git(root, 'merge-base', '--is-ancestor', good, bad)
    trials = []
    scratch_root = Path(tempfile.gettempdir()).resolve()
    if scratch_root.is_relative_to(root.resolve()):
        scratch_root = Path('/tmp').resolve()
        if scratch_root.is_relative_to(root.resolve()):
            raise InputError('bisect requires a temporary directory outside the source checkout')
    with tempfile.TemporaryDirectory(prefix='cgrx-bisect-', dir=scratch_root) as scratch:
        repo = Path(scratch) / 'repo'
        git(root, 'clone', '--quiet', '--no-checkout', '--no-hardlinks', '--', str(root), str(repo))
        git(repo, 'remote', 'remove', 'origin')

        def test(commit):
            outcome = classify(args.command[1:], repo, commit, args.timeout)
            trials.append(dict(commit=commit, outcome=outcome))
            return outcome

        if test(good) != 'good' or test(bad) != 'bad':
            raise InputError('benchmark did not reproduce the requested good and bad endpoints')
        output = git(repo, 'bisect', 'start', '--no-checkout', bad, good)
        seen = {good, bad}
        while True:
            first = re.match(rb"([0-9a-f]{40,64}) is the first (?:bad|'bad') commit\n", output)
            if first and first[1].decode() == oid(repo, 'refs/bisect/bad'):
                return dict(good=good, bad=bad, first_bad=first[1].decode(), trials=trials)
            commit = oid(repo, 'BISECT_HEAD')
            if commit in seen:
                raise InputError('Git bisect repeated a revision without resolving the first bad commit')
            seen.add(commit)
            output = git(repo, 'bisect', test(commit), commit)


def main():
    parser = argparse.ArgumentParser(prog='cgrx git')
    parser.add_argument('--repo', default='.', help='path inside the local Git checkout')
    commands = parser.add_subparsers(dest='operation', required=True)
    diff = commands.add_parser('diff')
    diff.add_argument('base')
    diff.add_argument('head')
    search = commands.add_parser('bisect', usage='%(prog)s [--timeout SECONDS] GOOD BAD --allow-command -- COMMAND ...')
    search.add_argument('good')
    search.add_argument('bad')
    search.add_argument('--allow-command', action='store_true')
    search.add_argument('--timeout', type=float, default=30)
    args, remainder = parser.parse_known_args()
    if remainder and (args.operation != 'bisect' or remainder[0] != '--'):
        parser.error('unexpected arguments')
    args.command = remainder
    try:
        root = Path(os.fsdecode(git(args.repo, 'rev-parse', '--show-toplevel').removesuffix(b'\n')))
        if args.operation == 'diff':
            report = semantic_diff(root, oid(root, args.base), oid(root, args.head))
        else:
            report = bisect(root, oid(root, args.good), oid(root, args.bad), args)
    except InputError as error:
        print(f'cgrx git: {error}', file=sys.stderr)
        return 2
    except (OSError, ValueError, subprocess.SubprocessError):
        print('cgrx git: could not read revisions or run the benchmark', file=sys.stderr)
        return 2
    print(json.dumps(report, sort_keys=True))
    return 0


if __name__ == '__main__':
    sys.exit(main())
