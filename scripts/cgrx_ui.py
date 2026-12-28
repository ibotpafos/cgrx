"""Local read-only MCP for explicit snapshots. Embedded by the CGRX CLI."""
from __future__ import annotations

import base64
import hashlib
import io
import os
import re
import stat
import sys
from contextlib import asynccontextmanager
from pathlib import Path
from typing import Any

if sys.argv[1:2] != ["--computer"]:
    from freefall_observation import freefall_gate, freefall_observe
    from mcp import ClientSession, StdioServerParameters
    from mcp.client.stdio import stdio_client
    from mcp.server.fastmcp import FastMCP, Context
    from PIL import Image, ImageChops

MAX_BYTES = 16 << 20
MAX_PIXELS = 12_000_000


def load(frame):
    if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,119}\.(png|jpe?g)", frame):
        raise ValueError("Expected a single PNG or JPEG filename")
    try:
        fd = os.open(frame, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=directory)
        with os.fdopen(fd, "rb") as file:
            info = os.fstat(fd)
            if not stat.S_ISREG(info.st_mode) or info.st_size > MAX_BYTES:
                raise ValueError("Invalid frame type or size")
            data = file.read(MAX_BYTES + 1)
        if len(data) > MAX_BYTES:
            raise ValueError("Frame too large")
        with Image.open(io.BytesIO(data), formats=["PNG", "JPEG"]) as image:
            if image.width * image.height > MAX_PIXELS or getattr(image, "is_animated", False):
                raise ValueError("Expected a static image up to 12 MP")
            if image.mode in ("RGB", "L") and "transparency" not in image.info:
                return image.convert("RGB")
            rgba = image.convert("RGBA")
            rgb = Image.new("RGB", image.size, "white")
            rgb.paste(rgba, mask=rgba.getchannel("A"))
            return rgb
    except OSError:
        raise ValueError("Frame missing or unreadable") from None


def ui_observe(frame: str) -> dict[str, Any]:
    """Summarize a local screenshot without returning pixels."""
    image = load(frame)
    return dict(width=image.width, height=image.height,
                sha256=hashlib.sha256(image.tobytes()).hexdigest())


def ui_compare(before: str, after: str) -> dict[str, Any]:
    """Find changed RGB pixels and a half-open bounding box."""
    return compare(load(before), load(after))


def compare(a, b):
    if a.size != b.size:
        return dict(changed=True, reason="dimensions", before=a.size, after=b.size)
    score = freefall_gate.diff_score(freefall_gate.thumbnail(a), freefall_gate.thumbnail(b))
    delta = ImageChops.difference(a, b)
    box = delta.getbbox()
    pixels = 0
    if box:
        r, g, blue = delta.crop(box).split()
        zeros = ImageChops.lighter(ImageChops.lighter(r, g), blue).histogram()[0]
        pixels = r.width * r.height - zeros
    return dict(changed=bool(box), box=box, pixels=pixels, thumbnail_score=round(score, 4))


previous = None


def ui_delta(frame: str, reset: bool = False) -> dict[str, Any]:
    """Compare successive reads of one filename in this stdio process."""
    global previous
    image = load(frame)
    if reset or previous is None or previous[0] != frame:
        result = dict(baseline=True, width=image.width, height=image.height)
    else:
        result = dict(baseline=False, **compare(previous[1], image))
    previous = (frame, image)
    return result


def ui_verify(before: str, after: str) -> dict[str, Any]:
    """Require exact equality to a caller-selected approved baseline."""
    diff = ui_compare(before, after)
    return dict(passed=not diff["changed"], **diff)


@asynccontextmanager
async def graph_session(_server):
    # Bind the checkout and executable at startup, never from browser data.
    args = (["connect", sys.argv[5]] if len(sys.argv) == 6 else
            ["serve", "--multi-repo", "--mode", "classic", "--toolset", "full", "--response-profile", "full",
             "--max-repos", "1", "--memory-budget-mib", "928"])
    params = StdioServerParameters(command=os.environ["CGRX_UI_BINARY"], args=args)
    async with stdio_client(params) as streams, ClientSession(*streams) as graph:
        await graph.initialize()
        native = any(tool.name == "execute" for tool in (await graph.list_tools()).tools)
        yield graph, native


def source_line(relative, offset, name):
    """Best-effort line for a graph-owned byte offset. Never follow links outside."""
    file = (repo / relative).resolve()
    if not file.is_relative_to(repo) or not 0 <= offset <= 4_000_000:
        return None
    try:
        with file.open("rb") as stream:
            data = stream.read(offset + len(name.encode()))
    except OSError:
        return None
    if data[offset:] == name.encode():
        return 1 + data.count(b"\n", 0, offset)
    return None


async def ui_find_source(ctx: Context, origin: str, component: str = "", marker: str = "",
                         path: str = "") -> dict[str, Any]:
    """Locate graph candidates from ui_element.js. Optional path is an exact repo-relative filter."""
    if origin not in ("dom", "react") or (component and marker):
        raise ValueError("Expected DOM or React evidence")
    if component and not re.fullmatch(r"[A-Z][A-Za-z0-9_$]{1,95}", component):
        raise ValueError("Invalid component")
    if marker and (origin != "dom" or not re.fullmatch("[a-z][a-z-]{2,62}", marker)):
        raise ValueError("Invalid DOM marker")
    if path and (len(path) > 512 or Path(path).is_absolute() or ".." in Path(path).parts):
        raise ValueError("Invalid path filter")
    if not component and not marker:
        return dict(status="unresolved", matches=[], reason="no_identifiers")
    graph, native = ctx.request_context.lifespan_context
    query = dict(query=component or marker, limit=50, include_body=bool(marker))
    if native:
        reply = await graph.call_tool("execute", dict(repo=str(repo), input=query,
                                      code="await cgrx.search_graph(input)", budget=8000))
    else:
        reply = await graph.call_tool("search_graph", dict(repo=str(repo), **query))
    payload = reply.structuredContent or {}
    result = payload.get("result") if native else payload
    if reply.isError or not result or "page" not in result:
        raise ValueError("CGRX graph lookup failed")
    if "matches" not in result:
        rows = [dict(zip(result["cols"], row, strict=True)) for row in result["rows"]]
        for row in rows:
            if "path_id" in row:
                row["path"] = result["paths"][row["path_id"]]
            row["span"] = {"start": row["start"]}
        result.update(matches=rows, truncated=result.get("more", False),
                      coverage_gap_count=result.get("gaps"))
    matches = []
    for row in result["matches"]:
        file, symbol = row["path"], row["symbol"]
        if path and file != path:
            continue
        if component and symbol.split("::")[-1].split(".")[-1] != component:
            continue
        if not file.endswith((".tsx", ".jsx", ".ts", ".js", ".mjs")):
            continue
        if marker and row["matched_by"] != "body":
            continue
        offset = row["span"]["start"]
        matches.append(dict(path=file, symbol=symbol, start=offset,
                            line=source_line(file, offset, symbol), symbol_ref=row.get("symbol_ref")))
        if len(matches) > 5:
            break
    more = result["page"]["has_more"] or result["truncated"] or len(matches) > 5
    status = "ambiguous" if len(matches) > 1 else "candidate" if matches else "unresolved"
    return dict(status="partial" if more else status, evidence=origin if component else "body",
                matches=matches[:5], truncated=more, snapshot=result["page"]["snapshot_id"],
                coverage_gaps=result.get("coverage_gap_count"))


class Snapshot:
    async def call(self, operation):
        if operation != "observe":
            raise ValueError("Observation only")
        data = freefall_gate.encode_jpeg(load(sys.argv[3]))
        return dict(mode="dry-run", jpeg=base64.b64encode(data).decode("ascii"))


def computer(pid, adapter):
    import json
    import subprocess
    import tempfile

    global directory, freefall_gate, Image, ImageChops
    with tempfile.TemporaryDirectory(prefix="cgrx-window-") as folder:
        directory = os.open(folder, os.O_DIRECTORY | os.O_RDONLY)
        with subprocess.Popen([adapter, pid, folder],
                              stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
                              env={"PATH": "/usr/bin:/bin"}) as worker:
            try:
                for line in sys.stdin:
                    request = json.loads(line)
                    worker.stdin.write(line)
                    worker.stdin.flush()
                    response = worker.stdout.readline()
                    if not response:
                        sys.exit("Window worker exited")
                    result = json.loads(response)
                    if "error" not in result:
                        if request.get("delta"):
                            try:
                                from freefall_observation import freefall_gate
                                from PIL import Image, ImageChops
                                result["delta"] = ui_compare("before.jpg", "current.jpg")
                            except ValueError:
                                result = {"error": "Actions completed but window comparison failed"}
                        if request.get("frame") and "error" not in result:
                            result["frame"] = str(Path(folder) / "current.jpg")
                    print(json.dumps(result), flush=True)
            finally:
                worker.stdin.close()
                os.close(directory)


if __name__ == "__main__" and sys.argv[1] == "--computer":
    computer(*sys.argv[2:])
elif __name__ == "__main__":
    root = Path(sys.argv[1])
    if not root.is_absolute():
        sys.exit("Use an absolute snapshot directory")
    directory = os.open(root, os.O_DIRECTORY | os.O_NOFOLLOW | os.O_RDONLY)
    mapped = len(sys.argv) in (4, 6) and sys.argv[2] == "--repo"
    if len(sys.argv) == 6 and (sys.argv[4] != "--socket" or not Path(sys.argv[5]).is_absolute()):
        sys.exit("Expected --socket and an absolute Unix socket path")
    if mapped:
        repo = Path(sys.argv[3])
        if not repo.is_absolute() or not (repo / ".git").exists():
            sys.exit("Use an absolute Git worktree root")
        repo = repo.resolve(strict=True)
    server = FastMCP("cgrx-ui", log_level="ERROR", lifespan=graph_session if mapped else None)
    if len(sys.argv) == 4 and sys.argv[2] == "--freefall-frame":
        freefall_observe.register(server, Snapshot())
    elif len(sys.argv) == 2 or mapped:
        if mapped:
            server.tool()(ui_find_source)
        for tool in (ui_observe, ui_delta, ui_compare, ui_verify):
            server.tool()(tool)
    else:
        sys.exit("Unexpected UI arguments")
    server.run(transport="stdio")
