import { useEffect, useRef, useState, type ReactNode } from "react";
import { Icon } from "./Icon";
import s from "./bits.module.css";

export type LineState = "ok" | "starting" | "fault" | "off" | "attention" | "unknown";

/** Gluon's state glyph, shared by the family: the form of a 2px line says the state, colour only confirms it. */
export function StateLine({ state, label, className }: { state: LineState; label?: ReactNode; className?: string }) {
  return (
    <span className={[s.stateWrap, className].filter(Boolean).join(" ")}>
      <span className={s.state} data-state={state} aria-hidden="true" />
      {label && <span className={s.stateLabel}>{label}</span>}
    </span>
  );
}

export function Notice({ tone = "neutral", children, action }: { tone?: "neutral" | "attention" | "fault"; children: ReactNode; action?: ReactNode }) {
  return (
    <div className={s.notice} data-tone={tone} role={tone === "fault" ? "alert" : "status"}>
      <StateLine state={tone === "fault" ? "fault" : tone === "attention" ? "attention" : "ok"} />
      <div className={s.noticeText}>{children}</div>
      {action && <div className={s.noticeAction}>{action}</div>}
    </div>
  );
}

/** Waits a beat before showing, so a fast load never flashes grey. */
export function Skeleton({ w, h = 14, r, className }: { w?: number | string; h?: number | string; r?: number; className?: string }) {
  return <span className={[s.skeleton, className].filter(Boolean).join(" ")} style={{ width: w, height: h, borderRadius: r }} aria-hidden="true" />;
}

export async function copyText(text: string): Promise<boolean> {
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    try {
      const ta = document.createElement("textarea");
      ta.value = text;
      ta.setAttribute("readonly", "");
      ta.style.position = "fixed";
      ta.style.opacity = "0";
      document.body.append(ta);
      ta.select();
      const ok = document.execCommand("copy");
      ta.remove();
      return ok;
    } catch {
      return false;
    }
  }
}

/** `name` is the accessible name while idle when the visible label alone wouldn't say what gets copied. */
export function CopyButton({ text, label = "Copy", copiedLabel = "Copied", size = "md", variant = "secondary", iconOnly, name }: { text: string; label?: string; copiedLabel?: string; size?: "sm" | "md"; variant?: "secondary" | "ghost"; iconOnly?: boolean; name?: string }) {
  const [state, setState] = useState<"idle" | "done" | "failed">("idle");
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  useEffect(() => () => clearTimeout(timer.current), []);
  async function copy() {
    const ok = await copyText(text);
    setState(ok ? "done" : "failed");
    clearTimeout(timer.current);
    timer.current = setTimeout(() => setState("idle"), 2000);
  }
  const shown = state === "done" ? copiedLabel : state === "failed" ? "Select and copy" : label;
  return (
    <button type="button" className={s.copy} data-size={size} data-variant={variant} data-icon-only={iconOnly ? "" : undefined} data-state={state} onClick={copy} aria-label={iconOnly ? shown : name && state === "idle" ? name : undefined}>
      <span className={s.copyIcons} aria-hidden="true">
        <Icon name="copy" size={16} className={s.copyA} />
        <Icon name="check" size={16} className={s.copyB} />
      </span>
      {!iconOnly && <span className={s.copyText}>{shown}</span>}
      <span className="sr-only" aria-live="polite">
        {state === "done" ? "Copied" : ""}
      </span>
    </button>
  );
}

/** A value to copy: a command, a link, a config line. Shown in full and selectable. */
export function CopyField({ value, label, multiline }: { value: string; label: string; multiline?: boolean }) {
  return (
    <div className={s.copyField} data-multiline={multiline ? "" : undefined}>
      <code className={s.copyValue} aria-label={label}>
        {value}
      </code>
      <CopyButton text={value} size="sm" />
    </div>
  );
}

/** Empty states draw the quark line with one end open: nothing joined yet. */
export function Empty({ title, children, action }: { title: string; children?: ReactNode; action?: ReactNode }) {
  return (
    <div className={s.empty}>
      <svg width="88" height="28" viewBox="0 0 88 28" aria-hidden="true" className={s.emptyArt}>
        <circle cx="6" cy="14" r="4" fill="currentColor" />
        <path d="M6 14H70" stroke="currentColor" strokeWidth="2" strokeLinecap="round" />
        <path d="M34 8l6 6-6 6" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" />
        <circle cx="80" cy="14" r="4" fill="none" stroke="currentColor" strokeWidth="1.6" strokeDasharray="2.4 2.4" />
      </svg>
      <p className={s.emptyTitle}>{title}</p>
      {children && <div className={s.emptyBody}>{children}</div>}
      {action}
    </div>
  );
}
