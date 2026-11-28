import { useEffect, useRef, useState, type ReactNode } from "react";
import { Link } from "react-router";
import { ApiError, call } from "../lib/api";
import { editConfig, readPrefs, setAuto, setChannel, type Edit } from "../lib/config-edit";
import { refreshSnapshot, useCmd } from "../lib/data";
import { date, relative } from "../lib/format";
import { useNow } from "../lib/hooks";
import { transport } from "../lib/session";
import type { BuildView, UpdateAuto, UpdateChannel, UpdateInfo } from "../lib/types";
import { buildLabel, busy, fraction, hasUpdate, IDLE, nextPoll, reduce, short, type UpdaterEvent, type UpdaterState } from "../lib/updater";
import { PageHeader, useUpdateInfo } from "../shell/Shell";
import { CopyField, Skeleton, StateLine, type LineState } from "../ui/bits";
import { Button } from "../ui/Button";
import { Segmented } from "../ui/Controls";
import { Disclosure } from "../ui/Disclosure";
import { Icon } from "../ui/Icon";
import { toast } from "../ui/toast";
import s from "./Update.module.css";

const GIVE_UP_MS = 3 * 60_000;
const NOTES_MAX = 12;

function Section({ title, children }: { title: string; children: ReactNode }) {
  return (
    <section className={s.section} aria-label={title}>
      <h2 className={s.h2}>{title}</h2>
      <div className={s.card}>{children}</div>
    </section>
  );
}

function Row({ title, description, control, children }: { title: ReactNode; description?: ReactNode; control?: ReactNode; children?: ReactNode }) {
  return (
    <div className={s.row}>
      <div className={s.rowText}>
        <span className={s.rowTitle}>{title}</span>
        {description && <span className={s.rowDesc}>{description}</span>}
      </div>
      {control && <div className={s.rowControl}>{control}</div>}
      {children && <div className={s.rowMore}>{children}</div>}
    </div>
  );
}

function CommitLink({ build, repo }: { build: BuildView; repo: string | null | undefined }) {
  const c = short(build.commit);
  if (!c || !build.commit) return null;
  if (!repo) return <code className={s.sha}>{c}</code>;
  return (
    <a className={s.sha} href={`${repo}/commit/${build.commit}`} target="_blank" rel="noreferrer noopener" aria-label={`Commit ${c} on GitHub`}>
      {c}
    </a>
  );
}

/** Version, and for edge and local builds the commit. */
function Running({ info, now }: { info: UpdateInfo; now: number }) {
  const b = info.build;
  if (!b) return <>{info.current}</>;
  return (
    <span className={s.build}>
      <span className="num">{b.version}</span>
      {b.commit && b.channel !== "stable" && (
        <>
          <span aria-hidden="true">·</span>
          <span>{b.channel === "edge" ? "edge" : "dev"}</span>
          <CommitLink build={b} repo={info.repoUrl} />
        </>
      )}
      {b.time && b.channel !== "stable" && <span className={s.when}>{relative(b.time, now)}</span>}
    </span>
  );
}

type Item = { key: string; text: string; href: string | null; sha?: string };

function changes(info: UpdateInfo): { title: string; items: Item[]; more: { n: number; href: string } | null } | null {
  if (info.commits?.length) {
    const total = info.totalCommits ?? info.commits.length;
    return {
      title: total === 1 ? "1 commit" : `${total} commits`,
      items: info.commits.map((c) => ({ key: c.sha, text: c.title, href: c.url, sha: c.sha.slice(0, 7) })),
      more: total > info.commits.length && info.compareUrl ? { n: total, href: info.compareUrl } : null,
    };
  }
  if (info.notes) {
    const lines = info.notes
      .split("\n")
      .filter((l) => !/^\s*#/.test(l))
      .map((l) => l.replace(/^\s*[-*]\s*/, "").trim())
      .filter((l) => l && !l.startsWith("<!--"));
    if (!lines.length) return null;
    return { title: "Release notes", items: lines.slice(0, NOTES_MAX).map((l, i) => ({ key: String(i), text: l, href: null })), more: lines.length > NOTES_MAX && info.url ? { n: lines.length, href: info.url } : null };
  }
  return null;
}

function Changes({ info }: { info: UpdateInfo }) {
  const c = changes(info);
  if (!c) return null;
  return (
    <div className={s.changes}>
      <Disclosure title={c.title} defaultOpen={c.items.length <= 5}>
        <ul className={s.list}>
          {c.items.map((it) => (
            <li key={it.key} className={s.item}>
              {it.sha && (
                <span className={s.itemSha} aria-hidden="true">
                  {it.sha}
                </span>
              )}
              {it.href ? (
                <a href={it.href} target="_blank" rel="noreferrer noopener" className={s.itemLink}>
                  {it.text}
                </a>
              ) : (
                <span>{it.text}</span>
              )}
            </li>
          ))}
        </ul>
        {c.more && (
          <a className={s.more} href={c.more.href} target="_blank" rel="noreferrer noopener">
            All {c.more.n} on GitHub
            <Icon name="external" size={14} />
          </a>
        )}
      </Disclosure>
    </div>
  );
}

const STEPS = [
  { id: "download", label: "Download" },
  { id: "check", label: "Check" },
  { id: "restart", label: "Restart" },
] as const;

function stepState(st: UpdaterState, i: number): LineState {
  const at = st.phase === "starting" || st.phase === "downloading" ? 0 : st.phase === "verifying" || st.phase === "installing" ? 1 : st.phase === "restarting" ? 2 : st.phase === "done" ? 3 : -1;
  if (st.phase === "failed") return "off";
  if (i < at) return "ok";
  if (i === at) return "starting";
  return "off";
}

function Progress({ st }: { st: UpdaterState }) {
  const f = fraction(st);
  const pct = st.phase === "downloading" && f !== null ? Math.round(f * 100) : null;
  const said =
    st.phase === "starting"
      ? "Checking the build"
      : st.phase === "downloading"
        ? pct === null
          ? "Downloading"
          : `Downloading, ${pct}%`
        : st.phase === "verifying"
          ? "Checking the download"
          : st.phase === "installing"
            ? "Putting it in place"
            : st.phase === "restarting"
              ? "Restarting. Chat apps reconnect by themselves."
              : "";
  return (
    <div className={s.progress}>
      <ol className={s.steps} aria-hidden="true">
        {STEPS.map((x, i) => (
          <li key={x.id} className={s.step} data-state={stepState(st, i)}>
            <StateLine state={stepState(st, i)} label={x.label} />
          </li>
        ))}
      </ol>
      <div className={s.bar} data-indeterminate={st.phase === "starting" || (st.phase === "downloading" && f === null) ? "" : undefined}>
        <span className={s.fill} style={{ transform: `scaleX(${f ?? 0})` }} />
      </div>
      <p className={s.said} role="status" aria-live="polite">
        {said}
      </p>
    </div>
  );
}

function headline(info: UpdateInfo | undefined, st: UpdaterState, failedCheck: boolean): string {
  if (st.phase === "done" && st.landed) return `Quark ${buildLabel(st.landed)} is running.`;
  if (busy(st) && st.target) return `Updating to ${buildLabel(st.target)}`;
  if (!info) return failedCheck ? "Couldn't check for updates." : "Updates";
  if (hasUpdate(info)) return info.latestBuild?.channel === "edge" ? `Edge ${short(info.latestBuild.commit)} is ready.` : `Quark ${info.latest} is ready.`;
  return "Quark is up to date.";
}

const TRACKS = (recommended: string) => [
  { value: "stable" as const, label: "Stable" },
  {
    value: "edge" as const,
    label: (
      <span className={s.edge}>
        Edge
        <span className={s.rec} title={recommended}>
          <span className="sr-only">, {recommended.toLowerCase()}</span>
        </span>
      </span>
    ),
  },
];

export default function Update() {
  const update = useUpdateInfo(true);
  const config = useCmd("config.get", {}, { revalidateOnFocus: false });
  const now = useNow(30_000);
  const [st, setSt] = useState<UpdaterState>(IDLE);
  const [checking, setChecking] = useState(false);
  const [pending, setPending] = useState<{ auto?: UpdateAuto; channel?: UpdateChannel }>({});
  const alive = useRef(true);
  useEffect(() => {
    alive.current = true;
    return () => {
      alive.current = false;
    };
  }, []);

  const info = update.data;
  const prefs = config.data ? readPrefs(config.data.text) : null;
  const auto = pending.auto ?? prefs?.auto ?? info?.auto ?? "notify";
  const channel = pending.channel ?? prefs?.channel ?? info?.channel ?? "stable";
  const locked = !prefs || prefs.locked.updates;
  const available = hasUpdate(info);
  const blocked = info?.installBlocked ?? null;
  const working = busy(st);

  async function install() {
    let cur = IDLE;
    const step = (e: UpdaterEvent) => {
      cur = reduce(cur, e);
      if (alive.current) setSt(cur);
    };
    const t = transport();
    try {
      const before = await call(t, "update.status", {});
      step({ type: "start", startedAt: before.startedAt, build: before.build, target: info?.latestBuild ?? null });
      await call(t, "update.install", {});
    } catch (e) {
      step({ type: "refused", message: e instanceof ApiError ? e.message : "The update didn't start. Try again." });
      return;
    }
    const until = Date.now() + GIVE_UP_MS;
    let misses = 0;
    while (alive.current && busy(cur)) {
      await new Promise((r) => setTimeout(r, nextPoll(cur, misses)));
      if (!alive.current) return;
      if (Date.now() > until) {
        step({ type: "timeout" });
        break;
      }
      try {
        step({ type: "status", status: await call(t, "update.status", {}) });
        misses = 0;
      } catch (e) {
        // While the old process stops and the new one starts, nothing answers, or a proxy answers for it.
        if (e instanceof ApiError && e.status === 401) break;
        misses++;
        step({ type: "unreachable" });
      }
    }
    if (cur.phase === "done") {
      toast.success(`Updated to ${buildLabel(cur.landed)}`);
      void refreshSnapshot();
      void update.mutate();
      void config.mutate();
    } else if (cur.landed) {
      void update.mutate();
    }
  }

  async function checkNow() {
    setChecking(true);
    try {
      const fresh = await call(transport(), "update.check", {});
      await update.mutate(fresh, { revalidate: false });
      if (!hasUpdate(fresh)) toast.success("Quark is up to date");
    } catch (e) {
      toast.error("Couldn't check for updates", e instanceof ApiError ? e.message : undefined);
    } finally {
      setChecking(false);
    }
  }

  async function change(next: typeof pending, edit: Edit, what: string) {
    setPending((p) => ({ ...p, ...next }));
    try {
      const text = await editConfig(edit);
      await config.mutate({ file: config.data?.file ?? "", text }, { revalidate: false });
      if (next.channel) await checkQuietly();
      else await update.mutate();
    } catch (e) {
      toast.error(`Couldn't change ${what}`, e instanceof ApiError ? e.message : undefined);
    } finally {
      setPending((p) => {
        const copy = { ...p };
        for (const k of Object.keys(next) as (keyof typeof next)[]) delete copy[k];
        return copy;
      });
    }
  }

  async function checkQuietly() {
    try {
      await update.mutate(await call(transport(), "update.check", {}), { revalidate: false });
    } catch {
      await update.mutate();
    }
  }

  const summary = st.phase === "done" ? "Back online. Chat apps have reconnected or will in a moment." : info ? (
    <>
      Checked {relative(Math.min(info.checkedAt, now), now)}.
    </>
  ) : update.error ? (
    update.error.message
  ) : (
    <Skeleton w={160} h={16} />
  );

  const showAvailable = available || st.phase !== "idle";
  const target = st.target ?? info?.latestBuild ?? null;
  const tag = info?.latest ? info.latest.split(".").slice(0, 2).join(".") : "";

  return (
    <div className={s.page}>
      <Link to="/settings#updates" className={s.back}>
        <Icon name="chevronRight" size={16} className={s.backIcon} />
        Settings
      </Link>
      <PageHeader
        title={headline(info, st, !!update.error)}
        summary={summary}
        actions={
          <Button icon="refresh" onClick={() => void checkNow()} loading={checking} disabled={working}>
            Check now
          </Button>
        }
      />

      <div className={s.sections}>
        <Section title="This server">
          <Row title="Running" description={info ? <Running info={info} now={now} /> : <Skeleton w={140} h={14} />} />
        </Section>

        {showAvailable && info && (
          <Section title={st.phase === "done" ? "Installed" : "Available"}>
            <Row
              title={target ? (target.channel === "edge" ? <>Edge <span className={s.titleSha}>{short(target.commit)}</span></> : `Quark ${target.version}`) : `Quark ${info.latest}`}
              description={
                target?.channel === "edge" && target.time ? (
                  <>Committed {relative(target.time, now)}</>
                ) : info.published ? (
                  <>Released {date(info.published)}</>
                ) : undefined
              }
              control={
                st.phase === "failed" ? (
                  <Button variant="primary" icon="refresh" onClick={() => void install()} disabled={!info.canInstall}>
                    Retry
                  </Button>
                ) : st.phase === "done" || (!info.canInstall && !working) ? null : (
                  <Button variant="primary" onClick={() => void install()} loading={working} disabled={!info.canInstall}>
                    Update now
                  </Button>
                )
              }
            >
              {st.phase !== "idle" && st.phase !== "failed" && st.phase !== "done" && <Progress st={st} />}
              {st.phase === "done" && (
                <p className={s.outcome} role="status">
                  <StateLine state="ok" />
                  <span>Back online on {buildLabel(st.landed)}.</span>
                </p>
              )}
              {st.phase === "failed" && (
                <p className={s.outcome} role="alert">
                  <StateLine state="fault" />
                  <span>{st.error}</span>
                </p>
              )}
              {st.phase === "idle" && !info.canInstall && blocked && <p className={s.blocked}>{blocked}</p>}
              {st.phase === "idle" && info.mode === "container" && (
                <div className={s.pull}>
                  <CopyField label="Command" value={`docker pull ghcr.io/slukedev/quark:${info.channel === "edge" ? "edge" : tag}`} />
                </div>
              )}
              {st.phase !== "done" && <Changes info={info} />}
            </Row>
          </Section>
        )}

        <Section title="Settings">
          <Row
            title="Track"
            description={channel === "edge" ? "Every commit on main, as soon as it builds." : "Tagged releases."}
            control={
              <Segmented aria-label="Track" value={channel} disabled={locked || working} onChange={(x) => void change({ channel: x }, setChannel(x), "the track")} options={TRACKS("Recommended for now")} />
            }
          />
          <Row
            title="Automatic updates"
            description={auto === "install" ? "New builds install and restart on their own." : auto === "notify" ? "New builds show here and on the overview." : "Quark doesn't look for new builds."}
            control={
              <Segmented
                aria-label="Automatic updates"
                value={auto}
                disabled={locked || working}
                onChange={(x) => void change({ auto: x }, setAuto(x), "automatic updates")}
                options={[
                  { value: "off", label: "Off" },
                  { value: "notify", label: "Notify" },
                  { value: "install", label: "Install", disabled: !!blocked && auto !== "install" },
                ]}
              />
            }
          />
          {prefs?.locked.updates && <p className={s.locked}>Set in the config file in a form this screen doesn't edit.</p>}
          {!prefs?.locked.updates && blocked && !showAvailable && <p className={s.locked}>{blocked}</p>}
        </Section>
      </div>
    </div>
  );
}

