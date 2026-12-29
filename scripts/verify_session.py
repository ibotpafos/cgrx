"""Keep a private CGRX Core alive across sandboxed verification requests."""
import argparse
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


def remap(config, source, copy):
    if str(source) not in config:
        raise ValueError("missing checks for this exact worktree")
    return {str(copy): config[str(source)]}


def inputs(source, names):
    files = {}
    for name in names:
        path = Path(name)
        target = source / path
        if (path.is_absolute() or ".." in path.parts or ".git" in path.parts
                or target.resolve() != target or not target.is_file()
                or target.stat().st_size > 2_097_152):
            raise ValueError("expected a regular worktree file")
        data = target.read_bytes()
        if len(data) > 2_097_152:
            raise ValueError("input grew during verification")
        files[name] = data
    return files


def revision(source):
    return subprocess.check_output(
        ["git", "-C", str(source), "rev-parse", "--verify", "HEAD"], text=True
    ).strip()


def serve(binary, source, targets, requests):
    """The owner chooses targets, runners and root. Clients only select preview or run."""
    source = source.resolve(strict=True)
    if not isinstance(targets, list) or not 1 <= len(targets) <= 8:
        raise ValueError("expected one to eight targets")
    with tempfile.TemporaryDirectory(prefix="cgrx-verify-") as directory:
        private = Path(directory).resolve()
        copy = private / "snapshot"
        env = os.environ | {"CGRX_MCP_MODE": "classic",
                            "CGRX_RESOURCE_DIR": str(private / "resources"),
                            "TMPDIR": str(private), "CGRX_QUALITY_TOOLS": "1"}
        names = set()
        for key in ("CGRX_QUALITY_CHECKS", "CGRX_INDEPENDENT_CHECKS"):
            config = remap(json.loads(env[key]), source, copy)
            env[key] = json.dumps(config)
            for target in targets:
                names.update(config[str(copy)][target["path"]]["files"])
        head = revision(source)
        subprocess.run(["git", "clone", "--quiet", "--no-hardlinks", "--local",
                        str(source), str(copy)], check=True, env=env)
        if revision(copy) != head:
            raise ValueError("HEAD changed while opening the verification session")
        with subprocess.Popen([binary, "serve", "--multi-repo", "--toolset", "full"],
                              stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                              text=True, env=env, cwd=copy) as core:
            for number, action in enumerate(requests, 1):
                if action not in ("preview", "run"):
                    raise ValueError("unknown verification action")
                if revision(source) != head:
                    raise ValueError("HEAD changed; restart verification")
                current = inputs(source, names)
                for name, data in current.items():
                    path = copy / name
                    if path.resolve() != path or (path.exists() and not path.is_file()):
                        raise ValueError("unsafe snapshot path")
                    if not path.exists() or path.read_bytes() != data:
                        path.parent.mkdir(parents=True, exist_ok=True)
                        path.write_bytes(data)
                args = dict(repo=str(copy), targets=targets, run=action == "run")
                frame = dict(jsonrpc="2.0", id=number, method="tools/call",
                             params=dict(name="verify_change", arguments=args))
                print(json.dumps(frame), file=core.stdin, flush=True)
                reply = json.loads(core.stdout.readline())
                if (reply.get("id") != number or "error" in reply
                        or reply.get("result", {}).get("isError")):
                    raise RuntimeError("Core rejected the verification batch")
                if revision(source) != head or inputs(source, names) != current:
                    raise ValueError("source changed during verification; discard results")
                yield reply["result"]["structuredContent"]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--repo", type=Path, required=True)
    parser.add_argument("--targets", type=Path, required=True)
    args = parser.parse_args()
    targets = json.loads(args.targets.read_text())
    for reply in serve(args.binary.resolve(strict=True), args.repo, targets,
                       (line.strip() for line in sys.stdin)):
        print(json.dumps(reply, separators=(",", ":")), flush=True)


if __name__ == "__main__":
    main()
