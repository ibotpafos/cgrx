"""Exercise the CLI embedded in cgrx research."""
import json
import subprocess
import time
import unittest
from concurrent.futures import ThreadPoolExecutor

import test_research_cache as fixture


class ResearchCoordination(unittest.TestCase):
    setUp = fixture.ResearchCacheTest.setUp
    git = fixture.ResearchCacheTest.git
    cli = fixture.ResearchCacheTest.cli
    def coordinate(self, action, task="review", **args):
        return subprocess.run(
            [*fixture.COMMAND, "coordinate", task],
            cwd=self.root, input=json.dumps({"op": action, **args}), text=True,
            capture_output=True,
        )

    def result(self, proc):
        self.assertEqual(proc.returncode, 0, proc.stderr)
        return json.loads(proc.stdout)

    def test_compare_and_put_refuses_changed_dependency(self):
        stamp = self.cli("stamp", key="parse")
        self.assertEqual(stamp.returncode, 0, stamp.stderr)
        (self.root / "dep").write_text("new inputs\n")
        result = subprocess.run(
            [*fixture.COMMAND, "put", "parse", "--paths", "dep",
             "--expect", stamp.stdout.strip()],
            cwd=self.root, text=True, input='{"finding":"old"}', capture_output=True,
        )
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertEqual(self.cli("get", key="parse").returncode, 1)

    def test_distribution_uses_actual_usage_and_releases_symbols(self):
        jobs = [
            {"id": "large", "tokens": 7, "symbols": [["src/a.py", "A"]]},
            {"id": "same-symbol", "tokens": 2, "symbols": [["src/a.py", "A"]]},
            {"id": "other-symbol", "tokens": 3, "symbols": [["src/a.py", "B"]]},
        ]
        workers = [{"id": "small", "budget": 4}, {"id": "large", "budget": 10}]
        assignment = self.result(self.coordinate("assign", jobs=jobs, workers=workers, budget=14))
        self.assertEqual([(a["job"], a["worker"]) for a in assignment["assigned"]],
                         [("large", "large"), ("other-symbol", "small")])
        self.assertEqual(assignment["pending"], ["same-symbol"])
        first = assignment["assigned"][0]
        self.assertEqual(self.coordinate("finish", job=first["job"], worker="small",
                                         lease=first["lease"], tokens=3).returncode, 1)
        self.result(self.coordinate("finish", job=first["job"], worker=first["worker"],
                                    lease=first["lease"], tokens=3))
        assignment = self.result(self.coordinate("assign", jobs=jobs, workers=workers, budget=14))
        self.assertEqual(assignment["usedTokens"], 3)
        self.assertEqual([a["job"] for a in assignment["assigned"]], ["same-symbol"])

    def test_expired_lease_is_reassigned_and_rejects_stale_finishes(self):
        job = {"id": "read", "tokens": 2, "symbols": [["src/a.py", "A"]]}
        workers = [{"id": "slow", "budget": 20}, {"id": "ready", "budget": 4}]
        first = self.result(self.coordinate("assign", jobs=[job], leaseSeconds=1,
                                           workers=workers, budget=20))["assigned"][0]
        self.assertEqual(first["worker"], "slow")
        time.sleep(1.05)
        second = self.result(self.coordinate("assign", jobs=[job], workers=workers,
                                            budget=20))["assigned"][0]
        self.assertEqual(second["worker"], "ready")
        self.assertNotEqual(first["lease"], second["lease"])
        self.assertEqual(self.coordinate("finish", job="read", worker="slow",
                                         lease=first["lease"], tokens=2).returncode, 1)

    def test_symbol_reservation_is_shared_by_tasks_and_corruption_fails_closed(self):
        job = {"id": "read", "tokens": 2, "symbols": [["src/a.py", "A"]]}
        args = dict(jobs=[job], workers=[{"id": "ready", "budget": 4}], budget=4)
        self.result(self.coordinate("assign", **args))
        self.assertEqual(self.result(self.coordinate("assign", task="other", **args))["assigned"], [])
        state = self.root / ".git/cgrx-research-v1/coordination.json"
        for corrupt in ("{}", "null"):
            state.write_text(corrupt)
            self.assertEqual(self.coordinate("assign", task="other", **args).returncode, 2)

    def test_concurrent_assignments_reserve_once_and_can_renew(self):
        job = {"id": "read", "tokens": 2, "symbols": [["src/a.py", "A"]]}
        args = dict(jobs=[job], workers=[{"id": "worker", "budget": 4}], budget=4)
        with ThreadPoolExecutor(max_workers=2) as pool:
            outcomes = list(pool.map(lambda task: self.result(self.coordinate("assign", task, **args)),
                                     ("task1","task2")))
        leases = [(index, lease) for index, result in enumerate(outcomes,1)
                  for lease in result["assigned"]]
        self.assertEqual(len(leases),1)
        index, lease = leases[0]
        renewed = self.result(self.coordinate("renew", f"task{index}", job=lease["job"],
                                              worker=lease["worker"], lease=lease["lease"], leaseSeconds=240))
        self.assertGreater(renewed["expiresAt"],lease["expiresAt"])


if __name__ == "__main__":
    unittest.main()
