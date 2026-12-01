#!/usr/bin/env python3
"""Compares independent runs, to show how far each result can be trusted.

    python3 report/compare.py results/<run1> results/<run2> ... > results/COMPARISON.md

For every headline metric and every server it lists each run's median and the spread between
runs: (largest - smallest) / median. It also checks the conclusion itself: whether Quark is
ahead, behind or level with each other server in every run.
"""
from __future__ import annotations

import statistics
import sys
from collections import defaultdict
from pathlib import Path

import report as R


def medians(d: Path) -> tuple[dict, dict]:
    recs, env = R.load(d)
    by = defaultdict(list)
    for r in recs:
        if "error" in r or r.get("kind") == "step":
            continue
        if r.get("kind") == "summary" or r.get("scenario_id") not in R.SWEEPS:
            by[(r["scenario_id"], r["variant"])].append(r)
    out = {}
    for (sid, v), rs in by.items():
        for m in R.METRICS.get(sid, []):
            if not m.key:
                continue
            vals = [x for x in (m.fn(r) for r in rs) if x is not None]
            if vals:
                out[(sid, m.label, v)] = statistics.median(vals)
    return out, env


def main(dirs: list[Path]) -> None:
    runs = [medians(d) for d in dirs]
    w = print
    w("# Run to run\n")
    w(f"{len(dirs)} independent runs. Each column is one run's median over its rounds; spread is")
    w("(largest - smallest) / median across runs. The verdict column says whether Quark came out")
    w("ahead in every run.\n")
    for i, (d, (_, env)) in enumerate(zip(dirs, runs), 1):
        w(f"- Run {i}: `{d.name}`, {env.get('date', '?')}, {env.get('repeat', '?')} rounds, "
          f"profile `{env.get('profile', '?')}`, server on CPUs {env.get('server_cpus')}.")
    w("")
    keys = []
    for sid in R.METRICS:
        for m in R.METRICS[sid]:
            if m.key:
                keys.append((sid, m))
    w("| Test | Server | " + " | ".join(f"Run {i}" for i in range(1, len(dirs) + 1)) + " | Spread | Quark ahead |")
    w("|---|---|" + "---|" * len(dirs) + "---|---|")
    worst = []
    for sid, m in keys:
        variants = [v for v in R.VARIANT_ORDER if any((sid, m.label, v) in r[0] for r in runs)]
        for v in variants:
            vals = [r[0].get((sid, m.label, v)) for r in runs]
            got = [x for x in vals if x is not None]
            if not got:
                continue
            med = statistics.median(got)
            spread = (max(got) - min(got)) / abs(med) * 100 if med and len(got) > 1 else None
            if v.startswith("quark"):
                verdict = ""
            else:
                q = "quark" if "nohistory" not in v else "quark-nohistory"
                wins = []
                for r in runs:
                    a, b = r[0].get((sid, m.label, q)), r[0].get((sid, m.label, v))
                    if a is None or b is None:
                        continue
                    wins.append(a > b if m.better == "higher" else a < b)
                verdict = (f"{sum(wins)} of {len(wins)}" if wins else "-")
            title = f"{R.short_title(sid, {})}: {m.label}"
            w(f"| {title} | {R.VARIANT_NAMES.get(v, v)} | " +
              " | ".join(R.fmt(x, m.unit) + R.unit_suffix(m.unit) if x is not None else "-" for x in vals) +
              f" | {'-' if spread is None else f'{spread:.0f}%'} | {verdict} |")
            if spread is not None:
                worst.append((spread, title, R.VARIANT_NAMES.get(v, v)))
    w("")
    worst.sort(reverse=True)
    if worst:
        spreads = [s for s, _, _ in worst]
        w(f"Median spread across every result: {statistics.median(spreads):.0f}%. Widest:\n")
        for s, t, v in worst[:5]:
            w(f"- {t}, {v}: {s:.0f}%")
        w("")


if __name__ == "__main__":
    main([Path(p) for p in sys.argv[1:]])
