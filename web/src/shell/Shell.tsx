import { lazy, Suspense, useEffect, useRef, useState, type ReactNode } from "react";
import { NavLink, useLocation } from "react-router";
import { pages, type PageId } from "../pages";
import { Mark } from "../brand/Mark";
import { findings } from "../lib/attention";
import { useCmd, useHost, useSnapshot } from "../lib/data";
import { useMediaQuery, useNow, useOnline } from "../lib/hooks";
import { sectionOf, sectionsFor, type Section } from "../lib/roles";
import { signOut } from "../lib/session";
import type { SessionUser } from "../lib/types";
import { Icon, type IconName } from "../ui/Icon";
import s from "./Shell.module.css";

const MobileMenu = lazy(() => import("./MobileMenu"));

const ICONS: Record<Section, IconName> = { overview: "overview", people: "people", groups: "groups", settings: "settings", account: "account" };
const PAGE: Record<Section, PageId> = { overview: "overview", people: "people", groups: "groups", settings: "settings", account: "account" };

export function useUpdateInfo(enabled: boolean) {
  return useCmd(enabled ? "update.check" : null, {}, { revalidateOnFocus: false, refreshInterval: 6 * 3600_000, dedupingInterval: 60_000, shouldRetryOnError: false });
}

function Nav({ user, onNavigate }: { user: SessionUser; onNavigate?: () => void }) {
  const admin = user.role === "admin";
  const snap = useSnapshot(admin);
  const update = useUpdateInfo(admin);
  const now = useNow(60_000);
  const needs = admin && snap.data ? findings(snap.data, update.data, now).length : 0;
  return (
    <nav className={s.nav} aria-label="Main">
      {sectionsFor(user.role).map((sec) => (
        <NavLink
          key={sec.id}
          to={sec.path}
          end={sec.path === "/"}
          className={s.link}
          onClick={onNavigate}
          onPointerEnter={() => void pages[PAGE[sec.id]].load()}
          onFocus={() => void pages[PAGE[sec.id]].load()}
          data-nav-link=""
        >
          <Icon name={ICONS[sec.id]} className={s.linkIcon} />
          <span className={s.linkText}>{sec.label}</span>
          {sec.id === "overview" && needs > 0 && (
            <span className={s.needs} aria-label={`${needs} need${needs === 1 ? "s" : ""} you`}>
              <span className={s.doubled} aria-hidden="true" />
              <span className="num">{needs}</span>
            </span>
          )}
        </NavLink>
      ))}
    </nav>
  );
}

function HostPicker() {
  const { data, host, setHost } = useHost();
  if (!data || data.hosts.length < 2 || !host) return null;
  return (
    <div className={s.hostPicker}>
      <select className={s.hostSelect} aria-label="Domain" value={host.host} onChange={(e) => setHost(e.target.value)}>
        {data.hosts.map((h) => (
          <option key={h.host} value={h.host}>
            {h.host}
          </option>
        ))}
      </select>
      <Icon name="chevronDown" size={16} className={s.hostChevron} />
    </div>
  );
}

export function RailBody({ user, onNavigate }: { user: SessionUser; onNavigate?: () => void }) {
  return (
    <>
      <div className={s.brand}>
        <span className={s.mark}>
          <Mark size={26} />
        </span>
        <div className={s.brandText}>
          <span className={s.wordmark}>Quark</span>
          <span className={s.server} title={user.host}>
            {user.host}
          </span>
        </div>
      </div>
      {user.role === "admin" && <HostPicker />}
      <Nav user={user} {...(onNavigate ? { onNavigate } : {})} />
      <div className={s.me}>
        <div className={s.meText}>
          <span className={s.meJid} title={user.jid}>
            {user.jid.split("@")[0]}
          </span>
          <span className={s.meRole}>{user.role === "admin" ? "Admin" : "Member"}</span>
        </div>
        <button type="button" className={s.signOut} onClick={() => void signOut()}>
          <Icon name="signout" size={18} />
          <span>Sign out</span>
        </button>
      </div>
    </>
  );
}

function OfflineBar() {
  const online = useOnline();
  if (online) return null;
  return (
    <div className={s.offline} role="status">
      <span className={s.offlineMark} aria-hidden="true" />
      Offline. Showing what was last loaded.
    </div>
  );
}

export function Shell({ user, children }: { user: SessionUser; children: ReactNode }) {
  const wide = useMediaQuery("(min-width: 900px)");
  const [open, setOpen] = useState(false);
  const location = useLocation();
  const main = useRef<HTMLElement>(null);
  const lastPointer = useRef(0);
  const section = sectionOf(location.pathname);
  const title = sectionsFor(user.role).find((x) => x.id === section)?.label ?? "Quark";

  useEffect(() => {
    document.title = section ? `${title} · Quark` : "Quark";
  }, [section, title]);

  // Pages reached by a click settle in; keyboard and first loads appear at once.
  useEffect(() => {
    const el = main.current;
    if (!el) return;
    if (performance.now() - lastPointer.current > 800) return;
    el.dataset.enter = "";
    const t = setTimeout(() => delete el.dataset.enter, 220);
    window.scrollTo({ top: 0 });
    return () => clearTimeout(t);
  }, [location.pathname]);

  return (
    <div
      className={s.shell}
      onPointerDownCapture={(e) => {
        if ((e.target as HTMLElement).closest("[data-nav-link]")) lastPointer.current = performance.now();
      }}
    >
      <a className={s.skip} href="#main">
        Skip to content
      </a>
      {wide ? (
        <aside className={s.rail}>
          <RailBody user={user} />
        </aside>
      ) : (
        <header className={s.top}>
          <Suspense fallback={<span className={s.menuButton} />}>
            <MobileMenu open={open} onOpenChange={setOpen}>
              <RailBody user={user} onNavigate={() => setOpen(false)} />
            </MobileMenu>
          </Suspense>
          <span className={s.topTitle}>{title}</span>
          <span className={s.topMark}>
            <Mark size={22} />
          </span>
        </header>
      )}
      <div className={s.column}>
        <OfflineBar />
        <main id="main" ref={main} className={s.main} tabIndex={-1}>
          {children}
        </main>
      </div>
    </div>
  );
}

export function PageHeader({ title, summary, actions }: { title: ReactNode; summary?: ReactNode; actions?: ReactNode }) {
  return (
    <header className={s.header}>
      <div className={s.headerText}>
        <h1 className={s.title}>{title}</h1>
        {summary && <p className={s.summary}>{summary}</p>}
      </div>
      {actions && <div className={s.actions}>{actions}</div>}
    </header>
  );
}
