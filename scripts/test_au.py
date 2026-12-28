"""Run with the helper executable and test_dsp's generated tone.wav."""
import json
import pathlib
import subprocess
import sys
import tempfile

binary, tone = sys.argv[1:3]


def run(ok=True, **request):
    p = subprocess.run([binary], input=json.dumps(request), text=True, capture_output=True, timeout=20)
    assert (p.returncode == 0) == ok, (p.returncode, p.stderr, p.stdout[:200])
    return json.loads(p.stdout)


assert run(input=tone, reference=tone)["maskingOverlap"] == 1
for plugin in sys.argv[3:]:
    assert "parameters" in run(effect=plugin)
effect = next(e["name"] for e in run()["effects"] if e["name"].endswith("AUHipass"))
unit = run(effect=effect)
p, q = unit["snapshot"][:2]
change = dict(p, value=4000)
updated = run(effect=effect, edits=[change, q])
assert updated["snapshot"][0] == change
assert run(effect=effect, edits=unit["snapshot"])["snapshot"] == unit["snapshot"]
assert "error" in run(False, effect=effect, edits=[change, dict(q, value=1e9)])
assert "error" in run(False, effect=effect, edits=[change, change])
with tempfile.TemporaryDirectory() as folder:
    out = str(pathlib.Path(folder) / "wet.wav")
    request = dict(effect=effect, input=tone, output=out, automation=[dict(change, frame=48000)])
    wet = run(**request)
    assert wet["frames"] == 96000
    assert run(input=out)["rmsDBFS"] < run(input=tone)["rmsDBFS"] - 2
    original = pathlib.Path(out).read_bytes()
    assert "rollback verified" in run(False, **request, edits=[change])["error"]
    assert original == pathlib.Path(out).read_bytes()
    assert "error" in run(False, **dict(request, output=out+"2.wav", automation=[dict(change, frame=-1)]))
