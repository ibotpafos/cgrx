"""Collect only per-response token counts from an isolated Codex evaluation."""

import argparse
from collections import Counter
import gzip
import hashlib
import io
import json
import os
from pathlib import Path
import secrets
import shlex
import shutil
import subprocess
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, HTTPServer


FIELDS = {
    "input_tokens": "input_token_count",
    "cached_input_tokens": "cached_token_count",
    "output_tokens": "output_token_count",
}
MAX_EXPORT_BYTES = 4 * 1024 * 1024


def startup_overrides(cache_label):
    return [
        "skills.include_instructions=false",
        "developer_instructions=" + json.dumps(
            f"CGRX evaluation cache cohort {cache_label}. Keep this label out of your answer."
        ),
    ]


def codex_command(codex, overrides, compact_start=False):
    command = [codex]
    for override in overrides:
        command.extend(["-c", override])
    if compact_start:
        command.extend(["--enable", "omit_tool_namespace_descriptions"])
    return command


def measure_startup(snapshot, count_tokens):
    parts = []
    protected = {"tool_schemas": [], "project_context": []}
    for item in snapshot:
        if item.get("type") == "additional_tools":
            kind = "tool_schemas"
            body = json.dumps(item["tools"], ensure_ascii=False, separators=(",", ":"))
        elif item.get("type") == "message":
            body = "".join(part.get("text", "") for part in item.get("content", []))
            if item.get("role") == "developer":
                kind = "environment_instructions" if "<permissions instructions>" in body else "developer_instructions"
            elif body.startswith("# AGENTS.md instructions"):
                kind = "project_context"
            elif item.get("role") == "user":
                kind = "user_task"
            else:
                kind = "other"
        else:
            raise ValueError(f"unrecognized startup snapshot item: {item.get('type')}")
        if kind in protected:
            protected[kind].append(body)
        parts.append((kind, body))
    counts = count_tokens([body for _, body in parts])
    if len(parts) != len(counts):
        raise ValueError("startup tokenizer returned an unexpected number of counts")
    buckets = Counter()
    for (kind, _), tokens in zip(parts, counts):
        buckets[kind] += tokens
    return {
        "buckets": dict(buckets),
        "estimated_tokens": sum(counts),
        "preserved_content_sha256": {
            kind: hashlib.sha256(json.dumps(bodies, ensure_ascii=False).encode()).hexdigest()
            for kind, bodies in protected.items()
        },
    }


def inspect_startup(codex, overrides, prompt, tokenizer, compact_start):
    snapshot = subprocess.run(
        [*codex_command(codex, overrides, compact_start), "debug", "prompt-input", "--",
         prompt.read_text(encoding="utf-8")],
        capture_output=True, timeout=30,
    )
    if snapshot.returncode:
        raise SystemExit(f"Codex startup inspection failed with exit {snapshot.returncode}")

    def count_tokens(items):
        data = "".join(json.dumps(item, ensure_ascii=False) + "\n" for item in items)
        result = subprocess.run(
            [str(tokenizer.resolve()), "count-text"], input=data, text=True,
            capture_output=True, check=True, timeout=10,
        )
        return [int(line) for line in result.stdout.splitlines()]

    return measure_startup(json.loads(snapshot.stdout), count_tokens)


def completed_requests(payload):
    rows = []
    for resource in payload.get("resourceLogs", []):
        for scope in resource.get("scopeLogs", []):
            for record in scope.get("logRecords", []):
                attributes = {
                    item["key"]: item["value"].get("intValue", item["value"].get("stringValue"))
                    for item in record.get("attributes", [])
                }
                if attributes.get("event.name") != "codex.sse_event" or attributes.get(
                    "event.kind"
                ) != "response.completed":
                    continue
                try:
                    row = {name: int(attributes[field]) for name, field in FIELDS.items()}
                    row["timestamp_ns"] = int(
                        record.get("timeUnixNano") or record.get("observedTimeUnixNano") or 0
                    )
                except (KeyError, TypeError, ValueError):
                    continue
                if min(row.values()) < 0 or row["cached_input_tokens"] > row["input_tokens"]:
                    continue
                rows.append(row)
    return rows


def reconcile(rows, usage):
    ordered = sorted(rows, key=lambda row: row["timestamp_ns"])
    precise_times = bool(rows) and all(row["timestamp_ns"] > 0 for row in rows) and (
        len({row["timestamp_ns"] for row in rows}) == len(rows)
    )
    requests = []
    for number, row in enumerate(ordered, 1):
        requests.append({
            "request": number,
            "completed_ms": (
                round((row["timestamp_ns"] - ordered[0]["timestamp_ns"]) / 1e6, 3)
                if precise_times else None
            ),
            **{name: row[name] for name in FIELDS},
            "uncached_input_tokens": row["input_tokens"] - row["cached_input_tokens"],
        })
    totals = {name: sum(row[name] for row in rows) for name in FIELDS}
    complete = bool(rows) and all(totals[name] == usage.get(name) for name in FIELDS)
    return {
        "status": "complete" if complete else "incomplete",
        "requests": requests,
        "observed_totals": totals,
        "turn_usage": usage,
    }


def collector():
    rows = []
    route = "/" + secrets.token_urlsafe(24) + "/v1/logs"

    class Receiver(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_POST(self):
            if self.path != route:
                self.send_error(404)
                return
            try:
                length = int(self.headers["Content-Length"])
                if not 0 <= length <= MAX_EXPORT_BYTES:
                    raise ValueError("invalid length")
                data = self.rfile.read(length)
                if self.headers.get("Content-Encoding") == "gzip":
                    with gzip.GzipFile(fileobj=io.BytesIO(data)) as stream:
                        data = stream.read(MAX_EXPORT_BYTES + 1)
                    if len(data) > MAX_EXPORT_BYTES:
                        raise ValueError("export is too large")
                sanitized = completed_requests(json.loads(data))
            except (KeyError, TypeError, ValueError, OSError, AttributeError):
                self.send_error(400)
                return
            rows.extend(sanitized)
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            self.wfile.write(b"{}")

    server = HTTPServer(("127.0.0.1", 0), Receiver)
    return server, f"http://127.0.0.1:{server.server_port}{route}", rows


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--runner", type=Path)
    parser.add_argument("--key")
    parser.add_argument("--prompt", required=True, type=Path)
    parser.add_argument("--cache-label", required=True)
    parser.add_argument("--compact-start", action="store_true")
    parser.add_argument("--inspect-startup", action="store_true")
    parser.add_argument("--tokenizer", type=Path)
    args = parser.parse_args()
    codex = shutil.which("codex")
    if not codex:
        parser.error("codex is not on PATH")
    if not args.cache_label.isascii() or not 1 <= len(args.cache_label) <= 120:
        parser.error("cache label must be 1–120 ASCII characters")
    overrides = startup_overrides(args.cache_label)
    if args.inspect_startup:
        if args.tokenizer is None:
            parser.error("--inspect-startup requires --tokenizer")
        startup = inspect_startup(codex, overrides, args.prompt, args.tokenizer, args.compact_start)
        print(json.dumps(startup, indent=2))
        return 0
    if args.runner is None or args.key is None:
        parser.error("evaluation requires --runner and --key")

    server, endpoint, rows = collector()
    listener = threading.Thread(target=server.serve_forever)
    listener.start()
    started = time.monotonic()
    try:
        with tempfile.TemporaryDirectory(prefix="cgrx-skill-eval-") as directory:
            overrides.extend([
                'otel.exporter={otlp-http={endpoint=' + json.dumps(endpoint) + ',protocol="json"}}',
                'otel.metrics_exporter="none"',
                'otel.trace_exporter="none"',
                "otel.log_user_prompt=false",
                "otel.log_agent_responses=false",
            ])
            command = codex_command(codex, overrides, args.compact_start)
            wrapper = Path(directory) / "codex"
            wrapper.write_text("#!/bin/sh\nexec " + shlex.join(command) + ' "$@"\n', encoding="utf-8")
            wrapper.chmod(0o700)
            env = dict(os.environ, PATH=directory + os.pathsep + os.environ.get("PATH", ""))
            for key in ("NO_PROXY", "no_proxy"):
                env[key] = ",".join(filter(None, (env.get(key), "127.0.0.1")))
            with args.prompt.open("rb") as prompt:
                process = subprocess.run(
                    [str(args.runner.resolve()), args.key],
                    stdin=prompt,
                    env=env,
                    capture_output=True,
                    timeout=240,
                )
    finally:
        server.shutdown()
        listener.join()
        server.server_close()

    events = [json.loads(line) for line in process.stdout.splitlines() if line.startswith(b"{")]
    usage = next((event["usage"] for event in reversed(events)
                  if event.get("type") == "turn.completed"), {})
    report = reconcile(rows, usage)
    items = [event["item"] for event in events if event.get("type") == "item.completed"]
    report.update({
        "wall_seconds": round(time.monotonic() - started, 2),
        "runner_exit": process.returncode,
        "command_calls": sum(item["type"] == "command_execution" for item in items),
        "tool_calls": sum(item["type"] == "tool_call" for item in items),
        "final_answer": next((item["text"] for item in reversed(items)
                             if item["type"] == "agent_message"), None),
    })
    print(json.dumps(report, ensure_ascii=False, indent=2))
    return process.returncode or int(report["status"] != "complete")


if __name__ == "__main__":
    raise SystemExit(main())
