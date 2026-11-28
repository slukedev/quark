import { useLayoutEffect, useMemo, useRef, useState } from "react";
import { rate } from "../lib/format";
import { WINDOW, type Sample } from "../lib/traffic";
import s from "./TrafficChart.module.css";

function niceMax(v: number): number {
  if (v <= 1) return 1;
  const p = 10 ** Math.floor(Math.log10(v));
  for (const m of [1, 2, 2.5, 5, 10]) if (v <= m * p) return m * p;
  return 10 * p;
}

const H = 132;
const PAD_TOP = 10;
const PAD_RIGHT = 44;

/** Stanzas per second over the last ten minutes: a 2px line on recessive guides, with a crosshair readout. */
export function TrafficChart({ samples, label }: { samples: readonly Sample[]; label: string }) {
  const box = useRef<HTMLDivElement>(null);
  const [width, setWidth] = useState(600);
  const [hover, setHover] = useState<number | null>(null);

  useLayoutEffect(() => {
    const el = box.current;
    if (!el) return;
    const ro = new ResizeObserver(([e]) => e && setWidth(Math.max(200, Math.round(e.contentRect.width))));
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  const end = samples.at(-1)?.at ?? 0;
  // Until ten minutes have been seen, the axis spans what has been measured (at least a minute), so early points
  // aren't squeezed against the right edge.
  const span = Math.min(WINDOW, Math.max(60_000, end - (samples[0]?.at ?? end)));
  const start = end - span;
  const plotW = width - PAD_RIGHT;
  const points = samples.filter((p) => p.rate !== null);
  const max = niceMax(Math.max(0, ...points.map((p) => p.rate ?? 0)) * 1.15);

  const { line, area } = useMemo(() => {
    const x = (t: number) => ((t - start) / span) * plotW;
    const y = (v: number) => PAD_TOP + (1 - v / max) * (H - PAD_TOP - 1);
    let line = "";
    let area = "";
    let run: [number, number][] = [];
    const flush = () => {
      if (run.length > 1) {
        line += run.map(([px, py], i) => `${i ? "L" : "M"}${px.toFixed(1)} ${py.toFixed(1)}`).join("");
        area += `M${run[0]![0].toFixed(1)} ${H}` + run.map(([px, py]) => `L${px.toFixed(1)} ${py.toFixed(1)}`).join("") + `L${run.at(-1)![0].toFixed(1)} ${H}Z`;
      }
      run = [];
    };
    for (const p of samples) {
      if (p.rate === null) flush();
      else run.push([x(p.at), y(p.rate)]);
    }
    flush();
    return { line, area };
  }, [samples, start, span, plotW, max]);

  const hovered = hover !== null ? points[hover] : undefined;
  const hx = hovered ? ((hovered.at - start) / span) * plotW : 0;
  const hy = hovered ? PAD_TOP + (1 - (hovered.rate ?? 0) / max) * (H - PAD_TOP - 1) : 0;

  function onMove(e: React.PointerEvent<SVGSVGElement>) {
    if (!points.length) return;
    const r = e.currentTarget.getBoundingClientRect();
    const t = start + ((e.clientX - r.left) / plotW) * span;
    let best = 0;
    for (let i = 1; i < points.length; i++) if (Math.abs(points[i]!.at - t) < Math.abs(points[best]!.at - t)) best = i;
    setHover(best);
  }

  const ago = hovered ? Math.round((end - hovered.at) / 1000) : 0;

  return (
    <div className={s.chart} ref={box}>
      <svg
        width={width}
        height={H + 22}
        viewBox={`0 0 ${width} ${H + 22}`}
        role="img"
        aria-label={label}
        onPointerMove={onMove}
        onPointerLeave={() => setHover(null)}
        className={s.svg}
      >
        <line x1={0} x2={plotW} y1={PAD_TOP} y2={PAD_TOP} className={s.grid} />
        <line x1={0} x2={plotW} y1={(PAD_TOP + H) / 2} y2={(PAD_TOP + H) / 2} className={s.grid} />
        <line x1={0} x2={plotW} y1={H - 0.5} y2={H - 0.5} className={s.base} />
        <text x={plotW + 8} y={PAD_TOP + 4} className={s.tick}>
          {rate(max)}
        </text>
        <text x={plotW + 8} y={H} className={s.tick}>
          0
        </text>
        <path d={area} className={s.area} />
        <path d={line} className={s.line} />
        {points.length > 0 && <circle cx={plotW} cy={PAD_TOP + (1 - (points.at(-1)!.rate ?? 0) / max) * (H - PAD_TOP - 1)} r={3.5} className={s.now} />}
        {hovered && (
          <g>
            <line x1={hx} x2={hx} y1={PAD_TOP} y2={H} className={s.cross} />
            <circle cx={hx} cy={hy} r={4.5} className={s.dot} />
          </g>
        )}
        <text x={0} y={H + 17} className={s.tick}>
          {Math.round(span / 60_000)} min ago
        </text>
        <text x={plotW} y={H + 17} className={s.tick} textAnchor="end">
          now
        </text>
      </svg>
      {hovered && (
        <div className={s.readout} style={{ transform: `translateX(${Math.min(Math.max(hx - 60, 0), plotW - 120)}px)` }} aria-hidden="true">
          <strong className="num">{rate(hovered.rate ?? 0)}/s</strong>
          <span>{ago < 5 ? "now" : ago < 60 ? `${ago} s ago` : `${Math.round(ago / 60)} min ago`}</span>
        </div>
      )}
    </div>
  );
}
