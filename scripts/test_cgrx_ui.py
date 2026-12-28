"""Run with the isolated UI environment and CGRX_TEST_BINARY."""
import os
import sys
import tempfile
import unittest
from pathlib import Path


@unittest.skipUnless(os.getenv("CGRX_UI_TEST"), "requires optional Freefall environment")
class UI(unittest.IsolatedAsyncioTestCase):
    async def test_source(self):
        import subprocess
        from mcp import ClientSession, StdioServerParameters
        from mcp.client.stdio import stdio_client

        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder).resolve()
            def git(*args):
                subprocess.run(["git", *args], cwd=root, check=True)
            git("init", "-q")
            for name in ("left.tsx", "right.tsx"):
                (root / name).write_text('export function NoticeCard(){return <aside className="notice-box"/>}')
            git("add", ".")
            git("-c", "user.name=Test", "-c", "user.email=test@example.invalid", "commit", "-qm", "test")
            cmd = StdioServerParameters(command=os.environ["CGRX_TEST_BINARY"],
                args=["ui", sys.executable, folder, "--repo", str(root)])
            async with stdio_client(cmd) as streams, ClientSession(*streams) as client:
                await client.initialize()
                async def find(**args):
                    r = await client.call_tool("ui_find_source", args)
                    self.assertFalse(r.isError, str(r.content)[:180])
                    return r.structuredContent
                query = dict(component="NoticeCard", origin="react")
                self.assertEqual((await find(**query))["status"], "ambiguous")
                self.assertEqual((await find(**query, path="right.tsx"))["matches"][0]["path"], "right.tsx")
                self.assertEqual((await find(**query, path="missing.tsx"))["status"], "unresolved")
                self.assertTrue((await client.call_tool("ui_find_source", dict(query, path="../outside.tsx"))).isError)
                (root / "left.tsx").write_text("export function Changed(){return null}")
                one = await find(**query)
                self.assertEqual(one["status"], "candidate")
                self.assertEqual(one["matches"][0]["line"], 1)
                self.assertEqual(one["matches"][0]["path"], "right.tsx")
                self.assertEqual((await find(origin="dom", marker="notice-box"))["status"], "candidate")
                self.assertEqual((await find(origin="dom"))["status"], "unresolved")

    async def test_shared_compact_graph(self):
        for mode in ("classic", "code"):
            with self.subTest(mode=mode):
                await self.shared_graph(mode)

    async def shared_graph(self, mode):
        from test_daemon import Daemon
        from mcp import ClientSession, StdioServerParameters
        from mcp.client.stdio import stdio_client
        fixture = Daemon()
        fixture.setUp()
        self.addCleanup(fixture.doCleanups)
        repo = fixture.repo("component")
        (repo / "Notice.tsx").write_text("export function NoticeCard(){return null}")
        fixture.env["CGRX_RESPONSE_PROFILE"] = "token-efficient"
        fixture.start("--mode", mode)
        if mode == "classic":
            warm = fixture.request(repo)
        else:
            warm = fixture.request(repo, "execute", code="await cgrx.status({brief:true})")
        self.assertIn("structuredContent", warm["result"])
        cmd = StdioServerParameters(command=fixture.exe, args=["ui",sys.executable,
            str(fixture.root),"--repo",str(repo),"--socket",fixture.sock])
        async with stdio_client(cmd) as streams, ClientSession(*streams) as client:
            await client.initialize()
            reply = await client.call_tool("ui_find_source",dict(component="NoticeCard",origin="react"))
            self.assertFalse(reply.isError, str(reply.content)[:150])
            self.assertEqual(reply.structuredContent["matches"][0]["path"],"Notice.tsx")
        import json
        self.assertEqual(json.loads((fixture.root/"usage").read_text().splitlines()[-1])["cache"],"hit")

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
