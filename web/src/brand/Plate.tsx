import s from "./Plate.module.css";

type P = readonly [number, number];

/** Arrowhead at the middle of a straight line from a to b, in the Mark's proportions. */
function arrow(a: P, b: P, size = 7): string {
  const dx = b[0] - a[0];
  const dy = b[1] - a[1];
  const len = Math.hypot(dx, dy);
  const ux = dx / len;
  const uy = dy / len;
  const mx = (a[0] + b[0]) / 2 + ux * size * 0.5;
  const my = (a[1] + b[1]) / 2 + uy * size * 0.5;
  const bx = mx - ux * size * 1.9;
  const by = my - uy * size * 1.9;
  const w = size * 1.25;
  const f = (n: number) => n.toFixed(1);
  return `M${f(bx + uy * w)} ${f(by - ux * w)}L${f(mx)} ${f(my)}L${f(bx - uy * w)} ${f(by + ux * w)}`;
}

const HUB: P = [250, 190];
const IN: P[] = [
  [40, 70],
  [30, 205],
  [70, 330],
];
const OUT: P[] = [
  [455, 95],
  [470, 290],
];

/**
 * The sign-in plate: phones and computers on the left sending into this server, and two other servers on the right,
 * every link a quark line with its arrow. It draws itself once.
 */
export function Plate() {
  const lines = [...IN.map((p) => [p, HUB] as const), ...OUT.map((p) => [HUB, p] as const)];
  return (
    <svg className={s.plate} viewBox="0 0 500 400" aria-hidden="true" preserveAspectRatio="xMidYMid meet">
      {lines.map(([a, b], i) => (
        <g key={i} className={s.link}>
          <line x1={a[0]} y1={a[1]} x2={b[0]} y2={b[1]} pathLength={1} className={s.line} style={{ animationDelay: `${120 + i * 70}ms` }} />
          <path d={arrow(a, b)} className={s.arrow} style={{ animationDelay: `${480 + i * 70}ms` }} />
        </g>
      ))}
      {IN.map((p, i) => (
        <circle key={`i${i}`} cx={p[0]} cy={p[1]} r={6} className={s.dot} />
      ))}
      {OUT.map((p, i) => (
        <circle key={`o${i}`} cx={p[0]} cy={p[1]} r={6} className={s.dotOpen} />
      ))}
      <circle cx={HUB[0]} cy={HUB[1]} r={13} className={s.hub} />
    </svg>
  );
}
