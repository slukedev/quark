import { useEffect, useRef, useState, type FormEvent } from "react";
import { useNavigate, useSearchParams } from "react-router";
import { Mark } from "../brand/Mark";
import { Plate } from "../brand/Plate";
import { ApiError, auth } from "../lib/api";
import { clock } from "../lib/format";
import { useCountdown } from "../lib/hooks";
import { afterSignIn } from "../lib/roles";
import { signIn, transport } from "../lib/session";
import { Notice } from "../ui/bits";
import { Button } from "../ui/Button";
import { Field, Input, PasswordInput } from "../ui/Field";
import s from "./SignIn.module.css";

type Reach = "checking" | "ok" | "unreachable";

export default function SignIn() {
  const [params] = useSearchParams();
  const navigate = useNavigate();
  const expired = params.get("expired") === "1";
  const next = params.get("next");

  const [reach, setReach] = useState<Reach>("checking");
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
    const ctl = new AbortController();
    auth.meta(transport(), ctl.signal).then(
      (meta) => {
        setHosts(meta.hosts);
        setReach("ok");
      },
      () => {
        if (!ctl.signal.aborted) setReach("unreachable");
      },
    );
    return () => ctl.abort();
  }, [attempt]);

  useEffect(() => {
    if (reach === "ok") jidRef.current?.focus();
  }, [reach]);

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

  const placeholderHost = hosts[0] ?? window.location.hostname;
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

          {reach === "unreachable" ? (
            <div className={s.problem}>
              <Notice tone="fault">Couldn't reach Quark. Check that the server is online.</Notice>
              <Button onClick={() => (setReach("checking"), setAttempt((n) => n + 1))} icon="refresh">
                Try again
              </Button>
            </div>
          ) : (
            <form className={s.form} onSubmit={submit} noValidate aria-busy={reach === "checking" || undefined}>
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
              <Button type="submit" variant="primary" className={s.submit} loading={busy} disabled={limited || reach === "checking"}>
                Sign in
              </Button>
            </form>
          )}
        </div>
      </main>
    </div>
  );
}
