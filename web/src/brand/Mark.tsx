/**
 * Quark's mark is the line a Feynman diagram draws for a quark: a straight fermion line between two vertices, its
 * arrow at the middle saying which way it travels. Gluon's mark is the curly line that binds them.
 */
export const MARK = {
  line: "M4 17 20 7",
  arrow: "M11.73 15.71 14.04 10.73 8.55 10.63",
  a: [4, 17],
  b: [20, 7],
} as const;

export function Mark({ size = 24, title }: { size?: number; title?: string }) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" role={title ? "img" : undefined} aria-hidden={title ? undefined : true} aria-label={title}>
      <path d={MARK.line} stroke="currentColor" strokeWidth={2} strokeLinecap="round" />
      <path d={MARK.arrow} stroke="var(--mark-arrow, currentColor)" strokeWidth={2} strokeLinecap="round" strokeLinejoin="round" />
      <circle cx={MARK.a[0]} cy={MARK.a[1]} r={2.2} fill="currentColor" />
      <circle cx={MARK.b[0]} cy={MARK.b[1]} r={2.2} fill="currentColor" />
    </svg>
  );
}
