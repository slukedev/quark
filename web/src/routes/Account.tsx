import { useState, type FormEvent } from "react";
import { ApiError, call } from "../lib/api";
import { useCmd } from "../lib/data";
import { relative } from "../lib/format";
import { useNow } from "../lib/hooks";
import { passwordProblem } from "../lib/password";
import { signOut, transport, useSession } from "../lib/session";
import type { Invite } from "../lib/types";
import { describeUa } from "../lib/ua";
import { PageHeader } from "../shell/Shell";
import { Empty, Notice, Skeleton, StateLine } from "../ui/bits";
import { Button } from "../ui/Button";
import { Field, PasswordInput } from "../ui/Field";
import { toast } from "../ui/toast";
import { InviteResult } from "./invite";
import { EncryptionKeys } from "./keys";
import s from "./Account.module.css";

function Devices() {
  const me = useCmd("me.get", {}, { refreshInterval: 15_000 });
  const now = useNow(30_000);
  const [busy, setBusy] = useState<string | null>(null);
  if (me.error && !me.data) return <Notice tone="fault">{me.error.message}</Notice>;
  if (!me.data) return <RowsSkeleton n={2} />;
  const list = me.data.devices;
  if (!list.length) return <Empty title="No devices connected right now" />;
  return (
    <ul className={s.list}>
      {list.map((d) => (
        <li key={d.resource} className={s.item}>
          <StateLine state="ok" />
          <span className={s.text}>
            <span className={s.name}>{d.client ?? "Chat app"}</span>
            <span className={s.meta}>{[d.ip, d.since ? `since ${relative(d.since, now)}` : null].filter(Boolean).join(" · ")}</span>
          </span>
          <Button
            size="sm"
            loading={busy === d.resource}
            onClick={async () => {
              setBusy(d.resource);
              try {
                await call(transport(), "me.signout", { resource: d.resource });
                toast.success(`Signed out ${d.client ?? "the device"}`);
              } catch (e) {
                toast.error("Couldn't sign it out", e instanceof ApiError ? e.message : undefined);
              } finally {
                setBusy(null);
                void me.mutate();
              }
            }}
          >
            Sign out
          </Button>
        </li>
      ))}
    </ul>
  );
}

function Password({ min }: { min: number | null | undefined }) {
  const [current, setCurrent] = useState("");
  const [next, setNext] = useState("");
  const [again, setAgain] = useState("");
  const [busy, setBusy] = useState(false);
  const [errors, setErrors] = useState<{ current?: string; next?: string; again?: string; form?: string }>({});

  async function submit(e: FormEvent) {
    e.preventDefault();
    if (busy) return;
    const v: typeof errors = {};
    if (!current) v.current = "Enter your current password.";
    const problem = passwordProblem(next, min);
    if (problem) v.next = problem;
    else if (next === current) v.next = "Pick a password you haven't used here.";
    if (again !== next) v.again = "The two new passwords don't match.";
    setErrors(v);
    if (Object.keys(v).length) return;
    setBusy(true);
    try {
      await call(transport(), "me.password", { current, next });
      setCurrent("");
      setNext("");
      setAgain("");
      toast.success("Password changed", "Your chat apps will ask for the new one. Other dashboard sessions were signed out.");
    } catch (err) {
      const msg = err instanceof ApiError ? err.message : "Couldn't change the password. Try again.";
      setErrors(err instanceof ApiError && err.code === "invalid" && /current/i.test(msg) ? { current: msg } : { form: msg });
    } finally {
      setBusy(false);
    }
  }

  return (
    <form className={s.form} onSubmit={submit} noValidate>
      <input type="text" autoComplete="username" hidden readOnly value="" />
      <Field label="Current password" error={errors.current}>
        {(p) => <PasswordInput {...p} value={current} onChange={(e) => setCurrent(e.target.value)} autoComplete="current-password" />}
      </Field>
      <div className={s.pair}>
        <Field label="New password" error={errors.next}>
          {(p) => <PasswordInput {...p} value={next} onChange={(e) => setNext(e.target.value)} autoComplete="new-password" />}
        </Field>
        <Field label="New password again" error={errors.again}>
          {(p) => <PasswordInput {...p} value={again} onChange={(e) => setAgain(e.target.value)} autoComplete="new-password" />}
        </Field>
      </div>
      {errors.form && <Notice tone="fault">{errors.form}</Notice>}
      <div>
        <Button type="submit" variant="primary" loading={busy}>
          Change password
        </Button>
      </div>
    </form>
  );
}

function Sessions() {
  const list = useCmd("me.sessions", {}, { refreshInterval: 30_000 });
  const now = useNow(30_000);
  const [busy, setBusy] = useState<string | null>(null);
  if (list.error && !list.data) return <Notice tone="fault">{list.error.message}</Notice>;
  if (!list.data) return <RowsSkeleton n={2} />;
  const sorted = list.data.toSorted((a, b) => Number(b.current) - Number(a.current) || b.lastSeen - a.lastSeen);
  return (
    <ul className={s.list}>
      {sorted.map((x) => (
        <li key={x.id} className={s.item}>
          <StateLine state={x.current ? "ok" : "off"} />
          <span className={s.text}>
            <span className={s.name}>
              {describeUa(x.ua)}
              {x.current && <span className={s.current}> · this browser</span>}
            </span>
            <span className={s.meta}>{x.current ? `Signed in ${relative(x.created, now)}` : `Last used ${relative(x.lastSeen, now)}`}</span>
          </span>
          {x.current ? (
            <Button size="sm" onClick={() => void signOut()}>
              Sign out
            </Button>
          ) : (
            <Button
              size="sm"
              loading={busy === x.id}
              onClick={async () => {
                setBusy(x.id);
                try {
                  await call(transport(), "me.sessions.revoke", { id: x.id });
                  toast.success("Signed out that session");
                } catch (e) {
                  toast.error("Couldn't sign it out", e instanceof ApiError ? e.message : undefined);
                } finally {
                  setBusy(null);
                  void list.mutate();
                }
              }}
            >
              Sign out
            </Button>
          )}
        </li>
      ))}
    </ul>
  );
}

function InviteFriend() {
  const [invite, setInvite] = useState<Invite | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const now = useNow(60_000);
  if (invite) return <InviteResult invite={invite} now={now} />;
  return (
    <div className={s.inviteStart}>
      <Button
        variant="primary"
        icon="link"
        loading={busy}
        onClick={async () => {
          setBusy(true);
          setError(null);
          try {
            setInvite(await call(transport(), "me.invite", {}));
          } catch (e) {
            setError(e instanceof ApiError ? e.message : "Couldn't make an invite. Try again.");
          } finally {
            setBusy(false);
          }
        }}
      >
        Make invite link
      </Button>
      {error && <Notice tone="fault">{error}</Notice>}
    </div>
  );
}

function RowsSkeleton({ n }: { n: number }) {
  return (
    <div className={s.list} aria-busy="true" aria-label="Loading">
      {Array.from({ length: n }, (_, i) => (
        <Skeleton key={i} h={56} r={10} />
      ))}
    </div>
  );
}

export default function Account() {
  const session = useSession();
  const me = useCmd("me.get", {}, { refreshInterval: 15_000 });
  const now = useNow(60_000);
  if (session.status !== "in") return null;
  const user = session.user;
  const facts = [user.role === "admin" ? "Admin" : "Member", me.data?.created ? `joined ${relative(me.data.created, now)}` : null, me.data?.storageMb !== undefined ? `${me.data.storageMb.toLocaleString(undefined, { maximumFractionDigits: 1 })} MB of files` : null].filter(Boolean).join(" · ");

  return (
    <div className={s.page}>
      <PageHeader title={<span className={s.jid}>{user.jid}</span>} summary={me.data ? facts : <Skeleton w={220} h={16} />} />

      <section className={s.section} aria-labelledby="devices-h">
        <h2 id="devices-h" className={s.h2}>
          Devices
        </h2>
        <Devices />
      </section>

      <EncryptionKeys jid={user.jid} className={s.section} />

      {me.data?.canInvite !== false && (
        <section className={s.section} aria-labelledby="invite-h">
          <h2 id="invite-h" className={s.h2}>
            Invite a friend
          </h2>
          <InviteFriend />
        </section>
      )}

      <section className={s.section} aria-labelledby="password-h">
        <h2 id="password-h" className={s.h2}>
          Password
        </h2>
        <div className={s.card}>
          <Password min={me.data?.minPassword} />
        </div>
      </section>

      <section className={s.section} aria-labelledby="sessions-h">
        <h2 id="sessions-h" className={s.h2}>
          Dashboard sessions
        </h2>
        <Sessions />
      </section>
    </div>
  );
}
