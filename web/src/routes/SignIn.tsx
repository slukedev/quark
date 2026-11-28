import { useEffect, useRef, useState, type FormEvent } from "react";
import { useNavigate, useSearchParams } from "react-router";
import { Mark } from "../brand/Mark";
import { Plate } from "../brand/Plate";
import { ApiError, auth } from "../lib/api";
import { clock } from "../lib/format";
import { useCountdown } from "../lib/hooks";
import { afterSignIn } from "../lib/roles";
import { originsLine, parseServer, probe, type Probe } from "../lib/server-url";
import { FIXED_SERVER, HOSTED, server as savedServer, setServer, signIn, transport } from "../lib/session";
import { CopyField, Notice } from "../ui/bits";
import { Button } from "../ui/Button";
import { Field, Input, PasswordInput } from "../ui/Field";
import s from "./SignIn.module.css";

type Reach = { state: "checking" } | { state: "done"; result: Probe } | { state: "none" };

function hostLabel(origin: string) {
  try {
    return new URL(origin).host;
  } catch {
    return origin;
  }
}

function ReachProblem({ result, origin, onRetry }: { result: Exclude<Probe, { kind: "ok" }>; origin: string; onRetry: () => void }) {
  const host = hostLabel(origin);
  if (result.kind === "blocked") {
    return (
      <div className={s.problem}>
        <Notice tone="attention">{host} doesn't allow this site yet. Add this to its quark.toml, then try again.</Notice>
        <CopyField label="Config to add" value={originsLine(window.location.origin)} multiline />
        <Button onClick={onRetry} icon="refresh">
          Try again
        </Button>
      </div>
    );
  }
  if (result.kind === "off") {
    return (
      <div className={s.problem}>
        <Notice tone="attention">The dashboard is off on {host}. Turn it on in quark.toml, then try again.</Notice>
        <CopyField label="Config to add" value={"[dashboard]\nenabled = true"} multiline />
        <Button onClick={onRetry} icon="refresh">
          Try again
        </Button>
      </div>
    );
  }
  return (
    <div className={s.problem}>
      <Notice tone="fault">{result.kind === "not_quark" ? `${host} doesn't answer like a Quark server.` : `Couldn't reach ${host}. Check the address and that the server is online.`}</Notice>
      <Button onClick={onRetry} icon="refresh">
        Try again
      </Button>
    </div>
  );
}

export default function SignIn() {
  const [params] = useSearchParams();
  const navigate = useNavigate();
  const expired = params.get("expired") === "1";
  const next = params.get("next");

  const [origin, setOrigin] = useState<string | null>(() => (HOSTED ? savedServer() : null));
  const [serverInput, setServerInput] = useState("");
  const [serverError, setServerError] = useState<string | null>(null);
  const [reach, setReach] = useState<Reach>(() => (HOSTED && !savedServer() ? { state: "none" } : { state: "checking" }));
  const [attempt, setAttempt] = useState(0);
  const [hosts, setHosts] = useState<string[]>([]);

  const [jid, setJid] = useState("");
  const [password, setPassword] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [retryAt, setRetryAt] = useState<number | null>(null);
  const wait = useCountdown(retryAt);
  const jidRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    if (HOSTED && !origin) return;
    const ctl = new AbortController();
    const check = async () => {
      if (HOSTED && origin) return probe(origin, ctl.signal);
      try {
        const meta = await auth.meta(transport(), ctl.signal);
        return { kind: "ok", meta } as const;
      } catch (e) {
        if (ctl.signal.aborted) throw e;
        return { kind: "unreachable" } as const;
      }
    };
    check().then(
      (result) => {
        setReach({ state: "done", result });
        if (result.kind === "ok") setHosts(result.meta.hosts);
      },
      () => {},
    );
    return () => ctl.abort();
  }, [origin, attempt]);

  const ready = reach.state === "done" && reach.result.kind === "ok";
  useEffect(() => {
    if (ready) jidRef.current?.focus();
  }, [ready]);

  function chooseServer(e: FormEvent) {
    e.preventDefault();
    const parsed = parseServer(serverInput, window.location.protocol);
    if (!parsed.ok) return setServerError(parsed.error);
    setServerError(null);
    setServer(parsed.origin);
    setReach({ state: "checking" });
    setOrigin(parsed.origin);
  }

  function changeServer() {
    setServer(null);
    setServerInput(origin ? hostLabel(origin) : "");
    setOrigin(null);
    setReach({ state: "none" });
    setError(null);
  }

  async function submit(e: FormEvent) {
    e.preventDefault();
    if (busy || wait > 0) return;
    const name = jid.trim();
    if (!name || !password) {
      setError(!name ? "Enter your chat address." : "Enter your password.");
      return;
    }
    setBusy(true);
    setError(null);
    try {
      const user = await signIn(name, password);
      setPassword("");
      navigate(afterSignIn(user.role, next), { replace: true });
    } catch (err) {
      if (err instanceof ApiError && err.status === 429) {
        setRetryAt(Date.now() + (err.retryAfter ?? 60) * 1000);
        setError(null);
      } else if (err instanceof ApiError && (err.code === "network" || err.code === "offline" || err.code === "timeout")) {
        setError(err.code === "offline" ? "You're offline. Connect and try again." : "Couldn't reach Quark. Try again in a moment.");
      } else {
        setError(err instanceof ApiError ? err.message : "That didn't work. Try again.");
      }
    } finally {
      setBusy(false);
    }
  }

  const placeholderHost = hosts[0] ?? (origin ? hostLabel(origin) : "chat.example.com");
  const limited = wait > 0;

  return (
    <div className={s.page}>
      <div className={s.art}>
        <div className={s.artInner}>
          <Plate />
        </div>
      </div>
      <main className={s.formSide}>
        <div className={s.card}>
          <div className={s.brand}>
            <span className={s.mark}>
              <Mark size={26} />
            </span>
            <span className={s.wordmark}>Quark</span>
          </div>
          <h1 className={s.title}>Sign in</h1>
          <p className={s.lede}>With your chat address and password.</p>

          {expired && <Notice tone="attention">Your session ended. Sign in again.</Notice>}

          {HOSTED && !origin ? (
            <form className={s.form} onSubmit={chooseServer} noValidate>
              <Field label="Server" error={serverError}>
                {(p) => <Input {...p} value={serverInput} onChange={(e) => setServerInput(e.target.value)} placeholder="chat.example.com" inputMode="url" autoComplete="url" autoCapitalize="off" spellCheck={false} autoFocus />}
              </Field>
              <Button type="submit" variant="primary" className={s.submit}>
                Continue
              </Button>
            </form>
          ) : (
            <>
              {HOSTED && origin && (
                <div className={s.server}>
                  <span className={s.serverName} title={origin}>
                    {hostLabel(origin)}
                  </span>
                  {!FIXED_SERVER && (
                    <button type="button" className={s.change} onClick={changeServer}>
                      Change
                    </button>
                  )}
                </div>
              )}
              {reach.state === "done" && reach.result.kind !== "ok" ? (
                <ReachProblem result={reach.result} origin={origin ?? window.location.origin} onRetry={() => (setReach({ state: "checking" }), setAttempt((n) => n + 1))} />
              ) : (
                <form className={s.form} onSubmit={submit} noValidate aria-busy={reach.state === "checking" || undefined}>
                  <Field label="Chat address">
                    {(p) => (
                      <Input
                        {...p}
                        ref={jidRef}
                        value={jid}
                        onChange={(e) => setJid(e.target.value)}
                        placeholder={`you@${placeholderHost}`}
                        autoComplete="username"
                        autoCapitalize="off"
                        autoCorrect="off"
                        spellCheck={false}
                        inputMode="email"
                        name="username"
                      />
                    )}
                  </Field>
                  <Field label="Password">
                    {(p) => <PasswordInput {...p} value={password} onChange={(e) => setPassword(e.target.value)} autoComplete="current-password" name="password" />}
                  </Field>
                  {limited && (
                    <Notice tone="attention">
                      Too many tries. Try again in <span className="num">{clock(wait)}</span>.
                    </Notice>
                  )}
                  {error && !limited && <Notice tone="fault">{error}</Notice>}
                  <Button type="submit" variant="primary" className={s.submit} loading={busy} disabled={limited || reach.state === "checking"}>
                    Sign in
                  </Button>
                </form>
              )}
            </>
          )}
        </div>
      </main>
    </div>
  );
}
