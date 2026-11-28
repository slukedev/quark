import { useWindowVirtualizer } from "@tanstack/react-virtual";
import { useDeferredValue, useLayoutEffect, useMemo, useRef, useState, type FormEvent } from "react";
import { NavLink, useLocation } from "react-router";
import { ApiError, call } from "../lib/api";
import { refreshSnapshot, useHost } from "../lib/data";
import { count, plural, relative } from "../lib/format";
import { useNow } from "../lib/hooks";
import { passwordProblem } from "../lib/password";
import { useSession, transport } from "../lib/session";
import type { Account, HostSnapshot, Invite, Role } from "../lib/types";
import { PageHeader } from "../shell/Shell";
import { CopyButton, Empty, Notice, Skeleton, StateLine } from "../ui/bits";
import { Button } from "../ui/Button";
import { Segmented, Select } from "../ui/Controls";
import { ConfirmDialog, Dialog, DialogClose } from "../ui/Dialog";
import { Field, Input, PasswordInput, SearchInput } from "../ui/Field";
import { Menu } from "../ui/Menu";
import { toast } from "../ui/toast";
import { inviteLink, InviteResult, NewInviteDialog } from "./invite";
import { EncryptionKeys } from "./keys";
import s from "./People.module.css";

type Filter = "all" | "admins" | "online" | "off";
type Sort = "name" | "active";

function roleOf(h: HostSnapshot, a: Account): Role {
  return h.admins.includes(`${a.user}@${h.host}`) ? "admin" : a.role;
}

function generatePassword(): string {
  const alphabet = "abcdefghijkmnpqrstuvwxyzABCDEFGHJKLMNPQRSTUVWXYZ23456789";
  const bytes = new Uint8Array(18);
  crypto.getRandomValues(bytes);
  let out = "";
  for (const b of bytes) if (b < 252) out += alphabet[b % alphabet.length];
  return out.slice(0, 16);
}

async function act(run: () => Promise<unknown>, ok: string) {
  try {
    await run();
    toast.success(ok);
    void refreshSnapshot();
  } catch (e) {
    toast.error(e instanceof ApiError ? e.message : "That didn't work. Try again.");
  }
}

function AddAccountDialog({ host, minPassword, open, onOpenChange }: { host: string; minPassword: number | null; open: boolean; onOpenChange: (o: boolean) => void }) {
  const [user, setUser] = useState("");
  const [password, setPassword] = useState("");
  const [role, setRole] = useState<Role>("member");
  const [busy, setBusy] = useState(false);
  const [errors, setErrors] = useState<{ user?: string; password?: string; form?: string }>({});

  async function submit(e?: FormEvent) {
    e?.preventDefault();
    if (busy) return;
    const name = user.trim().toLowerCase();
    const next: typeof errors = {};
    if (!/^[a-z0-9][a-z0-9._-]{0,63}$/.test(name)) next.user = name ? "Use lowercase letters, digits, dots, dashes or underscores." : "Enter a name.";
    const problem = passwordProblem(password, minPassword);
    if (problem) next.password = problem;
    setErrors(next);
    if (next.user || next.password) return;
    setBusy(true);
    try {
      await call(transport(), "account.create", { host, user: name, password, role });
      toast.success(`Added ${name}@${host}`);
      void refreshSnapshot();
      onOpenChange(false);
      setUser("");
      setPassword("");
      setRole("member");
    } catch (err) {
      const msg = err instanceof ApiError ? err.message : "Couldn't add the account. Try again.";
      setErrors(err instanceof ApiError && err.code === "exists" ? { user: msg } : { form: msg });
    } finally {
      setBusy(false);
    }
  }

  return (
    <Dialog
      open={open}
      onOpenChange={onOpenChange}
      title="Add account"
      footer={
        <>
          <DialogClose render={<Button variant="ghost" />}>Cancel</DialogClose>
          <Button variant="primary" onClick={() => void submit()} loading={busy}>
            Add account
          </Button>
        </>
      }
    >
      <form className={s.form} onSubmit={submit} noValidate>
        <Field label="Name" error={errors.user}>
          {(p) => <Input {...p} value={user} onChange={(e) => setUser(e.target.value)} after={`@${host}`} autoCapitalize="off" autoCorrect="off" spellCheck={false} autoComplete="off" />}
        </Field>
        <Field label="Password" error={errors.password} description="Share it with them privately.">
          {(p) => (
            <div className={s.passwordRow}>
              <PasswordInput {...p} value={password} onChange={(e) => setPassword(e.target.value)} autoComplete="new-password" />
              <Button onClick={() => setPassword(generatePassword())}>Make one</Button>
            </div>
          )}
        </Field>
        {password ? <CopyButton text={password} label="Copy password" size="sm" /> : null}
        <Field label="Role">{() => <Segmented aria-label="Role" value={role} onChange={setRole} options={[{ value: "member", label: "Member" }, { value: "admin", label: "Admin" }]} />}</Field>
        {errors.form && <Notice tone="fault">{errors.form}</Notice>}
        <button type="submit" hidden />
      </form>
    </Dialog>
  );
}

function AccountRow({ host, a, now, me, expanded, onToggle, onReset, onDelete }: { host: HostSnapshot; a: Account; now: number; me: string; expanded: boolean; onToggle: () => void; onReset: () => void; onDelete: () => void }) {
  const role = roleOf(host, a);
  const fromConfig = host.admins.includes(`${a.user}@${host.host}`);
  const jid = `${a.user}@${host.host}`;
  const isMe = jid === me;
  const online = a.devices.length;
  const state = !a.enabled ? "unknown" : online ? "ok" : "off";
  return (
    <div className={s.row} data-expanded={expanded ? "" : undefined} data-disabled={!a.enabled ? "" : undefined}>
      <button type="button" className={s.rowMain} onClick={onToggle} aria-expanded={expanded}>
        <StateLine state={state} />
        <span className={s.who}>
          <span className={s.name} title={jid}>
            {a.user}
            <span className={s.domain}>@{host.host}</span>
          </span>
          <span className={s.sub}>
            {[role === "admin" ? "Admin" : null, !a.enabled ? "Turned off" : null, isMe ? "You" : null].filter(Boolean).join(" · ") || "Member"}
          </span>
        </span>
        <span className={s.devices}>{online ? plural(online, "device") : "Offline"}</span>
        <span className={s.active}>{online ? "Now" : relative(a.lastActive, now)}</span>
      </button>
      <Menu
        label={`Actions for ${a.user}`}
        trigger={<Button variant="ghost" size="sm" icon="more" label={`Actions for ${a.user}`} />}
        items={[
          { label: "Reset password", onSelect: onReset },
          {
            label: role === "admin" ? "Make member" : "Make admin",
            disabled: fromConfig || isMe,
            onSelect: () => void act(() => call(transport(), "account.update", { host: host.host, user: a.user, role: role === "admin" ? "member" : "admin" }), role === "admin" ? `${a.user} is a member now` : `${a.user} is an admin now`),
          },
          {
            label: a.enabled ? "Turn off account" : "Turn on account",
            disabled: isMe,
            onSelect: () => void act(() => call(transport(), "account.update", { host: host.host, user: a.user, enabled: !a.enabled }), a.enabled ? `${a.user} is turned off` : `${a.user} is turned on`),
          },
          {
            label: "Sign out everywhere",
            disabled: !online,
            onSelect: () => void act(() => call(transport(), "account.update", { host: host.host, user: a.user, signOut: true }), `Signed ${a.user} out`),
          },
          "separator",
          { label: "Delete account", danger: true, disabled: isMe, onSelect: onDelete },
        ]}
      />
      {expanded && (
        <div className={s.detail}>
          {fromConfig && <p className={s.note}>Admin in the config file.</p>}
          {a.devices.length === 0 ? (
            <p className={s.note}>No devices connected. Last seen {relative(a.lastActive, now)}.</p>
          ) : (
            <ul className={s.deviceList}>
              {a.devices.map((d) => (
                <li key={d.resource} className={s.device}>
                  <StateLine state={d.inactive ? "off" : "ok"} />
                  <span className={s.deviceText}>
                    <span className={s.deviceName}>{d.client ?? "Unknown app"}</span>
                    <span className={s.deviceMeta}>
                      {[d.ip, d.since ? `since ${relative(d.since, now)}` : null, d.inactive ? "in the background" : null].filter(Boolean).join(" · ")}
                    </span>
                  </span>
                  <Button size="sm" onClick={() => void act(() => call(transport(), "account.update", { host: host.host, user: a.user, signOut: d.resource }), "Signed out")}>
                    Sign out
                  </Button>
                </li>
              ))}
            </ul>
          )}
          <p className={s.facts}>
            {a.created ? `Joined ${relative(a.created, now)}` : null}
            {a.passwordChanged ? ` · password changed ${relative(a.passwordChanged, now)}` : null}
          </p>
          <EncryptionKeys jid={jid} surface="panel" className={s.keys} />
        </div>
      )}
    </div>
  );
}

function Accounts({ host, onAdd }: { host: HostSnapshot; onAdd: () => void }) {
  const session = useSession();
  const me = session.status === "in" ? session.user.jid : "";
  const now = useNow(30_000);
  const [query, setQuery] = useState("");
  const q = useDeferredValue(query.trim().toLowerCase());
  const [filter, setFilter] = useState<Filter>("all");
  const [sort, setSort] = useState<Sort>("name");
  const [open, setOpen] = useState<string | null>(null);
  const [resetFor, setResetFor] = useState<string | null>(null);
  const [deleting, setDeleting] = useState<Account | null>(null);
  const listRef = useRef<HTMLDivElement>(null);
  const [offset, setOffset] = useState(0);

  const rows = useMemo(() => {
    const out = host.accounts.filter((a) => {
      if (q && !`${a.user}@${host.host}`.includes(q)) return false;
      if (filter === "admins") return roleOf(host, a) === "admin";
      if (filter === "online") return a.devices.length > 0;
      if (filter === "off") return !a.enabled;
      return true;
    });
    return sort === "name" ? out.toSorted((x, y) => x.user.localeCompare(y.user, undefined, { numeric: true })) : out.toSorted((x, y) => (y.devices.length ? now : (y.lastActive ?? 0)) - (x.devices.length ? now : (x.lastActive ?? 0)));
  }, [host, q, filter, sort, now]);

  useLayoutEffect(() => {
    setOffset(listRef.current?.offsetTop ?? 0);
  }, []);

  const virtual = useWindowVirtualizer({ count: rows.length, estimateSize: () => 64, overscan: 8, scrollMargin: offset, getItemKey: (i) => rows[i]!.user });
  const items = virtual.getVirtualItems();
  const offCount = host.accounts.filter((a) => !a.enabled).length;

  return (
    <>
      <div className={s.toolbar}>
        <SearchInput value={query} onChange={setQuery} label="Search people" />
        <div className={s.tools}>
          <Segmented
            size="sm"
            aria-label="Show"
            value={filter}
            onChange={setFilter}
            options={[
              { value: "all", label: "All" },
              { value: "online", label: "Online" },
              { value: "admins", label: "Admins" },
              ...(offCount ? [{ value: "off" as const, label: "Off" }] : []),
            ]}
          />
          <Select aria-label="Sort" value={sort} onChange={setSort} options={[{ value: "name", label: "By name" }, { value: "active", label: "Recently active" }]} />
        </div>
      </div>
      {rows.length === 0 ? (
        <Empty title={q ? `Nobody matches “${query.trim()}”` : "Nobody here yet"} action={q ? <Button onClick={() => setQuery("")}>Clear search</Button> : <Button onClick={onAdd}>Add account</Button>} />
      ) : (
        <div ref={listRef} className={s.list} style={{ height: virtual.getTotalSize() }} role="list" aria-label={`${rows.length} people`}>
          {items.map((it) => {
            const a = rows[it.index]!;
            return (
              <div key={it.key} role="listitem" data-index={it.index} ref={virtual.measureElement} className={s.item} style={{ transform: `translateY(${it.start - virtual.options.scrollMargin}px)` }}>
                <AccountRow
                  host={host}
                  a={a}
                  now={now}
                  me={me}
                  expanded={open === a.user}
                  onToggle={() => setOpen((v) => (v === a.user ? null : a.user))}
                  onReset={() => setResetFor(a.user)}
                  onDelete={() => setDeleting(a)}
                />
              </div>
            );
          })}
        </div>
      )}
      <NewInviteDialog host={host.host} open={resetFor !== null} onOpenChange={(o) => !o && setResetFor(null)} preset={resetFor ? { username: resetFor, reset: true } : null} now={now} />
      <ConfirmDialog
        open={deleting !== null}
        onOpenChange={(o) => !o && setDeleting(null)}
        title={deleting ? `Delete ${deleting.user}@${host.host}?` : ""}
        consequences={["Their contacts, message history and profile are removed.", "Their devices are signed out.", "This can't be undone."]}
        confirmLabel="Hold to delete"
        hold
        onConfirm={async () => {
          if (!deleting) return;
          await call(transport(), "account.delete", { host: host.host, user: deleting.user });
          toast.success(`Deleted ${deleting.user}`);
          void refreshSnapshot();
        }}
      />
    </>
  );
}

function Invites({ host, onNew }: { host: HostSnapshot; onNew: () => void }) {
  const now = useNow(30_000);
  const [shown, setShown] = useState<Invite | null>(null);
  const [revoking, setRevoking] = useState<Invite | null>(null);
  const list = useMemo(() => host.invites.toSorted((a, b) => b.created - a.created), [host.invites]);

  return (
    <>
      {list.length === 0 ? (
        <Empty title="No invites waiting" action={<Button onClick={onNew}>New invite</Button>} />
      ) : (
        <ul className={s.invites}>
          {list.map((i) => {
            const expired = i.expires <= now;
            const who = i.reset ? `${i.username}, new password` : (i.username ?? (i.reusable ? "Anyone with the link" : "Anyone, once"));
            return (
              <li key={i.token} className={s.invite}>
                <StateLine state={expired ? "off" : "ok"} />
                <button type="button" className={s.inviteMain} onClick={() => setShown(i)}>
                  <span className={s.name}>{who}</span>
                  <span className={s.sub}>
                    {[i.role === "admin" ? "Admin" : "Member", expired ? "Expired" : `expires ${relative(i.expires, now)}`, i.uses ? `used ${plural(i.uses, "time")}` : null, i.inviter ? `from ${i.inviter.split("@")[0]}` : null].filter(Boolean).join(" · ")}
                  </span>
                </button>
                <div className={s.inviteActions}>
                  <CopyButton text={inviteLink(i)} label="Copy link" size="sm" variant="ghost" />
                  <Button size="sm" variant="ghost" icon="qr" label="Show QR code" onClick={() => setShown(i)} />
                  <Button size="sm" variant="ghost" icon="trash" label="Revoke invite" onClick={() => setRevoking(i)} />
                </div>
              </li>
            );
          })}
        </ul>
      )}
      <Dialog open={shown !== null} onOpenChange={(o) => !o && setShown(null)} title="Invite" footer={<DialogClose render={<Button variant="primary" />}>Done</DialogClose>}>
        {shown && <InviteResult invite={shown} now={now} />}
      </Dialog>
      <ConfirmDialog
        open={revoking !== null}
        onOpenChange={(o) => !o && setRevoking(null)}
        title="Revoke this invite?"
        consequences={["The link stops working right away."]}
        confirmLabel="Revoke invite"
        danger
        onConfirm={async () => {
          if (!revoking) return;
          await call(transport(), "invite.revoke", { host: host.host, token: revoking.token });
          toast.success("Invite revoked");
          void refreshSnapshot();
        }}
      />
    </>
  );
}

function PeopleSkeleton() {
  return (
    <div aria-busy="true" aria-label="Loading">
      <div className={s.headSkeleton}>
        <Skeleton w={200} h={32} r={6} />
      </div>
      <Skeleton h={38} r={8} />
      <div className={s.skeletonRows}>
        {Array.from({ length: 8 }, (_, i) => (
          <Skeleton key={i} h={56} r={10} />
        ))}
      </div>
    </div>
  );
}

export default function People() {
  const { host, error, isLoading } = useHost();
  const location = useLocation();
  const tab = location.pathname.replace(/\/+$/, "").endsWith("/invites") ? "invites" : "accounts";
  const now = useNow(60_000);
  const [adding, setAdding] = useState(false);
  const [inviting, setInviting] = useState(false);

  if (!host) {
    if (isLoading || !error) return <PeopleSkeleton />;
    return <PageHeader title="Couldn't load people." summary={error.message} actions={<Button onClick={() => void refreshSnapshot()} icon="refresh">Try again</Button>} />;
  }

  const online = host.accounts.filter((a) => a.devices.length > 0).length;
  const title = tab === "accounts" ? plural(host.accounts.length, "person", "people") : host.invites.length ? plural(host.invites.length, "invite") : "Invites";
  const summary = tab === "accounts" ? (online ? `${count(online)} online now.` : "Nobody is online right now.") : host.settings.signUp === "closed" ? "Only admins can invite." : host.settings.signUp === "invite" ? "Members can invite friends too." : "Anyone can also sign up without one.";

  return (
    <div>
      <PageHeader
        title={title}
        summary={summary}
        actions={
          tab === "accounts" ? (
            <>
              <Button onClick={() => setAdding(true)}>Add account</Button>
              <Button variant="primary" icon="plus" onClick={() => setInviting(true)}>
                Invite
              </Button>
            </>
          ) : (
            <Button variant="primary" icon="plus" onClick={() => setInviting(true)}>
              New invite
            </Button>
          )
        }
      />
      <nav className={s.tabs} aria-label="People">
        <NavLink to="/people" end className={s.tab}>
          Accounts <span className={`${s.tabCount} num`}>{count(host.accounts.length)}</span>
        </NavLink>
        <NavLink to="/people/invites" className={s.tab}>
          Invites <span className={`${s.tabCount} num`}>{count(host.invites.length)}</span>
        </NavLink>
      </nav>
      {tab === "accounts" ? <Accounts host={host} onAdd={() => setAdding(true)} /> : <Invites host={host} onNew={() => setInviting(true)} />}
      <AddAccountDialog host={host.host} minPassword={host.settings.minPassword?.on ? host.settings.minPassword.length : null} open={adding} onOpenChange={setAdding} />
      <NewInviteDialog host={host.host} open={inviting} onOpenChange={setInviting} now={now} />
    </div>
  );
}
