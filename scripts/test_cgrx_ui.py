"""Run with the isolated UI environment and CGRX_TEST_BINARY."""
import os
import sys
import tempfile
import unittest
from pathlib import Path


@unittest.skipUnless(os.getenv("CGRX_UI_TEST"), "requires optional Freefall environment")
class UI(unittest.IsolatedAsyncioTestCase):
    async def test_stdio(self):
        from mcp import ClientSession, StdioServerParameters
        from mcp.client.stdio import stdio_client
        from PIL import Image

        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            a = Image.new("RGB", (240, 160))
            a.save(root / "a.png")
            a.putpixel((3, 5), (255, 255, 255))
            a.save(root / "b.png")
            a.save(root / "frame.jpg")
            a.resize((120, 80)).save(root / "small.png")
            (root / "link.png").symlink_to(root / "a.png")
            for raw in (False, True):
                args = ["ui", sys.executable, folder]
                if raw:
                    args.extend(["--freefall-frame", "a.png"])
                server = StdioServerParameters(command=os.environ["CGRX_TEST_BINARY"], args=args)
                async with stdio_client(server) as streams, ClientSession(*streams) as client:
                    await client.initialize()
                    names = {t.name for t in (await client.list_tools()).tools}
                    if raw:
                        self.assertEqual(names, {"freefall_observe"})
                        reply = await client.call_tool("freefall_observe", {})
                        self.assertEqual(reply.content[1].mimeType, "image/jpeg")
                        continue
                    self.assertEqual(names, {"ui_observe", "ui_compare", "ui_verify", "ui_delta"})
                    async def delta():
                        reply = await client.call_tool("ui_delta", {"frame":"a.png"})
                        self.assertIsNotNone(reply.structuredContent, str(reply.content)[:200])
                        return reply.structuredContent
                    self.assertTrue((await delta())["baseline"])
                    self.assertFalse((await delta())["changed"])
                    a.save(root / "a.png")
                    self.assertEqual((await delta())["pixels"],1)
                    Image.new("RGB",(240,160)).save(root / "a.png")
                    pair = dict(before="a.png", after="b.png")
                    observed = await client.call_tool("ui_observe", {"frame":"frame.jpg"})
                    self.assertEqual(observed.structuredContent["width"],240)
                    changed = await client.call_tool("ui_compare", pair)
                    self.assertEqual(changed.structuredContent["box"], [3, 5, 4, 6])
                    self.assertEqual(changed.structuredContent["pixels"], 1)
                    self.assertNotIn("image", str(changed.content))
                    for file, passed in [("a.png", True), ("b.png", False), ("small.png", False)]:
                        result = await client.call_tool("ui_verify", dict(pair, after=file))
                        self.assertEqual(result.structuredContent["passed"], passed)
                    for name in ("../a.png", "link.png", "/a.png", "absent.png"):
                        self.assertTrue((await client.call_tool("ui_observe", {"frame": name})).isError)


if __name__ == "__main__":
    unittest.main()
