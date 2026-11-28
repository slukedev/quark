import { useEffect, useRef, useState } from "react";
import { ApiError, auth, call } from "../lib/api";
import { date } from "../lib/format";
import { transport } from "../lib/session";
import type { UpdateInfo } from "../lib/types";
import { CopyField, Notice, StateLine } from "../ui/bits";
import { Button } from "../ui/Button";
import { Dialog, DialogClose } from "../ui/Dialog";
import { toast } from "../ui/toast";
import s from "./Update.module.css";

type Phase = "idle" | "starting" | "installing" | "restarting" | "done" | "slow" | "failed";

const GIVE_UP_MS = 3 * 60_000;

/**
 * Installs a release and follows the server through its restart: the old process answers until it swaps binaries,
 * then nothing answers, then the new version does.
 */
export function UpdateDialog({ info, open, onOpenChange, onDone }: { info: UpdateInfo; open: boolean; onOpenChange: (o: boolean) => void; onDone: () => void }) {
  const [phase, setPhase] = useState<Phase>("idle");
  const [error, setError] = useState<string | null>(null);
  const stop = useRef<(() => void) | null>(null);

  useEffect(() => () => stop.current?.(), []);

  async function install() {
    setPhase("starting");
    setError(null);
    try {
      await call(transport(), "update.install", {});
    } catch (e) {
      setPhase("failed");
      setError(e instanceof ApiError ? e.message : "The update didn't start. Try again.");
      return;
    }
    setPhase("installing");
    const started = Date.now();
    let sawDown = false;
    let cancelled = false;
    stop.current = () => (cancelled = true);
    while (!cancelled) {
      await new Promise((r) => setTimeout(r, 1500));
      if (cancelled) return;
      try {
        const meta = await auth.meta(transport());
        if (meta.version === info.latest || (sawDown && meta.version !== info.current)) {
          setPhase("done");
          toast.success(`Updated to ${meta.version}`);
          onDone();
          return;
        }
      } catch {
        sawDown = true;
        setPhase("restarting");
      }
      if (Date.now() - started > GIVE_UP_MS) {
        setPhase("slow");
        return;
      }
    }
  }

  const busy = phase === "starting" || phase === "installing" || phase === "restarting";
  const tag = info.latest ? info.latest.split(".").slice(0, 2).join(".") : "";

  return (
    <Dialog
      open={open}
      onOpenChange={(o) => {
        if (busy && !o) return;
        onOpenChange(o);
      }}
      title={`Quark ${info.latest ?? ""}`}
      footer={
        info.canInstall && info.mode === "binary" ? (
          phase === "done" ? (
            <DialogClose render={<Button variant="primary" />}>Done</DialogClose>
          ) : (
            <>
              <DialogClose render={<Button variant="ghost" disabled={busy} />}>Later</DialogClose>
              <Button variant="primary" onClick={install} loading={busy} disabled={phase === "slow"}>
                Install and restart
              </Button>
            </>
          )
        ) : (
          <DialogClose render={<Button variant="secondary" />}>Close</DialogClose>
        )
      }
    >
      <p className={s.meta}>
        You have {info.current}
        {info.published ? `. Released ${date(info.published)}.` : "."}
      </p>
      {info.notes && (
        <ul className={s.notes}>
          {info.notes
            .split("\n")
            .map((l) => l.replace(/^[-*]\s*/, "").trim())
            .filter(Boolean)
            .slice(0, 12)
            .map((l, i) => (
              <li key={i}>{l}</li>
            ))}
        </ul>
      )}
      {info.url && (
        <a className={s.link} href={info.url} target="_blank" rel="noreferrer noopener">
          Release notes
        </a>
      )}
      {info.mode === "container" && (
        <div className={s.steps}>
          <p>Pull the new image, then recreate the container.</p>
          <CopyField label="Command" value={`docker pull ghcr.io/slukedev/quark:${tag}`} />
        </div>
      )}
      {phase !== "idle" && phase !== "failed" && (
        <div className={s.progress} role="status" aria-live="polite">
          <Step state={phase === "starting" || phase === "installing" ? "starting" : "ok"} label="Download and check" />
          <Step state={phase === "restarting" ? "starting" : phase === "done" ? "ok" : phase === "slow" ? "attention" : "off"} label="Restart" />
          <Step state={phase === "done" ? "ok" : "off"} label={`Back on ${info.latest}`} />
        </div>
      )}
      {phase === "slow" && <Notice tone="attention">Quark hasn't come back after three minutes. Check the server; the previous version is kept for rollback.</Notice>}
      {error && <Notice tone="fault">{error}</Notice>}
      {info.canInstall && info.mode === "binary" && phase === "idle" && <p className={s.fine}>Chat apps reconnect by themselves after the restart.</p>}
    </Dialog>
  );
}

function Step({ state, label }: { state: "ok" | "starting" | "off" | "attention"; label: string }) {
  return (
    <div className={s.step} data-state={state}>
      <StateLine state={state} label={label} />
    </div>
  );
}
