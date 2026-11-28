import { useDeferredValue, useMemo, useState, type FormEvent } from "react";
import { Link } from "react-router";
import { ApiError, call } from "../lib/api";
import { refreshSnapshot, useHost } from "../lib/data";
import { count, plural } from "../lib/format";
import { useSession, transport } from "../lib/session";
import type { HostSnapshot, Room } from "../lib/types";
import { PageHeader } from "../shell/Shell";
import { CopyButton, Empty, Notice, Skeleton, StateLine } from "../ui/bits";
import { Button } from "../ui/Button";
import { ToggleRow } from "../ui/Controls";
import { ConfirmDialog, Dialog, DialogClose } from "../ui/Dialog";
import { Field, Input, SearchInput, TextArea } from "../ui/Field";
import { toast } from "../ui/toast";
import s from "./Groups.module.css";

/** "Book club!" becomes "book-club": the address part people see in their app. */
export function slug(name: string): string {
  return name
    .normalize("NFKD")
    .replace(/[̀-ͯ]/g, "")
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 64);
}

function NewGroupDialog({ host, service, open, onOpenChange }: { host: HostSnapshot; service: string; open: boolean; onOpenChange: (o: boolean) => void }) {
  const session = useSession();
  const [name, setName] = useState("");
  const [address, setAddress] = useState("");
  const [touched, setTouched] = useState(false);
  const [description, setDescription] = useState("");
  const [listed, setListed] = useState(true);
  const [membersOnly, setMembersOnly] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<{ address?: string; form?: string }>({});
  const local = touched ? address : slug(name);

  function reset() {
    setName("");
    setAddress("");
    setTouched(false);
    setDescription("");
    setListed(true);
    setMembersOnly(false);
    setError({});
  }

  async function submit(e?: FormEvent) {
    e?.preventDefault();
    if (busy) return;
    if (!/^[a-z0-9][a-z0-9._-]{0,63}$/.test(local)) {
      setError({ address: local ? "Use lowercase letters, digits, dots or dashes." : "Give the group a name." });
      return;
    }
    setBusy(true);
    setError({});
    try {
      const r = await call(transport(), "room.create", { service, room: local, name: name.trim() || local, description: description.trim(), public: listed, membersOnly, owner: session.status === "in" ? session.user.jid : null });
      toast.success(`Made ${r.jid}`);
      void refreshSnapshot();
      onOpenChange(false);
      setTimeout(reset, 200);
    } catch (err) {
      const msg = err instanceof ApiError ? err.message : "Couldn't make the group. Try again.";
      setError(err instanceof ApiError && err.code === "exists" ? { address: msg } : { form: msg });
    } finally {
      setBusy(false);
    }
  }

  return (
    <Dialog
      open={open}
      onOpenChange={onOpenChange}
      title="New group"
      footer={
        <>
          <DialogClose render={<Button variant="ghost" />}>Cancel</DialogClose>
          <Button variant="primary" onClick={() => void submit()} loading={busy}>
            Make group
          </Button>
        </>
      }
    >
      <form className={s.form} onSubmit={submit} noValidate>
        <Field label="Name">{(p) => <Input {...p} value={name} onChange={(e) => setName(e.target.value)} placeholder="Book club" maxLength={100} />}</Field>
        <Field label="Address" error={error.address}>
          {(p) => (
            <Input
              {...p}
              value={local}
              onChange={(e) => {
                setTouched(true);
                setAddress(e.target.value.toLowerCase());
              }}
              after={`@${service}`}
              autoCapitalize="off"
              autoCorrect="off"
              spellCheck={false}
            />
          )}
        </Field>
        <Field label="Description" optional>
          {(p) => <TextArea {...p} value={description} onChange={(e) => setDescription(e.target.value)} rows={2} maxLength={300} />}
        </Field>
        <div className={s.toggles}>
          <ToggleRow label="Listed" description="People here can find it in their app." checked={listed} onChange={setListed} />
          <ToggleRow label="Members only" description="Only people you add can join." checked={membersOnly} onChange={setMembersOnly} />
        </div>
        {error.form && <Notice tone="fault">{error.form}</Notice>}
        <button type="submit" hidden />
      </form>
      {host.settings.groups.whoCreates === "everyone" && <p className={s.fine}>People can also make groups in their own app.</p>}
    </Dialog>
  );
}

function RoomRow({ room, onDestroy }: { room: Room; onDestroy: () => void }) {
  const [local] = room.jid.split("@");
  const kind = [room.membersOnly ? "Members only" : "Open", room.public ? null : "Unlisted", room.persistent ? null : "Temporary"].filter(Boolean).join(" · ");
  return (
    <li className={s.room}>
      <StateLine state={room.occupants ? "ok" : "off"} />
      <div className={s.roomText}>
        <span className={s.roomName} title={room.jid}>
          {room.name ?? local}
        </span>
        <span className={s.roomJid}>{room.jid}</span>
        {room.description && <span className={s.roomDesc}>{room.description}</span>}
      </div>
      <span className={s.roomKind}>{kind}</span>
      <span className={`${s.occupants} num`}>{room.occupants ? `${count(room.occupants)} here` : "Empty"}</span>
      <div className={s.roomActions}>
        <CopyButton text={room.jid} label="Copy address" size="sm" variant="ghost" iconOnly />
        <Button size="sm" variant="ghost" icon="trash" label={`Delete ${room.name ?? local}`} onClick={onDestroy} />
      </div>
    </li>
  );
}

export default function Groups() {
  const { host, error, isLoading } = useHost();
  const [query, setQuery] = useState("");
  const q = useDeferredValue(query.trim().toLowerCase());
  const [creating, setCreating] = useState(false);
  const [destroying, setDestroying] = useState<Room | null>(null);
  const [reason, setReason] = useState("");

  const rooms = useMemo(() => {
    if (!host) return [];
    return host.rooms.filter((r) => !q || r.jid.includes(q) || (r.name ?? "").toLowerCase().includes(q)).toSorted((a, b) => b.occupants - a.occupants || a.jid.localeCompare(b.jid));
  }, [host, q]);

  if (!host) {
    if (isLoading || !error)
      return (
        <div aria-busy="true" aria-label="Loading">
          <div className={s.headSkeleton}>
            <Skeleton w={180} h={32} r={6} />
          </div>
          {Array.from({ length: 5 }, (_, i) => (
            <Skeleton key={i} h={64} r={10} className={s.skeletonRow} />
          ))}
        </div>
      );
    return <PageHeader title="Couldn't load groups." summary={error.message} actions={<Button onClick={() => void refreshSnapshot()} icon="refresh">Try again</Button>} />;
  }

  const service = host.groupsHost;
  if (!service) {
    return (
      <div>
        <PageHeader title="Group chats are off." />
        <Empty title="Turn them on to make rooms people chat in together." action={<Link to="/settings#groups" className={s.linkButton}>Open settings</Link>} />
      </div>
    );
  }

  const here = host.rooms.reduce((n, r) => n + r.occupants, 0);

  return (
    <div>
      <PageHeader
        title={host.rooms.length ? plural(host.rooms.length, "group") : "No groups yet"}
        summary={host.rooms.length ? (here ? `${plural(here, "person", "people")} in them now.` : "Nobody is in them right now.") : undefined}
        actions={
          <Button variant="primary" icon="plus" onClick={() => setCreating(true)}>
            New group
          </Button>
        }
      />
      {host.rooms.length > 6 && (
        <div className={s.toolbar}>
          <SearchInput value={query} onChange={setQuery} label="Search groups" />
        </div>
      )}
      {host.rooms.length === 0 ? (
        <Empty title={`Rooms live at ${service}`} action={<Button onClick={() => setCreating(true)}>New group</Button>} />
      ) : rooms.length === 0 ? (
        <Empty title={`No group matches “${query.trim()}”`} action={<Button onClick={() => setQuery("")}>Clear search</Button>} />
      ) : (
        <ul className={s.rooms}>
          {rooms.map((r) => (
            <RoomRow key={r.jid} room={r} onDestroy={() => setDestroying(r)} />
          ))}
        </ul>
      )}
      <NewGroupDialog host={host} service={service} open={creating} onOpenChange={setCreating} />
      <ConfirmDialog
        open={destroying !== null}
        onOpenChange={(o) => {
          if (!o) {
            setDestroying(null);
            setReason("");
          }
        }}
        title={destroying ? `Delete ${destroying.name ?? destroying.jid}?` : ""}
        consequences={[destroying?.occupants ? `${plural(destroying.occupants, "person", "people")} in it now are moved out.` : "Nobody is in it right now.", "Its history is removed. This can't be undone."]}
        confirmLabel="Hold to delete"
        hold
        onConfirm={async () => {
          if (!destroying) return;
          await call(transport(), "room.destroy", { jid: destroying.jid, reason: reason.trim() || null });
          toast.success("Group deleted");
          void refreshSnapshot();
        }}
      >
        <Field label="Message to people in it" optional>
          {(p) => <Input {...p} value={reason} onChange={(e) => setReason(e.target.value)} maxLength={200} />}
        </Field>
      </ConfirmDialog>
    </div>
  );
}
