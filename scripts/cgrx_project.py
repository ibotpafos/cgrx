"""Local Git diagnostics and cooperative path leases shared by linked checkouts."""
import argparse
import hashlib
import json
import keyword
import os
import re
import secrets
import shutil
import signal
import sqlite3
import stat
import struct
import subprocess
import sys
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from pathlib import Path
from urllib.parse import quote


JS_RUNNERS = ("vitest", "jest", "playwright")
RUNNERS = ("unittest", "pytest", "node", "cargo", "go", *JS_RUNNERS)
JS_TEST = r".+\.(?:test|spec)\.[cm]?[jt]sx?"
ERROR_LINE = re.compile(r"\b(?:[A-Za-z]*Error|FAIL(?:ED)?|Exception|panic)\b|error(?:\[\w+\])?:", re.I)


def git(*args, timeout=30):
    result = subprocess.run(["git", "--no-optional-locks", "--literal-pathspecs", *args],
                            capture_output=True, text=True, errors="replace", timeout=timeout)
    if result.returncode:
        raise ValueError(result.stderr.strip()[:4096] or f"git exited {result.returncode}")
    return result.stdout.rstrip("\n")


def commit_oid(ref):
    return git("rev-parse", "--verify", "--end-of-options", ref + "^{commit}")


def preflight(base, head):
    objects = Path(git("rev-parse", "--git-path", "objects")).resolve()
    # merge-tree writes result objects even when it leaves the checkout untouched.
    with tempfile.TemporaryDirectory() as scratch:
        info = Path(scratch, "info")
        info.mkdir()
        (info / "alternates").write_bytes(os.fsencode(objects) + b"\n")
        result = subprocess.run(
            ["git", "--no-optional-locks", "merge-tree", "--write-tree",
             "-z", "--name-only", "--no-messages", base, head],
            env=dict(os.environ, GIT_OBJECT_DIRECTORY=scratch),
            capture_output=True, text=True, errors="replace", timeout=30,
        )
    if result.returncode not in (0, 1):
        raise ValueError(result.stderr.strip()[:4096] or f"git merge-tree exited {result.returncode}")
    paths = result.stdout.split("\0")[1:]
    return {"base": base, "head": head, "conflicts": list(dict.fromkeys(filter(None, paths)))}, result.returncode


def symbol_pattern(symbol):
    if not re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]{0,127}", symbol):
        raise ValueError("symbol must be an identifier of at most 128 characters")
    return rf"\b{symbol}\b"


def function_blame(path, pattern):
    raw = git("-c", "core.quotePath=false", "blame", "-w", "-M", "-C", "-C", "-C",
              "--line-porcelain", "-L", f":{pattern}", "HEAD", "--", path)
    lines = []
    for line in raw.split("\n"):
        header = re.fullmatch(r"([0-9a-f]{40,64}) (\d+) (\d+)(?: \d+)?", line)
        if header:
            commit, source, target = header.groups()
            entry = {"commit": commit, "sourceLine": int(source), "line": int(target)}
        elif line.startswith("filename "):
            entry["path"] = line.removeprefix("filename ")
        elif line.startswith("\t"):
            lines.append(entry)
    return lines


def safe_test(root, name, pattern):
    if not isinstance(name, str) or not name or len(name) > 1024:
        return False
    return source_path(root, name) is not None and re.fullmatch(pattern, Path(name).name) is not None


def source_path(root, name, existing=True):
    if not isinstance(name, str) or not name or len(name) > 1024:
        return None
    path = Path(name)
    if (path.is_absolute() or path.as_posix() != name or name.startswith("-")
            or any(part in (".git", "..") for part in path.parts)
            or any(ord(ch) < 32 for ch in name)):
        return None
    full = root / path
    try:
        if full != root and full.resolve() == full and (not existing or full.is_file()):
            return full
    except (OSError, RuntimeError):
        return None
    return None


def json_file(path, limit=8 * 1024 * 1024):
    try:
        with path.open("rb") as stream:
            data = stream.read(limit + 1)
        if len(data) <= limit:
            value = json.loads(data)
            if isinstance(value, dict):
                return value
    except (OSError, ValueError, RecursionError):
        pass
    return {}


def run_command(command, root, deadline, log, env=None):
    if deadline <= time.monotonic():
        return 124, True
    with log.open("wb") as stream:
        with subprocess.Popen(command, cwd=root, env=env, stdin=subprocess.DEVNULL,
                              stdout=stream, stderr=subprocess.STDOUT,
                              start_new_session=True) as proc:
            try:
                return proc.wait(timeout=max(0, deadline - time.monotonic())), False
            except subprocess.TimeoutExpired:
                try:
                    os.killpg(proc.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                proc.wait()
                return 124, True


def log_summary(log):
    with log.open("rb") as stream:
        head = stream.read(65536).decode(errors="replace")
        stream.seek(max(0, stream.seek(0, os.SEEK_END) - 4096))
        tail = stream.read(4096).decode(errors="replace")
    # shortcut: classifies recognizable diagnostics in bounded output, use runner data for causal attribution.
    primary = next((line.strip()[:500] for line in (head + "\n" + tail).splitlines()
                    if ERROR_LINE.search(line)), None)
    return primary, tail


def semantic_paths(root, args, base, deadline, log):
    command = [os.environ.get("CGRX_BINARY", "cgrx"), "semantic-review", "--root", str(root),
               "--base", base, "--project", args.project]
    try:
        code, timed_out = run_command(command, root, deadline, log)
    except OSError as err:
        return [], str(err)
    if timed_out:
        return [], "semantic review timed out"
    if code:
        primary, tail = log_summary(log)
        return [], primary or tail.strip()[:500] or f"semantic review exited {code}"
    review = json_file(log)
    plan = review.get("tests")
    if (review.get("root") != str(root) or review.get("base") != base
            or review.get("project") != Path(args.project).as_posix()
            or review.get("incomplete") is not False or not isinstance(plan, dict)
            or plan.get("recommendation") != "selected"):
        return [], "semantic review did not return a complete selection"
    selected, discovered = plan.get("selected"), plan.get("discovered")
    if (not isinstance(selected, list) or not 1 <= len(selected) <= 64
            or not isinstance(discovered, list)
            or not all(safe_test(root, path, JS_TEST) and path in discovered for path in selected)):
        return [], "semantic test paths are empty, invalid or exceed the selection limit"
    return sorted(set(selected)), None


def runner_command(root, runner, paths):
    if runner in JS_RUNNERS:
        command = [str(root / "node_modules" / ".bin" / runner)]
        absolute = [str(root / path) for path in paths]
        if runner == "vitest":
            return [*command, "run", *absolute]
        if runner == "jest":
            return [*command, *(["--runTestsByPath", *absolute] if paths else [])]
        return [*command, "test", *(re.escape(path) + "$" for path in absolute)]
    return {
        "unittest": [sys.executable, "-B", "-m", "unittest",
                     *(["-v", *paths] if paths else ["discover", "-v"])],
        "pytest": [sys.executable, "-B", "-m", "pytest", "-q", "-rA", *paths],
        "node": ["node", "--test", "--test-reporter=tap", *paths],
        "cargo": ["cargo", "test", "--workspace", "--locked", "--offline"],
        "go": ["go", "test", "-json", "-count=1", "./..."],
    }[runner]


def runner_results(root, runner, data):
    failed, flaky, observed = set(), set(), set()
    passed_cases, failed_cases = set(), set()
    if runner == "playwright":
        stats = data.get("stats")
        if not isinstance(stats, dict):
            return None, failed, flaky, observed, passed_cases, failed_cases
        counts = [stats.get(key) for key in ("expected", "unexpected", "flaky")]
        count = sum(counts) if all(type(n) is int and n >= 0 for n in counts) else None
        pending = list(data.get("suites", [])) if isinstance(data.get("suites"), list) else []
        while pending:
            suite = pending.pop()
            if not isinstance(suite, dict):
                continue
            if isinstance(suite.get("suites"), list):
                pending.extend(suite["suites"])
            specs = suite.get("specs")
            for spec in specs if isinstance(specs, list) else []:
                if not isinstance(spec, dict) or not safe_test(root, spec.get("file"), JS_TEST):
                    continue
                entries = spec.get("tests")
                for test in entries if isinstance(entries, list) else []:
                    if not isinstance(test, dict):
                        continue
                    status = test.get("status")
                    if status in ("expected", "unexpected", "flaky"):
                        observed.add(spec["file"])
                    if status == "unexpected":
                        failed.add(spec["file"])
                    if status == "flaky":
                        flaky.add(spec["file"])
                    project, spec_id = test.get("projectName"), spec.get("id")
                    if isinstance(project, str) and isinstance(spec_id, str):
                        case = json.dumps([spec["file"], project, spec_id])
                        if status == "expected" and test.get("expectedStatus") == "passed":
                            passed_cases.add(case)
                        if status == "unexpected":
                            failed_cases.add(case)
        if data.get("errors"):
            failed.clear()
            failed_cases.clear()
        return count, failed, flaky, observed, passed_cases, failed_cases
    count = data.get("numTotalTests")
    if type(data.get("numPendingTests")) is int and type(count) is int:
        count -= data["numPendingTests"]
    entries = data.get("testResults")
    for entry in entries if isinstance(entries, list) else []:
        if not isinstance(entry, dict) or entry.get("status") not in ("passed", "failed"):
            continue
        name = entry.get("name")
        if isinstance(name, str) and Path(name).is_absolute() and Path(name).is_relative_to(root):
            name = Path(name).relative_to(root).as_posix()
        if safe_test(root, name, JS_TEST):
            observed.add(name)
            if entry["status"] == "failed":
                failed.add(name)
            assertions = entry.get("assertionResults")
            for assertion in assertions if isinstance(assertions, list) else []:
                if not isinstance(assertion, dict) or not isinstance(assertion.get("fullName"), str):
                    continue
                case = json.dumps([name, assertion["fullName"]])
                if assertion.get("status") == "passed":
                    passed_cases.add(case)
                if assertion.get("status") == "failed":
                    failed_cases.add(case)
    if data.get("wasInterrupted") or data.get("numRuntimeErrorTestSuites"):
        failed.clear()
        failed_cases.clear()
    count = count if type(count) is int and count >= 0 else None
    return count, failed, flaky, observed, passed_cases, failed_cases


def local_db(scope, kind):
    folder = Path.home() / ".local/share/cgrx" / kind
    return folder / (hashlib.sha256(bytes(scope)).hexdigest() + ".sqlite")


def checkout_key(root, runner, base, command, deadline):
    """Fingerprint all regular local inputs, including ignored files and configuration."""
    db = local_db(root, "test-cache")
    if db.is_relative_to(root) or local_db(root, "test-history").is_relative_to(root):
        raise ValueError("test cache and history must be outside the checkout")
    executable = shutil.which(command[0])
    if not executable:
        raise ValueError("runner executable is unavailable")
    digest = hashlib.sha256()
    environment = sorted(os.environ.items())
    exe_stat = Path(executable).stat()
    head = git("-C", str(root), "rev-parse", "HEAD", timeout=max(0, deadline - time.monotonic()))
    digest.update(json.dumps([1, runner, base, head, command, environment, str(Path(executable).resolve()),
                              exe_stat.st_size, exe_stat.st_mtime_ns, sys.version]).encode())
    total, entries = 0, 0

    def file_state(info):
        return info.st_dev, info.st_ino, info.st_mode, info.st_size, info.st_mtime_ns, info.st_ctime_ns

    def walk_error(err):
        raise err

    # shortcut: hashes the whole checkout, use a proven dependency manifest to narrow inputs.
    for folder, dirs, names in os.walk(root, onerror=walk_error):
        for name in sorted(dirs + names):
            if name == ".git":
                continue
            path = Path(folder, name)
            info = path.lstat()
            entries += 1
            if (entries > 20000 or total + info.st_size > 256 * 1024 * 1024
                    or deadline <= time.monotonic()):
                raise ValueError("checkout fingerprint exceeded its input budget")
            digest.update(os.fsencode(path.relative_to(root)) + b"\0")
            digest.update(str(info.st_mode).encode() + b"\0")
            if stat.S_ISLNK(info.st_mode):
                resolved = path.resolve(strict=True)
                if not resolved.is_relative_to(root) or ".git" in resolved.relative_to(root).parts:
                    raise ValueError("checkout contains a link to an external or Git metadata input")
                digest.update(os.fsencode(os.readlink(path)) + b"\0")
            elif stat.S_ISREG(info.st_mode):
                digest.update(str(info.st_size).encode() + b"\0")
                fd = os.open(path, os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW)
                with os.fdopen(fd, "rb") as stream:
                    state = file_state(info)
                    if file_state(os.fstat(stream.fileno())) != state:
                        raise ValueError("checkout changed during fingerprinting")
                    remaining = info.st_size
                    while remaining:
                        chunk = stream.read(min(remaining, 131072))
                        if not chunk or deadline <= time.monotonic():
                            raise ValueError("checkout changed or fingerprint timed out")
                        digest.update(chunk)
                        remaining -= len(chunk)
                    if file_state(os.fstat(stream.fileno())) != state or file_state(path.lstat()) != state:
                        raise ValueError("checkout changed during fingerprinting")
                total += info.st_size
            elif not stat.S_ISDIR(info.st_mode):
                raise ValueError("checkout contains a non-file input")
        dirs[:] = sorted(name for name in dirs if name != ".git")
    return digest.hexdigest()


def test_cache(root, key, report=None):
    db = local_db(root, "test-cache")
    if report is None and not db.is_file():
        return None
    db.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    with closing(sqlite3.connect(db, timeout=0.1)) as con, con:
        con.execute("CREATE TABLE IF NOT EXISTS passes (key TEXT PRIMARY KEY, report TEXT)")
        if report is None:
            row = con.execute("SELECT report FROM passes WHERE key=?", (key,)).fetchone()
            return json.loads(row[0]) if row else None
        con.execute("INSERT OR REPLACE INTO passes VALUES (?, ?)", (key, json.dumps(report)))
        con.execute("DELETE FROM passes WHERE rowid IN (SELECT rowid FROM passes "
                    "ORDER BY rowid DESC LIMIT -1 OFFSET 20)")


def test_prediction(paths, selected, history):
    scope = set(paths)
    relevant = [row for row in history
                if scope & set(row.get("changedPaths", [])) or selected and row.get("selection") == selected]
    failures = [row for row in relevant if row["status"] in ("failed", "flaky")]
    candidates = sorted({path for row in failures for path in row.get("failedFiles", []) + row["flakyFiles"]})
    return dict(observedRuns=len(relevant), failedRuns=len(failures), candidateFiles=candidates,
                risk="elevated" if failures else "no-observed-failures" if relevant else "unknown")

def test_history(root, runner, report=None):
    db = local_db(root, "test-history")
    if report is None and not db.is_file():
        return []
    with closing(sqlite3.connect(db, timeout=0.1)) as con, con:
        if report is not None:
            con.execute("CREATE TABLE IF NOT EXISTS runs (runner TEXT, report TEXT)")
            con.execute("INSERT INTO runs VALUES (?, ?)", (runner, json.dumps(report)))
            con.execute("DELETE FROM runs WHERE rowid IN (SELECT rowid FROM runs WHERE runner=? "
                        "ORDER BY rowid DESC LIMIT -1 OFFSET 20)", (runner,))
            return []
        return [json.loads(row[0]) for row in con.execute(
            "SELECT report FROM runs WHERE runner=? ORDER BY rowid DESC LIMIT 20", (runner,))]


COVERAGE_SUFFIXES = {".py", ".js", ".cjs", ".mjs", ".ts", ".cts", ".mts", ".jsx", ".tsx",
                     ".go", ".rs", ".swift", ".java", ".c", ".h", ".cpp", ".hpp", ".rb", ".php"}
MEASURE_RUNNERS = ("unittest", "pytest", "jest", "vitest")
HUNK = re.compile(r"^@@ -\d+(?:,\d+)? \+(\d+)(?:,(\d+))? @@", re.MULTILINE)
TRACE_TESTS = """import json, os, runpy, sys, threading
from collections import defaultdict
output, module, *sys.argv = sys.argv[1:]
sys.argv.insert(0, module)
root = os.getcwd() + os.sep
sys.path.insert(0, os.getcwd())
hits = defaultdict(set)

def record(frame, event, arg):
    if event == 'line':
        hits[frame.f_code.co_filename].add(frame.f_lineno)
    return record

def trace(frame, event, arg):
    if frame.f_code.co_filename.startswith(root):
        return record

try:
    threading.settrace(trace)
    sys.settrace(trace)
    runpy.run_module(module, run_name='__main__', alter_sys=True)
finally:
    sys.settrace(None)
    threading.settrace(None)
    with open(output, 'w', encoding='utf-8') as stream:
        json.dump({'trace': {name: sorted(lines.copy()) for name, lines in hits.copy().items()}}, stream)
"""


def coverage_command(command, runner, folder):
    if runner in ("unittest", "pytest"):
        path = folder / "trace.json"
        return [sys.executable, "-B", "-c", TRACE_TESTS, str(path), runner, *command[4:]], path
    flags = (["--coverage", "--coverageReporters=json", "--coverageDirectory", str(folder)]
             if runner == "jest" else ["--coverage.enabled", "--coverage.reporter=json",
                                       "--coverage.reportsDirectory", str(folder)])
    return command + flags, folder / "coverage-final.json"


def coverage_lines(path):
    def numbers(value):
        return {n for n in value if type(n) is int and n > 0} if isinstance(value, list) else set()

    with path.open("rb") as stream:
        text = stream.read(8 * 1024 * 1024 + 1)
    if len(text) > 8 * 1024 * 1024:
        raise ValueError("coverage report exceeds 8 MiB")
    if text.lstrip().startswith(b"{"):
        data = json.loads(text)
        if isinstance(data.get("trace"), dict):
            return {name: (numbers(lines), set(), set()) for name, lines in data["trace"].items()}
        if isinstance(data.get("files"), dict):
            return {
                name: (numbers(entry.get("executed_lines")), numbers(entry.get("missing_lines")),
                       numbers(entry.get("excluded_lines")))
                for name, entry in data["files"].items() if isinstance(entry, dict)
            }
        result = {}
        for name, entry in data.items():
            if not isinstance(entry, dict):
                continue
            statements, counts = entry.get("statementMap"), entry.get("s")
            if not isinstance(statements, dict) or not isinstance(counts, dict):
                continue
            hit, missed = set(), set()
            for key, statement in statements.items():
                start = statement.get("start") if isinstance(statement, dict) else None
                line = start.get("line") if isinstance(start, dict) else None
                count = counts.get(key)
                if type(line) is int and line > 0 and type(count) is int and count >= 0:
                    (hit if count else missed).add(line)
            result[name] = (hit - missed, missed, set())
        if result:
            return result
    else:
        result, active = {}, None
        for line in text.decode().splitlines():
            if line.startswith("SF:"):
                active = result.setdefault(line[3:], (set(), set(), set()))
            elif line == "end_of_record":
                active = None
            elif active and line.startswith("DA:"):
                fields = line[3:].split(",")
                number, count = map(int, fields[:2])
                if number > 0 and count >= 0:
                    active[0 if count else 1].add(number)
        if result:
            return {name: (hit, missed - hit, excluded) for name, (hit, missed, excluded) in result.items()}
    raise ValueError("expected Coverage.py JSON, Istanbul JSON, or LCOV line data")


def coverage_targets(root, base, paths, untracked, deadline):
    targets, gaps, remaining = {}, [], 20000
    for name in paths:
        if Path(name).suffix.lower() not in COVERAGE_SUFFIXES:
            continue
        path = source_path(root, name)
        if path is None:
            gaps.append(dict(path=name, reason="source deleted, non-regular or inaccessible"))
            continue
        if len(targets) >= 128 or path.stat().st_size > 2 * 1024 * 1024 or time.monotonic() >= deadline:
            gaps.append(dict(path=name, reason="coverage scope exceeds its budget"))
            continue
        try:
            contents = path.read_text().splitlines()
            if name in untracked:
                changed = range(1, len(contents) + 1)
            else:
                patch = git("-C", str(root), "diff", "--no-ext-diff", "--no-textconv", "--no-color",
                            "--unified=0", "--diff-algorithm=myers", base, "--", name,
                            timeout=max(0, deadline - time.monotonic()))
                changed = (i for first, count in HUNK.findall(patch)
                           for i in range(int(first), int(first) + (int(count) if count else 1)))
            lines = set()
            for i in changed:
                if 0 < i <= len(contents) and contents[i - 1].strip():
                    lines.add(i)
                    if len(lines) > remaining:
                        break
            if len(lines) > remaining:
                gaps.append(dict(path=name, reason="changed line count exceeds the coverage budget"))
                continue
            targets[name] = lines
            remaining -= len(lines)
            if not lines:
                gaps.append(dict(path=name, reason="no added nonblank lines to measure"))
        except (OSError, ValueError, subprocess.SubprocessError) as err:
            gaps.append(dict(path=name, reason=str(err)[:300]))
    return targets, gaps


def coverage_summary(root, path, source, targets, gaps):
    errors = list(gaps)
    evidence = {}
    if path is not None:
        try:
            for name, lines in coverage_lines(path).items():
                candidate = Path(name)
                if candidate.is_absolute():
                    if not candidate.is_relative_to(root):
                        continue
                    candidate = candidate.relative_to(root)
                name = candidate.as_posix()
                if name in targets:
                    evidence[name] = lines
        except (OSError, ValueError, RecursionError) as err:
            errors.append(dict(reason=str(err)[:300]))
    files = {}
    for name, target in targets.items():
        hit, missed, excluded = evidence.get(name, (set(), set(), set()))
        files[name] = dict(covered=sorted(target & hit), missed=sorted(target & missed),
                           excluded=sorted(target & (excluded - hit - missed)),
                           unknown=sorted(target - hit - missed - excluded))
    if not any(targets.values()):
        errors.append(dict(reason="no changed source lines to measure"))
    elif not any(row["covered"] or row["missed"] or row["unknown"] for row in files.values()):
        errors.append(dict(reason="all changed source lines were excluded"))
    complete = not errors and all(not row["missed"] and not row["unknown"] for row in files.values())
    return dict(source=source, status="complete" if complete else "partial", files=files, gaps=errors)

DIAGNOSTIC = re.compile(
    r"^(?:E\s+)?((?:[\w.]+(?:Error|Exception)|error(?:\[[\w]+\])?|panic|AssertionError):\s*.+)$",
    re.IGNORECASE,
)
ANSI = re.compile(r"\x1b\[[0-?]*[ -/]*[@-~]")


def diagnostic_output(log):
    if not log.is_file():
        return ""
    with log.open("rb") as stream:
        text = stream.read(65536)
        remaining = stream.seek(0, os.SEEK_END) - len(text)
        if remaining > 0:
            stream.seek(-min(remaining, 4096), os.SEEK_END)
            text += b"\n" + stream.read(4096)
    return text.decode(errors="replace")


def failure_diagnosis(root, runner, data, log):
    groups = {}

    def add(message, test=None, cause=None):
        if not isinstance(message, str):
            return None
        lines = ANSI.sub("", message).splitlines()
        for index, line in enumerate(lines):
            match = DIAGNOSTIC.match(line.strip())
            if not match:
                continue
            details = [item.strip() for item in lines[index + 1:index + 13]
                       if re.match(r"^\s*(?:Expected|Received|Actual):", item)]
            signature = " | ".join([match[1], *details]).replace(str(root) + "/", "")[:500]
            if cause and cause != signature:
                wrappers = groups[cause].setdefault("consequences", [])
                if signature not in wrappers and len(wrappers) < 10:
                    wrappers.append(signature)
                return cause
            if signature not in groups:
                if len(groups) >= 20:
                    continue
                groups[signature] = dict(signature=signature, occurrences=0, tests=[])
            group = groups[signature]
            group["occurrences"] += 1
            if test and test not in group["tests"] and len(group["tests"]) < 20:
                group["tests"].append(test[:200])
            return signature
        return None

    def records(value):
        return (item for item in value[:256] if isinstance(item, dict)) if isinstance(value, list) else ()

    if runner in ("vitest", "jest"):
        for file in records(data.get("testResults")):
            found = False
            for assertion in records(file.get("assertionResults")):
                if assertion.get("status") != "failed":
                    continue
                name = assertion.get("fullName")
                messages = assertion.get("failureMessages")
                if isinstance(messages, list):
                    for message in messages[:10]:
                        if add(message, name if isinstance(name, str) else None):
                            found = True
            if not found and file.get("status") == "failed":
                add(file.get("message"))
    elif runner == "playwright":
        for err in records(data.get("errors")):
            add(err.get("message"))
        pending = list(reversed(list(records(data.get("suites")))))
        for _ in range(512):
            if not pending:
                break
            suite = pending.pop()
            pending.extend(reversed(list(records(suite.get("suites")))))
            for spec in records(suite.get("specs")):
                for test in records(spec.get("tests")):
                    if test.get("status") != "unexpected":
                        continue
                    results = test.get("results")
                    last = results[-1] if isinstance(results, list) and results else {}
                    if isinstance(last, dict):
                        errors = list(records(last.get("errors")))
                        if not errors and isinstance(last.get("error"), dict):
                            errors = [last["error"]]
                        for err in errors:
                            add(err.get("message"), spec.get("title") if isinstance(spec.get("title"), str) else None)
    if not groups:
        test = previous = cause = None
        for line in diagnostic_output(log).splitlines():
            if (runner == "unittest" and line.startswith(("FAIL: ", "ERROR: "))
                    or runner == "go" and line.startswith("--- FAIL: ")):
                test = line.split(": ", 1)[1]
                previous = cause = None
                continue
            if ("direct cause of the following exception" in line
                    or "During handling of the above exception" in line):
                cause = previous
                continue
            signature = add(line, test, cause)
            if signature:
                previous, cause = signature, None
    listed = list(groups.values())
    for group in listed:
        group["relatedFailures"] = max(0, group["occurrences"] - 1)
    return dict(status="candidate" if listed else "partial",
                rootCandidate=listed[0]["signature"] if listed else None, groups=listed)


def test_pattern(runner):
    return {"unittest": r"test_\w+\.py", "pytest": r"(test_\w+|\w+_test)\.py",
            "node": r".+\.test\.[cm]?js"}.get(runner, JS_TEST if runner in JS_RUNNERS else r"(?!)")


def selected_tests(root, runner, paths):
    if (not isinstance(paths, list) or len(paths) > 64
            or not all(safe_test(root, path, test_pattern(runner)) for path in paths)):
        raise ValueError("expected up to 64 existing, runner-specific test paths inside the checkout")
    return sorted(set(paths))


def load_failure(root, runner, path):
    report_path = source_path(root, path)
    report = json_file(report_path) if report_path else {}
    case = report.get("failedScope")
    if (report.get("root") != str(root) or report.get("runner") != runner
            or report.get("status") != "failed" or not isinstance(case, dict)
            or not isinstance(case.get("signature"), str) or not case["signature"]):
        raise ValueError("fix check needs a failed test report with a diagnostic from this checkout and runner")
    failed_cases = case.get("cases")
    if (not isinstance(failed_cases, list) or len(failed_cases) > 128
            or not all(isinstance(item, str) and len(item) <= 1024 for item in failed_cases)):
        raise ValueError("invalid failed case list")
    return selected_tests(root, runner, case.get("paths")), case["signature"], set(failed_cases)


def test_attempt(root, runner, selected, deadline, log, result, measure_folder=None):
    command = runner_command(root, runner, selected)
    env = None
    if runner in JS_RUNNERS:
        result.unlink(missing_ok=True)
        if runner == "playwright":
            command[2:2] = ["--reporter=json"]
            env = dict(os.environ, PLAYWRIGHT_JSON_OUTPUT_FILE=str(result))
        else:
            flags = ["--reporter=json"] if runner == "vitest" else ["--json"]
            offset = 2 if runner == "vitest" else 1
            command[offset:offset] = [*flags, "--outputFile", str(result)]
    coverage_path = None
    if measure_folder is not None:
        measure_folder.mkdir()
        command, coverage_path = coverage_command(command, runner, measure_folder)
    log.unlink(missing_ok=True)
    started = time.monotonic()
    try:
        code, timed_out = run_command(command, root, deadline, log, env)
        executed = log.exists()
        primary, tail = log_summary(log) if executed else (None, "")
    except OSError as err:
        code, timed_out, primary, tail, executed = 127, False, str(err), str(err)[:4096], False
    data = json_file(result)
    count, failed, flaky, observed, passed_cases, failed_cases = runner_results(root, runner, data)
    failure_count = None
    missing = sorted(set(selected) - observed) if runner in JS_RUNNERS else []
    if runner == "unittest":
        match = re.search(r"Ran ([0-9]+) tests? in ", tail)
        excluded = re.findall(r"\b(?:skipped|expected failures)=(\d+)", tail)
        count = int(match[1]) - sum(map(int, excluded)) if match else None
        failure_count = sum(int(n) for n in re.findall(r"\b(?:failures|errors)=(\d+)", tail))
        current = None
        for line in diagnostic_output(log).splitlines():
            case = re.match(r"^\S+ \(([^()]+)\)(?:$|\s)", line)
            if case:
                current = case[1]
            if current and " ... " in line:
                state = line.rsplit(" ... ", 1)[1]
                if state == "ok":
                    passed_cases.add(current)
                if state in ("FAIL", "ERROR"):
                    failed_cases.add(current)
                current = None
    elif runner == "node":
        match = re.search(r"^# pass ([0-9]+)\s*$", tail, re.MULTILINE)
        count = int(match[1]) if match and not code else None
    elif runner == "pytest":
        count = sum(int(n) for n in re.findall(r"\b(\d+) (?:passed|failed)\b", tail))
        failure_count = sum(int(n) for n in re.findall(r"\b(\d+) (?:failed|error)\b", tail))
        for line in diagnostic_output(log).splitlines():
            state, _, detail = line.partition(" ")
            if state == "PASSED":
                passed_cases.add(detail.partition(" - ")[0])
            if state in ("FAILED", "ERROR"):
                failed_cases.add(detail.partition(" - ")[0])
    elif runner == "cargo" and not code:
        count = sum(int(n) for n in re.findall(r"test result: ok\. (\d+) passed", tail))
    elif runner == "go" and not code:
        count = sum(1 for line in tail.splitlines() if '"Action":"pass"' in line and '"Test":' in line)
    if runner in ("jest", "vitest"):
        failure_count = data.get("numFailedTests")
    elif runner == "playwright" and isinstance(data.get("stats"), dict):
        failure_count = data["stats"].get("unexpected")
    if (type(failure_count) is not int or len(failed_cases) != failure_count
            or failure_count > 128 or any(len(case) > 1024 for case in failed_cases)):
        failed_cases.clear()
    empty = (count == 0 and (not code or runner in JS_RUNNERS and code == 1
                             and not (primary or data.get("errors") or data.get("numFailedTestSuites")))
             or runner == "pytest" and code == 5)
    status = ("timeout" if timed_out else "unverified" if not executed else "no-tests" if empty
              else "failed" if code else "unverified" if count is None or missing else "passed")
    diagnosis = failure_diagnosis(root, runner, data, log) if status == "failed" else None
    attempt = dict(command=command, status=status, exitCode=code, paths=selected, executed=executed,
                   seconds=round(time.monotonic() - started, 3), tests=count,
                   failedFiles=sorted(failed), unobservedFiles=missing, tail=tail)
    return attempt, primary, flaky, diagnosis, coverage_path, passed_cases, failed_cases

def tests(root, args, deadline):
    base = git("-C", str(root), "rev-parse", "--verify", "--end-of-options", args.base + "^{commit}",
               timeout=max(0, deadline - time.monotonic()))
    changed = git("-C", str(root), "diff", "--no-renames", "--name-only", "-z", base, "--",
                  timeout=max(0, deadline - time.monotonic()))
    untracked = set(filter(None, git("-C", str(root), "ls-files", "-zo", "--exclude-standard",
                                     timeout=max(0, deadline - time.monotonic())).split("\0")))
    paths = sorted(set(filter(None, changed.split("\0"))) | untracked)
    runner = args.runner
    verify = args.action == "verify"
    if args.measure_coverage and runner not in MEASURE_RUNNERS:
        raise ValueError("coverage measurement supports unittest, pytest, Jest and Vitest; use --coverage-report")
    imported = source_path(root, args.coverage_report) if args.coverage_report else None
    if args.coverage_report and not imported:
        raise ValueError("coverage report must be an existing path inside the checkout")
    fix = load_failure(root, runner, args.check_fix) if args.check_fix else None
    selection, selected, reason = "full", [], None
    if fix:
        selection, selected = "failure-replay", fix[0]
    elif args.test:
        selection, selected = "explicit", selected_tests(root, runner, args.test)
    elif not args.full and not (verify and args.cache) and runner not in JS_RUNNERS and 0 < len(paths) <= 64 and all(
            safe_test(root, path, test_pattern(runner)) for path in paths):
        selection, selected = "changed-tests", paths
    with tempfile.TemporaryDirectory(prefix="cgrx-tests-") as temp:
        folder = Path(temp)
        log, result = folder / "output", folder / "runner.json"
        if runner in JS_RUNNERS and not (fix or args.test or args.full or verify and args.cache):
            selected, reason = semantic_paths(root, args, base, deadline, log)
            if selected:
                selection = "semantic-review"
        history_error = None
        try:
            history = test_history(root, runner)
        except (OSError, sqlite3.Error, ValueError) as err:
            history, history_error = [], str(err)
        flaky_files = {p for item in history for p in item["flakyFiles"]}
        report = dict(root=str(root), runner=runner, selection=selection, changed=len(paths), paths=selected,
                      command=runner_command(root, runner, selected), executed=False,
                      status="preview", base=base, fallbackReason=reason,
                      history=dict(runs=len(history), flakyFiles=sorted(flaky_files),
                                   meanSeconds=round(sum(r["seconds"] for r in history) / len(history), 3)
                                   if history else None))
        if args.predict:
            report["prediction"] = test_prediction(paths, selected, history)
        if history_error:
            report["historyError"] = history_error
        if imported or args.measure_coverage:
            targets, gaps = coverage_targets(root, base, paths, untracked, deadline)
            if imported:
                report["coverage"] = coverage_summary(root, imported, "imported", targets, gaps)
        if fix:
            report["fixCheck"] = dict(status="preview", priorSignature=fix[1])
        if not args.run:
            return report, 0
        key = None
        # Observations prioritize execution. Coverage cannot establish that other tests are unaffected.
        observation_key = f"observed-v1:{runner}:{base}"
        if args.cache:
            try:
                if flaky_files and (not selected or flaky_files.intersection(selected)):
                    raise ValueError("test scope includes historical flakes")
                key = checkout_key(root, runner, base, report["command"], deadline)
                previous = test_cache(root, key)
                if previous is not None:
                    report.update(status="passed", exitCode=0, cache=dict(status="hit", evidence=previous))
                    return report, 0
                report["cache"] = dict(status="miss")
            except (OSError, ValueError, RuntimeError, sqlite3.Error, subprocess.SubprocessError) as err:
                key = None
                report["cache"] = dict(status="unavailable", reason=str(err)[:300])
            if verify and not args.full and paths and not untracked:
                try:
                    prior = test_cache(root, observation_key) or {}
                    candidate = prior.get("test")
                    if (safe_test(root, candidate, test_pattern(runner))
                            and set(paths).issubset(prior.get("sources", []))
                            and all(source_path(root, path) for path in paths)):
                        selected = [candidate]
                        report.update(selection="observed-coverage", paths=selected,
                                      command=runner_command(root, runner, selected))
                except (OSError, ValueError, TypeError, AttributeError, sqlite3.Error):
                    pass
        attempts, original_failures, observed_flaky = [], set(), set()
        first_selection = selected
        primary_error = None
        retry = 0
        start = time.monotonic()
        while True:
            measure = folder / f"coverage-{len(attempts)}" if args.measure_coverage else None
            attempt, primary, flaky, diagnosis, coverage_path, passed_cases, failed_cases = test_attempt(
                root, runner, selected, deadline, log, result, measure)
            attempts.append(attempt)
            code, status = attempt["exitCode"], attempt["status"]
            failed, missing = attempt["failedFiles"], attempt["unobservedFiles"]
            observed_flaky.update(flaky)
            if (code or status == "unverified") and primary_error is None:
                primary_error = primary or (attempt["tail"].strip()[:500] or None)
            if diagnosis is not None and "diagnosis" not in report:
                report["diagnosis"] = diagnosis
                report["failedScope"] = dict(paths=selected, signature=diagnosis["rootCandidate"],
                                             cases=sorted(failed_cases))
            if coverage_path is not None:
                report["coverage"] = coverage_summary(root, coverage_path, "measured", targets, gaps)
                attempt["coverage"] = report["coverage"]
                if (status == "passed" and not flaky and len(selected) == 1
                        and not local_db(root, "test-cache").is_relative_to(root)):
                    try:
                        sources = set()
                        for name, (hits, _, _) in coverage_lines(coverage_path).items():
                            candidate = Path(name)
                            if candidate.is_absolute() and candidate.is_relative_to(root):
                                name = candidate.relative_to(root).as_posix()
                            path = source_path(root, name)
                            if (hits and path and path.suffix.lower() in COVERAGE_SUFFIXES
                                    and not safe_test(root, path.relative_to(root).as_posix(), test_pattern(runner))):
                                sources.add(path.relative_to(root).as_posix())
                        if sources and len(sources) <= 128:
                            test_cache(root, observation_key, dict(test=selected[0], sources=sorted(sources)))
                    except (OSError, ValueError, RecursionError, sqlite3.Error):
                        pass
            if fix and len(attempts) == 1:
                unobserved = fix[2] - passed_cases
                if status == "passed" and not flaky and fix[2] and not unobserved:
                    fix_status = "passed"
                elif diagnosis and diagnosis["rootCandidate"] == fix[1] and fix[2] & failed_cases:
                    fix_status = "still-fails"
                else:
                    fix_status = "unverified"
                report["fixCheck"].update(status=fix_status, unobservedCases=sorted(unobserved))
                if not fix[2]:
                    report["fixCheck"]["reason"] = "original failed case identities were unavailable"
            incomplete = verify and (args.partial or report.get("coverage", {}).get("status") != "complete"
                                     or imported is not None or bool(flaky))
            if selected and retry == 0 and (status in ("no-tests", "unverified") or
                                             status == "passed" and incomplete):
                report.update(selection="full", paths=[], command=runner_command(root, runner, []),
                              fallbackReason="verification evidence is incomplete" if status == "passed"
                              else "focused run produced no verified tests")
                selected = []
                continue
            if status == "passed":
                if original_failures and retry:
                    observed_flaky.update(original_failures)
                if observed_flaky or retry:
                    status = "flaky"
                break
            if status != "failed" or missing or not failed or retry >= args.retries:
                break
            original_failures.update(failed)
            selected = sorted(failed, key=lambda p: (p not in flaky_files, p))
            retry += 1
        if args.reproduce and status == "failed" and report.get("failedScope"):
            scope = report["failedScope"]
            replay, _, _, diagnosis, _, _, failed_cases = test_attempt(root, runner, scope["paths"], deadline, log, result)
            replay["purpose"] = "reproduction"
            attempts.append(replay)
            reproduced = (diagnosis and scope["signature"] and diagnosis["rootCandidate"] == scope["signature"]
                          and (not scope["cases"] or bool(failed_cases.intersection(scope["cases"]))))
            report["reproduction"] = dict(status="reproduced" if reproduced else "unverified",
                                          attempt=len(attempts) - 1)
        incomplete = (fix and report["fixCheck"]["status"] != "passed"
                      or verify and (status == "flaky" or args.partial
                                     or report.get("coverage", {}).get("status") == "partial"))
        if status in ("passed", "flaky") and incomplete:
            status = "partial"
        report.update(status=status, executed=any(a["executed"] for a in attempts),
                      exitCode=1 if status == "partial" else code, tail=attempt["tail"],
                      primaryError=primary_error, attempts=attempts)
        if key and status == "passed" and (len(attempts) == 1 or verify and not selected):
            try:
                if key == checkout_key(root, runner, base, report["command"], deadline):
                    test_cache(root, key, dict(tests=attempt["tests"], seconds=attempt["seconds"]))
                    report["cache"] = dict(status="stored")
                else:
                    report["cache"] = dict(status="unavailable", reason="checkout changed during test execution")
            except (OSError, ValueError, RuntimeError, sqlite3.Error, subprocess.SubprocessError) as err:
                report["cache"] = dict(status="unavailable", reason=str(err)[:300])
        try:
            db = local_db(root, "test-history")
            db.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
            test_history(root, runner, dict(seconds=round(time.monotonic() - start, 3),
                                            status=status, flakyFiles=sorted(observed_flaky),
                                            changedPaths=paths[:256], selection=first_selection,
                                            failedFiles=sorted({p for a in attempts if a["status"] == "failed"
                                                                for p in a["failedFiles"] or a["paths"]})))
        except (OSError, sqlite3.Error) as err:
            report["historyError"] = str(err)
        return report, 124 if status == "timeout" else int(status not in ("passed", "flaky"))


def png_size(path):
    if path.stat().st_size > 64 * 1024 * 1024:
        raise ValueError("PNG exceeds 64 MiB")
    with path.open("rb") as stream:
        header = stream.read(24)
    if len(header) != 24 or header[:16] != b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR":
        raise ValueError("visual inputs must be PNG screenshots")
    width, height = struct.unpack(">II", header[16:])
    if not (0 < width <= 8192 and 0 < height <= 8192 and width * height <= 16_000_000):
        raise ValueError("PNG dimensions exceed the comparison budget")
    return width, height


def visual_key(root, pair, deadline):
    executable = shutil.which("ffmpeg")
    if not executable or local_db(root, "test-cache").is_relative_to(root):
        raise ValueError("visual cache requires a decoder and a cache outside the checkout")
    decoder = Path(executable).resolve()
    info = decoder.stat()
    digest = hashlib.sha256(json.dumps(
        ["visual-v1", pair, str(decoder), info.st_size, info.st_mtime_ns,
         sorted(os.environ.items())]).encode())
    for name in pair:
        path = source_path(root, name)
        if path is None:
            raise ValueError("missing visual input")
        png_size(path)
        with path.open("rb") as stream:
            image = hashlib.sha256()
            remaining = 64 * 1024 * 1024
            while chunk := stream.read(131072):
                remaining -= len(chunk)
                if remaining < 0 or time.monotonic() >= deadline:
                    raise ValueError("visual cache exceeded its input budget")
                image.update(chunk)
        digest.update(image.digest())
    return digest.hexdigest()


def visual_check(root, baseline, actual, run, deadline, folder):
    report = dict(kind="visual", baseline=baseline, actual=actual, status="preview")
    if not run:
        return report
    paths = [source_path(root, name) for name in (baseline, actual)]
    if not all(paths):
        return dict(report, status="partial", reason="both PNG paths must exist inside the checkout")
    try:
        sizes, decoded = [], []
        for i, path in enumerate(paths):
            sizes.append(png_size(path))
            target, log = folder / f"pixels-{i}", folder / "ffmpeg.log"
            command = ["ffmpeg", "-nostdin", "-loglevel", "error", "-f", "png_pipe", "-i", str(path),
                       "-frames:v", "1", "-threads", "1", "-pix_fmt", "rgba", "-f", "rawvideo", "-y", str(target)]
            code, timed_out = run_command(command, root, deadline, log)
            if timed_out:
                return dict(report, status="timeout", reason="PNG decode timed out")
            if code or not target.is_file() or target.stat().st_size != sizes[-1][0] * sizes[-1][1] * 4:
                return dict(report, status="partial", reason="PNG decode did not return a complete frame")
            decoded.append(target)
        if sizes[0] != sizes[1]:
            return dict(report, status="failed", baselineSize=sizes[0], actualSize=sizes[1])
        changed = 0
        with decoded[0].open("rb") as before, decoded[1].open("rb") as after:
            while left := before.read(65536):
                if time.monotonic() >= deadline:
                    return dict(report, status="timeout", reason="pixel comparison timed out")
                right = after.read(len(left))
                if left != right:
                    changed += sum(left[i:i + 4] != right[i:i + 4] for i in range(0, len(left), 4))
        return dict(report, status="failed" if changed else "passed", changedPixels=changed,
                    totalPixels=sizes[0][0] * sizes[0][1])
    except (OSError, ValueError) as err:
        return dict(report, status="partial", reason=str(err)[:300])


def verification(root, args, deadline):
    report, code = tests(root, args, deadline)
    suites = [("integration", runner, None) for runner in dict.fromkeys(args.integration)]
    if args.ui:
        suites.append(("ui", "playwright", None))
    else:
        needs_more = (args.partial or report["status"] == "partial"
                      or report.get("coverage", {}).get("status") == "partial"
                      or not args.run and args.measure_coverage)
        if (needs_more and args.runner != "playwright" and "playwright" not in args.integration
                and any(source_path(root, f"playwright.config.{suffix}")
                        for suffix in ("ts", "js", "mts", "mjs", "cts", "cjs"))
                and os.access(root / "node_modules/.bin/playwright", os.X_OK)):
            suites.append(("ui", "playwright", "primary verification evidence is incomplete"))
    checks = []
    with tempfile.TemporaryDirectory(prefix="cgrx-verify-") as temp:
        folder = Path(temp)
        for kind, runner, condition in suites:
            check = dict(kind=kind, runner=runner, status="preview", command=runner_command(root, runner, []))
            if condition:
                check["condition"] = condition
            if args.run:
                attempt, _, flaky, diagnosis, _, _, _ = test_attempt(
                    root, runner, [], deadline, folder / "suite.log", folder / "suite.json")
                check.update(attempt)
                if flaky and check["status"] == "passed":
                    check["status"] = "flaky"
                if diagnosis:
                    check["diagnosis"] = diagnosis
            checks.append(check)
        if args.visual:
            def compare(item):
                index, pair = item
                directory = folder / f"visual-{index}"
                directory.mkdir()
                key = None
                if args.run and args.cache:
                    try:
                        key = visual_key(root, pair, deadline)
                        previous = test_cache(root, key)
                        if previous is not None:
                            return dict(previous, cache=dict(status="hit"))
                    except (OSError, ValueError, sqlite3.Error):
                        key = None
                check = visual_check(root, *pair, args.run, deadline, directory)
                if key and check["status"] == "passed":
                    try:
                        if key == visual_key(root, pair, deadline):
                            test_cache(root, key, check)
                            check["cache"] = dict(status="stored")
                    except (OSError, ValueError, sqlite3.Error):
                        pass
                return check

            with ThreadPoolExecutor(max_workers=min(4, len(args.visual))) as pool:
                checks.extend(pool.map(compare, enumerate(args.visual)))
    report["checks"] = checks
    if args.run:
        statuses = {check["status"] for check in checks} | {report["status"]}
        if "timeout" in statuses:
            report.update(status="timeout", exitCode=124)
            code = 124
        elif "failed" in statuses:
            report.update(status="failed", exitCode=1)
            code = 1
        elif statuses != {"passed"}:
            report.update(status="partial", exitCode=1)
            code = 1
    return report, code


def regression(root, args):
    def literal(text):
        if len(text) > 65536:
            raise ValueError("regression inputs are limited to 64 KiB each")
        return json.dumps(json.loads(text), allow_nan=False)
    parameters, expected = literal(args.args), literal(args.expected)
    if not isinstance(json.loads(parameters), list):
        raise ValueError("regression --args must be a JSON array")
    identifier = r"[A-Za-z_][A-Za-z_0-9]*"
    if not re.fullmatch(identifier, args.function):
        raise ValueError("function must be an identifier")
    pattern = test_pattern(args.runner)
    default = "test_regression.py" if args.runner == "unittest" else "regression.test.mjs"
    output = source_path(root, args.output or default, existing=False)
    if not output or not re.fullmatch(pattern, output.name):
        raise ValueError("output must be a conventional test path inside the checkout")
    if args.runner == "unittest":
        parts = args.target.split(".")
        if not all(re.fullmatch(identifier, part) and not keyword.iskeyword(part) for part in parts):
            raise ValueError("target must be a dotted Python module inside the checkout")
        module = "/".join(parts)
        if not (source_path(root, module + ".py") or source_path(root, module + "/__init__.py")):
            raise ValueError("target module does not exist inside the checkout")
        if keyword.iskeyword(args.function):
            raise ValueError("function must be a Python identifier")
        source = (f"import json\nimport unittest\nfrom {args.target} import {args.function}\n\n\n"
                  f"class RegressionTest(unittest.TestCase):\n"
                  f"    def test_regression(self):\n"
                  f"        actual = {args.function}(*json.loads({parameters!r}))\n"
                  f"        self.assertEqual(actual, json.loads({expected!r}))\n")
    else:
        target = source_path(root, args.target)
        if not target or target.suffix not in (".mjs", ".js", ".cjs"):
            raise ValueError("target must be a JavaScript module file inside the checkout")
        module = quote(os.path.relpath(target, output.parent), safe="/.")
        if not module.startswith("../"):
            module = "./" + module
        source = ('import assert from "node:assert/strict";\nimport test from "node:test";\n'
                  f'import * as target from {json.dumps(module)};\n\n'
                  f'test("regression", async () => {{\n'
                  f'    const actual = await target[{json.dumps(args.function)}](...JSON.parse({json.dumps(parameters)}));\n'
                  f'    assert.deepEqual(actual, JSON.parse({json.dumps(expected)}));\n'
                  '});\n')
    if args.output:
        with tempfile.NamedTemporaryFile(mode="w", encoding="utf-8", dir=output.parent) as stream:
            stream.write(source)
            stream.flush()
            os.link(stream.name, output)
    return dict(path=output.relative_to(root).as_posix(), written=bool(args.output), source=source)


def test_options(parser, verify=False):
    parser.add_argument("--runner", choices=RUNNERS, required=True)
    parser.add_argument("--base", default="HEAD")
    parser.add_argument("--timeout", type=int, default=120)
    parser.add_argument("--run", action="store_true")
    parser.add_argument("--project", default="tsconfig.json")
    parser.add_argument("--retries", type=int, default=0)
    scope = parser.add_mutually_exclusive_group()
    scope.add_argument("--test", action="append", default=[])
    scope.add_argument("--full", action="store_true")
    scope.add_argument("--check-fix", metavar="REPORT")
    coverage = parser.add_mutually_exclusive_group()
    coverage.add_argument("--coverage-report", metavar="REPORT")
    coverage.add_argument("--measure-coverage", action="store_true")
    parser.add_argument("--predict", action="store_true")
    parser.add_argument("--reproduce", action="store_true")
    if verify:
        parser.add_argument("--partial", action="store_true")
        parser.add_argument("--integration", action="append", choices=RUNNERS, default=[])
        parser.add_argument("--ui", action="store_true")
        parser.add_argument("--visual", action="append", nargs=2, metavar=("BASELINE", "ACTUAL"), default=[])
    else:
        parser.set_defaults(partial=False)
    parser.add_argument("--cache", action="store_true")


def doctor(root):
    markers = ("Cargo.toml", "package.json", "go.mod", "pyproject.toml", "CMakeLists.txt",
               "Package.swift", "tsconfig.json", "bun.lock", "bun.lockb", "pnpm-lock.yaml",
               "package-lock.json", "yarn.lock", "Cargo.lock", "go.sum", "uv.lock",
               "poetry.lock", "requirements.txt")
    manifests = [name for name in markers if (root / name).is_file()]
    systems = {"package.json": ("node",), "tsconfig.json": ("node",),
               "Cargo.toml": ("cargo", "rustc"), "go.mod": ("go",),
               "CMakeLists.txt": ("cmake", "cc"), "Package.swift": ("swift",),
               "bun.lock": ("bun",), "bun.lockb": ("bun",), "pnpm-lock.yaml": ("pnpm",),
               "package-lock.json": ("npm",), "yarn.lock": ("yarn",)}
    required = {"git", "python3"}
    for marker in manifests:
        required.update(systems.get(marker, ()))
    tools = {name: shutil.which(name) for name in sorted(required)}
    tools["python3"] = sys.executable
    issues = [f"{name} is unavailable on PATH" for name, executable in tools.items() if not executable]
    deps = dict(checked=0, missing=[], versionRequirements={})
    if "package.json" in manifests:
        package = json_file(root / "package.json", 1024 * 1024)
        if not package:
            issues.append("package.json is empty, invalid or exceeds the diagnostic size limit")
        for group in ("dependencies", "devDependencies"):
            entries = package.get(group)
            if not isinstance(entries, dict):
                continue
            for name in sorted(entries):
                if not re.fullmatch(r"(?:@[\w.-]+/)?[\w.-]+", name) or set(name.split("/")) & {".", ".."}:
                    continue
                deps["checked"] += 1
                if not (root / "node_modules" / name / "package.json").is_file():
                    deps["missing"].append(name)
        deps["missing"] = sorted(set(deps["missing"]))
        if deps["missing"]:
            issues.append("Some declared dependencies have no package.json in root node_modules")
        engines = package.get("engines")
        if isinstance(engines, dict):
            deps["versionRequirements"] = {name: value for name, value in engines.items()
                                           if isinstance(value, str)}
    if "Cargo.toml" in manifests and "Cargo.lock" not in manifests:
        issues.append("Cargo.lock is missing for the locked Cargo test runner")
    if len(set(manifests) & {"bun.lock", "bun.lockb", "pnpm-lock.yaml", "package-lock.json", "yarn.lock"}) > 1:
        issues.append("Multiple JavaScript lockfiles are present")
    return dict(head=git("rev-parse", "HEAD"), clean=not git("status", "--porcelain=v1", "-z"),
                tracked=sum(bool(p) for p in git("ls-files", "-z").split("\0")),
                conflicts=bool(git("ls-files", "-u", "-z")), manifests=manifests, tools=tools,
                pythonVersion=sys.version.split()[0], dependencies=deps, issues=issues,
                worktrees=sum(line.startswith("worktree ") for line in
                              git("worktree", "list", "--porcelain").splitlines()))



TASK_ACTIONS = ("enqueue", "next", "finish", "status")
MAX_TASK_ATTEMPTS = 3


def lease_conflicts(paths, leases):
    return [lease for lease in leases if any(
        Path(path).is_relative_to(lease["path"]) or Path(lease["path"]).is_relative_to(path)
        for path in paths)]


def reserve(con, paths, owner, expires, task):
    token = secrets.token_hex(16)
    con.executemany("INSERT INTO leases (path,owner,key,expires,task) VALUES(?,?,?,?,?)",
                    [(path, owner, token, expires, task) for path in paths])
    return token


def task_queue(con, args, relative, owner, now, leases):
    if args.action == "enqueue":
        dependencies = list(dict.fromkeys(args.after))
        if not re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9_.-]{0,79}", args.id):
            raise ValueError("task ID must contain 1..80 letters, digits, dots, underscores or hyphens")
        if con.execute("SELECT 1 FROM tasks WHERE id=?", (args.id,)).fetchone():
            return {"error": "duplicate task ID", "id": args.id}, 1
        for dependency in dependencies:
            if not con.execute("SELECT 1 FROM tasks WHERE id=?", (dependency,)).fetchone():
                return {"error": "unknown dependency", "id": dependency}, 2
        paths = sorted(set(relative(path) for path in args.paths))
        role = "astra" if args.high_risk else "sol"
        con.execute("INSERT INTO tasks (id,role,paths,dependencies) VALUES(?,?,?,?)",
                    (args.id, role, json.dumps(paths), json.dumps(dependencies)))
        return dict(id=args.id, role=role, paths=paths, dependencies=dependencies), 0

    if args.action == "finish":
        if len(args.result) > 500 or not args.result.isprintable():
            raise ValueError("result must contain 1..500 printable characters")
        state = "failed" if args.failed else "done"
        row = con.execute(
            "SELECT id FROM tasks WHERE token=? AND owner=?", (args.token, owner)).fetchone()
        if row is None:
            return {"finished": False}, 1
        con.execute("UPDATE tasks SET state=?, result=?, token=NULL, owner=NULL WHERE id=?",
                    (state, args.result, row[0]))
        con.execute("DELETE FROM leases WHERE key=?", (args.token,))
        return dict(id=row[0], state=state, result=args.result), 0

    if args.action == "next" and not 1 <= args.ttl <= 86400:
        raise ValueError("TTL must be 1..86400 seconds")
    states = {}
    tasks = []
    for task_id, role, paths, dependencies, state, attempts, owner_path, expires, result in con.execute("""
        SELECT id, role, paths, dependencies, state, attempts, owner,
               (SELECT MIN(expires) FROM leases WHERE key=tasks.token), result
        FROM tasks ORDER BY rowid
    """):
        paths = json.loads(paths)
        dependencies = json.loads(dependencies)
        if state == "pending":
            required = [states[dependency] for dependency in dependencies]
            if any(status in ("failed", "blocked") for status in required):
                state = "blocked"
            elif all(status == "done" for status in required):
                state = "waiting" if lease_conflicts(paths, leases) else "ready"
        states[task_id] = state
        task = dict(id=task_id, role=role, paths=paths, dependencies=dependencies, state=state,
                    attempts=attempts)
        if args.action == "next" and state == "ready" and role == args.role:
            expires = now + args.ttl
            token = reserve(con, paths, owner, expires, task_id)
            con.execute("UPDATE tasks SET state='running', attempts=attempts+1, token=?, owner=? WHERE id=?",
                        (token, owner, task_id))
            return dict(task, state="running", attempts=attempts+1, expires=expires, token=token), 0
        if state == "running":
            task.update(owner=owner_path, expires=expires)
        if result is not None:
            task["result"] = result
        tasks.append(task)
    if args.action == "next":
        return {"task": None}, 1
    return {"tasks": tasks}, 0


def project():
    parser = argparse.ArgumentParser(prog="cgrx project")
    sub = parser.add_subparsers(dest="action", required=True)
    sub.add_parser("doctor")
    test_options(sub.add_parser("tests"))
    test_options(sub.add_parser("verify"), verify=True)
    generator = sub.add_parser("regression")
    generator.add_argument("--runner", choices=("unittest", "node"), required=True)
    generator.add_argument("--target", required=True)
    generator.add_argument("--function", required=True)
    generator.add_argument("--args", default="[]")
    generator.add_argument("--expected", required=True)
    generator.add_argument("--output")
    history = sub.add_parser("history")
    history.add_argument("path")
    history.add_argument("--symbol")
    merge = sub.add_parser("preflight")
    merge.add_argument("head")
    merge.add_argument("--base", default="HEAD")
    blame = sub.add_parser("blame")
    blame.add_argument("path")
    blame.add_argument("--symbol", required=True)
    summary = sub.add_parser("pr-summary")
    summary.add_argument("base")
    summary.add_argument("--head", default="HEAD")
    sub.add_parser("related-fixes").add_argument("symbol")
    sub.add_parser("claims")
    claim = sub.add_parser("claim")
    claim.add_argument("paths", nargs="+")
    claim.add_argument("--ttl", type=int, default=1800)
    claim.add_argument("--task")
    sub.add_parser("release").add_argument("token")
    sub.add_parser("handoff").add_argument("token")
    enqueue = sub.add_parser("enqueue")
    enqueue.add_argument("id")
    enqueue.add_argument("paths", nargs="+")
    enqueue.add_argument("--after", action="append", default=[])
    enqueue.add_argument("--high-risk", action="store_true")
    next_task = sub.add_parser("next")
    next_task.add_argument("--role", choices=("sol", "astra"), default="sol")
    next_task.add_argument("--ttl", type=int, default=1800)
    finish = sub.add_parser("finish")
    finish.add_argument("token")
    finish.add_argument("--result", required=True)
    finish.add_argument("--failed", action="store_true")
    sub.add_parser("status")
    args = parser.parse_args()
    root = Path(git("rev-parse", "--show-toplevel")).resolve()
    common = Path(git("rev-parse", "--git-common-dir")).resolve()

    def relative(path):
        full = (root / path).resolve()
        if full == root / ".git" or root / ".git" in full.parents:
            raise ValueError("metadata is not a source path")
        return str(full.relative_to(root))

    if args.action in ("tests", "verify"):
        if not 1 <= args.timeout <= 3600 or not 0 <= args.retries <= 3:
            raise ValueError("timeout must be 1..3600 seconds and retries 0..3")
        if args.cache and (args.measure_coverage or args.coverage_report or args.reproduce or args.check_fix
                           or args.retries or args.partial or args.action == "verify" and args.test):
            raise ValueError("cache is unavailable with fresh evidence, reproduction or retries")
        deadline = time.monotonic() + args.timeout
        if args.action == "verify":
            return verification(root, args, deadline)
        return tests(root, args, deadline)
    if args.action == "regression":
        return regression(root, args), 0
    if args.action == "doctor":
        return doctor(root), 0
    if args.action in ("preflight", "pr-summary", "blame", "related-fixes"):
        os.chdir(root)
    if args.action == "preflight":
        return preflight(commit_oid(args.base), commit_oid(args.head))
    if args.action == "pr-summary":
        base, head = commit_oid(args.base), commit_oid(args.head)
        ancestor = git("merge-base", base, head)
        stat = git("diff", "--no-ext-diff", "--no-textconv", "--no-color",
                   "--stat=100,64,20", ancestor, head, "--")
        return {"base": base, "head": head, "mergeBase": ancestor, "stat": stat}, 0
    if args.action == "blame":
        path = relative(args.path)
        lines = function_blame(path, symbol_pattern(args.symbol))
        return {"path": path, "symbol": args.symbol, "lines": lines}, 0
    if args.action == "related-fixes":
        symbol_pattern(args.symbol)
        pattern = rf"(^|[^[:alnum:]_]){args.symbol}([^[:alnum:]_]|$)"
        # shortcut: fix subjects and changed symbol lines are heuristics, use semantic history for indirect changes
        raw = git("log", "-20", "--format=%H%x09%cs%x09%s", "--no-ext-diff", "--no-textconv",
                  "--regexp-ignore-case", "--extended-regexp",
                  r"--grep=^[[:space:]]*(fix|bugfix|hotfix)([^[:alnum:]_]|$)", "-G", pattern, "HEAD", "--")
        commits = [line.split("\t", 2) for line in raw.splitlines()]
        return {"symbol": args.symbol, "commits": commits}, 0
    if args.action == "history":
        path = relative(args.path)
        flags = ["-20", "--format=%H%x09%cs%x09%s"]
        if args.symbol is None:
            raw = git("log", *flags, "--follow", "--", path)
            commits = [line.split("\t", 2) for line in raw.splitlines()]
            return {"path": path, "commits": commits}, 0
        pattern = symbol_pattern(args.symbol)
        # Git uses its function-header rules and tracks the matching line range backwards.
        raw = git("log", *flags, "--no-patch", "-L", f":{pattern}:{path}", "HEAD")
        commits = [line.split("\t", 2) for line in raw.splitlines() if "\t" in line]
        return {"path": path, "symbol": args.symbol, "commits": commits}, 0

    db = local_db(common, "leases")
    db.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    with closing(sqlite3.connect(db)) as con, con:
        con.execute("CREATE TABLE IF NOT EXISTS leases (path TEXT PRIMARY KEY, owner TEXT, key TEXT, expires INTEGER)")
        con.execute("BEGIN IMMEDIATE")
        if "task" not in {row[1] for row in con.execute("PRAGMA table_info(leases)")}:
            con.execute("ALTER TABLE leases ADD COLUMN task TEXT")
        now = int(time.time())
        con.execute("DELETE FROM leases WHERE expires <= ?", (now,))
        con.execute("""CREATE TABLE IF NOT EXISTS tasks (
            id TEXT NOT NULL UNIQUE, role TEXT NOT NULL, paths TEXT NOT NULL, dependencies TEXT NOT NULL,
            state TEXT NOT NULL DEFAULT 'pending', attempts INTEGER NOT NULL DEFAULT 0,
            token TEXT, owner TEXT, result TEXT
        )""")
        con.execute("""
            UPDATE tasks SET state=CASE WHEN attempts >= ? THEN 'failed' ELSE 'pending' END,
                result=CASE WHEN attempts >= ? THEN 'lease expired' END, token=NULL, owner=NULL
            WHERE state='running' AND NOT EXISTS (SELECT 1 FROM leases WHERE key=tasks.token)
        """, (MAX_TASK_ATTEMPTS, MAX_TASK_ATTEMPTS))

        if args.action in ("release", "handoff") and con.execute(
            "SELECT 1 FROM tasks WHERE token=?", (args.token,)
        ).fetchone():
            return {("released" if args.action == "release" else "transferred"): False}, 1
        if args.action == "release":
            count = con.execute("DELETE FROM leases WHERE key=? AND owner=?", (args.token, str(root))).rowcount
            return {"released": bool(count)}, int(not count)
        if args.action == "handoff":
            rows = con.execute("SELECT path, owner, expires, task FROM leases WHERE key=? ORDER BY path",
                               (args.token,)).fetchall()
            if not rows or rows[0][1] == str(root):
                return {"transferred": False}, 1
            token = secrets.token_hex(16)
            con.execute("UPDATE leases SET owner=?, key=? WHERE key=?", (str(root), token, args.token))
            return dict(transferred=True, token=token, paths=[row[0] for row in rows],
                        previousOwner=rows[0][1], expires=rows[0][2], task=rows[0][3]), 0
        leases = [dict(path=p, owner=o, expires=e, task=task) for p, o, e, task in con.execute(
            "SELECT path,owner,expires,task FROM leases ORDER BY path")]
        if args.action in TASK_ACTIONS:
            return task_queue(con, args, relative, str(root), now, leases)
        if args.action == "claims":
            return {"claims": leases}, 0
        if not 1 <= args.ttl <= 86400:
            raise ValueError("TTL must be 1..86400 seconds")
        paths = sorted(set(relative(p) for p in args.paths))
        conflicts = lease_conflicts(paths, leases)
        if conflicts:
            return {"conflicts": conflicts}, 1
        if args.task is not None and (len(args.task) > 200 or not args.task.isprintable()):
            raise ValueError("task must contain 1..200 printable characters")
        token = reserve(con, paths, str(root), now + args.ttl, args.task)
        return {"token": token, "paths": paths, "expires": now + args.ttl, "task": args.task}, 0


if __name__ == "__main__":
    try:
        result, code = project()
        print(json.dumps(result, ensure_ascii=False))
        sys.exit(code)
    except subprocess.TimeoutExpired as err:
        print(str(err), file=sys.stderr)
        sys.exit(124)
    except (OSError, sqlite3.Error, ValueError, subprocess.SubprocessError) as err:
        print(str(err), file=sys.stderr)
        sys.exit(2)
