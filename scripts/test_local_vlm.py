"""Exercise the fail-closed routing without importing an ML framework."""
import json
from pathlib import Path
import subprocess
import sys

def check(*args):
    out = subprocess.check_output([sys.executable, str(Path(__file__).with_name("local_vlm.py")), *args])
    return json.loads(out)

assert check("--confidence","0.99")["route"] == "native"
assert check("--confidence","0.3","--playback")["route"] == "defer"
assert check("--confidence","0.3")["route"] == "needs_authorized_crop"
assert check("--confidence","0.3","--authorized-crop","missing.png")["route"] == "unavailable"
print("VLM routing OK")
