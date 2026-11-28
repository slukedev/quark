#!/usr/bin/env python3
"""Prints a side-by-side table from a results/*.jsonl file (median over repeats)."""
import json, re, sys
from collections import defaultdict
from statistics import median

rows = defaultdict(list)
for line in open(sys.argv[1]):
    line = line.strip()
    if line:
        r = json.loads(line)
        server, label = r["label"].split("/", 1)
        rows[(label, server)].append(r)

def mib(s):
    m = re.match(r"([\d.]+)(\w+)", s or "")
    if not m: return 0.0
    return float(m.group(1)) * {"B": 1/2**20, "KiB": 1/1024, "MiB": 1, "GiB": 1024}.get(m.group(2), 1)

def metrics(label, r):
    s = r.get("server", {})
    out = {}
    if r["scenario"] == "login":
        out["logins/s"] = r["logins_per_s"]
        out["sign-in p50 ms"] = r["latency"].get("p50_ms")
        out["sign-in p99 ms"] = r["latency"].get("p99_ms")
        out["failures"] = r["failures"]
    elif r["scenario"] == "msg":
        out["msgs/s"] = r["messages_per_s"]
        out["RTT p50 ms"] = r["round_trip_latency"].get("p50_ms")
        out["RTT p99 ms"] = r["round_trip_latency"].get("p99_ms")
    elif r["scenario"] == "idle":
        before, peak = mib(s.get("mem_before")), s.get("mem_max_mib", 0)
        out["mem peak MiB"] = round(peak, 1)
        out["KiB/conn"] = round((peak - before) * 1024 / max(1, r["users"] - r["failures"]), 1)
        out["failures"] = r["failures"]
    out["server CPU avg %"] = s.get("cpu_avg_pct")
    return out

labels = list(dict.fromkeys(l for l, _ in rows))
servers = sorted({s for _, s in rows})
print(f"{'scenario':14} {'metric':18} " + " ".join(f"{s:>12}" for s in servers))
for label in labels:
    per = {s: [metrics(label, r) for r in rows.get((label, s), [])] for s in servers}
    keys = list(dict.fromkeys(k for ms in per.values() for m in ms for k in m))
    for k in keys:
        vals = []
        for s in servers:
            v = [m[k] for m in per[s] if m.get(k) is not None]
            vals.append(f"{median(v):>12g}" if v else f"{'-':>12}")
        print(f"{label:14} {k:18} " + " ".join(vals))
    print()
