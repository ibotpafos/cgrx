"""Private, dependency-keyed research findings for a Git repository."""

import argparse
from contextlib import contextmanager
import fcntl
import hashlib
import json
import os
import re
import secrets
from pathlib import Path
import stat
import subprocess
import sys
import time

MAX_PAYLOAD = 16 * 1024
MAX_ENTRIES = 64
MAX_STORAGE = 2 * MAX_ENTRIES * MAX_PAYLOAD + 16384
MAX_DEPENDENCY = 16 * 1024 * 1024
TTL = 24 * 60 * 60
NOFOLLOW = os.O_NOFOLLOW
DIRECTORY = os.O_RDONLY | os.O_DIRECTORY | NOFOLLOW


def git(*args):
    return subprocess.check_output(
        ["git", "rev-parse", *args], stderr=subprocess.DEVNULL, timeout=10,
    ).removesuffix(b"\n")


def digest_dependency(root, parts):
    with open_directory(root, parts[:-1]) as parent:
        fd = os.open(parts[-1], os.O_RDONLY | NOFOLLOW | os.O_NONBLOCK, dir_fd=parent)
        with os.fdopen(fd, "rb") as source:
            before = os.fstat(source.fileno())
            if not stat.S_ISREG(before.st_mode) or before.st_size > MAX_DEPENDENCY:
                raise ValueError("dependencies must be regular files of at most 16 MiB")
            content = source.read(MAX_DEPENDENCY + 1)
            after = os.fstat(source.fileno())
            if len(content) != before.st_size or (
                before.st_mtime_ns, before.st_ctime_ns, before.st_size
            ) != (after.st_mtime_ns, after.st_ctime_ns, after.st_size):
                raise ValueError("dependency changed during fingerprinting")
    return hashlib.sha256(content).hexdigest()


@contextmanager
def open_directory(root, parts=()):
    fd = os.open(root, DIRECTORY)
    try:
        for part in parts:
            child = os.open(part, DIRECTORY, dir_fd=fd)
            os.close(fd)
            fd = child
        yield fd
    finally:
        os.close(fd)


def fingerprint(root, key, paths):
    if not key.strip() or len(key.encode()) > 256 or len(paths) > 32:
        raise ValueError("use a non-empty key up to 256 bytes and at most 32 dependencies")
    dependencies = {}
    revision = git("--verify", "HEAD")
    tree = git("--verify", revision.decode("ascii") + "^{tree}")
    for value in paths:
        path = Path(value)
        if path.is_absolute() or not path.parts or ".." in path.parts or ".git" in path.parts:
            raise ValueError("dependencies must be worktree-relative paths without '..' or '.git'")
        name = path.as_posix()
        if name not in dependencies:
            dependencies[name] = digest_dependency(root, path.parts)
    if revision != git("--verify", "HEAD"):
        raise ValueError("Git HEAD changed during fingerprinting")
    identity = [key, revision.decode("ascii"), tree.decode("ascii"), sorted(dependencies.items())]
    return hashlib.sha256(json.dumps(identity).encode()).hexdigest()


def findings(data):
    if len(data) > MAX_PAYLOAD:
        raise ValueError("findings exceed 16 KiB")
    obj = json.loads(data.decode("utf-8"))
    if not isinstance(obj, dict):
        raise ValueError("findings must be a JSON object")
    result = json.dumps(obj, separators=(",", ":"), allow_nan=False)
    if len(result) > MAX_PAYLOAD:
        raise ValueError("serialized findings exceed 16 KiB")
    return result


def require_private(fd, kind, mode):
    info = os.fstat(fd)
    if not kind(info.st_mode) or info.st_uid != os.getuid() or stat.S_IMODE(info.st_mode) != mode:
        raise ValueError("research cache must be private and owned by the current user")
    if kind is stat.S_ISREG and info.st_nlink != 1:
        raise ValueError("research cache files must not have hard links")


@contextmanager
def locked_cache(common):
    with open_directory(common) as parent:
        try:
            os.mkdir("cgrx-research-v1", 0o700, dir_fd=parent)
        except FileExistsError:
            pass
        cache = os.open("cgrx-research-v1", DIRECTORY, dir_fd=parent)
        try:
            require_private(cache, stat.S_ISDIR, 0o700)
            flags = os.O_RDWR | NOFOLLOW | os.O_NONBLOCK
            try:
                lock = os.open("lock", flags | os.O_CREAT | os.O_EXCL, 0o600, dir_fd=cache)
            except FileExistsError:
                lock = os.open("lock", flags, dir_fd=cache)
            try:
                require_private(lock, stat.S_ISREG, 0o600)
                fcntl.flock(lock, fcntl.LOCK_EX)
                yield cache
            finally:
                os.close(lock)
        finally:
            os.close(cache)


def read_state(cache, name, missing=None, recover=False):
    try:
        fd = os.open(name, os.O_RDONLY | NOFOLLOW | os.O_NONBLOCK, dir_fd=cache)
    except FileNotFoundError:
        return missing
    with os.fdopen(fd, "rb") as source:
        require_private(source.fileno(), stat.S_ISREG, 0o600)
        data = source.read(MAX_STORAGE + 1)
    if len(data) > MAX_STORAGE:
        if recover:
            return missing
        raise ValueError("state exceeds the storage limit")
    try:
        return json.loads(data)
    except (json.JSONDecodeError, UnicodeDecodeError, RecursionError):
        if recover:
            return missing
        raise


def read_entries(cache, now):
    entries = read_state(cache, "entries.json", recover=True)
    if not isinstance(entries, dict) or len(entries) > MAX_ENTRIES:
        return {}
    return {
        key: entry for key, entry in entries.items()
        if len(key) == 64 and isinstance(entry, list) and len(entry) == 2
        and type(entry[0]) in (int, float) and 0 <= now - entry[0] < TTL
        and isinstance(entry[1], str) and len(entry[1]) <= MAX_PAYLOAD
    }


def write_state(cache, name, value):
    data = json.dumps(value, separators=(",", ":"), allow_nan=False)
    if len(data) > MAX_STORAGE:
        raise ValueError("state exceeds the storage limit")
    temp = name + ".tmp"
    try:
        os.unlink(temp, dir_fd=cache)
    except FileNotFoundError:
        pass
    fd = os.open(temp, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600, dir_fd=cache)
    with os.fdopen(fd, "w", encoding="ascii") as output:
        output.write(data)
        output.flush()
        os.fsync(output.fileno())
    os.replace(temp, name, src_dir_fd=cache, dst_dir_fd=cache)


def identifier(value, chars=128):
    if not isinstance(value, str) or not value.strip() or len(value) > chars or any(
        ord(char) < 32 for char in value
    ):
        raise ValueError("expected a short nonempty identifier")
    return value


def count(value, minimum=0, maximum=2**53-1):
    if type(value) is not int or not minimum <= value <= maximum:
        raise ValueError(f"expected an integer between {minimum} and {maximum}")
    return value


def objects(value, limit):
    if not isinstance(value, list) or not 1 <= len(value) <= limit or not all(
        isinstance(row, dict) for row in value
    ):
        raise ValueError(f"expected 1 to {limit} objects")
    rows = {identifier(row.get("id")): row for row in value}
    if len(rows) != len(value):
        raise ValueError("duplicate IDs")
    return rows


def symbol_keys(values):
    if not isinstance(values, list) or len(values) > 16:
        raise ValueError("expected up to 16 [path, symbol] pairs")
    keys = set()
    for pair in values:
        if not isinstance(pair, list) or len(pair) != 2:
            raise ValueError("expected [path, symbol]")
        path, symbol = (identifier(value,1024) for value in pair)
        if path.startswith("/") or set(path.split("/")) & {"", ".", "..", ".git"}:
            raise ValueError("expected a canonical worktree-relative symbol path")
        keys.add((path,symbol))
    return sorted(map(list, keys))


def charge(task, worker, tokens, measured):
    usage = task["usage"].setdefault(worker, {"charged":0,"measured":0,"unreported":0})
    usage["charged"] += tokens
    if measured:
        usage["measured"] += tokens
    else:
        usage["unreported"] += 1


def assign(tasks, task, request, now):
    budget = count(request.get("budget"),1)
    ttl = count(request.get("leaseSeconds",120),1,900)
    workers = {key: count(row.get("budget"),1)
               for key, row in objects(request.get("workers"),16).items()}
    jobs = {key: {"tokens":count(row.get("tokens"),1),
                  "symbols":symbol_keys(row.get("symbols",[]))}
            for key, row in objects(request.get("jobs"),64).items()}
    active = task["active"]
    usage = task["usage"]
    done = task["done"]
    expired = task["expired"]
    if len(set(jobs) | set(active) | set(done) | set(expired)) > 128:
        raise ValueError("too many jobs for one task")
    reserved = {tuple(symbol) for other in tasks.values() for lease in other["active"].values()
                for symbol in lease["symbols"]}
    spent = sum(row["charged"] for row in usage.values())
    load = {worker: usage.get(worker,{}).get("charged",0) for worker in workers}
    available = budget - spent
    for lease in active.values():
        available -= lease["tokens"]
        if lease["worker"] in load:
            load[lease["worker"]] += lease["tokens"]
    assigned, pending = [], []
    for job, spec in sorted(jobs.items(),key=lambda item: -item[1]["tokens"]):
        previous = expired.get(job)
        existing = active.get(job) or done.get(job) or previous
        if existing and any(existing[key]!=value for key,value in spec.items()):
            raise ValueError("job definition changed")
        if job in active or job in done:
            continue
        tokens = spec["tokens"]
        symbols = set(map(tuple,spec["symbols"]))
        eligible = [worker for worker in workers if workers[worker]-load[worker]>=tokens]
        if not eligible or tokens>available or reserved & symbols:
            pending.append(job)
            continue
        prior_worker = previous and previous["worker"]
        worker = min(eligible,key=lambda key: (key==prior_worker,(load[key]+tokens)/workers[key],key))
        expired.pop(job,None)
        lease = {"worker":worker,"lease":secrets.token_urlsafe(18),"expiresAt":now+ttl,**spec}
        active[job] = lease
        assigned.append({"job":job,**lease})
        load[worker] += tokens
        available -= tokens
        reserved.update(symbols)
    return {"assigned":assigned,"pending":pending,"usedTokens":sum(row["measured"] for row in usage.values()),
            "chargedTokens":spent,"unreportedAttempts":sum(row["unreported"] for row in usage.values()),
            "availableTokens":max(0,available)}


def coordinate(cache, key, request, now):
    key = identifier(key)
    name = "coordination.json"
    storage = read_state(cache, name, missing={"version":1,"tasks":{}})
    if not isinstance(storage,dict) or storage.get("version")!=1 or not isinstance(storage.get("tasks"),dict):
        raise ValueError("invalid coordination state")
    tasks = storage["tasks"]
    for task_key, task in list(tasks.items()):
        for job, lease in list(task["active"].items()):
            if lease["expiresAt"]<=now:
                charge(task,lease["worker"],lease["tokens"],False)
                task["expired"][job] = {field:lease[field] for field in ("worker","tokens","symbols")}
                del task["active"][job]
        if not task["active"] and now-task["touched"]>=TTL:
            del tasks[task_key]

    op = request.get("op")
    if op=="assign":
        if key not in tasks and len(tasks)>=64:
            raise ValueError("too many coordination tasks")
        task = tasks.setdefault(key,{"active":{},"done":{},"expired":{},"usage":{},"touched":now})
        result = assign(tasks,task,request,now)
    elif op in ("renew","finish"):
        job = identifier(request.get("job"))
        task = tasks.get(key)
        lease = task and task["active"].get(job)
        if not lease or lease["worker"]!=request.get("worker") or lease["lease"]!=request.get("lease"):
            return 1
        if op=="renew":
            lease["expiresAt"] = now+count(request.get("leaseSeconds",120),1,900)
            result = {"expiresAt":lease["expiresAt"]}
        else:
            measured = "tokens" in request
            charged = count(request["tokens"]) if measured else lease["tokens"]
            charge(task,lease["worker"],charged,measured)
            task["done"][job] = {field:lease[field] for field in ("tokens","symbols")}
            del task["active"][job]
            result = {"finished":job}
    else:
        raise ValueError("expected assign, renew or finish")
    task["touched"] = now
    write_state(cache,name,storage)
    print(json.dumps(result,separators=(",",":")))
    return 0


def main():
    parser = argparse.ArgumentParser(prog="cgrx research", description=__doc__)
    parser.add_argument("action", choices=("get", "put", "stamp", "coordinate"))
    parser.add_argument("key")
    parser.add_argument("--paths", nargs="+", metavar="FILE")
    parser.add_argument("--expect", metavar="STAMP")
    args = parser.parse_args()
    try:
        common = os.fsdecode(git("--path-format=absolute", "--git-common-dir"))
        if args.action == "coordinate":
            if args.paths is not None or args.expect is not None:
                raise ValueError("coordinate takes a task key and a JSON request on stdin")
            request = json.loads(findings(sys.stdin.buffer.read(MAX_PAYLOAD + 1)))
            with locked_cache(common) as cache:
                return coordinate(cache,args.key,request,time.time())

        if not args.paths:
            raise ValueError("--paths is required")
        if args.expect is not None and (args.action != "put" or not re.fullmatch(r"[a-f0-9]{64}",args.expect)):
            raise ValueError("--expect requires a stamp and is available for put")
        payload = findings(sys.stdin.buffer.read(MAX_PAYLOAD + 1)) if args.action == "put" else None
        root = os.fsdecode(git("--show-toplevel"))
        try:
            identity = fingerprint(root, args.key, args.paths)
        except FileNotFoundError:
            if args.action in ("get","stamp") or args.expect is not None:
                return 1
            raise
        if args.action == "stamp":
            print(identity)
            return 0
        if args.expect is not None and identity != args.expect:
            return 1
        with locked_cache(common) as cache:
            now = time.time()
            entries = read_entries(cache, now)
            if args.action == "get":
                if identity not in entries:
                    return 1
                try:
                    print(findings(entries[identity][1].encode("ascii")))
                except (ValueError, RecursionError):
                    return 1
            else:
                entries[identity] = [now, payload]
                if len(entries) > MAX_ENTRIES:
                    oldest = min(entries, key=lambda key: entries[key][0])
                    del entries[oldest]
                write_state(cache, "entries.json", entries)
        return 0
    except (OSError, ValueError, TypeError, KeyError, AttributeError, RecursionError, subprocess.SubprocessError) as error:
        print(f"cgrx research: {error}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
