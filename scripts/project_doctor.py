"""Read-only project health checks with local, explainable evidence."""

import argparse
import ast
from collections import defaultdict
from importlib.metadata import PackageNotFoundError, version
import json
import os
from pathlib import Path
import re
import subprocess
import sys
from urllib.parse import unquote, urlsplit

try:
    import tomllib
except ModuleNotFoundError:
    tomllib = None


MAX_BYTES = 2 * 1024 * 1024
SKIP = {'.git', '.venv', 'venv', '__pycache__', 'node_modules', 'target', 'dist', 'build', 'vendor'}
JS_EXTENSIONS = ('.js', '.jsx', '.mjs', '.cjs', '.ts', '.tsx', '.mts', '.cts')
PACKAGE = re.compile(r'(?:@[\w.-]+/)?[\w-][\w.-]*')
JS_REFS = re.compile(r'''/\*[\s\S]*?\*/|//[^\n]*|
    (?<![\w$.])(?:
        import\s*(?:\(\s*|[\w${},*\s]+?\s+from\s*)?|
        export\s+(?:\{[^}]*\}|\*(?:\s+as\s+\w+)?)\s+from\s*|
        require\s*\(\s*
    )(?P<quote>["'])(?P<name>[^"'\n]+)(?P=quote)|
    "(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|`(?:\\.|[^`\\])*`
''', re.VERBOSE)
DOC_LINK = re.compile(r'(?<!!)\[[^\]\n]+\]\(\s*(<[^>\n]+>|[^()\s]+)')
HEADING = re.compile(r'^ {0,3}#{1,6}\s+(.+?)\s*#*\s*$')
NUMBER = re.compile(r'v?(0|[1-9]\d*)(?:\.(0|[1-9]\d*))?(?:\.(0|[1-9]\d*))?')


def project_files(root):
    try:
        git_env = {key: value for key, value in os.environ.items() if not key.startswith('GIT_')}
        result = subprocess.run(['git', '--no-optional-locks', 'ls-files', '-z',
                                 '--cached', '--others', '--exclude-standard', '--', '.'],
                                cwd=root, env=git_env, capture_output=True, timeout=10)
        if result.returncode == 0:
            return sorted({Path(os.fsdecode(path)) for path in result.stdout.split(b'\0')
                           if path and not SKIP.intersection(Path(os.fsdecode(path)).parts)})
    except (OSError, subprocess.SubprocessError):
        pass
    paths = []
    for directory, dirs, files in os.walk(root):
        dirs[:] = [name for name in dirs if name not in SKIP and not name.startswith('.')]
        paths.extend((Path(directory) / name).relative_to(root) for name in files)
    return sorted(paths)


def read_file(root, path):
    target = root / path
    try:
        if (target.is_symlink() or not target.resolve().is_relative_to(root)
                or not target.is_file() or target.stat().st_size > MAX_BYTES):
            return None
        with target.open('rb') as stream:
            content = stream.read(MAX_BYTES + 1)
        return content.decode('utf-8-sig') if len(content) <= MAX_BYTES else None
    except (OSError, UnicodeError, RuntimeError):
        return None


def manifest(root, path, load, gaps):
    if not (root / path).exists():
        return {}
    text = read_file(root, path)
    try:
        value = load(text) if text is not None else None
        if isinstance(value, dict):
            return value
    except ValueError:
        pass
    gaps.append(str(path))
    return {}


def numeric(value):
    match = NUMBER.fullmatch(value)
    return tuple(int(part) for part in match.groups() if part is not None) if match else ()


def pad(parts):
    return (*parts, *((0,) * (3 - len(parts))))


def npm_range(value, requirement):
    actual = numeric(value.partition('+')[0])
    if len(actual) != 3:
        return None
    alternatives = []
    for alternative in requirement.strip().split('||'):
        expression = alternative.strip()
        expression = re.sub(r'(>=|<=|[><=~^])\s+', r'\1', expression)
        hyphen = re.fullmatch(r'(\S+)\s+-\s+(\S+)', expression)
        terms = ['>=' + hyphen[1], '<=' + hyphen[2]] if hyphen else expression.split()
        checks = []
        for term in terms:
            match = re.fullmatch(r'(>=|<=|[><=~^])?(.*)', term)
            op, bound = match[1] or '=', match[2]
            parts = re.split(r'\.[xX*]', bound, maxsplit=1)
            if re.fullmatch(r'[xX*](?:\.[xX*]){0,2}', bound):
                checks.append(True if op == '=' else None)
                continue
            if len(parts) == 2 and not re.fullmatch(r'(?:\.[xX*])?', parts[1]):
                checks.append(None)
                continue
            specified = numeric(parts[0])
            if not specified:
                checks.append(None)
                continue
            lo = pad(specified)
            index = len(specified) - 1
            if op == '~':
                index = min(index, 1)
            if op == '^':
                index = next((i for i, part in enumerate(specified) if part), index)
            hi = pad((*specified[:index], specified[index] + 1))
            exact = len(specified) == 3
            if op in ('~', '^', '='):
                checks.append(actual == lo if exact and op == '=' else lo <= actual < hi)
            elif op == '>=':
                checks.append(actual >= lo)
            elif op == '>':
                checks.append(actual > lo if exact else actual >= hi)
            elif op == '<=':
                checks.append(actual <= lo if exact else actual < hi)
            else:
                checks.append(actual < lo)
        alternatives.append(False if False in checks else None if None in checks else True)
    return True if True in alternatives else None if None in alternatives else False


def python_range(value, requirement):
    actual = numeric(value)
    operators = {'==': lambda a, b: a == b, '!=': lambda a, b: a != b,
                 '<': lambda a, b: a < b, '<=': lambda a, b: a <= b,
                 '>': lambda a, b: a > b, '>=': lambda a, b: a >= b}
    if not actual:
        return None
    for term in requirement.split(','):
        match = re.fullmatch(r'\s*(~=|==|!=|<=|>=|[<>])\s*([\d.]+)(\.\*)?\s*', term)
        if not match or not (bound := numeric(match[2])):
            return None
        op = match[1]
        if match[3] and op in ('==', '!='):
            valid = (pad(actual)[:len(bound)] == bound) == (op == '==')
        elif match[3]:
            return None
        elif op == '~=':
            if len(bound) < 2:
                return None
            valid = pad(actual) >= pad(bound) and pad(actual)[:len(bound) - 1] == bound[:-1]
        else:
            valid = operators[op](pad(actual), pad(bound))
        if not valid:
            return False
    return True


def check_version(report, ecosystem, name, requirement, actual, source, matches):
    row = dict(ecosystem=ecosystem, package=name, requirement=requirement, version=actual, source=source)
    outcome = matches(actual, requirement) if isinstance(actual, str) else None
    if outcome is False:
        report['version_conflicts'].append(row)
    elif outcome is None:
        report['unassessed_versions'].append(row)


def mapping(data, key):
    value = data.get(key)
    return value if isinstance(value, dict) else {}


def npm_dependencies(root, package, used, report):
    gaps = report['coverage']['unreadable_files']
    lock = manifest(root, 'package-lock.json', json.loads, gaps)
    scripts = ' '.join(value for value in mapping(package, 'scripts').values() if isinstance(value, str))
    declared = {name: requirement for group in ('dependencies', 'devDependencies', 'optionalDependencies')
                for name, requirement in mapping(package, group).items()
                if PACKAGE.fullmatch(name) and isinstance(requirement, str)}
    installed = {}
    for name in sorted(declared):
        path = f'node_modules/{name}/package.json'
        local = manifest(root, path, json.loads, gaps)
        installed[name] = local
        current = local.get('version')
        source = path
        if not isinstance(current, str):
            locked = mapping(mapping(lock, 'packages'), f'node_modules/{name}')
            current = (locked or mapping(mapping(lock, 'dependencies'), name)).get('version')
            source = 'package-lock.json' if isinstance(current, str) else 'package.json'
        if not local and name not in mapping(package, 'optionalDependencies'):
            report['missing_packages'].append(dict(ecosystem='npm', package=name))
        check_version(report, 'npm', name, declared[name], current, source, npm_range)
    peer_uses = set()
    for owner, local in installed.items():
        for name, required in sorted(mapping(local, 'peerDependencies').items()):
            if not PACKAGE.fullmatch(name) or not isinstance(required, str):
                continue
            peer_uses.add(name)
            peer = installed.get(name)
            path = f'node_modules/{name}/package.json'
            if peer is None:
                peer = manifest(root, path, json.loads, gaps)
            if not peer:
                if mapping(mapping(local, 'peerDependenciesMeta'), name).get('optional') is True:
                    continue
                report['missing_packages'].append(dict(ecosystem='npm-peer', package=name, required_by=owner))
            check_version(report, 'npm-peer', name, required, peer.get('version'),
                          f'node_modules/{owner}/package.json', npm_range)
    for name, local in installed.items():
        if not local or name in used or name in peer_uses:
            continue
        bins = local.get('bin')
        if isinstance(bins, dict):
            commands = list(bins)
        else:
            commands = [name.rsplit('/', 1)[-1]]
        if not any(re.search(r'(?<![\w./-])' + re.escape(command) + r'(?![\w./-])', scripts)
                   for command in commands):
            report['unused_packages'].append(name)
    engine = mapping(package, 'engines').get('node')
    if isinstance(engine, str):
        try:
            node = subprocess.run(['node', '--version'], env={'PATH': os.getenv('PATH', os.defpath)},
                                  capture_output=True, text=True, timeout=5, check=True).stdout.strip()
        except (OSError, subprocess.SubprocessError):
            node = None
        check_version(report, 'node', 'node', engine, node, 'package.json', npm_range)


def toml_dependencies(root, report):
    gaps = report['coverage']['unreadable_files']
    names = ('pyproject.toml', 'Cargo.toml', 'rust-toolchain.toml')
    if tomllib is None:
        gaps.extend(name for name in names if (root / name).exists())
        return
    pyproject, cargo, toolchain = (manifest(root, name, tomllib.loads, gaps) for name in names)
    project = mapping(pyproject, 'project')
    required = project.get('requires-python')
    if isinstance(required, str):
        actual = '.'.join(map(str, sys.version_info[:3]))
        check_version(report, 'python', 'python', required, actual, 'pyproject.toml', python_range)
    requirements = project.get('dependencies')
    for entry in requirements if isinstance(requirements, list) else ():
        if not isinstance(entry, str):
            continue
        match = re.fullmatch(r'\s*([\w.-]+)(?:\[[^\]]+\])?\s*([^;@]*)\s*', entry)
        if not match:
            report['unassessed_versions'].append(dict(ecosystem='python', package=entry.split(';', 1)[0].split('@', 1)[0].strip(), source='pyproject.toml'))
            continue
        name, required = match[1], match[2].strip()
        try:
            actual = version(name)
        except PackageNotFoundError:
            actual = None
            report['missing_packages'].append(dict(ecosystem='python', package=name))
        if required:
            check_version(report, 'python', name, required, actual, 'pyproject.toml', python_range)
    required = mapping(cargo, 'package').get('rust-version')
    if required is None or required == {'workspace': True}:
        required = mapping(mapping(cargo, 'workspace'), 'package').get('rust-version')
    channel = mapping(toolchain, 'toolchain').get('channel')
    if isinstance(required, str):
        check_version(report, 'rust', 'rustc', '>=' + required, channel, 'rust-toolchain.toml', python_range)


def python_module(path):
    parts = path.with_suffix('').parts
    if parts[:1] == ('src',):
        parts = parts[1:]
    return parts[:-1] if parts[-1:] == ('__init__',) else parts


def python_imports(path, tree):
    package = python_module(path)
    if path.name != '__init__.py':
        package = package[:-1]
    for node in ast.walk(tree):
        if isinstance(node, ast.Import):
            yield from (tuple(alias.name.split('.')) for alias in node.names)
        elif isinstance(node, ast.ImportFrom):
            prefix = tuple((node.module or '').split('.')) if node.module else ()
            if node.level:
                if node.level > len(package):
                    continue
                prefix = package[:len(package) + 1 - node.level] + prefix
            yield prefix
            yield from ((*prefix, alias.name) for alias in node.names)


def components(graph):
    reverse = defaultdict(set)
    for source, targets in graph.items():
        for target in targets:
            reverse[target].add(source)
    seen = set()
    order = []
    for source in graph:
        pending = [(source, False)]
        while pending:
            node, expanded = pending.pop()
            if expanded:
                order.append(node)
            elif node not in seen:
                seen.add(node)
                pending.append((node, True))
                pending.extend((target, False) for target in graph.get(node, ()))
    seen.clear()
    clusters = []
    for source in reversed(order):
        cluster = []
        pending = [source]
        while pending:
            node = pending.pop()
            if node not in seen:
                seen.add(node)
                cluster.append(node.as_posix())
                pending.extend(reverse[node])
        if len(cluster) > 1 or len(cluster) == 1 and source in graph.get(source, ()):
            clusters.append(sorted(cluster))
    return sorted(clusters)


def code_health(sources, report):
    graph = defaultdict(set)
    uses = set()
    packages = set()
    definitions = []
    modules = defaultdict(list)
    for path in sources:
        if path.suffix == '.py':
            modules[python_module(path)].append(path)
    js_paths = {path for path in sources if path.suffix in JS_EXTENSIONS}
    for path, content in sources.items():
        if path.suffix == '.py':
            try:
                tree = ast.parse(content)
            except (SyntaxError, RecursionError):
                report['coverage']['unparsed_python'].append(path.as_posix())
                continue
            for name in python_imports(path, tree):
                if name in modules and len(modules[name]) == 1 and modules[name][0] != path:
                    graph[path].add(modules[name][0])
            uses.update(node.id for node in ast.walk(tree) if isinstance(node, ast.Name) and isinstance(node.ctx, ast.Load))
            uses.update(node.attr for node in ast.walk(tree) if isinstance(node, ast.Attribute))
            uses.update(alias.name for node in ast.walk(tree) if isinstance(node, ast.ImportFrom) for alias in node.names)
            uses.update(node.value for node in ast.walk(tree) if isinstance(node, ast.Constant)
                        and isinstance(node.value, str) and node.value.isidentifier())
            definitions.extend(dict(path=path.as_posix(), symbol=node.name, line=node.lineno)
                               for node in tree.body if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef))
                               and node.name.startswith('_') and not node.name.startswith('__') and not node.decorator_list)
        elif path in js_paths:
            for match in JS_REFS.finditer(content):
                name = match['name']
                if not name:
                    continue
                if name.startswith(('./', '../')):
                    target = Path(os.path.normpath(path.parent / name))
                    if target in js_paths:
                        graph[path].add(target)
                        continue
                    candidates = [Path(str(target) + suffix) for suffix in JS_EXTENSIONS]
                    candidates.extend(target / ('index' + suffix) for suffix in JS_EXTENSIONS)
                    if target.suffix in ('.js', '.mjs', '.cjs'):
                        candidates.extend(target.with_suffix(suffix) for suffix in ('.ts', '.tsx', '.mts', '.cts'))
                    resolved = js_paths.intersection(candidates)
                    if len(resolved) == 1:
                        graph[path].update(resolved)
                elif not name.startswith(('/', '#', '.')) and ':' not in name:
                    packages.add('/'.join(name.split('/')[:2 if name.startswith('@') else 1]))
    report['cycles'] = components(graph)
    report['unused_code'] = [row for row in definitions if row['symbol'] not in uses]
    return packages


def markdown_lines(text):
    fence = None
    for line, text in enumerate(text.splitlines(), 1):
        marker = re.match(r'^ {0,3}(`{3,}|~{3,})(.*)$', text)
        if marker and fence is None:
            fence = marker[1]
        elif marker and marker[1].startswith(fence) and not marker[2].strip():
            fence = None
        elif fence is None:
            yield line, text


def markdown_anchors(text):
    anchors = set()
    for _, line in markdown_lines(text):
        match = HEADING.match(line)
        if match:
            slug = re.sub(r'[^\w-]', '', re.sub(r'\s+', '-', match[1].strip().lower()))
            name = slug
            count = 0
            while name in anchors:
                count += 1
                name = f'{slug}-{count}'
            anchors.add(name)
    return anchors


def stale_docs(root, sources):
    targets = {}
    for path, content in sources.items():
        if path.suffix.lower() not in ('.md', '.markdown'):
            continue
        for line, text in markdown_lines(content):
            for match in DOC_LINK.finditer(text):
                link = match[1].strip('<>')
                try:
                    url = urlsplit(link)
                    if url.scheme or url.netloc or url.path.startswith('/'):
                        continue
                    target = Path(os.path.normpath(path.parent / unquote(url.path))) if url.path else path
                    resolved = (root / target).resolve()
                    if not resolved.is_relative_to(root):
                        continue
                    reason = None
                    if not resolved.exists():
                        reason = 'missing_target'
                    elif url.fragment and resolved.is_file():
                        if target not in targets:
                            targets[target] = read_file(root, target)
                        destination = targets[target]
                        if destination is None:
                            continue
                        fragment = unquote(url.fragment)
                        lines = re.fullmatch(r'L(\d+)(?:-L(\d+))?', fragment)
                        if lines:
                            last = len(destination.splitlines())
                            if not 1 <= int(lines[1]) <= int(lines[2] or lines[1]) <= last:
                                reason = 'stale_line'
                        elif target.suffix.lower() in ('.md', '.markdown') and fragment not in markdown_anchors(destination):
                            reason = 'missing_heading'
                    if reason:
                        yield dict(path=path.as_posix(), line=line, target=link, reason=reason)
                except (OSError, ValueError, RuntimeError):
                    continue


def main():
    parser = argparse.ArgumentParser(prog='cgrx project-doctor')
    parser.add_argument('--root', default='.')
    args = parser.parse_args()
    root = Path(args.root).resolve()
    if not root.is_dir():
        parser.error('project root must be a directory')
    report = {key: [] for key in ('version_conflicts', 'unassessed_versions', 'missing_packages',
                                  'unused_packages', 'unused_code', 'cycles', 'stale_docs')}
    coverage = dict(unreadable_files=[], unparsed_python=[], source_files=0, markdown_files=0)
    report['coverage'] = coverage
    sources = {}
    for path in project_files(root):
        suffix = path.suffix.lower()
        if suffix in (*JS_EXTENSIONS, '.py', '.md', '.markdown'):
            content = read_file(root, path)
            if content is None:
                coverage['unreadable_files'].append(path.as_posix())
            else:
                sources[path] = content
                counter = 'markdown_files' if suffix in ('.md', '.markdown') else 'source_files'
                coverage[counter] += 1
    package = manifest(root, 'package.json', json.loads, coverage['unreadable_files'])
    npm_dependencies(root, package, code_health(sources, report), report)
    toml_dependencies(root, report)
    report['stale_docs'] = list(stale_docs(root, sources))
    coverage['unreadable_files'] = sorted(set(coverage['unreadable_files']))
    print(json.dumps(report, sort_keys=True))
    return 0


if __name__ == '__main__':
    sys.exit(main())
