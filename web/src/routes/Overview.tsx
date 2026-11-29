import { Link } from "react-router";
import { Mark } from "../brand/Mark";
import { devicesOnline, findings, type Finding } from "../lib/attention";
import { refreshSnapshot, traffic, useHost, useTraffic } from "../lib/data";
import { count, daysLeft, date, plural, pushDevices, rate, span } from "../lib/format";
import { useNow } from "../lib/hooks";
import type { HostSnapshot, Snapshot, UpdateInfo } from "../lib/types";
import { useUpdateInfo, PageHeader } from "../shell/Shell";
import { CopyButton, Notice, Skeleton, StateLine } from "../ui/bits";
import { Button, ButtonLink } from "../ui/Button";
import { Flow, paceFor } from "../ui/Flow";
import { TrafficChart } from "../ui/TrafficChart";
import s from "./Overview.module.css";

function FindingRow({ f, snap, update }: { f: Finding; snap: Snapshot; update: UpdateInfo | undefined }) {
  let text: string;
  let action: React.ReactNode = null;
  switch (f.kind) {
    case "update":
      text = f.latest.startsWith("edge ") ? `Edge build ${f.latest.slice(5)} is out.` : `Quark ${f.latest} is out.`;
      action = (
        <ButtonLink size="sm" to="/settings/update">
          {update?.canInstall ? "Install update" : "See update"}
        </ButtonLink>
      );
      break;
    case "cert-expiring":
      text = `The certificate for ${f.host} runs out ${f.days <= 0 ? "today" : f.days === 1 ? "tomorrow" : `in ${f.days} days`}.`;
      action = <CopyButton text={snap.certDir} label="Copy folder" size="sm" />;
      break;
    case "cert-expired":
      text = `The certificate for ${f.host} has run out. Apps can't connect safely.`;
      action = <CopyButton text={snap.certDir} label="Copy folder" size="sm" />;
      break;
    case "cert-self-signed":
      text = `${f.host} uses a self-signed certificate, so apps warn people.`;
      action = <CopyButton text={snap.certDir} label="Copy folder" size="sm" />;
      break;
    case "dns-record":
      text = f.message;
      action = <CopyButton text={f.zone} label="Copy record" size="sm" />;
      break;
    case "relay-down":
      text = "The call relay isn't running, so calls between networks fail.";
      action = (
        <Link to="/settings#calls" className={s.rowLink}>
          Open calls
        </Link>
      );
      break;
  }
  const hint = f.kind.startsWith("cert") ? (
    <span className={s.hint}>
      New certificates in <code>{snap.certDir}</code> load by themselves.
    </span>
  ) : f.kind === "dns-record" ? (
    <span className={s.hint}>
      <code>{f.zone}</code>
    </span>
  ) : null;
  return (
    <li className={s.finding} data-severity={f.severity}>
      <StateLine state={f.severity === "fault" ? "fault" : "attention"} />
      <div className={s.findingText}>
        <span>{text}</span>
        {hint}
      </div>
      <div className={s.findingAction}>{action}</div>
    </li>
  );
}

function Readings({ host, snap }: { host: HostSnapshot; snap: Snapshot }) {
  const admins = host.accounts.filter((a) => a.role === "admin" || host.admins.includes(`${a.user}@${host.host}`)).length;
  const online = host.accounts.filter((a) => a.devices.length > 0).length;
  const inRooms = host.rooms.reduce((n, r) => n + r.occupants, 0);
  const reusable = host.invites.filter((i) => i.reusable).length;
  const items = [
    { to: "/people", label: "People", value: host.accounts.length, context: host.accounts.length === 1 ? "just you so far" : plural(admins, "admin") },
    { to: "/people", label: "Online now", value: online, context: online ? `on ${plural(devicesOnline({ ...snap, hosts: [host] }), "device")}` : "nobody right now" },
    { to: "/groups", label: "Groups", value: host.rooms.length, context: !host.groupsHost ? "group chats are off" : host.rooms.length ? `${plural(inRooms, "person", "people")} in them now` : "none yet" },
    { to: "/people/invites", label: "Invites", value: host.invites.length, context: host.invites.length ? (reusable ? `${count(reusable)} reusable` : "waiting to be used") : "none waiting" },
  ];
  return (
    <ul className={s.readings}>
      {items.map((it) => (
        <li key={it.label}>
          <Link to={it.to} className={s.reading}>
            <span className={s.readingLabel}>{it.label}</span>
            <span className={`${s.readingValue} num`}>{count(it.value)}</span>
            <span className={s.readingContext}>{it.context}</span>
          </Link>
        </li>
      ))}
    </ul>
  );
}

const FEATURES: { key: string; label: string; on: (h: HostSnapshot) => boolean; value: (h: HostSnapshot) => string; anchor: string }[] = [
  { key: "signup", label: "Sign-up", on: (h) => h.settings.signUp !== "closed", value: (h) => ({ closed: "Admins only", invite: "Invites", open: "Anyone" })[h.settings.signUp], anchor: "sign-up" },
  { key: "history", label: "History", on: (h) => h.settings.history !== "off", value: (h) => ({ off: "Off", "1w": "A week", "1m": "A month", "3m": "3 months", "1y": "A year", never: "Forever" })[h.settings.history], anchor: "history" },
  { key: "groups", label: "Group chats", on: (h) => h.settings.groups.on, value: (h) => (h.settings.groups.on ? (h.settings.groups.whoCreates === "admins" ? "Admins create" : "Everyone creates") : "Off"), anchor: "groups" },
  { key: "files", label: "Photos and files", on: (h) => h.settings.files.on, value: (h) => (h.settings.files.on ? `Up to ${count(h.settings.files.maxMb)} MB` : "Off"), anchor: "files" },
  { key: "push", label: "Push", on: (h) => h.settings.push, value: (h) => (h.settings.push ? "On" : "Off"), anchor: "push" },
  { key: "fed", label: "Other servers", on: (h) => h.settings.federation, value: (h) => (h.settings.federation ? "On" : "Off"), anchor: "federation" },
  { key: "web", label: "Web chat", on: (h) => h.settings.web, value: (h) => (h.settings.web ? "On" : "Off"), anchor: "web" },
  { key: "calls", label: "Calls", on: (h) => h.settings.calls.on, value: (h) => (h.settings.calls.on ? "On" : "Off"), anchor: "calls" },
];

function Certificate({ host, now }: { host: HostSnapshot; now: number }) {
  const tls = host.tls;
  if (!tls) return <StateLine state="unknown" label="No certificate yet" />;
  if (tls.selfSigned) return <StateLine state="attention" label="Self-signed" />;
  if (tls.notAfter === null) return <StateLine state="ok" label={tls.issuer ?? "Valid"} />;
  const days = daysLeft(tls.notAfter, now);
  const state = tls.notAfter <= now ? "fault" : days < 14 ? "attention" : "ok";
  return <StateLine state={state} label={`${tls.issuer ?? "Valid"}, until ${date(tls.notAfter)}`} />;
}

function DnsState({ host }: { host: HostSnapshot }) {
  const dns = host.dns;
  if (!dns || dns.status === "skipped") return <StateLine state="off" label="Not checked for this domain" />;
  const warnings = dns.problems.filter((p) => p.severity === "warning").length;
  if (warnings > 0) return <StateLine state="attention" label={`${plural(warnings, "record")} to fix`} />;
  if (dns.status === "unchecked") return <StateLine state="unknown" label={dns.checkedAt === null ? "Not checked yet" : "Couldn't check"} />;
  return <StateLine state="ok" label="Match the ports" />;
}

function PushServerState({ host }: { host: HostSnapshot }) {
  const n = host.pushDevices;
  if (!host.pushHost) return <StateLine state="off" label="Off" />;
  if (host.pushGateway === false) return <StateLine state="attention" label="No push gateway set" />;
  if (typeof n !== "number") return <StateLine state="ok" label="On" />;
  return <StateLine state="ok" className="num" label={pushDevices(n)} />;
}

function OverviewSkeleton() {
  return (
    <div className={s.page} aria-busy="true" aria-label="Loading">
      <div className={s.headSkeleton}>
        <Skeleton w="min(420px, 80%)" h={36} r={6} />
        <Skeleton w={220} h={16} />
      </div>
      <div className={s.live}>
        <Skeleton h={120} r={12} />
        <Skeleton h={150} r={12} />
      </div>
      <div className={s.readings}>
        {Array.from({ length: 4 }, (_, i) => (
          <Skeleton key={i} h={88} r={10} />
        ))}
      </div>
    </div>
  );
}

export default function Overview() {
  const { data: snap, error, host, isLoading } = useHost();
  const update = useUpdateInfo(true);
  const now = useNow(30_000);
  useTraffic();

  if (!snap || !host) {
    if (isLoading || !error) return <OverviewSkeleton />;
    return (
      <div className={s.page}>
        <PageHeader title="Couldn't load the server." summary={error.message} actions={<Button onClick={() => void refreshSnapshot()} icon="refresh">Try again</Button>} />
      </div>
    );
  }

  const list = findings(snap, update.data, now);
  const samples = traffic.list();
  const current = traffic.latestRate();
  const typical = traffic.typicalRate();
  const title = list.length === 0 ? "Everything is working." : list.length === 1 ? "One thing needs you." : `${list.length} things need you.`;
  const multi = snap.hosts.length > 1;

  return (
    <div className={s.page}>
      <PageHeader
        title={title}
        summary={<>Quark {snap.version}, up {span(now - snap.startedAt)}.</>}
        actions={
          host.accounts.length <= 1 ? (
            <Link to="/people/invites" className={s.firstInvite}>
              Invite someone
            </Link>
          ) : undefined
        }
      />

      {error && (
        <div className={s.stale}>
          <Notice tone="attention">Can't reach Quark right now. Showing the last reading and trying again.</Notice>
        </div>
      )}

      {list.length > 0 && (
        <section aria-label="Needs you" className={s.section}>
          <ul className={s.findings}>
            {list.map((f) => (
              <FindingRow key={f.id} f={f} snap={snap} update={update.data} />
            ))}
          </ul>
        </section>
      )}

      <section className={s.live} aria-label="Live">
        <div className={s.flowCard}>
          <Flow
            devices={snap.stats.c2s}
            s2sIn={snap.stats.s2sIn}
            s2sOut={snap.stats.s2sOut}
            federation={host.settings.federation}
            pace={paceFor(current)}
            hub={
              <span className={s.hub}>
                <Mark size={22} />
                <span className={s.hubName} title={host.host}>
                  {host.host}
                </span>
                {multi && <span className={s.hubMore}>+{snap.hosts.length - 1} more</span>}
              </span>
            }
          />
        </div>
        <div className={s.trafficCard}>
          <div className={s.trafficHead}>
            <h2 className={s.h2}>Traffic</h2>
            <span className={s.figure}>
              {current === null ? <span className={s.measuring}>Measuring</span> : <span className="num">{rate(current)}</span>}
              {current !== null && <span className={s.unit}>per second</span>}
            </span>
          </div>
          <p className={s.context}>{typical !== null ? `Messages, presence and requests. Usually ${rate(typical)} a second.` : "Messages, presence and requests, from when this page opened."}</p>
          <TrafficChart samples={samples} label={`Traffic over the last 10 minutes${current !== null ? `, now ${rate(current)} per second` : ""}`} />
        </div>
      </section>

      <section className={s.section} aria-labelledby="people-h">
        <h2 id="people-h" className="sr-only">
          People and groups
        </h2>
        <Readings host={host} snap={snap} />
      </section>

      <section className={s.section} aria-labelledby="server-h">
        <div className={s.sectionHead}>
          <h2 id="server-h" className={s.h2}>
            {multi ? host.host : "Server"}
          </h2>
          <Link to="/settings" className={s.headLink}>
            Settings
          </Link>
        </div>
        <div className={s.server}>
          <dl className={s.facts}>
            <div>
              <dt>Certificate</dt>
              <dd>
                <Certificate host={host} now={now} />
              </dd>
            </div>
            <div>
              <dt>DNS records</dt>
              <dd>
                <DnsState host={host} />
              </dd>
            </div>
            <div>
              <dt>Call relay</dt>
              <dd>
                {!snap.turn.builtIn ? (
                  <StateLine state="off" label="Built-in relay off" />
                ) : snap.turn.running ? (
                  <StateLine state="ok" label={`Running on port ${snap.turn.port}`} />
                ) : (
                  <StateLine state={host.settings.calls.on ? "fault" : "off"} label="Not running" />
                )}
              </dd>
            </div>
            {host.settings.pushServer && (
              <div>
                <dt>Push server</dt>
                <dd>
                  <PushServerState host={host} />
                </dd>
              </div>
            )}
            <div>
              <dt>Encryption</dt>
              <dd>
                <StateLine state={host.requireEncryption ? "ok" : "attention"} label={host.requireEncryption ? "Required for every app" : "Optional"} />
              </dd>
            </div>
            <div>
              <dt>Started</dt>
              <dd className={s.plain}>{date(snap.startedAt)}</dd>
            </div>
          </dl>
          <ul className={s.features} aria-label="Features">
            {FEATURES.map((f) => (
              <li key={f.key}>
                <Link to={`/settings#${f.anchor}`} className={s.feature}>
                  <StateLine state={f.on(host) ? "ok" : "off"} />
                  <span className={s.featureName}>{f.label}</span>
                  <span className={s.featureValue}>{f.value(host)}</span>
                </Link>
              </li>
            ))}
          </ul>
        </div>
        <p className={s.paths}>
          <span>
            Config <code>{snap.configFile}</code>
          </span>
          <span>
            Certificates <code>{snap.certDir}</code>
          </span>
        </p>
      </section>

    </div>
  );
}
