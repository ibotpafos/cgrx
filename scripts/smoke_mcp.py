#!/usr/bin/env python3
"""End-to-end stdio MCP smoke test on a temporary synthetic repository."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile

binary = str(Path(sys.argv[1]).resolve())
with tempfile.TemporaryDirectory(prefix="cgrx-smoke-") as directory:
    repo = Path(directory)
    (repo / "main.py").write_text(
        "def target():\n    return 'smoke_body_token'\n\ndef caller():\n    return target()\n\n"
        "def save(value):\n    pass\n\ndef first(input_value):\n    prepared = input_value + 1\n"
        "    save(prepared)\n    return prepared\n\ndef second(value):\n    output = value + 9\n"
        "    save(output)\n    return output\n"
    )
    def git(*args):
        subprocess.run(["git", "-C", directory, *args], check=True, capture_output=True)
    git("init", "-q")
    git("add", "main.py")
    git("-c", "user.name=CGRX Test", "-c", "user.email=test@example.invalid", "commit", "-qm", "fixture")
    frames = [
        {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "cgrx-smoke", "version": "1"}}},
        {"jsonrpc": "2.0", "method": "notifications/initialized"},
        {"jsonrpc": "2.0", "id": 2, "method": "tools/list"},
        {"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {
            "name": "trace_path", "arguments": {"repo": directory, "symbol": "target",
            "path": "main.py", "direction": "callers", "depth": 1, "limit": 10}}},
        {"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {
            "name": "search_graph", "arguments": {"repo": directory,
            "query": "smoke_body_token", "language": "python", "include_body": True}}},
        {"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {
            "name": "get_outline", "arguments": {"repo": directory,
            "path": "main.py", "limit": 20}}},
        {"jsonrpc": "2.0", "id": 6, "method": "tools/call", "params": {
            "name": "find_usages", "arguments": {"repo": directory,
            "symbol": "target", "path": "main.py", "limit": 20}}},
        {"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": {
            "name": "suggest_refactors", "arguments": {"repo": directory,
            "scope": "main.py", "language": "python", "min_score": 760, "limit": 20}}},
        {"jsonrpc": "2.0", "id": 8, "method": "tools/call", "params": {
            "name": "get_architecture", "arguments": {"repo": directory,
            "scope": "**", "package_depth": 1, "limit": 20}}},
        {"jsonrpc": "2.0", "id": 9, "method": "tools/call", "params": {
            "name": "check_repository_gates", "arguments": {"repo": directory,
            "scope": "**", "package_depth": 1}}},
    ]
    result = subprocess.run(
        [binary, "serve", "--multi-repo", "--toolset", "full", "--response-profile", "full"],
                            input="".join(json.dumps(f) + "\n" for f in frames),
                            text=True, capture_output=True, timeout=60)
    assert result.returncode == 0, result.stderr
    responses = [json.loads(line) for line in result.stdout.splitlines()]
    assert len(responses) == 9, responses
    assert all("error" not in r for r in responses), responses
    tool_count = len(responses[1]["result"]["tools"])
    assert tool_count in (26, 27), responses[1]
    nodes = responses[2]["result"]["structuredContent"]["nodes"]
    assert len(nodes) == 1 and nodes[0]["symbol"] == "caller", responses[2]
    matches = responses[3]["result"]["structuredContent"]["matches"]
    assert len(matches) == 1 and matches[0]["symbol"] == "target", responses[3]
    assert matches[0]["matched_by"] == "body", responses[3]
    symbols = responses[4]["result"]["structuredContent"]["symbols"]
    assert [item["symbol"] for item in symbols] == ["target", "caller", "save", "first", "second"], responses[4]
    usages = responses[5]["result"]["structuredContent"]["usages"]
    assert len(usages) == 1 and usages[0]["source"]["symbol"] == "caller", responses[5]
    assert usages[0]["confidence"] == "PROVEN", responses[5]
    assert usages[0]["hop"] == 1 and usages[0]["via"]["symbol"] == "target", responses[5]
    assert responses[5]["result"]["structuredContent"]["depth"] == 1, responses[5]
    refactors = responses[6]["result"]["structuredContent"]
    assert refactors["total"] == 1 and refactors["status"] == "review_required", responses[6]
    assert set(refactors["snapshot"]) == {"repo_revision", "working_tree_digest", "graph_generation"}, responses[6]
    candidate = refactors["candidates"][0]
    assert candidate["id"].startswith("refactor1."), candidate
    assert candidate["shared_callees"][0]["target"]["symbol"] == "save", candidate
    assert "projection" not in candidate and "strategies" not in candidate, candidate
    visible = json.loads(responses[6]["result"]["content"][0]["text"])
    assert visible["payload_tokens"] > 0, visible
    architecture = responses[7]["result"]["structuredContent"]
    assert architecture["packages"][0]["name"] == ".", responses[7]
    assert architecture["packages"][0]["symbols"] == 5, responses[7]
    assert "CALLS" in architecture["relation_kinds"], responses[7]
    assert architecture["import_resolution"] == {
        "proven": 0, "external": 0, "out_of_scope": 0, "unresolved_local": 0
    }, responses[7]
    assert architecture["reference_resolution"] == {
        "proven": 0, "external": 0, "out_of_scope": 0, "unresolved_local": 0
    }, responses[7]
    assert architecture["symbol_community_detection"]["method"] == \
        "DETERMINISTIC_WEIGHTED_MODULARITY", responses[7]
    assert architecture["totals"]["symbol_communities"] >= 1, responses[7]
    assert architecture["symbol_communities"][0]["top_nodes"], responses[7]
    assert set(architecture["snapshot"]) == {"repo_revision", "working_tree_digest", "graph_generation"}, responses[7]
    repository_gate = responses[8]["result"]["structuredContent"]
    assert repository_gate["verdict"] == "PASS", responses[8]
    assert repository_gate["would_block"] is False and repository_gate["llm_used"] is False, responses[8]
print(f"MCP_SMOKE=PASS; TOOLS={tool_count}; CALLER=caller; BODY_SEARCH=target; OUTLINE=5; USAGES=1; REFACTORS=1; ARCHITECTURE=1")
