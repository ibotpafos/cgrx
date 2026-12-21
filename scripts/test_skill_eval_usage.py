import unittest

from skill_eval_usage import codex_command, completed_requests, measure_startup, reconcile, startup_overrides


def record(name, kind, timestamp, **fields):
    values = {"event.name": name, "event.kind": kind, **fields}
    return {
        "timeUnixNano": str(timestamp),
        "attributes": [
            {"key": key, "value": {"stringValue": str(value)}}
            for key, value in values.items()
        ],
    }


def envelope(records):
    return {"resourceLogs": [{"scopeLogs": [{"logRecords": records}]}]}


class SkillEvalUsageTests(unittest.TestCase):
    def test_startup_measurement_counts_buckets_without_exporting_text(self):
        private = "private fixture"
        snapshot = [
            {"type": "additional_tools", "tools": [{"name": "functions", "description": private}]},
            {"type": "message", "role": "developer", "content": [{"text": private}]},
            {"type": "message", "role": "user", "content": [{"text": "# AGENTS.md instructions\n" + private}]},
            {"type": "message", "role": "user", "content": [{"text": private}]},
        ]
        report = measure_startup(snapshot, lambda items: [7, 11, 13, 17])
        self.assertEqual(report["estimated_tokens"], 48)
        self.assertEqual(report["buckets"], {
            "tool_schemas": 7, "developer_instructions": 11, "project_context": 13, "user_task": 17,
        })
        self.assertNotIn(private, str(report))
        with self.assertRaises(ValueError):
            measure_startup(snapshot, lambda items: [1])

    def test_compact_start_only_changes_namespace_descriptions(self):
        overrides = startup_overrides("example")
        normal = codex_command("codex", overrides)
        compact = codex_command("codex", overrides, True)
        self.assertEqual(compact, normal + ["--enable", "omit_tool_namespace_descriptions"])

    def test_extract_only_token_counts_from_completed_model_requests(self):
        complete = record(
            "codex.sse_event", "response.completed", 30,
            input_token_count=200, cached_token_count=150, output_token_count=10,
            tool_output="private",
        )
        earlier = record(
            "codex.sse_event", "response.completed", 10,
            input_token_count=100, cached_token_count=0, output_token_count=5,
        )
        rows = completed_requests(envelope([
            record("codex.user_prompt", "prompt", 1, prompt="private"),
            complete, earlier,
            record("codex.sse_event", "response.completed", 30),
        ]))
        report = reconcile(rows, {
            "input_tokens": 300, "cached_input_tokens": 150, "output_tokens": 15,
        })
        self.assertEqual(report["status"], "complete")
        self.assertEqual([r["uncached_input_tokens"] for r in report["requests"]], [100, 50])
        self.assertNotIn("private", str(report))

    def test_incomplete_telemetry_does_not_invent_per_request_counts(self):
        report = reconcile([], {
            "input_tokens": 300, "cached_input_tokens": 150, "output_tokens": 15,
        })
        self.assertEqual(report["status"], "incomplete")
        self.assertEqual(report["requests"], [])

    def test_batch_timestamp_is_not_reported_as_per_request_latency(self):
        complete = record(
            "codex.sse_event", "response.completed", 30,
            input_token_count=100, cached_token_count=30, output_token_count=5,
        )
        report = reconcile(completed_requests(envelope([complete, complete])), {
            "input_tokens": 200, "cached_input_tokens": 60, "output_tokens": 10,
        })
        self.assertEqual([r["completed_ms"] for r in report["requests"]], [None, None])

    def test_reject_invalid_cache_counts(self):
        bad = record("codex.sse_event", "response.completed", 1,
                     input_token_count=5, cached_token_count=6, output_token_count=1)
        self.assertEqual(completed_requests(envelope([bad])), [])


if __name__ == "__main__":
    unittest.main()
