"""Static SVG charts for the report. They follow the page's light or dark theme and use the
first three slots of a palette checked for colour-blind separation, one per server, always the
same server in the same colour."""
from __future__ import annotations

import math
from html import escape
from pathlib import Path

STYLE = """<style>
svg{--bg:#ffffff;--ink:#191919;--ink2:#666666;--grid:#e6e6e6;--quark:#257de0;--ejabberd:#f47230;--prosody:#00b894;font-family:-apple-system,BlinkMacSystemFont,"Segoe UI",Helvetica,Arial,sans-serif}
@media (prefers-color-scheme: dark){svg{--bg:#191919;--ink:#efefef;--ink2:#9c9c9c;--grid:#333333;--quark:#338ced;--ejabberd:#e76624;--prosody:#00a888}}
.bg{fill:var(--bg)}.t{fill:var(--ink);font-size:15px;font-weight:600}.s{fill:var(--ink2);font-size:12px}
.l{fill:var(--ink);font-size:13px}.v{fill:var(--ink);font-size:13px;font-variant-numeric:tabular-nums}
.ax{fill:var(--ink2);font-size:11px;font-variant-numeric:tabular-nums}.g{stroke:var(--grid);stroke-width:1}
.quark{fill:var(--quark);stroke:var(--quark)}.ejabberd{fill:var(--ejabberd);stroke:var(--ejabberd)}.prosody{fill:var(--prosody);stroke:var(--prosody)}
.ln{fill:none;stroke-width:2;stroke-linejoin:round;stroke-linecap:round}.dash{stroke-dasharray:5 4}
.ring{stroke:var(--bg);stroke-width:2}.slo{stroke:var(--ink2);stroke-width:1;stroke-dasharray:3 3}
</style>"""


def human(v: float, unit: str = "") -> str:
    if v is None:
        return ""
    a = abs(v)
    if a >= 1e6:
        s = f"{v / 1e6:.1f}M"
    elif a >= 10_000:
        s = f"{v / 1e3:.0f}k"
    elif a >= 1000:
        s = f"{v:,.0f}"
    elif a >= 10:
        s = f"{v:.0f}" if a >= 100 else f"{v:.1f}"
    elif a >= 1:
        s = f"{v:.2f}"
    else:
        s = f"{v:.2f}" if a >= 0.01 else f"{v:.3f}"
    return s + ({"ms": " ms", "%": "%", "KiB": " KiB", "MiB": " MiB", "% of a core": "%", "MB/s": " MB/s"}.get(unit, ""))


def bars(path: Path, title: str, subtitle: str, items: list[tuple[str, float, str]], unit: str) -> None:
    """Horizontal bars, one per server, value at the end of each bar."""
    W, left, right, top, bar, gap = 640, 96, 96, 62, 22, 14
    H = top + len(items) * (bar + gap) + 6
    vmax = max(v for _, v, _ in items) or 1
    span = W - left - right
    out = [f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {W} {H}" width="{W}" height="{H}" role="img" aria-label="{escape(title)}">',
           STYLE, f'<rect class="bg" width="{W}" height="{H}" rx="8"/>',
           f'<text class="t" x="16" y="26">{escape(title)}</text>', f'<text class="s" x="16" y="45">{escape(subtitle)}</text>']
    for i, (label, v, cls) in enumerate(items):
        y = top + i * (bar + gap)
        w = max(2.0, span * v / vmax)
        r = min(4.0, w / 2)
        # Square at the baseline, rounded at the data end.
        d = (f"M{left},{y} H{left + w - r} Q{left + w},{y} {left + w},{y + r} V{y + bar - r} "
             f"Q{left + w},{y + bar} {left + w - r},{y + bar} H{left} Z")
        out.append(f'<text class="l" x="{left - 10}" y="{y + bar / 2 + 4.5}" text-anchor="end">{escape(label)}</text>')
        out.append(f'<path class="{cls}" d="{d}"><title>{escape(label)}: {escape(human(v, unit))}</title></path>')
        out.append(f'<text class="v" x="{left + w + 8}" y="{y + bar / 2 + 4.5}">{escape(human(v, unit))}</text>')
    out.append("</svg>")
    path.write_text("\n".join(out))


def tick(t: float) -> str:
    if t >= 10_000:
        return f"{t / 1000:g}k"
    return f"{t:,.0f}" if t >= 1 else f"{t:g}"


def _ticks(lo: float, hi: float) -> list[float]:
    out = []
    e = math.floor(math.log10(lo))
    while 10 ** e <= hi * 1.0001:
        for m in (1, 2, 5):
            t = m * 10 ** e
            if lo * 0.9999 <= t <= hi * 1.0001:
                out.append(t)
        e += 1
    return out


def sweep(path: Path, title: str, subtitle: str, series: dict[str, tuple[list, str, bool]], x_label: str,
          slo: float = 100.0) -> None:
    """p99 latency against offered rate, both on log scales. Failed steps get a hollow marker."""
    W, H = 720, 380
    L, R, T, B = 64, 150, 62, 48
    pts = [p for s in series.values() for p in s[0]]
    xs = [p[0] for p in pts]
    ys = [min(p[1], 1e5) for p in pts] + [slo]
    xlo, xhi = min(xs), max(xs)
    ylo = max(0.1, 10 ** math.floor(math.log10(max(0.1, min(ys)))))
    yhi = 10 ** math.ceil(math.log10(max(ys)))
    if xhi <= xlo:
        xhi = xlo * 2

    def X(x):
        return L + (W - L - R) * (math.log10(x) - math.log10(xlo)) / (math.log10(xhi) - math.log10(xlo))

    def Y(y):
        y = min(max(y, ylo), yhi)
        return H - B - (H - T - B) * (math.log10(y) - math.log10(ylo)) / (math.log10(yhi) - math.log10(ylo))

    out = [f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {W} {H}" width="{W}" height="{H}" role="img" aria-label="{escape(title)}">',
           STYLE, f'<rect class="bg" width="{W}" height="{H}" rx="8"/>',
           f'<text class="t" x="16" y="26">{escape(title)}</text>', f'<text class="s" x="16" y="45">{escape(subtitle)}</text>']
    for t in _ticks(ylo, yhi):
        if t in (1, 10, 100, 1000, 10000, 100000) or t == ylo:
            out.append(f'<line class="g" x1="{L}" x2="{W - R}" y1="{Y(t):.1f}" y2="{Y(t):.1f}"/>')
            out.append(f'<text class="ax" x="{L - 8}" y="{Y(t) + 4:.1f}" text-anchor="end">{tick(t)}</text>')
    for t in _ticks(xlo, xhi):
        out.append(f'<text class="ax" x="{X(t):.1f}" y="{H - B + 18}" text-anchor="middle">{tick(t)}</text>')
    out.append(f'<text class="ax" x="{(L + W - R) / 2}" y="{H - 12}" text-anchor="middle">{escape(x_label)}</text>')
    out.append(f'<line class="slo" x1="{L}" x2="{W - R}" y1="{Y(slo):.1f}" y2="{Y(slo):.1f}"/>')
    labels = []
    for name, (p, cls, dashed) in series.items():
        if not p:
            continue
        d = " ".join(f"{'M' if i == 0 else 'L'}{X(x):.1f},{Y(y):.1f}" for i, (x, y) in enumerate(p))
        out.append(f'<path class="ln {cls}{" dash" if dashed else ""}" d="{d}" style="fill:none"/>')
        for x, y in p:
            tip = f"{name}: {human(x)}/s offered, p99 {human(y, 'ms')}"
            out.append(f'<circle class="{cls} ring" cx="{X(x):.1f}" cy="{Y(y):.1f}" r="4"><title>{escape(tip)}</title></circle>')
        lx, ly = p[-1]
        labels.append([Y(ly), name, cls])
    # Direct labels at the end of each line, nudged apart so they don't overlap.
    labels.sort()
    for i in range(1, len(labels)):
        if labels[i][0] - labels[i - 1][0] < 15:
            labels[i][0] = labels[i - 1][0] + 15
    for y, name, cls in labels:
        out.append(f'<circle class="{cls}" cx="{W - R + 14}" cy="{y:.1f}" r="4"/>')
        out.append(f'<text class="l" x="{W - R + 24}" y="{y + 4.5:.1f}">{escape(name)}</text>')
    out.append("</svg>")
    path.write_text("\n".join(out))
