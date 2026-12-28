"""Exercise the same visible window and queries against two Freefall binaries."""
import json
from pathlib import Path
import resource
import statistics
import sys
import tempfile
import time

from test_local_ui import process, read


def measure(binary, pid, window):
    with tempfile.TemporaryDirectory() as folder, process([binary, str(pid), folder]) as worker:
        def request(**args):
            steps = [["window", window], ["local", json.dumps(args)]]
            start = time.perf_counter()
            worker.stdin.write(json.dumps({"steps": steps, "speed": "instant"}) + "\n")
            worker.stdin.flush()
            result = json.loads(read(worker))
            elapsed = (time.perf_counter() - start) * 1000
            assert "local" in result, result.get("error")
            return result["local"][0], elapsed

        page, cold = request(op="readParameters", limit=8)
        assert page["total"] == 8250 and len(page["items"]) == 8
        times = []
        previous = page["items"][0]["value"]
        for i in range(40):
            time.sleep(.14)
            n = (i * 733) % 8250
            if i % 2:
                row, elapsed = request(op="readParameters", name=f"Gain {n}")
                assert row["total"] == 1
                value = row["items"][0]["value"]
            else:
                row, elapsed = request(op="readParameters", names=["Gain 0","Gain 1"])
                assert row["Gain 1"] == 1
                value = row["Gain 0"]
            if i % 2:
                assert value == n
            else:
                assert value > previous
                previous = value
            times.append(elapsed)
        print("reads >25ms",sum(t>25 for t in times),"slowest index",times.index(max(times)),flush=True)
        return [round(x, 2) for x in (cold, statistics.median(times), sorted(times)[37], max(times))]


if __name__ == "__main__":
    with process([sys.argv[1], "large", "--meter"]) as app:
        window = read(app).split()[1]
        time.sleep(.5)
        def timer():
            print("report", file=app.stdin, flush=True)
            return read(app)
        timer()
        for binary in sys.argv[2:]:
            before = resource.getrusage(resource.RUSAGE_CHILDREN)
            result = measure(binary, app.pid, window)
            after = resource.getrusage(resource.RUSAGE_CHILDREN)
            cpu = (after.ru_utime + after.ru_stime) - (before.ru_utime + before.ru_stime)
            print(Path(binary).parent.name, "cold/median/p95/max ms", result, "worker CPU s", round(cpu,3),timer(),flush=True)
