import type { ReactNode } from "react";
import { count } from "../lib/format";
import s from "./Flow.module.css";

type Pace = "still" | "slow" | "steady" | "busy";

export function paceFor(perSecond: number | null): Pace {
  if (perSecond === null || perSecond < 0.5) return "still";
  if (perSecond < 5) return "slow";
  if (perSecond < 40) return "steady";
  return "busy";
}

function Wire({ dir, pace, off, label }: { dir: "right" | "left"; pace: Pace; off?: boolean; label: string }) {
  return (
    <div className={s.wire} data-dir={dir} data-pace={off ? "still" : pace} data-off={off ? "" : undefined} aria-hidden="true">
      <span className={s.track} />
      <span className={s.runner}>
        <svg viewBox="0 0 12 12" width="12" height="12" className={s.chevron}>
          <path d="M3 1.5 8.5 6 3 10.5" />
        </svg>
      </span>
      <span className={s.wireLabel}>{label}</span>
    </div>
  );
}

function Node({ figure, label, children, tone }: { figure?: ReactNode; label: ReactNode; children?: ReactNode; tone?: "hub" | "off" }) {
  return (
    <div className={s.node} data-tone={tone}>
      {figure !== undefined && <span className={s.figure}>{figure}</span>}
      <span className={s.nodeLabel}>{label}</span>
      {children}
    </div>
  );
}

/**
 * The overview's signature: devices on one side, other servers on the other, this server between them, each link a
 * quark line whose arrow travels at the pace of the traffic. Still when idle and under reduced motion.
 */
export function Flow({ devices, s2sIn, s2sOut, federation, pace, hub }: { devices: number; s2sIn: number; s2sOut: number; federation: boolean; pace: Pace; hub: ReactNode }) {
  const links = s2sIn + s2sOut;
  return (
    <div className={s.box}>
    <div className={s.flow} role="group" aria-label={`${count(devices)} devices online, ${federation ? `${count(links)} links to other servers` : "chat with other servers is off"}`}>
      <Node figure={<span className="num">{count(devices)}</span>} label={devices === 1 ? "device online" : "devices online"} />
      <div className={s.wires}>
        <Wire dir="right" pace={pace} label="" />
      </div>
      <Node label={hub} tone="hub" />
      <div className={s.wires} data-pair="">
        <Wire dir="right" pace={pace} off={!federation} label={federation ? `${count(s2sOut)} out` : ""} />
        <Wire dir="left" pace={pace} off={!federation} label={federation ? `${count(s2sIn)} in` : ""} />
      </div>
      <Node figure={federation ? <span className="num">{count(links)}</span> : "Off"} label={federation ? (links === 1 ? "server link" : "server links") : "other servers"} tone={federation ? undefined : "off"} />
    </div>
    </div>
  );
}
