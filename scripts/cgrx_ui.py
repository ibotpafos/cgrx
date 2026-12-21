"""Local read-only MCP for explicit snapshots. Embedded by the CGRX CLI."""
import base64
import hashlib
import io
import os
import re
import stat
import sys
from pathlib import Path
from typing import Any

from freefall_observation import freefall_gate, freefall_observe
from mcp.server.fastmcp import FastMCP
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


class Snapshot:
    async def call(self, operation):
        if operation != "observe":
            raise ValueError("Observation only")
        data = freefall_gate.encode_jpeg(load(sys.argv[3]))
        return dict(mode="dry-run", jpeg=base64.b64encode(data).decode("ascii"))


if __name__ == "__main__":
    root = Path(sys.argv[1])
    if not root.is_absolute():
        sys.exit("Use an absolute snapshot directory")
    directory = os.open(root, os.O_DIRECTORY | os.O_NOFOLLOW | os.O_RDONLY)
    server = FastMCP("cgrx-ui", log_level="ERROR")
    if len(sys.argv) == 4 and sys.argv[2] == "--freefall-frame":
        freefall_observe.register(server, Snapshot())
    elif len(sys.argv) == 2:
        for tool in (ui_observe, ui_delta, ui_compare, ui_verify):
            server.tool()(tool)
    else:
        sys.exit("Unexpected UI arguments")
    server.run(transport="stdio")
