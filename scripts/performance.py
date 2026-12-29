"""Local performance measurement and aggregate reports."""
import argparse
from collections import defaultdict
import json
import math
import os
from pathlib import Path
import pstats
import signal
import subprocess
import sys
import tempfile
import time
from urllib.parse import unquote, urlsplit


class InputError(ValueError):
    """An error message safe to print without echoing input."""


class Parser(argparse.ArgumentParser):
    def error(self, message):
        super().error("invalid arguments (see --help)")


def nonnegative(value):
    if type(value) not in (int, float) or value < 0 or not math.isfinite(value):
        raise InputError("expected finite nonnegative numbers")
    return value


def read_json(path):
    return json.loads(Path(path).read_text(encoding="utf-8"))


def tree_rss(root, timeout):
    try:
        snapshot = subprocess.run(
            ["ps", "-axo", "pid=,ppid=,pgid=,rss="], capture_output=True,
            check=True, timeout=min(0.25, timeout), encoding="ascii",
        )
        rows = [tuple(map(int, row.split())) for row in snapshot.stdout.splitlines() if row.strip()]
    except (OSError, ValueError, subprocess.SubprocessError):
        return None
    children = defaultdict(list)
    members = {root}
    for pid, parent, group, _ in rows:
        children[parent].append(pid)
        if group == root:
            members.add(pid)
    pending = list(members)
    while pending:
        for child in children[pending.pop()]:
            if child not in members:
                members.add(child)
                pending.append(child)
    rss = [rss for pid, _, _, rss in rows if pid in members and rss > 0]
    return len(rss), 1024 * sum(rss)


def measure(command, timeout, cwd=None, *, cleanup_group=False):
    if not hasattr(os, "wait4") or sys.platform not in ("darwin", "linux"):
        raise InputError("command measurement requires macOS or Linux")
    if not nonnegative(timeout):
        raise InputError("timeout must be positive")

    start = time.monotonic()
    child = subprocess.Popen(
        command, cwd=cwd, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL, start_new_session=True,
    )
    pid = 0
    timed_out = False
    samples = max_processes = peak_tree_rss = 0
    next_sample = start
    try:
        while True:
            pid, status, usage = os.wait4(child.pid, os.WNOHANG)
            if pid:
                break
            now = time.monotonic()
            remaining = start + timeout - now
            if remaining <= 0:
                timed_out = True
                break
            if now >= next_sample:
                snapshot = tree_rss(child.pid, remaining)
                if snapshot is not None and snapshot[0]:
                    count, rss = snapshot
                    samples += 1
                    max_processes = max(max_processes, count)
                    peak_tree_rss = max(peak_tree_rss, rss)
                next_sample = now + 0.05
            else:
                time.sleep(min(0.01, remaining))
    finally:
        if not pid or cleanup_group:
            try:
                os.killpg(child.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
        if not pid:
            _, status, usage = os.wait4(child.pid, 0)
        child.returncode = os.waitstatus_to_exitcode(status)

    return {
        "exit_code": child.returncode,
        "timed_out": timed_out,
        "process_tree": {"samples": samples, "max_processes": max_processes},
        "metrics": {
            **({"peak_tree_rss_bytes": peak_tree_rss} if samples else {}),
            "wall_ms": (time.monotonic() - start) * 1000,
            "cpu_ms": (usage.ru_utime + usage.ru_stime) * 1000,
            "peak_rss_bytes": usage.ru_maxrss * (1 if sys.platform == "darwin" else 1024),
        },
    }


def profile_entry(args, root):
    if args.entry:
        names = [args.entry]
    else:
        names = ["__main__.py", "main.py"]
        manifest = root / "package.json"
        if manifest.is_file():
            main = read_json(manifest).get("main")
            if isinstance(main, str) and main:
                names.append(main)
        names.extend(("main.js", "index.js", "main.mjs", "index.mjs", "main.cjs", "index.cjs"))
    for name in names:
        path = (root / name).resolve()
        if path.is_relative_to(root) and path.is_file():
            if path.suffix == ".py":
                return "python", path
            if path.suffix in (".js", ".mjs", ".cjs"):
                return "node", path
    raise InputError("no supported entry point found inside the project; use --entry")


def hotspot_location(root, path, function, line, include_labels):
    source = Path(path) if path else None
    local = bool(source and source.is_absolute() and source.is_relative_to(root))
    location = {"scope": "project" if local else "runtime"}
    if local and include_labels:
        location.update(path=source.relative_to(root).as_posix(), function=function, line=line)
    return location


def profile(args):
    if not args.allow_command or (args.command and args.command[0] != "--"):
        raise InputError("profile requires --allow-command; put application arguments after --")
    root = Path(args.project).resolve()
    runtime, entry = profile_entry(args, root)
    with tempfile.TemporaryDirectory() as directory:
        output = Path(directory) / "profile"
        if runtime == "python":
            command = [sys.executable, "-B", "-m", "cProfile", "-o", str(output), str(entry)]
        else:
            command = ["node", "--cpu-prof", "--cpu-prof-dir=" + directory,
                       "--cpu-prof-name=" + output.name, str(entry)]
        report = measure([*command, *args.command[1:]], args.timeout, cwd=root, cleanup_group=True)
        rows = []
        if output.is_file() and runtime == "python":
            for (file, line, name), (_, calls, own_time, cumulative, _) in pstats.Stats(str(output)).stats.items():
                location = hotspot_location(root, file, name, line, args.include_labels)
                rows.append(dict(location, calls=calls, self_ms=own_time * 1000,
                                 cumulative_ms=cumulative * 1000))
            key = "self_ms"
        else:
            key = "samples"
            if output.is_file():
                for node in read_json(output)["nodes"]:
                    if not node.get("hitCount"):
                        continue
                    frame = node["callFrame"]
                    url = urlsplit(frame["url"])
                    file = unquote(url.path) if url.scheme == "file" and not url.netloc else ""
                    location = hotspot_location(root, file, frame["functionName"],
                                                frame["lineNumber"] + 1, args.include_labels)
                    rows.append(dict(location, samples=node["hitCount"]))
    ranked = sorted(rows, key=lambda row: row[key], reverse=True)
    report.update(runtime=runtime, profile_available=bool(rows),
                  hotspots=ranked[:10],
                  project_hotspots=[row for row in ranked if row["scope"] == "project"][:10])
    return report


def react_evidence(records):
    previous = {}
    compared = 0
    candidates = []
    for record in records:
        identity = record.get("id")
        fingerprint = record.get("inputFingerprint")
        if not isinstance(identity, str) or not identity:
            continue
        if not isinstance(fingerprint, str) or not fingerprint:
            previous.pop(identity, None)
            continue
        if record.get("phase") == "update" and identity in previous:
            compared += 1
            if previous[identity] == fingerprint:
                candidates.append(nonnegative(record["actualDuration"]))
        previous[identity] = fingerprint
    return {"compared_updates": compared, "candidates": len(candidates)}, math.fsum(candidates)


def timings(values):
    samples = [nonnegative(value) for value in values]
    if not samples:
        raise InputError("no timing samples found")
    return {
        "samples": len(samples),
        "metrics": {"total_ms": math.fsum(samples), "max_ms": max(samples)},
    }


def summarize(args):
    kind = args.kind
    if kind == "bundle":
        paths = [Path(path) for path in args.paths]
        if not all(path.is_file() for path in paths):
            raise InputError("bundle inputs must be regular files")
        sizes = [path.stat().st_size for path in paths]
        return {
            "samples": len(sizes),
            "metrics": {"total_bytes": sum(sizes), "max_bytes": max(sizes)},
        }
    data = read_json(args.path)
    if kind == "har":
        return timings(entry["time"] for entry in data["log"]["entries"])
    if kind == "react":
        if isinstance(data, dict):
            return timings(
                commit["duration"]
                for root in data["dataForRoots"] for commit in root["commitData"]
            )
        report = timings(sample["actualDuration"] for sample in data)
        evidence, duration = react_evidence(data)
        report["render_evidence"] = evidence
        if evidence["compared_updates"]:
            report["metrics"]["candidate_render_ms"] = duration
        return report
    return timings(sample["duration_ms"] for sample in data)


def compare(args, report):
    baseline = read_json(args.baseline)
    if (baseline["version"] != report["version"]
            or baseline["kind"] != report["kind"]
            or baseline.get("timed_out")
            or baseline.get("exit_code", 0) != 0
            or baseline["metrics"].keys() != report["metrics"].keys()):
        raise InputError("baseline must be a successful report of the same kind and version")
    if args.kind == "profile" and report["runtime"] != baseline.get("runtime"):
        raise InputError("profile baseline must use the same runtime")
    regressions = []
    for metric, current in report["metrics"].items():
        if metric in ("peak_tree_rss_bytes", "candidate_render_ms") and metric not in baseline["metrics"]:
            continue
        previous = nonnegative(baseline["metrics"][metric])
        if current > previous * (1 + args.threshold / 100):
            regressions.append(metric)
    return regressions


def main():
    parser = Parser(prog="cgrx perf")
    commands = parser.add_subparsers(dest="kind", required=True)
    for kind in ("run", "profile", "react", "har", "bundle", "sql"):
        command = commands.add_parser(kind)
        command.add_argument("--baseline", help="compare against a prior JSON report")
        command.add_argument("--threshold", type=float, default=10,
                             help="allowed percentage increase (default: 10)")
        if kind in ("run", "profile"):
            if kind == "profile":
                command.add_argument("--project", default=".")
                command.add_argument("--entry", help="script path relative to the project")
                command.add_argument("--include-labels", action="store_true")
            command.add_argument("--allow-command", action="store_true")
            command.add_argument("--timeout", type=float, default=30, help="seconds")
            command.add_argument("command", nargs=argparse.REMAINDER)
        elif kind == "bundle":
            command.add_argument("paths", nargs="+")
        else:
            command.add_argument("path")

    args = parser.parse_args()
    try:
        nonnegative(args.threshold)
        report = {"version": 1, "kind": args.kind}
        if args.kind == "run":
            if not args.allow_command or len(args.command) < 2 or args.command[0] != "--":
                raise InputError("run requires --allow-command and a command after --")
            report.update(measure(args.command[1:], args.timeout))
        elif args.kind == "profile":
            report.update(profile(args))
        else:
            report.update(summarize(args))
        status = 124 if report.get("timed_out") else int(bool(report.get("exit_code")))
        if args.baseline and not status:
            report["regressions"] = compare(args, report)
            if report["regressions"]:
                status = 3
        print(json.dumps(report, allow_nan=False, sort_keys=True))
    except InputError as error:
        print(f"cgrx perf: {error}", file=sys.stderr)
        return 2
    except (OSError, ValueError, TypeError, KeyError, AttributeError, OverflowError):
        print("cgrx perf: could not read input, validate the report, or run the command",
              file=sys.stderr)
        return 2
    return status


if __name__ == "__main__":
    sys.exit(main())
