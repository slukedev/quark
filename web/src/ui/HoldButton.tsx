import { useEffect, useRef, useState } from "react";
import s from "./HoldButton.module.css";

const HOLD_MS = 1400;

/**
 * Hold to confirm, for the actions that can't be undone. Pointer and keyboard (Space or Enter held down) both work.
 * The sweep is a CSS transition, so it runs at the display's rate and releases quickly.
 */
export function HoldButton({ onConfirm, children, loading, disabled }: { onConfirm: () => void; children: string; loading?: boolean; disabled?: boolean }) {
  const [holding, setHolding] = useState(false);
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const fired = useRef(false);

  useEffect(() => () => clearTimeout(timer.current), []);

  function start() {
    if (disabled || loading || timer.current) return;
    fired.current = false;
    setHolding(true);
    timer.current = setTimeout(() => {
      timer.current = undefined;
      fired.current = true;
      setHolding(false);
      onConfirm();
    }, HOLD_MS);
  }

  function stop() {
    clearTimeout(timer.current);
    timer.current = undefined;
    setHolding(false);
  }

  return (
    <button
      type="button"
      className={s.hold}
      data-holding={holding ? "" : undefined}
      data-loading={loading ? "" : undefined}
      disabled={disabled}
      aria-busy={loading || undefined}
      aria-label={/hold/i.test(children) ? children : `${children}, hold to confirm`}
      onPointerDown={(e) => {
        if (e.button !== 0) return;
        e.currentTarget.setPointerCapture(e.pointerId);
        start();
      }}
      onPointerUp={stop}
      onPointerCancel={stop}
      onLostPointerCapture={stop}
      onKeyDown={(e) => {
        if ((e.key === " " || e.key === "Enter") && !e.repeat) {
          e.preventDefault();
          start();
        }
      }}
      onKeyUp={(e) => {
        if (e.key === " " || e.key === "Enter") stop();
      }}
      onBlur={stop}
      onContextMenu={(e) => e.preventDefault()}
    >
      <span className={s.label}>{loading ? "Working" : children}</span>
      <span className={s.fill} aria-hidden="true">
        <span className={s.inverse}>{loading ? "Working" : children}</span>
      </span>
    </button>
  );
}
