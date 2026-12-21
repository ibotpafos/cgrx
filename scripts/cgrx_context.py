"""Build a worktree-specific CGRX catalog and prepare scoped context for a task."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import time


def encode(value):
    return json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(",", ":"), allow_nan=False)


def digest(value):
    return hashlib.sha256(encode(value).encode()).hexdigest()


def inventory(text):
    roots = dict(re.findall(r"^- \x60(r\d+)\x60 = \x60([^\x60]+)\x60", text, re.M))
    entries = {}
    for name, location in re.findall(r"^- (.+?): .*?\(file: ([^\n]+?SKILL.md)\)", text, re.M):
        prefix, _, suffix = location.partition("/")
        path = Path(roots[prefix]) / suffix if prefix in roots else Path(location)
        if not path.is_absolute() or name in entries:
            raise ValueError(f"unresolved or duplicate skill: {name}")
        entries[name] = str(path)
    if not entries:
        raise ValueError("no enabled file-backed skills in Codex snapshot")
    return entries


def delta(data, scope, previous):
    """The caller retains the last receipt only after consuming the response."""
    if not scope or not isinstance(data, dict):
        raise ValueError("a scope and a JSON object are required")
    fields = {key: digest(value) for key, value in data.items()}
    receipt = {"scope": digest(scope), "fields": fields}
    full = {"full": data, "receipt": receipt}
    if (not previous or previous.get("scope") != receipt["scope"]
            or not isinstance(previous.get("fields"), dict)
            or any(data.get(k) for k in ("error", "errors", "isError"))):
        return full
    old = previous["fields"]
    changes = {key: value for key, value in data.items()
               if old.get(key) != fields[key] or key in
               ("partial", "truncated", "more", "errors", "gaps", "status", "freshness", "check_exit")}
    result = {"changed": changes, "removed": sorted(old.keys() - fields.keys()), "receipt": receipt}
    return result if len(encode(result)) < len(encode(full)) else full


def run(cmd, data=None, cwd=None):
    result = subprocess.run(cmd, input=None if data is None else encode(data),
                            cwd=cwd, text=True, capture_output=True, timeout=180)
    if result.returncode:
        raise ValueError(f"{Path(cmd[0]).name} {cmd[1]} exited {result.returncode}: {result.stderr[-240:]}")
    return json.loads(result.stdout)


def embed(binary, texts, kind):
    result = run([binary, "skill", "embed", kind], texts)
    if result.get("status") == "unavailable":
        return None, [None] * len(texts)
    if len(result["vectors"]) != len(texts):
        raise ValueError("E5 returned incomplete vectors")
    return result["model"], result["vectors"]


def terms(text):
    return set(re.findall(r"[^\W_]+", text.casefold()))


def similarity(left, right):
    if not left or not right:
        return 0
    return sum(a * b for a, b in zip(left, right, strict=True))


def rank(entries, query, vector):
    words = terms(query)
    scored = []
    for entry in entries:
        name = entry["id"]
        aliases = terms(" ".join(entry.get("aliases", [])))
        score = similarity(vector, entry["vector"])
        score += .08 * len(words & terms(name)) + .014 * len(words & terms(entry["description"]))
        score += .035 * len(words & aliases)
        if query.strip().casefold() == name.casefold():
            score += 2
        scored.append((score, entry))
    return sorted(scored, key=lambda pair: (-pair[0], pair[1]["id"]))


def section_titles(query, sections, vector):
    words = terms(query) - {"test", "tests", "a", "the", "of", "and", "for"}
    # Short English titles benefit from bilingual intent hints when E5 scores cluster.
    for pattern, concepts in (
        (r"запуск|выполн|runner|execute", "run"),
        (r"добав|напис|созда|implement", "write"),
        (r"конкурент|race|coverage", "run"),
        (r"архитектур|интерфейс|границ|design|architecture", "principles designing"),
        (r"сбой|падени|повтор|crash|retry", "failure"),
        (r"гаранти|идемпотент|доставк|delivery|idempot", "guarantees"),
    ):
        if re.search(pattern, query, re.I):
            words.update(concepts.split())
    scores = []
    for section in sections:
        title = section["title"]
        if "project-wide only" in title.lower() and not re.search(r"project.wide|всего проекта", query, re.I):
            continue
        score = similarity(vector, section["vector"]) + .05 * len(words & terms(title))
        scores.append((score, title))
    scores.sort(key=lambda pair: -pair[0])
    if not scores or scores[0][0] <= 0:
        return []
    return [title for score, title in scores[:2] if score >= scores[0][0] - .055]


def save(path, value):
    with tempfile.NamedTemporaryFile("w", dir=path.parent, delete=False, encoding="utf-8") as file:
        temporary = Path(file.name)
        try:
            file.write(encode(value))
            file.flush()
            os.replace(temporary, path)
        finally:
            temporary.unlink(missing_ok=True)


def validate_entry(path):
    if path.name != "SKILL.md" or path.is_symlink() or not path.is_file() or path.stat().st_size > 65536:
        raise ValueError(f"unavailable or oversized skill: {path.parent.name}")
    return path.read_bytes()


def index(binary, repo, path, aliases):
    snapshot = run(["codex", "debug", "prompt-input", "check"], cwd=repo)
    text = "\n".join(part.get("text", "") for item in snapshot if item.get("role") == "developer"
                     for part in item.get("content", []))
    packages = inventory(text)
    prior = json.loads(path.read_text()) if path.exists() else {}
    if prior and prior["repo"] != str(repo):
        raise ValueError("use a separate index for each worktree")
    model, _ = embed(binary, [], "passage")
    cached = {entry["id"]: entry for entry in prior.get("entries", [])} if prior.get("model") == model else {}
    entries, pending = [], []
    for name, location in sorted(packages.items()):
        source = Path(location)
        raw = validate_entry(source)
        fingerprint = digest([str(source.resolve()), hashlib.sha256(raw).hexdigest(), aliases.get(name, [])])
        first = re.search(rb"^#{1,6} .+$", raw, re.M)
        needs_heading_upgrade = (prior.get("format") != 2 and first
                                 and not first.group().startswith(b"# "))
        if not needs_heading_upgrade and cached.get(name, {}).get("fingerprint") == fingerprint:
            entries.append(cached[name])
            continue
        body = raw.decode("utf-8")
        match = re.search(r"^description:\s*(.*(?:\n[ \t]+[^\n]+)*)", body.split("\n---", 1)[0], re.M)
        description = " ".join(match.group(1).strip(">|- '\"").split()) if match else name
        entry = {"id": name, "root": str(source.parent.resolve()), "fingerprint": fingerprint,
                 "description": description.encode()[:500].decode("utf-8", "ignore") or name,
                 "aliases": aliases.get(name, []), "sections": []}
        entries.append(entry)
        pending.append((entry, f"{name} {description[:500]}"))
    if pending:
        with tempfile.TemporaryDirectory() as tmp:
            for entry, _ in list(pending):
                # Use the same Markdown parser and version contract as skill load.
                manifest = Path(tmp) / "one.json"
                save(manifest, {"skills": [skill_metadata(entry)]})
                args = ["--catalog", str(manifest), "--repo", str(repo)]
                match = run([binary, "skill", "search", *args, "--query", entry["id"]])["matches"][0]
                entry["version"] = match["version"]
                outline = run([binary, "skill", "load", *args, "--id", entry["id"],
                               "--version", entry["version"], "--sections", "[]"])["outline"]
                lines = (Path(entry["root"]) / "SKILL.md").read_text().splitlines()
                for title in outline:
                    if outline.count(title) != 1 or len(title.encode()) > 256:
                        continue
                    i = next((i for i, line in enumerate(lines) if line.lstrip("# ").strip() == title), None)
                    if i is None or lines[i].startswith("# "):
                        continue
                    excerpt = []
                    for line in lines[i+1:]:
                        if line.startswith("#") or len(excerpt) >= 5:
                            break
                        if line.strip():
                            excerpt.append(line.strip())
                    section = {"title": title}
                    entry["sections"].append(section)
                    pending.append((section, f"{title} {' '.join(excerpt)[:360]}"))
    for offset in range(0, len(pending), 1024):
        chunk = pending[offset:offset+1024]
        revision, vectors = embed(binary, [text for _, text in chunk], "passage")
        if revision != model:
            raise ValueError("model revision changed during indexing")
        for (target, _), vector in zip(chunk, vectors, strict=True):
            target["vector"] = vector
    if pending or cached.keys() != packages.keys():
        save(path, {"format": 2, "repo": str(repo), "model": model, "entries": entries})
    return {"skills": len(entries), "model": "E5" if model else "lexical",
            "updated": sum("id" in target for target, _ in pending),
            "removed": len(cached.keys() - packages.keys())}


def skill_metadata(entry):
    return {key: entry[key] for key in ("id", "root", "description", "aliases")}


def rule_ids(routes, repo, skill, query):
    words = terms(query)
    return [(route["repo"], route["id"]) for route in routes
            if route["repo"] in (repo, "@global")
            and (skill in route.get("skills", []) or words.intersection(route.get("terms", [])))]


def prepare(binary, paths, requests, rules=None, *, loaded=None, worker=None):
    if not 1 <= len(requests) <= 8 or len({r["key"] for r in requests}) != len(requests):
        raise ValueError("expected 1..8 unique request keys")
    if any(not isinstance(r["query"], str) or not r["query"].strip()
           or len(r["query"].encode()) > 1024 for r in requests):
        raise ValueError("queries require 1..1024 bytes")
    indexes = {}
    for path in paths:
        stat = path.stat()
        identity = (stat.st_dev, stat.st_ino, stat.st_mtime_ns, stat.st_size)
        if loaded is not None and loaded.get(path, (None,))[0] == identity:
            catalog = loaded[path][1]
        else:
            catalog = json.loads(path.read_text())
            if loaded is not None:
                loaded[path] = (identity, catalog)
        if catalog["repo"] in indexes:
            raise ValueError("duplicate worktree")
        indexes[catalog["repo"]] = catalog
    if worker is None:
        revision, vectors = embed(binary, [r["query"] for r in requests], "query")
    else:
        revision, process = worker
        print(encode(["query: " + r["query"] for r in requests]), file=process.stdin, flush=True)
        vectors = json.loads(process.stdout.readline())
        if len(vectors) != len(requests) or any(len(v) != 384 for v in vectors):
            raise ValueError("invalid worker result")
    results = []
    routes = []
    if rules:
        policy = json.loads(rules.read_text())
        routes = policy["routes"]
    documents = {}
    with tempfile.TemporaryDirectory() as tmp:
        manifest = Path(tmp) / "one.json"
        for request, vector in zip(requests, vectors, strict=True):
            repo = str(Path(request["repo"]).resolve(strict=True))
            catalog = indexes[repo]
            if revision != catalog["model"]:
                raise ValueError("model changed; refresh the index")
            ranked = rank(catalog["entries"], request["query"], vector)
            score, skill = ranked[0]
            applied = rule_ids(routes, repo, skill["id"], request["query"])
            for scope, route in applied:
                if (scope, route) not in documents:
                    doc = run([binary, "rules", "read", "--manifest", policy["manifest"],
                               "--repo", scope, "--id", route])
                    documents[scope, route] = {"repo": scope, "id": route, "text": doc["text"]}
            options = [item["id"] for _, item in ranked[:3]]
            if score <= 0 or (vector and score < .78) or (len(ranked) > 1 and score - ranked[1][0] < .012):
                results.append({"key": request["key"], "status": "needs_selection", "options": options})
                continue
            titles = section_titles(request["query"], skill["sections"], vector)
            save(manifest, {"skills": [skill_metadata(skill)]})
            args = [binary, "skill", "load", "--catalog", str(manifest), "--repo", repo,
                    "--id", skill["id"], "--version", skill["version"]]
            if titles:
                args.extend(["--sections", encode(titles)])
            document = run(args)
            results.append({"key": request["key"], "status": "resolved", "id": skill["id"],
                            "sections": titles, "text": document["text"]})
    return {"results": results, "rules": list(documents.values()), "model": "E5" if revision else "lexical"}


def serve(args):
    revision, _ = embed(args.binary, [], "query")
    process = None
    loaded = {}
    if revision:
        process = subprocess.Popen([args.binary, "__memory-embed"], text=True,
                                   stdin=subprocess.PIPE, stdout=subprocess.PIPE)
    try:
        for line in sys.stdin:
            try:
                worker = (revision, process) if process else None
                result = prepare(args.binary, args.index, json.loads(line), args.rules,
                                 loaded=loaded, worker=worker)
            except (OSError, ValueError, KeyError, TypeError) as error:
                result = {"error": str(error)}
            print(encode(result), flush=True)
    finally:
        if process:
            process.stdin.close()
            process.wait(timeout=10)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", default="cgrx")
    commands = parser.add_subparsers(dest="command", required=True)
    build = commands.add_parser("index")
    build.add_argument("--repo", type=Path, required=True)
    build.add_argument("--output", type=Path, required=True)
    build.add_argument("--aliases", type=Path)
    build.add_argument("--watch", action="store_true", help="Refresh enabled skills every minute")
    read = commands.add_parser("prepare")
    read.add_argument("--index", type=Path, action="append", required=True)
    read.add_argument("--rules", type=Path)
    read.add_argument("--serve", action="store_true", help="Keep E5 and indexes warm for JSON lines")
    changes = commands.add_parser("delta")
    changes.add_argument("--repo", required=True, type=Path)
    changes.add_argument("--tool", required=True)
    changes.add_argument("--scope", required=True)
    args = parser.parse_args()
    if args.command == "index":
        while True:
            aliases = {}
            if args.aliases:
                aliases = {s["id"]: s.get("aliases", []) for s in json.loads(args.aliases.read_text())["skills"]}
            result = index(args.binary, args.repo.resolve(strict=True), args.output, aliases)
            if not args.watch:
                break
            print(encode(result), flush=True)
            time.sleep(60)
    elif args.command == "prepare":
        if args.serve:
            return serve(args)
        result = prepare(args.binary, args.index, json.load(sys.stdin), args.rules)
    else:
        request = json.load(sys.stdin)
        scope = [str(args.repo.resolve(strict=True)), args.tool, args.scope, request["arguments"]]
        result = delta(request["result"], scope, request.get("previous"))
    print(encode(result))


if __name__ == "__main__":
    main()
