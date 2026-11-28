import { useEffect, useEffectEvent, useId, useLayoutEffect, useMemo, useRef, useState } from "react";
import { ApiError } from "../lib/api";
import { useOmemo } from "../lib/data";
import { plural, relative } from "../lib/format";
import { useNow } from "../lib/hooks";
import { byAttention, deviceLabel, fingerprintGroups, legacyOnly, updatedAt } from "../lib/omemo";
import type { OmemoDevice } from "../lib/types";
import { CopyButton, Empty, Notice, Skeleton, StateLine } from "../ui/bits";
import { Button } from "../ui/Button";
import { ConfirmDialog } from "../ui/Dialog";
import { toast } from "../ui/toast";
import s from "./keys.module.css";

const EXIT_MS = 180;
const SETTLE_MS = 220;
const EASE_OUT = "cubic-bezier(0.23, 1, 0.32, 1)";
/** How much of the tail's top keys.module.css hides; it must stay under the surface it extends. */
const TAIL_CLIP = 16;

const reducedMotion = () => window.matchMedia("(prefers-reduced-motion: reduce)").matches;

/** How screen readers and dialogs name a device: its label, or "device 12345". */
function spoken(d: OmemoDevice): string {
  return deviceLabel(d) ?? `device ${d.id}`;
}

interface Shown {
  d: OmemoDevice;
  exiting: boolean;
}

/** Keeps rows that left the list on screen until their exit has played, at the place they had. */
function usePresence(list: OmemoDevice[] | undefined) {
  const [prev, setPrev] = useState(list);
  const [leaving, setLeaving] = useState<ReadonlyMap<number, { d: OmemoDevice; at: number }>>(new Map());
  if (list !== prev) {
    setPrev(list);
    if (prev && list) {
      const ids = new Set(list.map((d) => d.id));
      const next = new Map([...leaving].filter(([id]) => !ids.has(id)));
      prev.forEach((d, at) => {
        if (!ids.has(d.id) && !next.has(d.id)) next.set(d.id, { d, at });
      });
      setLeaving(next);
    }
  }
  const shown: Shown[] = (list ?? []).map((d) => ({ d, exiting: false }));
  for (const { d, at } of [...leaving.values()].sort((a, b) => a.at - b.at)) shown.splice(Math.min(at, shown.length), 0, { d, exiting: true });
  const done = (id: number) =>
    setLeaving((m) => {
      const next = new Map(m);
      next.delete(id);
      return next;
    });
  return { shown, done };
}

function Row({ d, exiting, now, onRemove, onExited }: { d: OmemoDevice; exiting: boolean; now: number; onRemove: () => void; onExited: () => void }) {
  const ref = useRef<HTMLLIElement>(null);
  const label = deviceLabel(d);
  const groups = fingerprintGroups(d.fingerprint);
  const at = updatedAt(d);
  const name = spoken(d);
  const finish = useEffectEvent(onExited);

  useLayoutEffect(() => {
    const el = ref.current;
    if (!exiting || !el) return;
    const away = reducedMotion() ? "none" : "translateX(-8px) scale(0.99)";
    const a = el.animate([{ opacity: 1, transform: "none" }, { opacity: 0, transform: away }], { duration: EXIT_MS, easing: EASE_OUT, fill: "forwards" });
    a.finished.then(finish, () => {});
    return () => a.cancel();
  }, [exiting]);

  const meta = [!groups ? "No keys" : null, at !== null ? `Updated ${relative(at, now)}` : null, groups && legacyOnly(d) ? "Old protocol" : null].filter((x) => x !== null);

  return (
    <li ref={ref} className={s.item} data-id={d.id} data-exiting={exiting ? "" : undefined} inert={exiting} aria-hidden={exiting || undefined}>
      <StateLine state={groups ? "ok" : "attention"} className={s.line} />
      <span className={s.text}>
        <span className={s.name} dir="auto" title={label ?? undefined}>
          {label ?? (
            <>
              Device <span className="num">{d.id}</span>
            </>
          )}
        </span>
        {meta.length > 0 && (
          <span className={s.meta}>
            {meta.map((m, i) => (
              <span key={m} className={i === 0 && !groups ? s.noKeys : undefined}>
                {i > 0 && " · "}
                {m}
              </span>
            ))}
          </span>
        )}
      </span>
      <Button variant="ghost" size="sm" icon="trash" className={s.remove} data-remove={d.id} label={`Remove ${name}`} onClick={onRemove} />
      {groups && (
        <div className={s.fp}>
          <div className={s.fpBox}>
            <code className={s.code} aria-label={`Fingerprint of ${name}`} translate="no">
              {groups.join(" ")}
            </code>
          </div>
          <CopyButton text={groups.join(" ")} size="sm" variant="ghost" name={`Copy fingerprint of ${name}`} />
        </div>
      )}
    </li>
  );
}

function KeysSkeleton() {
  return (
    <div aria-busy="true" aria-label="Loading">
      <Skeleton h="calc(2 * var(--keys-row))" className={s.skeleton} />
    </div>
  );
}

/**
 * The OMEMO devices of one account, with their fingerprints, and removing one. The member's own account page and an
 * admin's view of a person both use it; `surface` says what it sits on.
 */
export function EncryptionKeys({ jid, surface = "page", className }: { jid: string; surface?: "page" | "panel"; className?: string }) {
  const { devices, error, retry, remove } = useOmemo(jid);
  const ordered = useMemo(() => devices && byAttention(devices), [devices]);
  const { shown, done } = usePresence(ordered);
  const now = useNow(60_000);
  const headingId = useId();
  const listRef = useRef<HTMLUListElement>(null);
  const headingRef = useRef<HTMLHeadingElement>(null);
  const focusAfter = useRef<HTMLElement | null>(null);
  const places = useRef<Map<string, number> | null>(null);
  const tailRef = useRef<HTMLSpanElement>(null);
  const sectionRef = useRef<HTMLElement>(null);
  const height = useRef(0);
  const [confirming, setConfirming] = useState<OmemoDevice | null>(null);
  const [said, setSaid] = useState("");
  const stale = devices?.filter((d) => !fingerprintGroups(d.fingerprint)).length ?? 0;
  const order = shown.map((x) => x.d.id).join(",");

  const measure = useEffectEvent(() => {
    const list = listRef.current;
    places.current = list ? new Map([...list.querySelectorAll<HTMLElement>(":scope > li")].map((el) => [el.dataset.id ?? "", el.offsetTop])) : null;
    height.current = list?.offsetHeight ?? 0;
  });
  const hasList = shown.length > 0;

  // A new width moves every row, so the places a removal glides from are kept current.
  useEffect(() => {
    const list = listRef.current;
    if (!list || typeof ResizeObserver === "undefined") return;
    const ro = new ResizeObserver(() => measure());
    ro.observe(list);
    return () => ro.disconnect();
  }, [hasList]);

  // Rows glide to their new place when one leaves or comes back, and one that comes back fades in. The surface's lower
  // edge (a second copy of it, the tail) and the sections after this one glide up with them, so nothing overlaps.
  useLayoutEffect(() => {
    const list = listRef.current;
    const before = places.current;
    const tall = height.current;
    measure();
    if (!list || !before || reducedMotion()) return;
    const view = window.innerHeight;
    const shrunk = tall - list.offsetHeight;
    if (shrunk > 0.5) {
      const glide = (el: Element, by: number) => el.animate([{ transform: `translateY(${by}px)` }, { transform: "none" }], { duration: SETTLE_MS, easing: EASE_OUT });
      if (tailRef.current) glide(tailRef.current, Math.min(shrunk, list.offsetHeight - TAIL_CLIP));
      for (let next = sectionRef.current?.nextElementSibling; next && next.getBoundingClientRect().top < view; next = next.nextElementSibling) glide(next, shrunk);
    }
    for (const el of list.querySelectorAll<HTMLElement>(":scope > li")) {
      const top = el.getBoundingClientRect().top;
      if (top > view || top + el.offsetHeight < 0) continue;
      const was = before.get(el.dataset.id ?? "");
      if (was === undefined) el.animate([{ opacity: 0 }, { opacity: 1 }], { duration: SETTLE_MS, easing: EASE_OUT });
      else if (Math.abs(was - el.offsetTop) > 0.5) el.animate([{ transform: `translateY(${was - el.offsetTop}px)` }, { transform: "none" }], { duration: SETTLE_MS, easing: EASE_OUT });
    }
  }, [order]);

  function ask(d: OmemoDevice) {
    focusAfter.current = null;
    setConfirming(d);
  }

  function confirm(d: OmemoDevice) {
    const rest = shown.filter((x) => !x.exiting);
    const i = rest.findIndex((x) => x.d.id === d.id);
    const neighbour = rest[i + 1] ?? rest[i - 1];
    focusAfter.current = neighbour ? (listRef.current?.querySelector<HTMLElement>(`[data-remove="${neighbour.d.id}"]`) ?? null) : headingRef.current;
    const name = spoken(d);
    setSaid(`Removed ${name}`);
    remove(d.id).catch((e: unknown) => {
      setSaid("");
      toast.error(`Couldn't remove ${name}`, e instanceof ApiError ? e.message : "Try again.");
    });
    return Promise.resolve();
  }

  let body;
  if (error && !devices) {
    body = (
      <Notice tone="fault" action={<Button size="sm" icon="refresh" onClick={retry}>Try again</Button>}>
        {error.message}
      </Notice>
    );
  } else if (!devices) {
    body = <KeysSkeleton />;
  } else if (!shown.length) {
    body = <Empty title="No encryption keys" />;
  } else {
    body = (
      <div className={s.group}>
        <span ref={tailRef} className={s.tail} aria-hidden="true" />
        <ul ref={listRef} className={s.list}>
          {shown.map(({ d, exiting }) => (
            <Row key={d.id} d={d} exiting={exiting} now={now} onRemove={() => ask(d)} onExited={() => done(d.id)} />
          ))}
        </ul>
      </div>
    );
  }

  return (
    <section ref={sectionRef} className={[s.section, className].filter(Boolean).join(" ")} data-surface={surface} aria-labelledby={headingId}>
      <div className={s.head}>
        <h2 id={headingId} ref={headingRef} tabIndex={-1} className={s.title}>
          Encryption keys
          {devices && devices.length > 0 && <span className={`${s.count} num`}>{devices.length}</span>}
        </h2>
        {stale > 0 && <StateLine state="attention" label={`${plural(stale, "device")} without keys`} className={s.stale} />}
      </div>
      {body}
      <p className="sr-only" role="status">
        {said}
      </p>
      <ConfirmDialog
        open={confirming !== null}
        onOpenChange={(o) => !o && setConfirming(null)}
        title={confirming ? `Remove ${deviceLabel(confirming) ?? `device ${confirming.id}`}?` : ""}
        consequences={["New encrypted messages won't reach it until the app connects again."]}
        confirmLabel="Remove"
        danger
        finalFocus={() => focusAfter.current ?? true}
        onConfirm={() => (confirming ? confirm(confirming) : Promise.resolve())}
      />
    </section>
  );
}
