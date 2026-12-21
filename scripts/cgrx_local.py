#!/usr/bin/env python3
"""CGRX local read-only bundles. Python 3.11+. JSON object on stdin, JSON on stdout."""
import argparse
from collections import Counter
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import sys
import tempfile
import time
import tomllib


def encode(value):
    return json.dumps(value, ensure_ascii=True, separators=(",", ":"), sort_keys=True)


def digest(value):
    return hashlib.sha256(encode(value).encode()).hexdigest()


def git(*args):
    return subprocess.check_output(["git", *args], timeout=30)


def delta(items, previous, scope):
    if not isinstance(items, dict):
        raise ValueError("items must be keyed by stable identity")
    current = {k: digest(v) for k, v in items.items()}
    old = previous["hashes"] if previous and previous["scope"] == scope else {}
    changes = {k: v for k, v in items.items() if old.get(k) != current[k]}
    for key in old.keys() - current.keys():
        changes[key] = {"removed": True}
    return {"changes": changes, "unchanged": sum(current[k] == old[k] for k in current.keys() & old.keys()),
            "snapshot": {"scope": scope, "hashes": current}}


def workspace(data):
    head = git("rev-parse", "HEAD").decode().strip()
    scope = digest([os.getcwd(), head])
    records = git("status", "--porcelain=v1", "--no-renames", "-z", "-uall")
    items = {}
    for entry in records.split(b"\0"):
        if not entry:
            continue
        name = os.fsdecode(entry[3:])
        path = Path(name)
        row = {"status": entry[:2].decode(), "index": digest(
            git("--literal-pathspecs", "ls-files", "-s", "--", name).hex())}
        if path.is_symlink():
            row["link_hash"] = digest(os.readlink(path))
        elif path.is_file():
            with path.open("rb") as file:
                row["sha256"] = hashlib.file_digest(file, "sha256").hexdigest()
            row["mode"] = path.stat().st_mode
        elif path.exists():
            raise ValueError("nested repository or directory: inspect git status directly")
        items[name] = row
    if head != git("rev-parse", "HEAD").decode().strip() or records != git(
            "status", "--porcelain=v1", "--no-renames", "-z", "-uall"):
        raise ValueError("workspace changed during scan")
    report = delta(items, data.get("previous"), scope)
    if data.get("compact"):
        report["total"] = len(items)
        report["changes"] = {name: row.get("status", row)
                             for name, row in report["changes"].items()}
    report["head"] = head
    paths = list(report["changes"])
    if paths:
        report["stat"] = git("--literal-pathspecs", "diff", "--no-ext-diff",
                             "--numstat", head, "--", *paths).decode(errors="replace")
    check = subprocess.run(["git", "diff", "--check", head], capture_output=True, timeout=30)
    report["check_exit"] = check.returncode
    if check.returncode:
        report["diagnostics"] = (check.stdout + check.stderr).decode(errors="replace")
    return report


def workspace_view(report):
    """TOON 4.4 keyed table for ordinary files only. Keep other shapes in JSON."""
    data = {k: v for k, v in report.items() if k != "snapshot"}
    fallback = encode(data)
    if (set(data) != {"changes", "check_exit", "head", "metrics", "stat", "unchanged"}
            or data["check_exit"] or len(data["changes"]) < 7
            or set(data["metrics"]) != {"source_bytes"} or not data["stat"].isascii()):
        return fallback

    def hash_cell(value):
        # A digest can resemble a decimal or exponent.
        return value if re.search("[a-df]", value) else encode(value)

    changes = data["changes"]
    lines = [f"changes[{len(changes)}:]{{index,mode,sha256,status}}:"]
    for path, row in sorted(changes.items()):
        if (set(row) != {"index", "mode", "sha256", "status"}
                or not path.isascii() or not path.isprintable()):
            return fallback
        key = path if re.fullmatch(r"[A-Za-z_][\w.-]*", path) else encode(path)
        status = "??" if row["status"] == "??" else encode(row["status"])
        lines.append(f'  {key}: {hash_cell(row["index"])},{row["mode"]},{hash_cell(row["sha256"])},{status}')
    lines.extend(["check_exit: 0", "head: " + hash_cell(data["head"]), "metrics:",
                  f'  source_bytes: {data["metrics"]["source_bytes"]}',
                  "stat: " + encode(data["stat"]), f'unchanged: {data["unchanged"]}'])
    view = "\n".join(lines)
    return view if len(view) < len(fallback) else fallback


def compact(data):
    out = dict(data)
    if isinstance(data.get("gaps"), list) and all(isinstance(g, dict) for g in data["gaps"]):
        counts = Counter(str(g.get("code", "unknown")) for g in data["gaps"])
        if counts:
            out["sample_counts"] = dict(counts)
    for k in ("gaps", "changed", "coverage_gaps"):
        if isinstance(out.get(k), list) and len(out[k]) > 4:
            out[k + "_returned"] = len(out[k])
            out[k] = out[k][:4]
            out["more"] = True
    for k, v in list(out.items()):
        if len(encode(v)) > 1200:
            out[k] = {"omitted_bytes": len(encode(v)), "hash": digest(v)}
            out["more"] = True
    return out


READS = {"search_graph", "prepare_task_context", "prepare_change_plan", "prepare_edit_bundle",
         "find_usages", "get_code_snippet", "get_outline", "check_index_coverage",
         "review_change", "generate_test_plan", "analyze_change_impact", "status", "memory_recall"}


class InvalidRead(ValueError):
    """Safe diagnostic without including argument values."""


def batch(data, search):
    config = tomllib.loads((Path.home() / ".codex/config.toml").read_text())["mcp_servers"]["cgrx"]
    if not config.get("enabled", True):
        raise ValueError("CGRX disabled")
    calls = data.get("calls")
    if search:
        query = data["query"]
        paths = data.get("paths", [])
        args = {"query": query, "include_body": True, "limit": 5, "brief": True}
        if paths:
            args["scope"] = {"include": paths}
        calls = [{"name": "search_graph", "arguments": args},
                 {"name": "prepare_task_context", "arguments": {
                     "task": query, "paths": paths, "budget": data.get("budget", 1800),
                     "include_memory": False}}]
    if not isinstance(calls, list) or not 1 <= len(calls) <= 8:
        raise ValueError("provide 1..8 independent reads")
    root = os.getcwd()
    frames = []
    distinct = {}
    positions = []
    for call in [{"name": "status", "arguments": {"brief": True}}, *calls]:
        name = call["name"]
        args = call.get("arguments", {})
        if (name not in READS or name not in config.get("enabled_tools", READS)
                or name in config.get("disabled_tools", []) or "repo" in args):
            raise InvalidRead("Use enabled reads only, no nested repo. Reads: " + ", ".join(sorted(READS)))
        key = encode([name, args])
        positions.append(distinct.setdefault(key, len(frames)))
        if positions[-1] < len(frames):
            continue
        frames.append(encode({"jsonrpc": "2.0", "id": len(frames) + 1, "method": "tools/call",
                              "params": {"name": name, "arguments": dict(args, repo=root)}}))
    proc = subprocess.run([config["command"], *config["args"]], input="\n".join(frames) + "\n",
                          capture_output=True, text=True, timeout=config.get("tool_timeout_sec", 180),
                          env=os.environ | config.get("env", {}), check=True)
    replies = [json.loads(line) for line in proc.stdout.splitlines()]
    if sorted(r.get("id") for r in replies) != list(range(1, len(frames) + 1)):
        raise ValueError("invalid or missing response IDs")
    results = []
    errors = []
    raw = 0
    for r in sorted(replies, key=lambda x: x["id"]):
        i = r["id"] - 1
        result = r.get("result", {})
        if "error" in r or result.get("isError") or "structuredContent" not in result:
            errors.append({"positions": [j for j, slot in enumerate(positions) if slot == i],
                           "code": r.get("error", {}).get("code", "tool_error")})
            results.append(None)
            continue
        value = result["structuredContent"]
        raw += len(encode(value))
        if i == 0:
            value = compact(value)
        results.append(value)
    report = {"status": results[0], "results": [results[n] for n in positions[1:]], "errors": errors,
              "metrics": {"calls": len(frames), "deduplicated": len(positions) - len(frames), "source_bytes": raw}}
    if search and not errors:
        scope = digest([root, query, paths, data.get("budget"), results[0].get("at")])
        diff = delta({str(i): v for i, v in enumerate(report["results"])}, data.get("previous"), scope)
        report["snapshot"] = diff["snapshot"]
        report["unchanged"] = diff["unchanged"]
        report["results"] = [diff["changes"].get(str(i), {"unchanged": True})
                             for i in range(len(report["results"]))]
    return report


def tests(data):
    log = data["log"]
    rc = data["exit"]
    if type(rc) is not int:
        raise ValueError("exit must be an integer")
    failures = {}
    counts = {}
    unknown = []

    def record(name, state, detail):
        counts[state] = counts.get(state, 0) + 1
        if state in ("failed", "fail", "timedOut", "interrupted", "error"):
            failures.setdefault(str(detail) or state, []).append(name)
        elif state not in ("pass", "passed", "skip", "skipped", "pending", "todo", "disabled"):
            unknown.append([name, state])

    def suite(node):
        for spec in node.get("specs", []):
            for case in spec["tests"]:
                if not case["results"]:
                    unknown.append(spec["title"])
                for result in case["results"]:
                    record(spec["title"], result["status"], result.get("error", result.get("errors", "")))
        for child in node.get("suites", []):
            suite(child)

    if isinstance(log, dict) and "testResults" in log:
        for file in log["testResults"]:
            for case in file["assertionResults"]:
                record(case["fullName"], case["status"], "\n".join(case.get("failureMessages", [])))
            if file.get("status") == "failed":
                record(file.get("name"), "failed", file.get("message", "suite failure"))
        if log.get("success") is False and not failures:
            unknown.append("runner failed")
    elif isinstance(log, dict) and "suites" in log:
        suite(log)
        unknown.extend(log.get("errors", []))
    elif isinstance(log, list):
        for file in log:
            if file.get("errorCount", 0) > sum(m["severity"] == 2 for m in file["messages"]):
                unknown.append(file["filePath"])
            if not file["messages"]:
                record(file["filePath"], "pass", "")
            for msg in file["messages"]:
                location = f"{file['filePath']}:{msg.get('line', '?')}"
                record(location, "error" if msg["severity"] == 2 else "warning", msg["message"])
    elif isinstance(log, str):
        tail = {}
        active = set()
        for line in log.splitlines():
            if line.startswith("{"):
                row = json.loads(line)
                name = row.get("Package", "") + "/" + row.get("Test", "")
                action = row["Action"]
                if action in ("run", "start"):
                    active.add(name)
                elif action == "output":
                    tail[name] = (tail.get(name, "") + row["Output"])[-1200:]
                elif action not in ("pause", "cont", "bench"):
                    active.discard(name)
                    record(name, action, tail.pop(name, ""))
            elif re.fullmatch(r"ok\s+\S+\s+(?:[\d.]+s|\(cached\))(?:\s+coverage: .*)?", line):
                record(line.split()[1], "pass", "")
            elif re.fullmatch(r"ok \d+ - .*", line):
                record(line, "pass", "")
            elif line.startswith(("not ok ", "FAIL\t", "FAIL ", "--- FAIL:", "(fail) ")):
                record("runner", "failed", line)
            elif re.search(r"\berror TS\d+:", line):
                record("tsc", "error", line)
            elif line.strip():
                unknown.append(line)
        unknown.extend(sorted(active))
        unknown.extend(sorted(tail))
    return {"exit": rc, "counts": counts, "failures": failures,
            "partial": bool(unknown or not counts or (rc and not failures)),
            "unknown_count": len(unknown), "sample": unknown[:3]}


def jobs(data, ci):
    rows = data["checks" if ci else "events"]
    latest, failures, transitions = {}, [], []
    for row in rows:
        key = str(row.get("id") or row["name"])
        if ci and key in latest:
            raise ValueError("ambiguous check ID")
        state = (row.get("conclusion") or row.get("status") or "unknown").lower()
        if latest.get(key) != state:
            transitions.append([key, state])
        latest[key] = state
        if state not in ("success", "passed", "running", "in_progress", "queued", "pending"):
            failures.append(row)
    result = {"transitions": transitions, "failures": failures,
              "partial": not latest or any(s not in ("success", "passed") for s in latest.values())
              or bool(data.get("truncated"))}
    if ci:
        result["unresolved"] = [t for t in data.get("threads", []) if not t.get("isResolved")]
        changes = delta({str(r.get("id") or r["name"]): r for r in rows},
                        data.get("previous"), "ci")
        result.update(changes)
    return result


def runner_input(raw, rc):
    try:
        log = json.loads(raw)
        if isinstance(log, dict) and "Action" in log:
            log = raw
    except ValueError:
        log = raw
    return {"exit": rc, "log": log}


def summarize_check(raw, rc):
    data = runner_input(raw, rc)
    log = data["log"]
    if isinstance(log, dict) and ("jobs" in log or "checks" in log):
        log = dict(log, checks=log.get("checks", log.get("jobs")))
        if log.get("total_count", 0) > len(log["checks"]):
            log["truncated"] = True
    elif isinstance(log, dict) and "status" in log and ("id" in log or "databaseId" in log):
        log = {"checks": [dict(log, id=log.get("id") or log.get("databaseId"))]}
    elif isinstance(log, list) and log and all(isinstance(r, dict) and
            ("conclusion" in r or "status" in r) and ("id" in r or "name" in r) for r in log):
        log = {"checks": log}
    else:
        return tests(data)
    report = jobs(log, True)
    report.pop("snapshot", None)
    report.pop("changes", None)
    report["exit"] = rc
    report["partial"] |= bool(rc or report["unresolved"])
    return report


def check(command):
    # Only the local CLI accepts argv. The MCP bridge cannot run a command.
    with tempfile.NamedTemporaryFile(prefix="cgrx-check-", suffix=".log", delete=False) as file:
        process = subprocess.run(command, stdout=file, stderr=subprocess.STDOUT)
        size = file.tell()
    path = Path(file.name)
    rc = process.returncode
    try:
        if size > 16 * 1024 * 1024:
            raise ValueError("inspect large log")
        report = summarize_check(path.read_text(errors="replace"), rc)
        if len(encode(report)) > 15000:
            raise ValueError("inspect large report")
    except (ValueError, KeyError, TypeError, AttributeError, RecursionError):
        report = {"exit": rc, "partial": True}
    if rc or report.get("partial") or report.get("failures") or os.getenv("CGRX_KEEP_LOG"):
        report["local_log"] = str(path)
    else:
        path.unlink()
    report["source_bytes"] = size
    payload = encode(report)
    print(payload)
    # Optional metadata only. Reporting failures must not alter the test exit.
    state = Path.home()/".local/state/cgrx-savings"
    try:
        if state.is_dir() and not state.is_symlink() and not state.stat().st_mode & 0o077:
            fd = os.open(state/"checks.jsonl", os.O_CREAT | os.O_APPEND | os.O_WRONLY | os.O_NOFOLLOW, 0o600)
            with os.fdopen(fd, "a") as out:
                print(encode(dict(event="tool_call", tool="check", timestamp_ms=time.time_ns()//1000000,
                                  ok=not rc, partial=report["partial"], source_bytes=size,
                                  returned_bytes=len(payload)+1)), file=out)
    except OSError:
        print("Check counters unavailable", file=sys.stderr)
    return rc if rc >= 0 else 128 - rc


def read_ranges(ranges):
    """Read bounded, tracked source only. Never follow a symlink component."""
    if not 1 <= len(ranges) <= 16:
        raise ValueError("expected 1..16 ranges")
    items = {}
    size = 0
    for r in ranges:
        name, first, last = r["path"], r["start"], r["end"]
        parts = name.split("/")
        if (type(first) is not int or type(last) is not int or not 1 <= first <= last
                or last-first >= 400 or any(not p or p.startswith(".") for p in parts)
                or Path(name).suffix.lower() not in {
                    ".py",".rs",".go",".ts",".tsx",".js",".jsx",".mjs",".cjs",".vue",
                    ".css",".html",".md",".sql",".swift",".kt",".java",".c",".h",".cpp",".sh"}
                or git("--literal-pathspecs", "ls-files", "-z", "--", name) != os.fsencode(name)+b"\0"):
            raise ValueError("invalid source range")
        fd = os.open(".", os.O_RDONLY | os.O_DIRECTORY)
        try:
            for i, part in enumerate(parts):
                flags = os.O_DIRECTORY if i < len(parts)-1 else os.O_NONBLOCK
                child = os.open(part, os.O_RDONLY | os.O_NOFOLLOW | flags, dir_fd=fd)
                os.close(fd)
                fd = child
            info = os.fstat(fd)
            if not stat.S_ISREG(info.st_mode) or info.st_size > 2**21 or info.st_nlink != 1:
                raise ValueError("unsupported file")
            with os.fdopen(fd, "rb", closefd=False) as src:
                raw = src.read(2**21+1)
            if len(raw) != info.st_size or b"\0" in raw:
                raise ValueError("invalid text")
            lines = raw.decode().splitlines(keepends=True)
            if first > len(lines):
                raise ValueError("start past EOF")
            excerpt = "".join(lines[first-1:last])
            size += len(excerpt.encode())
            if size > 512*1024:
                raise ValueError("narrow ranges")
            items[f"{name}:{first}-{min(last,len(lines))}"] = excerpt
        finally:
            os.close(fd)
    return items


def compact_git_view(report):
    """Keep the original numstat order and distinguish absent stats from zero."""
    pending = dict(report["changes"])
    rows = []
    for line in report.get("stat", "").splitlines():
        fields = line.split("\t")
        if len(fields) != 3 or fields[2] not in pending or fields[2].startswith('"'):
            return None
        added, deleted, path = fields
        rows.append([path, pending.pop(path), added, deleted])
    if not rows:
        return None
    rows.extend([path, status, None, None] for path, status in sorted(pending.items()))
    lines = [f"check_exit: {report['check_exit']}", f"total: {report['total']}",
             f"unchanged: {report['unchanged']}", f"head: {report['head']}"]
    if "diagnostics" in report:
        lines.append("diagnostics: " + encode(report["diagnostics"]))
    lines.append("changes: [path,status,added,deleted]")
    lines.extend(map(encode, rows))
    return "\n".join(lines)


def bridge(op):
    # Statically embedded by the multi-repository router. No executable input.
    data = json.load(sys.stdin)
    if op == "workspace_delta":
        report = workspace(data)
        if data.get("model_view") and data.get("compact"):
            report["_git_view"] = compact_git_view(report)
        elif data.get("model_view"):
            report["metrics"] = {"source_bytes": 2}
            view = workspace_view(report)
            if view.startswith("changes["):
                report["_toon"] = view
    elif op == "context_delta":
        items = read_ranges(data["ranges"]) if "ranges" in data else data["items"]
        report = delta(items, data.get("previous"), digest([os.getcwd(), data.get("scope")]))
        if "ranges" in data:
            report["_full"] = encode(items)
    elif op == "test_summary":
        report = tests(data)
    elif op in ("job_summary", "ci_summary"):
        report = jobs(data, op == "ci_summary")
    else:
        raise ValueError("unknown summary")
    print(encode(report))


def main():
    if sys.argv[1:3] == ["check", "--"] and len(sys.argv) > 3:
        return check(sys.argv[3:])
    if sys.argv[1:2] == ["--bridge"]:
        return bridge(sys.argv[2])
    parser = argparse.ArgumentParser(description=__doc__, epilog="check -- PROGRAM [ARGS...] runs a local test and preserves its exit.")
    parser.add_argument("operation", choices=["status", "batch", "search_bundle", "workspace_delta",
                                              "context_delta", "ci_summary", "test_summary", "job_summary"])
    parser.add_argument("--max-bytes", type=int, default=16000, help="overflow returns partial, exit 1")
    parser.add_argument("--stats", action="store_true", help="emit size and call counters on stderr")
    parser.add_argument("--model-view", action="store_true",
                        help="workspace_delta only: omit snapshot and render eligible tables in TOON")
    parser.add_argument("--follow", action="store_true", help="job_summary: consume JSON lines until watcher EOF")
    parser.add_argument("--exit-code", type=int, help="test_summary: read raw runner JSON or text with actual exit code")
    args = parser.parse_args()
    op = args.operation
    if args.model_view and op != "workspace_delta":
        parser.error("--model-view requires workspace_delta")
    if args.follow and op == "job_summary" and args.exit_code is None:
        data = {"events": (json.loads(line) for line in sys.stdin)}
    elif args.exit_code is not None and op == "test_summary" and not args.follow:
        data = runner_input(sys.stdin.read(), args.exit_code)
    elif args.follow or args.exit_code is not None:
        parser.error("input mode incompatible with operation")
    else:
        if op == "workspace_delta" and sys.stdin.isatty():
            data = {}
        else:
            raw = sys.stdin.read()
            data = {} if op == "workspace_delta" and not raw.strip() else json.loads(raw)
    if not isinstance(data, dict):
        raise ValueError("expected an object")
    if op in ("batch", "search_bundle", "workspace_delta"):
        os.chdir(os.fsdecode(git("rev-parse", "--show-toplevel").rstrip(b"\n")))
    if op == "status":
        report = compact(data)
    elif op in ("batch", "search_bundle"):
        report = batch(data, op == "search_bundle")
    elif op == "workspace_delta":
        report = workspace(data)
    elif op == "context_delta":
        report = delta(data["items"], data.get("previous"), digest([os.getcwd(), data.get("scope")]))
    elif op == "test_summary":
        report = tests(data)
    else:
        report = jobs(data, op == "ci_summary")
    failed = any(report.get(k) for k in ("errors", "exit", "failures", "partial", "check_exit", "unresolved"))
    metrics = report.setdefault("metrics", {})
    if args.follow:
        metrics["mode"] = "stream"
    else:
        metrics.setdefault("source_bytes", len(encode(data)))
    payload = workspace_view(report) if args.model_view else encode(report)
    if len(payload) + 1 > args.max_bytes:
        payload = encode({"partial": True, "required_bytes": len(payload) + 1,
                          "action": "narrow input or raise --max-bytes; retain original evidence"})
        failed = True
    if args.stats:
        print(encode(dict(metrics, returned_bytes=len(payload) + 1, operation=op, attention=failed)),
              file=sys.stderr)
    print(payload)
    return int(failed)


if __name__ == "__main__":
    try:
        sys.exit(main())
    except InvalidRead as error:
        print(encode({"error": str(error), "partial": True}), file=sys.stderr)
        sys.exit(2)
    except (OSError, ValueError, TypeError, KeyError, AttributeError, subprocess.SubprocessError) as error:
        print(encode({"error": type(error).__name__, "partial": True}), file=sys.stderr)
        sys.exit(2)
