#!/usr/bin/env python3
"""Turns a results folder (raw.jsonl + environment.json) into report.md, summary.json and SVG
charts. Every number is the median over the rounds; cells whose rounds disagree by more than
10% are marked.

    python3 report/report.py results/<run>
"""
from __future__ import annotations

import json
import math
import statistics
import sys
from collections import defaultdict
from pathlib import Path

import charts

SERVERS = ("quark", "ejabberd", "prosody")
NAMES = {"quark": "Quark", "ejabberd": "ejabberd", "prosody": "Prosody"}
VARIANT_NAMES = {
    "quark": "Quark", "quark-nohistory": "Quark, history off",
    "ejabberd": "ejabberd", "ejabberd-sqlite": "ejabberd, SQLite", "ejabberd-nohistory": "ejabberd, history off",
    "prosody": "Prosody", "prosody-nohistory": "Prosody, history off",
}
VARIANT_ORDER = list(VARIANT_NAMES)


def get(r: dict, path: str):
    for p in path.split("."):
        if not isinstance(r, dict) or p not in r:
            return None
        r = r[p]
    return r


# Each metric: label, unit, how to read it from one result line, which way is better.
class M:
    def __init__(self, label, unit, fn, better="higher", key=False):
        self.label, self.unit, self.fn, self.better, self.key = label, unit, fn, better, key


def lat(prefix: str, label: str, pcts=("p50", "p99"), key_p50=False):
    out = []
    for p in pcts:
        name = {"p50": "typical (p50)", "p90": "p90", "p99": "slowest 1% (p99)", "p999": "slowest 0.1% (p99.9)", "max": "worst"}[p]
        out.append(M(f"{label}, {name}", "ms", lambda r, p=p: get(r, f"{prefix}.{p}_ms"), "lower", key=(key_p50 and p == "p50")))
    return out


def cpu(r):
    return get(r, "resources.cpu_pct")


def per_conn_kib(r):
    before, med = get(r, "resources.rss_mib_before"), get(r, "resources.rss_mib_median")
    n = (r.get("users") or 0) - (r.get("failures") or 0)
    if before is None or med is None or n <= 0:
        return None
    return (med - before) * 1024 / n


def cpu_ms_per_1k(r):
    s, n = get(r, "resources.cpu_seconds"), r.get("messages_delivered")
    if not s or not n:
        return None
    return 1000 * s / n * 1000


METRICS = {
    "login-plain": [M("Sign-ins per second", "/s", lambda r: r.get("logins_per_s"), key=True),
                    *lat("latency", "Sign-in time"), M("Server CPU", "%", cpu, "lower"),
                    M("Failed sign-ins", "", lambda r: r.get("failures"), "lower")],
    "login-scram": [M("Sign-ins per second", "/s", lambda r: r.get("logins_per_s"), key=True),
                    *lat("latency", "Sign-in time"),
                    M("Authentication step, typical", "ms", lambda r: get(r, "phases.auth.p50_ms"), "lower"),
                    M("Server CPU", "%", cpu, "lower"), M("Failed sign-ins", "", lambda r: r.get("failures"), "lower")],
    "latency": [*lat("round_trip", "Round trip", ("p50", "p99", "p999", "max"), key_p50=True),
                M("Messages per second", "/s", lambda r: r.get("messages_per_s"))],
    "throughput-100": [M("Messages per second", "/s", lambda r: r.get("messages_per_s"), key=True),
                       *lat("round_trip", "Round trip"), M("Server CPU", "%", cpu, "lower")],
    "throughput-500": [M("Messages per second", "/s", lambda r: r.get("messages_per_s"), key=True),
                       *lat("round_trip", "Round trip"), M("Server CPU", "%", cpu, "lower")],
    "throughput-4k": [M("Messages per second", "/s", lambda r: r.get("messages_per_s"), key=True),
                      M("Megabytes per second", "MB/s", lambda r: (r.get("messages_per_s") or 0) * (r.get("body_bytes") or 0) / 1e6),
                      *lat("round_trip", "Round trip"), M("Server CPU", "%", cpu, "lower")],
    "rate": [M("Highest rate kept (p99 < 100 ms, none lost)", "msg/s", lambda r: r.get("max_rate_per_s"), key=True)],
    "muc": [M("Highest posting rate kept", "posts/s", lambda r: r.get("max_rate_per_s")),
            M("Deliveries per second at that rate", "/s", lambda r: r.get("max_deliveries_per_s"), key=True)],
    "presence": [M("Highest status-change rate kept", "/s", lambda r: r.get("max_rate_per_s")),
                 M("Presence deliveries per second at that rate", "/s", lambda r: r.get("max_deliveries_per_s"), key=True)],
    "iq": [M("Pings answered per second", "/s", lambda r: r.get("iq_per_s"), key=True),
           *lat("round_trip", "Round trip"), M("Server CPU", "%", cpu, "lower")],
    "history": [M("History pages per second", "/s", lambda r: r.get("queries_per_s"), key=True),
                *lat("query_latency", "Page load time"), M("Server CPU", "%", cpu, "lower"),
                M("Short or failed pages", "", lambda r: (r.get("short_pages") or 0) + (r.get("errors") or 0), "lower")],
    "offline": [*lat("sign_in_to_all_delivered", "Sign-in to all 50 messages", key_p50=True),
                *lat("store", "Storing 50 messages"),
                M("Messages never delivered", "", lambda r: r.get("missing"), "lower")],
    "resume": [*lat("resume", "Resumption", key_p50=True), *lat("full_sign_in", "Full sign-in, for comparison", ("p50",)),
               M("Failed resumptions", "", lambda r: r.get("failures"), "lower")],
    "mixed": [M("Server CPU", "% of a core", cpu, "lower", key=True),
              M("CPU time per 1,000 messages", "ms", cpu_ms_per_1k, "lower"),
              *lat("latency", "Delivery"), M("Server memory", "MiB", lambda r: get(r, "resources.rss_mib_median"), "lower"),
              M("Messages lost", "", lambda r: max(0, (r.get("messages_sent") or 0) - (r.get("messages_delivered") or 0)), "lower")],
    "idle": [M("Memory per connection", "KiB", per_conn_kib, "lower", key=True),
             M("Server memory with everyone online", "MiB", lambda r: get(r, "resources.rss_mib_median"), "lower"),
             M("Server memory before", "MiB", lambda r: get(r, "resources.rss_mib_before"), "lower"),
             M("Server CPU while idle", "%", cpu, "lower"),
             *lat("sign_in", "Sign-in time, 200 at once", ("p50",)),
             M("Failed sign-ins", "", lambda r: r.get("failures"), "lower")],
}

SWEEPS = {"rate": "messages", "muc": "deliveries", "presence": "deliveries"}


def fmt(v, unit: str = "") -> str:
    if v is None:
        return "-"
    if isinstance(v, str):
        return v
    a = abs(v)
    if unit == "" and float(v).is_integer():
        s = f"{int(v):,}"
    elif a >= 100:
        s = f"{v:,.0f}"
    elif a >= 10:
        s = f"{v:,.1f}"
    elif a >= 1:
        s = f"{v:.2f}"
    else:
        s = f"{v:.3f}".rstrip("0").rstrip(".") if v else "0"
    return s


def unit_suffix(unit: str) -> str:
    return {"ms": " ms", "%": "%", "KiB": " KiB", "MiB": " MiB", "MB/s": " MB/s", "% of a core": "%"}.get(unit, "")


def ratio_text(q, x, better: str) -> str:
    if q is None or x is None or q == 0 or x == 0:
        return "-"
    r = (q / x) if better == "higher" else (x / q)
    if r >= 1:
        return f"{r:.1f}× better" if r < 10 else f"{r:.0f}× better"
    inv = 1 / r
    return f"{inv:.1f}× worse" if inv < 10 else f"{inv:.0f}× worse"


def load(d: Path):
    recs = [json.loads(l) for l in (d / "raw.jsonl").read_text().splitlines() if l.strip()]
    env = json.loads((d / "environment.json").read_text()) if (d / "environment.json").exists() else {}
    return recs, env


def main(d: Path | str) -> None:
    d = Path(d)
    recs, env = load(d)
    by = defaultdict(list)          # (scenario, variant) -> result lines (summary lines for sweeps)
    steps = defaultdict(list)       # (scenario, variant) -> step lines
    errors = []
    for r in recs:
        sid, v = r.get("scenario_id"), r.get("variant")
        if "error" in r:
            errors.append(f"{v} / {sid}, round {r.get('round')}: {r['error']}")
            continue
        if r.get("kind") == "step":
            steps[(sid, v)].append(r)
        elif r.get("kind") == "summary" or sid not in SWEEPS:
            by[(sid, v)].append(r)

    scen_ids = list(dict.fromkeys(r.get("scenario_id") for r in recs if r.get("scenario_id")))
    variants = [v for v in VARIANT_ORDER if any(k[1] == v for k in by)]
    titles = env.get("scenarios", {})
    summary: dict = {"environment": env, "scenarios": {}}
    lines: list[str] = []
    w = lines.append

    # A sweep that never failed a step only shows a floor: the server can do at least that much.
    def open_top(sid, v) -> bool:
        st = steps.get((sid, v), [])
        return bool(st) and sid in SWEEPS and all(r.get("pass") for r in st)

    def ge(sid, v, m: M) -> str:
        return "≥ " if m.better == "higher" and open_top(sid, v) else ""

    def lowest(sid) -> float | None:
        rates = [r["offered_per_s"] for (k, _), rs in steps.items() if k == sid for r in rs]
        return min(rates) if rates else None

    def shown(sid, v, m: M, x) -> str:
        """A sweep that failed its first step has no rate to show, only that it's under the lowest."""
        if x is None:
            return "-"
        if sid in SWEEPS and x == 0 and lowest(sid):
            fan = next((r.get("fanout", 1) for r in steps.get((sid, v), [])), 1)
            low = lowest(sid) * (fan if "eliveries" in m.label else 1)
            return f"< {fmt(low, '')}"
        return ge(sid, v, m) + fmt(x, m.unit) + unit_suffix(m.unit)

    def ratio(sid, q, o, m: M, vq, vo) -> str:
        if sid in SWEEPS and vo == 0 and vq and lowest(sid):
            fan = next((r.get("fanout", 1) for r in steps.get((sid, o), [])), 1)
            low = lowest(sid) * (fan if "eliveries" in m.label else 1)
            return f"> {vq / low:.0f}× better"
        rt = ratio_text(vq, vo, m.better)
        return ("≥ " if ge(sid, q, m) and rt != "-" and not ge(sid, o, m) else "") + rt

    def cell(sid, v, m: M):
        vals = [x for x in (m.fn(r) for r in by.get((sid, v), [])) if x is not None]
        if not vals:
            return None, False
        med = statistics.median(vals)
        spread = len(vals) > 1 and med and (max(vals) - min(vals)) / abs(med) > 0.10
        return med, spread

    # ---- headline
    head_rows = []

    def headline(title: str, intro: str, trio: tuple[str, str, str], collect: bool) -> None:
        q, e, p = trio
        rows = []
        for sid in scen_ids:
            for m in METRICS.get(sid, []):
                if not m.key:
                    continue
                vals = {s: cell(sid, s, m) for s in trio}
                if vals[q][0] is None or all(vals[s][0] is None for s in (e, p)):
                    continue
                row = [f"{short_title(sid, titles)}: {m.label}"]
                for s in trio:
                    v, sp = vals[s]
                    row.append(shown(sid, s, m, v) + (" ✱" if sp else ""))
                for o in (e, p):
                    row.append(ratio(sid, q, o, m, vals[q][0], vals[o][0]))
                rows.append("| " + " | ".join(row) + " |")
                if collect:
                    head_rows.append((sid, m, {"quark": vals[q], "ejabberd": vals[e], "prosody": vals[p]}))
        if not rows:
            return
        w(f"## {title}\n")
        w(intro + "\n")
        w("| Test | Quark | ejabberd | Prosody | Quark vs ejabberd | Quark vs Prosody |")
        w("|---|---|---|---|---|---|")
        for r in rows:
            w(r)
        w("")

    rounds = env.get("repeat", 0)
    how = ("One round, so there's no spread to mark." if rounds == 1 else
           "Medians over every round; ✱ marks a result whose rounds\ndiffered by more than 10%.")
    headline("Headline: default settings", "Each server as it ships, history on. " + how,
             ("quark", "ejabberd", "prosody"), True)
    headline("History off: routing only",
             "The same servers with message history turned off, which measures how fast each one moves\n"
             "stanzas between people.", ("quark-nohistory", "ejabberd-nohistory", "prosody-nohistory"), False)

    # ---- charts for the headline
    chart_dir = d / "charts"
    chart_dir.mkdir(exist_ok=True)
    made = []
    for sid, m, vals in head_rows:
        items = [(NAMES[s], vals[s][0], s) for s in SERVERS if vals[s][0] is not None]
        if len(items) < 2:
            continue
        name = f"{sid}.svg"
        sub = ("Higher is better" if m.better == "higher" else "Lower is better") + (f" · {m.unit}" if m.unit else "")
        charts.bars(chart_dir / name, f"{short_title(sid, titles)}: {m.label}", sub, items, m.unit)
        made.append(name)
    for sid, unit in SWEEPS.items():
        series = {}
        for v in variants:
            pts = sweep_points(steps.get((sid, v), []))
            if pts:
                series[v] = pts
        if series:
            name = f"{sid}-sweep.svg"
            charts.sweep(chart_dir / name, f"{short_title(sid, titles)}: slowest 1% vs offered load",
                         f"p99 latency (ms) as the offered rate rises · dashed line: the 100 ms target",
                         {VARIANT_NAMES[v]: (pts, base_server(v), "nohistory" in v) for v, pts in series.items()},
                         x_label=f"offered rate per second")
            made.append(name)
    if made:
        w("## Charts\n")
        for n in made:
            w(f"![{n}](charts/{n})\n")

    # ---- every scenario
    w("## Every test\n")
    for sid in scen_ids:
        ms = METRICS.get(sid)
        if not ms:
            continue
        vs = [v for v in variants if (sid, v) in by]
        if not vs:
            continue
        w(f"### {titles.get(sid, sid)}\n")
        w("| | " + " | ".join(VARIANT_NAMES[v] for v in vs) + " |")
        w("|---|" + "---|" * len(vs))
        sdata = {}
        for m in ms:
            row = [m.label + (f" ({m.unit})" if m.unit and m.unit not in ("/s",) else "")]
            vals = {}
            for v in vs:
                x, sp = cell(sid, v, m)
                vals[v] = x
                row.append(shown(sid, v, m, x).replace(unit_suffix(m.unit), "") + (" ✱" if sp else ""))
            w("| " + " | ".join(row) + " |")
            sdata[m.label] = vals
        extra = notes_for(sid, vs, by)
        w("")
        for e in extra:
            w(f"- {e}")
        if extra:
            w("")
        if sid in SWEEPS:
            w(sweep_table(sid, vs, steps))
        summary["scenarios"][sid] = sdata

    # ---- how
    w("## Setup\n")
    if env:
        w(f"- Run on {env.get('date')}, profile `{env.get('profile')}`, {env.get('repeat')} round(s), took {round(env.get('seconds', 0) / 60)} min.")
        w(f"- {env.get('cpu_model')}, {env.get('cpus')} CPUs, {round(env.get('memory_mib', 0) / 1024)} GiB, Linux {env.get('kernel')}, Docker {env.get('docker')}.")
        w(f"- Each server on CPUs {env.get('server_cpus')} with {env.get('server_memory')} of memory; the load generator on CPUs {env.get('loadgen_cpus')}.")
        vers = env.get("versions", {})
        w("- Versions: " + ", ".join(f"{VARIANT_NAMES.get(k, k)}: {v}" for k, v in vers.items()) + ".")
        if env.get("quark_commit"):
            w(f"- Quark built from commit `{env['quark_commit']}`.")
        for name, img in env.get("images", {}).items():
            dig = (img.get("digest") or "").split(",")[0]
            w(f"- {name} image: `{img.get('image')}`" + (f" (`{dig}`)" if dig else ""))
        w("")
    lg = loadgen_hot(recs, cpu_count(env.get("loadgen_cpus", "")))
    if lg:
        w("Load generator busy (over 90% of its CPUs) during: " + ", ".join(lg) +
          ". Those results may be limited by the load generator, not the server.\n")
    if errors:
        w("Errors:\n")
        for e in errors:
            w(f"- {e}")
        w("")
    (d / "report.md").write_text("# Results\n\n" + "\n".join(lines) + "\n")
    (d / "summary.json").write_text(json.dumps(summary, indent=2, default=str))


def base_server(v: str) -> str:
    return v.split("-")[0]


def short_title(sid: str, titles: dict) -> str:
    return {
        "login-plain": "Sign-ins (PLAIN)", "login-scram": "Sign-ins (SCRAM)", "latency": "Message round trip",
        "throughput-100": "Throughput, 100 conversations", "throughput-500": "Throughput, 500 conversations",
        "throughput-4k": "Throughput, 4 KB messages", "rate": "Fixed-rate messaging", "muc": "Group chats",
        "presence": "Presence", "iq": "Server pings", "history": "History catch-up", "offline": "Offline messages",
        "resume": "Stream resumption", "mixed": "Community server day", "idle": "Idle connections",
    }.get(sid, titles.get(sid, sid))


def sweep_points(step_lines: list[dict]) -> list[tuple[float, float]]:
    """Median p99 per offered rate over the rounds, only for rates every round reached."""
    per = defaultdict(list)
    for r in step_lines:
        p99 = get(r, "latency.p99_ms")
        if p99 is not None:
            per[r["offered_per_s"]].append(p99)
    return sorted((k, statistics.median(v)) for k, v in per.items())


def sweep_table(sid: str, vs: list[str], steps) -> str:
    rates = sorted({r["offered_per_s"] for v in vs for r in steps.get((sid, v), [])})
    if not rates:
        return ""
    out = ["<details><summary>Every step (median p99 ms; ✗ = failed: late, lost, or the senders fell behind)</summary>\n",
           "| offered/s | " + " | ".join(VARIANT_NAMES[v] for v in vs) + " |", "|---|" + "---|" * len(vs)]
    for rate in rates:
        row = [fmt(rate, "")]
        for v in vs:
            rs = [r for r in steps.get((sid, v), []) if r["offered_per_s"] == rate]
            if not rs:
                row.append("")
                continue
            p = statistics.median(get(r, "latency.p99_ms") or 0 for r in rs)
            ok = all(r.get("pass") for r in rs)
            lost = sum(r.get("lost", 0) for r in rs)
            cpu = [get(r, "resources.cpu_pct") for r in rs if get(r, "resources.cpu_pct") is not None]
            txt = f"{fmt(p, 'ms')}" + ("" if ok else " ✗") + (f", {lost:,} lost" if lost else "")
            if cpu:
                txt += f" · CPU {statistics.median(cpu):.0f}%"
            row.append(txt)
        out.append("| " + " | ".join(row) + " |")
    out.append("\n</details>\n")
    return "\n".join(out)


def notes_for(sid: str, vs: list[str], by) -> list[str]:
    out = []
    if sid.startswith("login"):
        mechs = {v: by[(sid, v)][0].get("mech") for v in vs if by.get((sid, v))}
        out.append("Mechanism used: " + ", ".join(f"{VARIANT_NAMES[v]} {m}" for v, m in mechs.items()) + ".")
        miss = {v: by[(sid, v)][0].get("client_hash_misses", 0) for v in vs if by.get((sid, v))}
        if any(miss.values()):
            out.append("Servers that send a new salt on every sign-in (" + ", ".join(VARIANT_NAMES[v] for v, n in miss.items() if n) +
                       ") make the client hash the password each time; that client time is left out of the sign-in times.")
    return out


def cpu_count(spec: str) -> int:
    """'2-3' or '0,2,4-7' -> number of CPUs."""
    n = 0
    for part in filter(None, spec.split(",")):
        a, _, b = part.partition("-")
        n += (int(b) - int(a) + 1) if b else 1
    return n or 1


def loadgen_hot(recs: list[dict], cpus: int) -> list[str]:
    hot = set()
    for r in recs:
        p = get(r, "resources.loadgen_cpu_pct")
        if p is not None and p > 90 * cpus:
            hot.add(f"{VARIANT_NAMES.get(r.get('variant'), r.get('variant'))} / {r.get('scenario_id')}")
    return sorted(hot)


if __name__ == "__main__":
    main(Path(sys.argv[1]))
