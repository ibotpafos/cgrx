"""Summarize private test_local_ui.py JSONL, counting serialized text only."""
import json
from pathlib import Path
from statistics import median
import subprocess
import sys

def summarize(path, baseline=None):
    reports = {}
    fixtures = {}
    for line in Path(path).read_text().splitlines():
        name, ops, ms, rss, reply = json.loads(line)
        if name in {"fixture","geometry","large","secure"}:
            fixtures.setdefault(name,[]).append(ms)
            continue
        row = reports.setdefault(name, {"maxRSS":0})
        row["maxRSS"] = max(row["maxRSS"],rss)
        op = ops[0]
        if op == ["refs"]:
            row["legacy"] = reply
            continue
        result = reply["local"][0]
        if op["op"] == "analyzeRegion":
            if op.get("delta"):
                row["repeatMS"] = ms
                row["changed"] = result["changed"]
            elif "name" not in op:
                row["ocrMS"] = ms
                row["words"] = result["total"]
                row["titleHit"] = any(name.lower() in item["text"].lower() for item in result["items"])
        elif op["op"] == "inspect":
            row["editorControls"] = result["total"]
        elif op["op"] == "verify":
            row["verifyMS"] = ms
            row["verified"] = result["verified"]
        elif op["op"] in ("readParameters","diff"):
            row[op["op"]] = result
            row[op["op"]+"MS"] = ms
    if baseline:
        for line in Path(baseline).read_text().splitlines():
            name,ops,ms,rss,reply=json.loads(line)
            row=reports[name]
            assert [r[1:] for r in row["legacy"]["refs"]] == [r[1:] for r in reply["refs"]]
            row["legacy"]=reply
            row["legacyMS"]=ms
            row["legacyRSSKiB"]=rss
        assert all("legacyMS" in r for r in reports.values())
    for row in reports.values():
        for key in ["legacy","readParameters","diff"]:
            payload = json.dumps(row.pop(key),ensure_ascii=False,separators=(",",":"))
            row[key+"Tokens"] = int(subprocess.check_output(
                ["cgrx-count-local","count-text"],input=json.dumps(payload)+"\n",text=True))
    def total(key):
        return sum(row[key] for row in reports.values())
    metrics = {k:round(median(r[k] for r in reports.values()),2)
               for k in ["verifyMS","ocrMS","repeatMS","readParametersMS","diffMS"]}
    metrics.update({k:total(k) for k in ["titleHit","verified","legacyTokens","readParametersTokens","diffTokens","changed"]})
    metrics["maxRSSKiB"] = max(row["maxRSS"] for row in reports.values())
    return {"medianAndTotals":metrics,"plugins":reports,"fixtureMS":fixtures}

if __name__=="__main__":
    print(json.dumps(summarize(*sys.argv[1:]),indent=2))
