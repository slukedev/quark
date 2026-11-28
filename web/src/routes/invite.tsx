import { useState, type FormEvent } from "react";
import { ApiError, call } from "../lib/api";
import { refreshSnapshot } from "../lib/data";
import { relative } from "../lib/format";
import { transport } from "../lib/session";
import type { Invite, Role } from "../lib/types";
import { CopyButton, Notice } from "../ui/bits";
import { QrCode } from "../ui/Qr";
import { Button } from "../ui/Button";
import { Segmented, Select, ToggleRow } from "../ui/Controls";
import { Dialog, DialogClose } from "../ui/Dialog";
import { Field, Input } from "../ui/Field";
import s from "./invite.module.css";

export function inviteLink(i: Invite): string {
  return i.page ?? i.uri;
}

/** The finished invite: a QR code to scan with a phone's camera, the link to send, and when it stops working. */
export function InviteResult({ invite, now }: { invite: Invite; now: number }) {
  const link = inviteLink(invite);
  const who = invite.reset ? `New password for ${invite.username}` : invite.username ? `For ${invite.username}` : invite.reusable ? "For anyone with the link" : "For one person";
  return (
    <div className={s.result}>
      <div className={s.qr}>
        <QrCode value={link} size={220} label={`QR code for the invite link`} />
      </div>
      <div className={s.resultText}>
        <p className={s.who}>{who}</p>
        <p className={s.expires}>Expires {relative(invite.expires, now)}</p>
        <div className={s.linkRow}>
          <code className={s.link}>{link}</code>
        </div>
        <CopyButton text={link} label="Copy link" />
      </div>
    </div>
  );
}

const DAYS = [
  { value: "1", label: "1 day" },
  { value: "7", label: "7 days" },
  { value: "30", label: "30 days" },
] as const;

export function NewInviteDialog({ host, open, onOpenChange, preset, now }: { host: string; open: boolean; onOpenChange: (o: boolean) => void; preset?: { username: string; reset: true } | null; now: number }) {
  const [username, setUsername] = useState("");
  const [role, setRole] = useState<Role>("member");
  const [days, setDays] = useState<"1" | "7" | "30">("7");
  const [reusable, setReusable] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [made, setMade] = useState<Invite | null>(null);

  function reset() {
    setUsername("");
    setRole("member");
    setDays("7");
    setReusable(false);
    setError(null);
    setMade(null);
  }

  async function create(e?: FormEvent) {
    e?.preventDefault();
    if (busy) return;
    const name = preset?.username ?? username.trim().toLowerCase();
    if (name && !/^[a-z0-9][a-z0-9._-]{0,63}$/.test(name)) {
      setError("Use lowercase letters, digits, dots, dashes or underscores.");
      return;
    }
    setBusy(true);
    setError(null);
    try {
      const inv = await call(transport(), "invite.create", { host, username: name || null, role: preset ? "member" : role, days: Number(preset ? "1" : days), reusable: preset ? false : reusable, ...(preset ? { reset: true } : {}) });
      setMade(inv);
      void refreshSnapshot();
    } catch (err) {
      setError(err instanceof ApiError ? err.message : "Couldn't make the invite. Try again.");
    } finally {
      setBusy(false);
    }
  }

  return (
    <Dialog
      open={open}
      onOpenChange={(o) => {
        onOpenChange(o);
        if (!o) setTimeout(reset, 200);
      }}
      title={made ? (preset ? "Password reset link" : "Invite ready") : preset ? `Reset ${preset.username}'s password` : "New invite"}
      footer={
        made ? (
          <DialogClose render={<Button variant="primary" />}>Done</DialogClose>
        ) : (
          <>
            <DialogClose render={<Button variant="ghost" />}>Cancel</DialogClose>
            <Button variant="primary" onClick={() => void create()} loading={busy}>
              {preset ? "Make link" : "Make invite"}
            </Button>
          </>
        )
      }
    >
      {made ? (
        <InviteResult invite={made} now={now} />
      ) : preset ? (
        <>
          <p className={s.copy}>The link lets {preset.username} pick a new password for one day. Their devices are signed out when they do.</p>
          {error && <Notice tone="fault">{error}</Notice>}
        </>
      ) : (
        <form className={s.form} onSubmit={create} noValidate>
          <Field label="Name" optional description="Leave empty to let them choose." error={error}>
            {(p) => <Input {...p} value={username} onChange={(e) => setUsername(e.target.value)} after={`@${host}`} autoCapitalize="off" autoCorrect="off" spellCheck={false} placeholder="sam" />}
          </Field>
          <div className={s.row}>
            <Field label="Role">{() => <Segmented aria-label="Role" value={role} onChange={setRole} options={[{ value: "member", label: "Member" }, { value: "admin", label: "Admin" }]} />}</Field>
            <Field label="Works for">{(p) => <Select id={p.id} aria-label="Works for" value={days} onChange={setDays} options={[...DAYS]} />}</Field>
          </div>
          <ToggleRow label="Many people can use it" checked={reusable} onChange={setReusable} />
          <button type="submit" hidden />
        </form>
      )}
    </Dialog>
  );
}
