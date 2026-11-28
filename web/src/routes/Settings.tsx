import { useEffect, useId, useRef, useState, type ReactNode } from "react";
import { useLocation } from "react-router";
import { ApiError, call } from "../lib/api";
import { readPrefs, setAuto, setChannel, type Edit } from "../lib/config-edit";
import { refreshSnapshot, saveSettings, useCmd, useHost } from "../lib/data";
import { count, pushDevices, relative } from "../lib/format";
import { useNow } from "../lib/hooks";
import { transport } from "../lib/session";
import type { ConfigCheck, HistoryKeep, HostSnapshot, Lockout, MinPassword, PushServer, Settings as S, Snapshot, UpdateAuto, UpdateChannel } from "../lib/types";
import { PageHeader, useUpdateInfo } from "../shell/Shell";
import { Notice, Skeleton, StateLine } from "../ui/bits";
import { Disclosure } from "../ui/Disclosure";
import { Button } from "../ui/Button";
import { Segmented, Select, Switch } from "../ui/Controls";
import { Field, Input, PasswordInput, TextArea } from "../ui/Field";
import { Icon } from "../ui/Icon";
import { toast } from "../ui/toast";
import { UpdateDialog } from "./Update";
import s from "./Settings.module.css";

const HOST_RE = /^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?(\.[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?)+$/;

const SECTIONS = [
  { id: "sign-up", label: "Sign-up" },
  { id: "sign-in", label: "Sign-in" },
  { id: "history", label: "History" },
  { id: "groups", label: "Group chats" },
  { id: "files", label: "Photos and files" },
  { id: "push", label: "Notifications" },
  { id: "federation", label: "Other servers" },
  { id: "web", label: "Web chat" },
  { id: "calls", label: "Calls" },
  { id: "welcome", label: "Welcome" },
  { id: "contact", label: "Contact" },
  { id: "updates", label: "Updates" },
  { id: "config", label: "Config file" },
] as const;

const SIGN_UP: Record<S["signUp"], string> = {
  closed: "Admins add people or send invites.",
  invite: "Members can invite friends too. Nobody joins without an invite.",
  open: "Anyone can make an account from a chat app. Spammers look for servers like this.",
};

const HISTORY: { value: HistoryKeep; label: string }[] = [
  { value: "off", label: "Don't keep" },
  { value: "1w", label: "A week" },
  { value: "1m", label: "A month" },
  { value: "3m", label: "Three months" },
  { value: "1y", label: "A year" },
  { value: "never", label: "Forever" },
];

const KEEP = [
  { value: "7", label: "A week" },
  { value: "30", label: "A month" },
  { value: "90", label: "Three months" },
  { value: "365", label: "A year" },
  { value: "0", label: "Forever" },
] as const;

function useApply(host: string) {
  return (what: string, patch: (x: S) => S) =>
    saveSettings(host, patch).then(
      (r) => {
        if (r.notes.length) toast.attention("Saved", r.notes.join(" "));
        return true;
      },
      (e: unknown) => {
        toast.error(`Couldn't change ${what}`, e instanceof ApiError ? e.message : undefined);
        return false;
      },
    );
}

function Row({ title, description, control, children, toggle }: { title?: string; description?: ReactNode; control?: ReactNode; children?: ReactNode; toggle?: boolean }) {
  return (
    <div className={s.row} data-toggle={toggle ? "" : undefined}>
      <div className={s.rowText}>
        {title && <span className={s.rowTitle}>{title}</span>}
        {description && <span className={title ? s.rowDesc : s.rowLead}>{description}</span>}
      </div>
      {control && <div className={s.rowControl}>{control}</div>}
      {children && <div className={s.rowMore}>{children}</div>}
    </div>
  );
}

function Section({ id, title, children }: { id: string; title: string; children: ReactNode }) {
  return (
    <section id={id} className={s.section} aria-labelledby={`${id}-h`}>
      <h2 id={`${id}-h`} className={s.h2}>
        {title}
      </h2>
      <div className={s.card}>{children}</div>
    </section>
  );
}

/** A text setting that saves when it loses focus or on Enter, after checking it; Escape puts it back. */
function CommitInput({ value, onCommit, validate, label, mono, after, placeholder, inputMode, multiline }: { value: string; onCommit: (v: string) => Promise<boolean>; validate?: (v: string) => string | null; label: string; mono?: boolean; after?: string; placeholder?: string; inputMode?: "numeric" | "text" | "email" | "url"; multiline?: boolean }) {
  const [draft, setDraft] = useState(value);
  const [focused, setFocused] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [saved, setSaved] = useState(false);
  const shown = focused || error ? draft : value;
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  useEffect(() => () => clearTimeout(timer.current), []);

  async function commit() {
    const v = draft.trim();
    if (v === value.trim()) {
      setError(null);
      return;
    }
    const problem = validate?.(v) ?? null;
    setError(problem);
    if (problem) return;
    const ok = await onCommit(v);
    if (ok) {
      setSaved(true);
      clearTimeout(timer.current);
      timer.current = setTimeout(() => setSaved(false), 1800);
    } else setDraft(value);
  }

  const common = {
    value: shown,
    placeholder,
    spellCheck: !mono,
    autoCapitalize: "off",
    onFocus: () => {
      if (!error) setDraft(value);
      setFocused(true);
    },
    onBlur: () => {
      setFocused(false);
      void commit();
    },
  } as const;

  return (
    <Field label={label} error={error}>
      {(p) => (
        <div className={s.commit}>
          {multiline ? (
            <TextArea
              {...p}
              {...common}
              rows={3}
              maxLength={2000}
              onChange={(e) => setDraft(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) (e.target as HTMLTextAreaElement).blur();
                if (e.key === "Escape") {
                  setDraft(value);
                  setError(null);
                }
              }}
            />
          ) : (
            <Input
              {...p}
              {...common}
              mono={mono}
              after={after}
              inputMode={inputMode}
              onChange={(e) => setDraft(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter") (e.target as HTMLInputElement).blur();
                if (e.key === "Escape") {
                  setDraft(value);
                  setError(null);
                  requestAnimationFrame(() => (e.target as HTMLInputElement).blur());
                }
              }}
            />
          )}
          <span className={s.saved} data-shown={saved ? "" : undefined} aria-live="polite">
            <Icon name="check" size={16} />
            {saved ? "Saved" : ""}
          </span>
        </div>
      )}
    </Field>
  );
}

type Apply = ReturnType<typeof useApply>;

function PushServerRow({ host, push, apply }: { host: HostSnapshot; push: PushServer; apply: Apply }) {
  const set = (what: string, change: Partial<PushServer>) => apply(what, (c) => (c.pushServer ? { ...c, pushServer: { ...c.pushServer, ...change } } : c));
  const devices = host.pushDevices;
  return (
    <Row toggle title="Push server" description="Phones register here and get woken through your push gateway." control={<Switch aria-label="Push server" checked={push.on} onChange={(on) => void set("the push server", { on })} />}>
      {push.on && (
        <div className={s.more}>
          <div className={s.status}>
            {host.pushGateway === false ? (
              <StateLine state="attention" label="No push gateway set in the config file." />
            ) : typeof devices === "number" ? (
              <StateLine state="ok" className="num" label={pushDevices(devices)} />
            ) : (
              <Skeleton w={150} h={14} />
            )}
          </div>
          <CommitInput
            label="Address"
            mono
            value={push.host}
            validate={(x) => (HOST_RE.test(x.toLowerCase()) && x.toLowerCase() !== host.host ? null : `Use an address like push.${host.host}.`)}
            onCommit={(x) => set("the push server address", { host: x.toLowerCase() })}
          />
          <Field label="Devices from">
            {() => (
              <Segmented
                aria-label="Devices from"
                value={push.federated ? "any" : "here"}
                onChange={(x) => void set("who can register", { federated: x === "any" })}
                options={[
                  { value: "here", label: "This server" },
                  { value: "any", label: "Any server" },
                ]}
              />
            )}
          </Field>
          {push.federated && !host.settings.federation && (
            <div className={`${s.status} ${s.appear}`}>
              <StateLine state="attention" label="Other servers are off, so only devices here can register." />
            </div>
          )}
        </div>
      )}
    </Row>
  );
}

/** A whole number from `min` to `max`, as typed, or the sentence that says what's allowed. */
function wholeIn(min: number, max: number, unit: string) {
  return (x: string) => (/^\d+$/.test(x) && Number(x) >= min && Number(x) <= max ? null : `Between ${min} and ${max} ${unit}.`);
}

function SignInRows({ min, lockout, apply }: { min?: MinPassword; lockout?: Lockout; apply: Apply }) {
  const setMin = (what: string, change: Partial<MinPassword>) => apply(what, (c) => (c.minPassword ? { ...c, minPassword: { ...c.minPassword, ...change } } : c));
  const setLockout = (what: string, change: Partial<Lockout>) => apply(what, (c) => (c.lockout ? { ...c, lockout: { ...c.lockout, ...change } } : c));
  return (
    <>
      {min && (
        <Row toggle title="Minimum length" description="New passwords need at least this many characters." control={<Switch aria-label="Minimum password length" checked={min.on} onChange={(on) => void setMin("the minimum password length", { on })} />}>
          {min.on && (
            <div className={s.more}>
              <CommitInput label="Characters" inputMode="numeric" value={String(min.length)} validate={wholeIn(1, 128, "characters")} onCommit={(x) => setMin("the minimum password length", { length: Number(x) })} />
            </div>
          )}
        </Row>
      )}
      {lockout && (
        <Row toggle title="Account lockout" description="Wrong passwords make that account wait to sign in to the dashboard." control={<Switch aria-label="Account lockout" checked={lockout.on} onChange={(on) => void setLockout("the account lockout", { on })} />}>
          {lockout.on && (
            <div className={s.more}>
              <div className={`${s.pair} ${s.even}`}>
                <CommitInput label="Tries allowed" inputMode="numeric" value={String(lockout.tries)} validate={wholeIn(1, 100, "tries")} onCommit={(x) => setLockout("the tries allowed", { tries: Number(x) })} />
                <CommitInput label="Longest wait" inputMode="numeric" after="min" value={String(lockout.minutes)} validate={wholeIn(1, 1440, "minutes")} onCommit={(x) => setLockout("the longest wait", { minutes: Number(x) })} />
              </div>
            </div>
          )}
        </Row>
      )}
    </>
  );
}

function ChatSettings({ host, snap }: { host: HostSnapshot; snap: Snapshot }) {
  const apply = useApply(host.host);
  const v = host.settings;
  const relay = snap.turn;
  return (
    <>
      <Section id="sign-up" title="Who can make an account">
        <Row description={SIGN_UP[v.signUp]}>
          <Segmented
            aria-label="Who can make an account"
            value={v.signUp}
            onChange={(x) => void apply("sign-up", (c) => ({ ...c, signUp: x }))}
            options={[
              { value: "closed", label: "Admins only" },
              { value: "invite", label: "With an invite" },
              { value: "open", label: "Anyone" },
            ]}
          />
        </Row>
      </Section>

      {(v.minPassword || v.lockout) && (
        <Section id="sign-in" title="Passwords and sign-in">
          <SignInRows min={v.minPassword} lockout={v.lockout} apply={apply} />
        </Section>
      )}

      <Section id="history" title="Message history">
        <Row
          title="Keep messages"
          description={v.history === "off" ? "Messages reach only the devices online when they arrive." : "Every device shows the same conversation, and a new phone gets past messages."}
          control={<Select aria-label="Keep messages" value={v.history} onChange={(x) => void apply("history", (c) => ({ ...c, history: x }))} options={HISTORY} />}
        />
      </Section>

      <Section id="groups" title="Group chats">
        <Row toggle description="Rooms several people chat in." control={<Switch aria-label="Group chats" checked={v.groups.on} onChange={(on) => void apply("group chats", (c) => ({ ...c, groups: { ...c.groups, on } }))} />}>
          {v.groups.on && (
            <div className={s.more}>
              <CommitInput label="Address" mono value={v.groups.host} validate={(x) => (HOST_RE.test(x.toLowerCase()) ? null : `Use an address like rooms.${host.host}.`)} onCommit={(x) => apply("the group address", (c) => ({ ...c, groups: { ...c.groups, host: x.toLowerCase() } }))} />
              <Field label="Who makes new ones">
                {() => (
                  <Segmented
                    aria-label="Who makes new group chats"
                    value={v.groups.whoCreates}
                    onChange={(x) => void apply("who makes groups", (c) => ({ ...c, groups: { ...c.groups, whoCreates: x } }))}
                    options={[
                      { value: "everyone", label: "Everyone" },
                      { value: "admins", label: "Admins" },
                    ]}
                  />
                )}
              </Field>
            </div>
          )}
        </Row>
      </Section>

      <Section id="files" title="Photos and files">
        <Row toggle description="People can send photos and files. Uploads stay on this server." control={<Switch aria-label="Photos and files" checked={v.files.on} onChange={(on) => void apply("file sharing", (c) => ({ ...c, files: { ...c.files, on } }))} />}>
          {v.files.on && (
            <div className={s.more}>
              <CommitInput
                label="Largest file"
                inputMode="numeric"
                after="MB"
                value={String(v.files.maxMb)}
                validate={(x) => (/^\d+$/.test(x) && Number(x) >= 1 && Number(x) <= 2048 ? null : "Between 1 and 2048 MB.")}
                onCommit={(x) => apply("the largest file", (c) => ({ ...c, files: { ...c.files, maxMb: Number(x) } }))}
              />
              <Field label="Keep files for">
                {(p) => (
                  <Select
                    id={p.id}
                    aria-label="Keep files for"
                    value={(KEEP.some((k) => k.value === String(v.files.keepDays)) ? String(v.files.keepDays) : "30") as (typeof KEEP)[number]["value"]}
                    onChange={(x) => void apply("how long files are kept", (c) => ({ ...c, files: { ...c.files, keepDays: Number(x) } }))}
                    options={[...KEEP]}
                  />
                )}
              </Field>
              <CommitInput label="Upload address" mono value={v.files.host} validate={(x) => (HOST_RE.test(x.toLowerCase()) ? null : `Use an address like upload.${host.host}.`)} onCommit={(x) => apply("the upload address", (c) => ({ ...c, files: { ...c.files, host: x.toLowerCase() } }))} />
            </div>
          )}
        </Row>
      </Section>

      <Section id="push" title="Push notifications">
        <Row toggle title="When the app is closed" description="Phones get a short nudge through Apple or Google. The message itself stays here." control={<Switch aria-label="Notifications when the app is closed" checked={v.push} onChange={(x) => void apply("notifications", (c) => ({ ...c, push: x }))} />} />
        {v.pushServer && <PushServerRow host={host} push={v.pushServer} apply={apply} />}
      </Section>

      <Section id="federation" title="Other servers">
        <Row toggle title="Chat with other servers" description="Like email between providers. Needs port 5269 open." control={<Switch aria-label="Chat with other servers" checked={v.federation} onChange={(x) => void apply("chat with other servers", (c) => ({ ...c, federation: x }))} />} />
      </Section>

      <Section id="web" title="Web chat">
        <Row toggle title="Chat in a browser" description={`Web apps like Converse connect through https://${host.host}.`} control={<Switch aria-label="Chat in a browser" checked={v.web} onChange={(x) => void apply("web chat", (c) => ({ ...c, web: x }))} />} />
      </Section>

      <Section id="calls" title="Calls">
        <Row toggle title="Calls across networks" description="A relay on this server for voice and video between homes and on mobile data." control={<Switch aria-label="Calls across networks" checked={v.calls.on} onChange={(on) => void apply("calls", (c) => ({ ...c, calls: { ...c.calls, on } }))} />}>
          {v.calls.on && (
            <div className={s.more}>
              <div className={s.status}>
                {!relay.builtIn ? (
                  <StateLine state="off" label="Built-in relay off" />
                ) : relay.running ? (
                  <StateLine state="ok" label={`Relay running on port ${relay.port}, ports ${relay.relayMin} to ${relay.relayMax} for calls`} />
                ) : (
                  <StateLine state="fault" label="The relay isn't running. Check the turn section of the config file." />
                )}
              </div>
              <CommitInput label="Relay address" mono value={v.calls.host} validate={(x) => (HOST_RE.test(x.toLowerCase()) ? null : `Use an address like turn.${host.host}.`)} onCommit={(x) => apply("the relay address", (c) => ({ ...c, calls: { ...c.calls, host: x.toLowerCase() } }))} />
              <Disclosure title="Use your own relay">
                <ExternalRelay />
              </Disclosure>
            </div>
          )}
        </Row>
      </Section>

      <Section id="welcome" title="Welcome message">
        <Row title="Sent to every new account">
          <div className={s.more}>
            <CommitInput multiline label="Message" value={v.welcome ?? ""} placeholder="Say hello" onCommit={(x) => apply("the welcome message", (c) => ({ ...c, welcome: x || null }))} />
          </div>
        </Row>
      </Section>

      <Section id="contact" title="Admin contact">
        <Row title="Where people can reach you" description="Shown to apps and other servers, for example about spam.">
          <div className={s.more}>
            <CommitInput
              label="Chat or email address"
              value={v.contact ?? ""}
              placeholder={`you@${host.host}`}
              mono
              validate={(x) => (!x || /^(?:(?:xmpp:|mailto:)?[^\s@]+@[^\s@]+|https?:\/\/\S+)$/.test(x) ? null : `Use a chat or email address, like you@${host.host}.`)}
              onCommit={(x) => apply("the admin contact", (c) => ({ ...c, contact: x || null }))}
            />
          </div>
        </Row>
      </Section>
    </>
  );
}

function ExternalRelay() {
  const [hostName, setHostName] = useState("");
  const [port, setPort] = useState("3478");
  const [secret, setSecret] = useState("");
  const [busy, setBusy] = useState<"save" | "clear" | null>(null);
  const [error, setError] = useState<string | null>(null);
  async function save(clear: boolean) {
    setError(null);
    if (!clear && (!HOST_RE.test(hostName.trim().toLowerCase()) || !/^\d{1,5}$/.test(port) || Number(port) > 65535 || secret.length < 16)) {
      setError("Enter the relay's address, its port and a shared secret of at least 16 characters.");
      return;
    }
    setBusy(clear ? "clear" : "save");
    try {
      await call(transport(), "turn.set", clear ? { secret: null, host: null, port: null } : { secret, host: hostName.trim().toLowerCase(), port: Number(port) });
      toast.success(clear ? "Using the built-in relay" : "Using your relay");
      setSecret("");
      void refreshSnapshot();
    } catch (e) {
      setError(e instanceof ApiError ? e.message : "Couldn't change the relay. Try again.");
    } finally {
      setBusy(null);
    }
  }
  return (
    <div className={s.relay}>
      <div className={s.pair}>
        <Field label="Relay address">{(p) => <Input {...p} mono value={hostName} onChange={(e) => setHostName(e.target.value)} placeholder="turn.example.com" autoCapitalize="off" spellCheck={false} />}</Field>
        <Field label="Port">{(p) => <Input {...p} inputMode="numeric" value={port} onChange={(e) => setPort(e.target.value.replace(/\D/g, "").slice(0, 5))} />}</Field>
      </div>
      <Field label="Shared secret" description="The static-auth-secret from coturn. It isn't shown again.">
        {(p) => <PasswordInput {...p} value={secret} onChange={(e) => setSecret(e.target.value)} autoComplete="off" />}
      </Field>
      {error && <Notice tone="fault">{error}</Notice>}
      <div className={s.buttons}>
        <Button onClick={() => void save(false)} loading={busy === "save"}>
          Use this relay
        </Button>
        <Button variant="ghost" onClick={() => void save(true)} loading={busy === "clear"}>
          Use the built-in relay
        </Button>
      </div>
    </div>
  );
}

/** Writes one edit to quark.toml: on the file as it is now, checked first, so a change made elsewhere isn't lost. */
async function editConfig(edit: Edit): Promise<string> {
  const t = transport();
  const current = await call(t, "config.get", {});
  const next = edit(current.text);
  if (next === null) throw new ApiError(0, "config", "This part of the config file is written in a way this screen can't change. Edit it in the config file below.");
  if (next === current.text) return next;
  const check = await call(t, "config.check", { text: next });
  if (!check.ok) throw new ApiError(0, "config", check.line ? `Line ${check.line}: ${check.message}` : check.message);
  await call(t, "config.set", { text: next });
  return next;
}

function ConfigSettings() {
  const config = useCmd("config.get", {}, { revalidateOnFocus: false });
  const update = useUpdateInfo(true);
  const now = useNow(60_000);
  const [pending, setPending] = useState<{ auto?: UpdateAuto; channel?: UpdateChannel }>({});
  const [checking, setChecking] = useState(false);
  const [updateOpen, setUpdateOpen] = useState(false);
  const prefs = config.data ? readPrefs(config.data.text) : null;
  const auto = pending.auto ?? prefs?.auto ?? "notify";
  const channel = pending.channel ?? prefs?.channel ?? "stable";

  async function change(next: typeof pending, edit: Edit, what: string): Promise<boolean> {
    setPending((p) => ({ ...p, ...next }));
    try {
      const text = await editConfig(edit);
      await config.mutate({ file: config.data?.file ?? "", text }, { revalidate: false });
      return true;
    } catch (e) {
      toast.error(`Couldn't change ${what}`, e instanceof ApiError ? e.message : undefined);
      return false;
    } finally {
      setPending((p) => {
        const copy = { ...p };
        for (const k of Object.keys(next) as (keyof typeof next)[]) delete copy[k];
        return copy;
      });
    }
  }

  async function checkNow() {
    setChecking(true);
    try {
      const info = await call(transport(), "update.check", {});
      await update.mutate(info, { revalidate: false });
      if (!info.latest || info.latest === info.current) toast.success("You're on the newest version");
    } catch (e) {
      toast.error("Couldn't check for updates", e instanceof ApiError ? e.message : undefined);
    } finally {
      setChecking(false);
    }
  }

  const info = update.data;
  // On servers with several domains, server-wide settings belong to the first domain's admins.
  if (config.error?.status === 403) return null;

  return (
    <>
      <Section id="updates" title="Updates">
        <Row
          title="Version"
          description={
            info ? (
              info.latest && info.latest !== info.current ? (
                <>
                  {info.current} now, {info.latest} is out.
                </>
              ) : (
                <>
                  {info.current} is the newest. Checked {relative(info.checkedAt, now)}.
                </>
              )
            ) : update.error ? (
              update.error.code === "unavailable" ? update.error.message : "Couldn't check for updates."
            ) : (
              <Skeleton w={180} h={14} />
            )
          }
          control={
            info?.latest && info.latest !== info.current ? (
              <Button variant="primary" onClick={() => setUpdateOpen(true)}>
                {info.canInstall && info.mode === "binary" ? `Install ${info.latest}` : `See ${info.latest}`}
              </Button>
            ) : (
              <Button onClick={() => void checkNow()} loading={checking} icon="refresh">
                Check now
              </Button>
            )
          }
        />
        <Row title="Automatic updates" description={info?.mode === "container" ? "Containers update when you pull a new image." : auto === "install" ? "New releases install and restart overnight." : auto === "notify" ? "You see new releases here and choose when." : "Quark doesn't look for new releases."}>
          <Segmented
            aria-label="Automatic updates"
            value={auto}
            disabled={!prefs || prefs.locked.updates}
            onChange={(x) => void change({ auto: x }, setAuto(x), "automatic updates")}
            options={[
              { value: "off", label: "Off" },
              { value: "notify", label: "Tell me" },
              { value: "install", label: "Install" },
            ]}
          />
        </Row>
        <Row
          title="Releases"
          description={channel === "edge" ? "Includes test releases before they're final." : "Final releases only."}
          control={
            <Segmented
              aria-label="Releases"
              size="sm"
              value={channel}
              disabled={!prefs || prefs.locked.updates}
              onChange={(x) => void change({ channel: x }, setChannel(x), "the release channel")}
              options={[
                { value: "stable", label: "Stable" },
                { value: "edge", label: "Edge" },
              ]}
            />
          }
        />
        {prefs?.locked.updates && <p className={s.locked}>Set in the config file in a form this screen doesn't edit.</p>}
      </Section>

      {info?.latest && <UpdateDialog info={info} open={updateOpen} onOpenChange={setUpdateOpen} onDone={() => void (refreshSnapshot(), update.mutate())} />}
    </>
  );
}

function ConfigEditor() {
  const config = useCmd("config.get", {}, { revalidateOnFocus: false });
  const forbidden = config.error?.status === 403;
  const [text, setText] = useState<string | null>(null);
  const [base, setBase] = useState<string | null>(null);
  const [check, setCheck] = useState<ConfigCheck | null>(null);
  const [checking, setChecking] = useState(false);
  const [saving, setSaving] = useState(false);
  const [stale, setStale] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const id = useId();
  const seq = useRef(0);
  const shown = text ?? config.data?.text ?? "";
  const dirty = text !== null && text !== (base ?? config.data?.text);

  useEffect(() => {
    if (text === null || !dirty) return;
    const mine = ++seq.current;
    const t = setTimeout(async () => {
      setChecking(true);
      try {
        const r = await call(transport(), "config.check", { text });
        if (mine === seq.current) setCheck(r);
      } catch (e) {
        if (mine === seq.current) setCheck({ ok: false, line: null, message: e instanceof ApiError ? e.message : "Couldn't check it." });
      } finally {
        if (mine === seq.current) setChecking(false);
      }
    }, 450);
    return () => clearTimeout(t);
  }, [text, dirty]);

  async function save() {
    if (text === null) return;
    setSaving(true);
    setError(null);
    try {
      const now = await call(transport(), "config.get", {});
      const from = base ?? config.data?.text;
      if (now.text !== from) {
        setStale(true);
        return;
      }
      await call(transport(), "config.set", { text });
      await config.mutate({ file: now.file, text }, { revalidate: false });
      setBase(text);
      setText(null);
      setCheck(null);
      toast.success("Config saved and reloaded");
      void refreshSnapshot();
    } catch (e) {
      setError(e instanceof ApiError ? e.message : "Couldn't save the config. Try again.");
    } finally {
      setSaving(false);
    }
  }

  async function reload() {
    const fresh = await config.mutate();
    setBase(fresh?.text ?? null);
    setText(null);
    setCheck(null);
    setStale(false);
  }

  if (forbidden) return <p className={s.none}>Only admins of the first domain change the config file.</p>;
  if (config.error) return <Notice tone="fault">{config.error.message}</Notice>;
  if (!config.data) return <Skeleton h={240} r={10} />;

  const lines = shown.split("\n").length;
  return (
    <div className={s.editor}>
      <label htmlFor={id} className={s.editorFile}>
        <code>{config.data.file}</code>
        <span className={s.lines}>{count(lines)} lines</span>
      </label>
      <TextArea id={id} mono value={shown} onChange={(e) => setText(e.target.value)} spellCheck={false} rows={Math.min(28, Math.max(12, lines + 1))} className={s.code} aria-invalid={check && !check.ok ? true : undefined} />
      <div className={s.editorBar}>
        <span className={s.checkState} aria-live="polite">
          {!dirty ? null : checking || !check ? (
            <StateLine state="starting" label="Checking" />
          ) : check.ok ? (
            <StateLine state="ok" label="Looks good" />
          ) : (
            <StateLine state="fault" label={check.line ? `Line ${check.line}: ${check.message}` : check.message} />
          )}
        </span>
        <div className={s.buttons}>
          {dirty && (
            <Button variant="ghost" onClick={() => (setText(null), setCheck(null))}>
              Discard
            </Button>
          )}
          <Button variant="primary" disabled={!dirty || checking || !check?.ok} loading={saving} onClick={() => void save()}>
            Save and reload
          </Button>
        </div>
      </div>
      {stale && (
        <Notice tone="attention" action={<Button size="sm" onClick={() => void reload()}>Load new version</Button>}>
          The file changed since you opened it. Load the new version, then make your change again.
        </Notice>
      )}
      {error && <Notice tone="fault">{error}</Notice>}
    </div>
  );
}

function Index({ active }: { active: string }) {
  return (
    <nav className={s.index} aria-label="Settings sections">
      {SECTIONS.map((x) => (
        <a key={x.id} href={`#${x.id}`} className={s.indexLink} aria-current={active === x.id ? "true" : undefined}>
          {x.label}
        </a>
      ))}
    </nav>
  );
}

function useActiveSection(ready: boolean): string {
  const [active, setActive] = useState<string>(SECTIONS[0].id);
  useEffect(() => {
    if (!ready) return;
    const seen = new Map<string, boolean>();
    const io = new IntersectionObserver(
      (entries) => {
        for (const e of entries) seen.set(e.target.id, e.isIntersecting);
        const first = SECTIONS.find((x) => seen.get(x.id));
        if (first) setActive(first.id);
      },
      { rootMargin: "-80px 0px -55% 0px" },
    );
    for (const x of SECTIONS) {
      const el = document.getElementById(x.id);
      if (el) io.observe(el);
    }
    return () => io.disconnect();
  }, [ready]);
  return active;
}

/** Options that open under a switch ease in, but not the ones already open when the page loads. */
function settleAfterFirstPaint(el: HTMLDivElement | null) {
  if (!el) return;
  let id = requestAnimationFrame(() => (id = requestAnimationFrame(() => (el.dataset.live = ""))));
  return () => cancelAnimationFrame(id);
}

export default function Settings() {
  const { data: snap, host, error, isLoading } = useHost();
  const location = useLocation();
  const ready = Boolean(host);
  const active = useActiveSection(ready);

  useEffect(() => {
    if (!ready || !location.hash) return;
    const el = document.getElementById(decodeURIComponent(location.hash.slice(1)));
    if (!el) return;
    const reduce = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
    requestAnimationFrame(() => el.scrollIntoView({ behavior: reduce ? "auto" : "smooth", block: "start" }));
  }, [ready, location.hash]);

  if (!snap || !host) {
    if (isLoading || !error)
      return (
        <div className={s.layout} aria-busy="true" aria-label="Loading">
          <div />
          <div className={s.sections}>
            {Array.from({ length: 4 }, (_, i) => (
              <div key={i} className={s.section}>
                <Skeleton w={160} h={18} />
                <Skeleton h={i === 0 ? 120 : 76} r={12} />
              </div>
            ))}
          </div>
        </div>
      );
    return <PageHeader title="Couldn't load settings." summary={error.message} actions={<Button onClick={() => void refreshSnapshot()} icon="refresh">Try again</Button>} />;
  }

  return (
    <div>
      <h1 className="sr-only">Settings for {host.host}</h1>
      {snap.hosts.length > 1 && <p className={s.forHost}>For {host.host}</p>}
      <div className={s.layout} ref={settleAfterFirstPaint}>
        <Index active={active} />
        <div className={s.sections}>
          <ChatSettings host={host} snap={snap} />
          <ConfigSettings />
          <section id="config" className={s.section} aria-labelledby="config-h">
            <h2 id="config-h" className={s.h2}>
              Config file
            </h2>
            <Disclosure title="Edit quark.toml">
              <div className={s.editorWrap}>
                <ConfigEditor />
              </div>
            </Disclosure>
          </section>
        </div>
      </div>
    </div>
  );
}
