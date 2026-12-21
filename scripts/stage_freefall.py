"""Stage the pinned, observation-only Freefall subset without running it."""
import hashlib
from pathlib import Path
import re
import sys


def stage(upstream, output):
    def checked(path, expected):
        data = (upstream / path).read_bytes()
        if hashlib.sha256(data).hexdigest() != expected:
            raise ValueError(f"Unexpected Freefall content in {path}")
        return data

    gate = checked("src/freefall/capture/gate.py",
                   "057fbc9f99469efe1ac14c349eabde883b9a77c0711c439bccd9ef91e1c3c515")
    src = checked("src/freefall/mcp/__init__.py",
                  "a0332707f35fed3265bd727bbaa79c6acc9035cbd65f256eeb331960c9e3a149").decode()
    license_text = checked("LICENSE",
                           "88609e5af51d7179633b2f967375596b4d99dc9f3c58d713d3be57b23ba9d9ad")
    lock = checked("scripts/brain-lock.txt",
                   "f75cc2d584183906a63eac8c99b6e2815d24ebe09bbc2d431e53ec048aaf1685").decode()
    # Only the MCP SDK and Pillow dependency closure on macOS, Python 3.13.
    names = set("""annotated-types anyio attrs certifi cffi click cryptography h11
        httpcore httpx httpx-sse idna jsonschema jsonschema-specifications mcp
        pillow pycparser pydantic pydantic-core pydantic-settings pyjwt python-dotenv
        python-multipart referencing rpds-py sse-starlette starlette typing-extensions
        typing-inspection uvicorn""".split())
    rows = [r for r in re.split(r"\n(?=\w)", lock) if r.partition("==")[0] in names]
    if len(rows) != len(names):
        raise ValueError("Incomplete observation lock")
    start = src.index("    @m.tool()\n    async def freefall_observe")
    end = src.index("    @m.tool()", start + 10)
    header = '''"""Freefall 0.3.0 observation-only extract. See LICENSE."""
import json
from mcp.types import ImageContent, TextContent

def register(m, bridge):
'''
    output.mkdir(mode=0o700)
    (output / "LICENSE").write_bytes(license_text)
    (output / "requirements.txt").write_text("\n".join(rows) + "\n")
    (output / "freefall_gate.py").write_bytes(gate)
    (output / "freefall_observe.py").write_text(header + src[start:end])


if __name__ == "__main__":
    stage(Path(sys.argv[1]), Path(sys.argv[2]))
