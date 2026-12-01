//! The scenarios. Each signs its clients in, measures one thing, and emits its result lines.
//! benchmark/METHOD.md says what each one means.

use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use serde_json::json;
use tokio::task::JoinSet;

use crate::client::{self, Client, Reader, Tap};
use crate::framer;
use crate::signin;
use crate::stats::{fast_rand, now_ns, round1, round3, Counter, Hist, SharedHist, Timeline};
use crate::sweep::{Sender, Sweep};
use crate::Ctx;

pub async fn run(ctx: Arc<Ctx>) -> Result<()> {
    let c = ctx.clone();
    match ctx.a.scenario.as_str() {
        "login" => Box::pin(login(c)).await,
        "pingpong" => Box::pin(pingpong(c)).await,
        "rate" => Box::pin(rate(c)).await,
        "muc" => Box::pin(muc(c)).await,
        "presence" => Box::pin(presence(c)).await,
        "presence-setup" => Box::pin(presence_setup(c)).await,
        "mam" => Box::pin(mam(c)).await,
        "offline" => Box::pin(offline(c)).await,
        "iq" => Box::pin(iq(c)).await,
        "resume" => Box::pin(resume(c)).await,
        "idle" => Box::pin(idle(c)).await,
        "mixed" => Box::pin(mixed(c)).await,
        other => bail!("unknown scenario {other}"),
    }
}

fn users(ctx: &Ctx, first: usize, n: usize) -> Vec<String> {
    (first..first + n).map(|i| ctx.user(i)).collect()
}

fn body_ts(b: &[u8]) -> Option<i64> {
    framer::child_text(b, "body")?.split('|').next()?.parse().ok()
}

// ---------- login ----------

/// `--users` full sign-ins, `--concurrency` at a time. A first, untimed pass warms the server
/// and fills the SCRAM key cache, as a returning chat app would have it.
async fn login(ctx: Arc<Ctx>) -> Result<()> {
    let list = users(&ctx, ctx.a.first, ctx.a.users);
    let warm = signin::many(&ctx.opts, list.clone(), ctx.a.concurrency, false).await;
    if warm.failures == ctx.a.users as u64 {
        bail!("every sign-in failed: {}", warm.first_error);
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    let t0 = now_ns();
    let r = signin::many(&ctx.opts, list, ctx.a.concurrency, false).await;
    ctx.out.measured(t0, now_ns());
    let ok = ctx.a.users as f64 - r.failures as f64;
    ctx.out.emit(json!({
        "users": ctx.a.users, "concurrency": ctx.a.concurrency, "mech": r.mech, "failures": r.failures,
        "first_error": r.first_error, "seconds": round3(r.took.as_secs_f64()),
        "logins_per_s": round1(ok / r.took.as_secs_f64()), "client_hash_misses": r.hash_misses,
        "latency": r.total.summary(),
        "phases": {
            "tcp": r.tcp.summary(), "tls": r.tls.summary(), "auth": r.auth.summary(),
            "bind": r.bind.summary(), "presence": r.presence.summary(),
        },
    }));
    Ok(())
}

// ---------- pingpong ----------

/// `--pairs` pairs; A keeps `--window` messages in flight to B, B echoes each one back. Closed
/// loop: round-trip latency (window 1) and saturated throughput (bigger windows).
async fn pingpong(ctx: Arc<Ctx>) -> Result<()> {
    let a = &ctx.a;
    let cs = signin::all(&ctx.opts, users(&ctx, a.first, 2 * a.pairs), a.concurrency).await?;
    let body = "x".repeat(a.body.saturating_sub(20));
    let measuring = Arc::new(AtomicBool::new(false));
    let delivered = Counter::default();
    let errors = Arc::new(AtomicI64::new(0));
    let stop_at = Instant::now() + a.warmup + a.duration;
    let mut writers = Vec::new();
    let mut echoes = JoinSet::new();
    let mut senders = JoinSet::new();
    let mut it = cs.into_iter();
    for p in 0..a.pairs {
        let (Some(ca), Some(cb)) = (it.next(), it.next()) else { break };
        let (aj, bj) = (ctx.jid(a.first + 2 * p), ctx.jid(a.first + 2 * p + 1));
        let (mut ar, aw) = (ca.reader, ca.writer);
        let (mut br, bw) = (cb.reader, cb.writer);
        writers.extend([aw.clone(), bw.clone()]);
        echoes.spawn(async move {
            while let Ok(m) = br.recv().await {
                if framer::name(&m) == "message" {
                    if let Some(bd) = framer::child_text(&m, "body") {
                        if bw.send(&format!("<message to='{aj}' type='chat'><body>{bd}</body></message>")).await.is_err() {
                            return;
                        }
                    }
                }
            }
        });
        let (body, measuring, delivered, errors, window, timeout) =
            (body.clone(), measuring.clone(), delivered.clone(), errors.clone(), a.window, a.timeout);
        senders.spawn(async move {
            let mut h = Hist::new();
            let send = |w: &client::Writer| {
                let msg = format!("<message to='{bj}' type='chat'><body>{}|{body}</body></message>", now_ns());
                let w = w.clone();
                async move { w.send(&msg).await }
            };
            for _ in 0..window {
                if send(&aw).await.is_err() {
                    errors.fetch_add(1, Ordering::Relaxed);
                    return h;
                }
            }
            while Instant::now() < stop_at {
                let left = stop_at.saturating_duration_since(Instant::now()) + timeout;
                let Ok(m) = ar.recv_within(left).await else {
                    errors.fetch_add(1, Ordering::Relaxed);
                    return h;
                };
                if framer::name(&m) != "message" {
                    continue;
                }
                let Some(ts) = body_ts(&m) else { continue };
                if measuring.load(Ordering::Relaxed) {
                    h.add_ns(now_ns() - ts);
                    delivered.add(2); // A -> B and B -> A
                }
                if send(&aw).await.is_err() {
                    errors.fetch_add(1, Ordering::Relaxed);
                    return h;
                }
            }
            h
        });
    }
    tokio::time::sleep(a.warmup).await;
    let start = delivered.get();
    let tl = Timeline::start(delivered.clone());
    measuring.store(true, Ordering::Relaxed);
    let m_start = now_ns();
    let mut all = Hist::new();
    while let Some(h) = senders.join_next().await {
        all.merge(&h.unwrap_or_default());
    }
    let m_end = now_ns();
    measuring.store(false, Ordering::Relaxed);
    ctx.out.measured(m_start, m_end);
    let points = tl.finish().await;
    let n = delivered.get() - start;
    let secs = (m_end - m_start) as f64 / 1e9;
    echoes.abort_all();
    for w in &writers {
        w.close().await;
    }
    ctx.out.emit(json!({
        "pairs": a.pairs, "window": a.window, "body_bytes": a.body, "seconds": round3(secs),
        "messages_delivered": n, "messages_per_s": round1(n as f64 / secs),
        "round_trip": all.summary(), "pair_errors": errors.load(Ordering::Relaxed), "timeline_per_s": points,
    }));
    Ok(())
}

// ---------- rate ----------

fn message_body(_: &Reader, b: &[u8]) -> Option<String> {
    (framer::name(b) == "message").then(|| framer::child_text(b, "body")).flatten()
}

/// `--pairs` pairs, A sends to B on a fixed schedule: one-way delivery latency.
async fn rate(ctx: Arc<Ctx>) -> Result<()> {
    let a = &ctx.a;
    let cs = signin::all(&ctx.opts, users(&ctx, a.first, 2 * a.pairs), a.concurrency).await?;
    let mut sw =
        Sweep { name: "rate", senders: Vec::new(), receivers: Vec::new(), fanout: 1, extract: Arc::new(message_body), unit: "messages" };
    let mut it = cs.into_iter();
    for p in 0..a.pairs {
        let (Some(ca), Some(cb)) = (it.next(), it.next()) else { break };
        let to = ctx.jid(a.first + 2 * p + 1);
        sw.senders.push(Sender {
            writer: ca.writer,
            share: 1.0 / a.pairs as f64,
            stanza: Arc::new(move |pl| format!("<message to='{to}' type='chat'><body>{pl}</body></message>")),
        });
        sw.receivers.push(cb.reader);
        drop(ca.reader); // A only sends; dropping its reader doesn't close the connection
    }
    if a.rates.is_empty() {
        bail!("--rates is required");
    }
    let rates = a.rates.clone();
    for w in sw.run(ctx.clone(), &rates).await {
        w.close().await;
    }
    Ok(())
}

// ---------- muc ----------

/// `--rooms` rooms of `--members`; every member posts on a fixed schedule and every post is
/// delivered to every member (fan-out = members).
async fn muc(ctx: Arc<Ctx>) -> Result<()> {
    let a = &ctx.a;
    if a.muc_domain.is_empty() {
        bail!("--muc-domain is required");
    }
    let n = a.rooms * a.members;
    let cs = signin::all(&ctx.opts, users(&ctx, a.first, n), a.concurrency).await?;
    let mut by_room: Vec<Vec<Client>> = Vec::new();
    let mut it = cs.into_iter();
    for _ in 0..a.rooms {
        by_room.push(it.by_ref().take(a.members).collect());
    }
    let mut set = JoinSet::new();
    for (r, members) in by_room.into_iter().enumerate() {
        let room = format!("benchroom{}@{}", r + 1, a.muc_domain);
        let timeout = a.timeout;
        set.spawn(async move {
            // The first member creates the room (and unlocks it if the server locks new
            // rooms), then the others join together.
            let mut members = members.into_iter();
            let Some(mut owner) = members.next() else { return Ok((room, Vec::new())) };
            join_room(&mut owner, &room, "m0", timeout).await?;
            let mut joins = JoinSet::new();
            for (i, mut c) in members.enumerate() {
                let room = room.clone();
                joins.spawn(async move { join_room(&mut c, &room, &format!("m{}", i + 1), timeout).await.map(|_| c) });
            }
            let mut out = vec![owner];
            while let Some(j) = joins.join_next().await {
                out.push(j.map_err(|e| anyhow!("{e}"))??);
            }
            Ok::<_, anyhow::Error>((room, out))
        });
    }
    let mut rooms = Vec::new();
    while let Some(j) = set.join_next().await {
        rooms.push(j.map_err(|e| anyhow!("{e}"))?.context("joining rooms")?);
    }
    // Joining sends a burst of presence to every room; a ping answered on every connection
    // means the server has worked through it.
    let t = Instant::now();
    for (_, members) in &mut rooms {
        settle(members, &ctx).await;
    }
    ctx.out.log(format!("{n} people joined {} rooms; server settled in {:.1}s", a.rooms, t.elapsed().as_secs_f64()));
    tokio::time::sleep(Duration::from_secs(2)).await;
    let extract = Arc::new(|_: &Reader, b: &[u8]| {
        (framer::name(b) == "message" && framer::attr(b, "type").as_deref() == Some("groupchat"))
            .then(|| framer::child_text(b, "body"))
            .flatten()
    });
    let mut sw = Sweep { name: "muc", senders: Vec::new(), receivers: Vec::new(), fanout: a.members, extract, unit: "deliveries" };
    for (room, members) in rooms {
        for c in members {
            let room = room.clone();
            sw.senders.push(Sender {
                writer: c.writer,
                share: 1.0 / n as f64,
                stanza: Arc::new(move |pl| format!("<message to='{room}' type='groupchat'><body>{pl}</body></message>")),
            });
            sw.receivers.push(c.reader);
        }
    }
    let rates = a.rates.clone();
    for w in sw.run(ctx.clone(), &rates).await {
        w.close().await;
    }
    Ok(())
}

async fn settle(cs: &mut [Client], ctx: &Ctx) {
    let mut set = JoinSet::new();
    for c in cs.iter() {
        let w = c.writer.clone();
        let msg = format!("<iq type='get' id='settle' to='{}'><ping xmlns='urn:xmpp:ping'/></iq>", ctx.a.domain);
        set.spawn(async move { w.send(&msg).await });
    }
    while set.join_next().await.is_some() {}
    for c in cs.iter_mut() {
        let _ = tokio::time::timeout(
            Duration::from_secs(120),
            c.reader.recv_until(|b| framer::name(b) == "iq" && framer::attr(b, "id").as_deref() == Some("settle")),
        )
        .await;
    }
}

async fn join_room(c: &mut Client, room: &str, nick: &str, timeout: Duration) -> Result<()> {
    c.writer
        .send(&format!("<presence to='{room}/{nick}'><x xmlns='http://jabber.org/protocol/muc'><history maxstanzas='0'/></x></presence>"))
        .await?;
    let prefix = format!("{room}/");
    loop {
        let b = c.reader.recv_within(timeout).await.with_context(|| format!("joining {room}"))?;
        if framer::name(&b) != "presence" || !framer::attr(&b, "from").is_some_and(|f| f.starts_with(&prefix)) {
            continue;
        }
        if framer::attr(&b, "type").as_deref() == Some("error") {
            bail!("{room}: {}", String::from_utf8_lossy(&b));
        }
        if !framer::contains(&b, "code='110'") && !framer::contains(&b, "code=\"110\"") {
            continue;
        }
        if framer::contains(&b, "code='201'") || framer::contains(&b, "code=\"201\"") {
            // New room, locked until configured: accept the default configuration.
            let r = c
                .iq("cfg", &format!("<iq type='set' id='cfg' to='{room}'><query xmlns='http://jabber.org/protocol/muc#owner'><x xmlns='jabber:x:data' type='submit'/></query></iq>"), timeout)
                .await?;
            if framer::attr(&r, "type").as_deref() != Some("result") {
                bail!("configuring {room}: {}", String::from_utf8_lossy(&r));
            }
        }
        return Ok(());
    }
}

// ---------- presence ----------

// Users first..first+users-1 form groups of contacts+1 people who all have each other as
// contacts. presence-setup creates those subscriptions (idempotent); presence measures how fast
// a status change reaches every contact.

fn group_of(ctx: &Ctx, i: usize) -> (usize, usize) {
    let g = ctx.a.contacts + 1;
    let lo = i / g * g;
    (lo, (lo + g).min(ctx.a.users))
}

fn mutual(roster: &[u8]) -> usize {
    let s = String::from_utf8_lossy(roster);
    s.matches("subscription='both'").count() + s.matches("subscription=\"both\"").count()
}

async fn presence_setup(ctx: Arc<Ctx>) -> Result<()> {
    let a = &ctx.a;
    let mut o = ctx.opts.clone();
    o.presence = false;
    let cs = signin::all(&o, users(&ctx, a.first, a.users), a.concurrency).await?;
    // Every reader approves every subscription request and reports roster sizes back.
    let mut writers = Vec::new();
    let mut counts = Vec::new();
    let mut tasks = JoinSet::new();
    for c in cs {
        let (mut r, w) = (c.reader, c.writer);
        let (tx, rx) = tokio::sync::mpsc::channel::<usize>(4);
        writers.push(w.clone());
        counts.push(rx);
        tasks.spawn(async move {
            while let Ok(b) = r.recv().await {
                match framer::name(&b) {
                    "presence" if framer::attr(&b, "type").as_deref() == Some("subscribe") => {
                        let from = framer::attr(&b, "from").unwrap_or_default();
                        let bare = from.split('/').next().unwrap_or_default();
                        let _ = w.send(&format!("<presence to='{bare}' type='subscribed'/>")).await;
                    }
                    "iq" if framer::attr(&b, "id").as_deref() == Some("ro") => {
                        let _ = tx.send(mutual(&b)).await;
                    }
                    _ => {}
                }
            }
        });
    }
    for w in &writers {
        w.send("<presence/>").await?;
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
    // Requests go one direction at a time (lower number first, then higher), never crossing:
    // two people asking each other at the same moment is a different test, and a race some
    // servers lose. Anything still incomplete is asked again.
    let mut missing = usize::MAX;
    for attempt in 1..=4 {
        if missing == 0 {
            break;
        }
        for upward in [true, false] {
            for (i, w) in writers.iter().enumerate() {
                let (lo, hi) = group_of(&ctx, i);
                for j in (lo..hi).filter(|&j| j != i && (j > i) == upward) {
                    w.queue(&format!("<presence to='{}' type='subscribe'/>", ctx.jid(a.first + j))).await?;
                }
                w.flush().await?;
            }
            tokio::time::sleep(Duration::from_secs((3 + a.users * a.contacts / 4000) as u64)).await;
        }
        missing = 0;
        for (i, (w, rx)) in writers.iter().zip(counts.iter_mut()).enumerate() {
            let (lo, hi) = group_of(&ctx, i);
            w.send("<iq type='get' id='ro'><query xmlns='jabber:iq:roster'/></iq>").await?;
            let have = tokio::time::timeout(a.timeout, rx.recv()).await.ok().flatten().unwrap_or(0);
            missing += (hi - lo - 1).saturating_sub(have);
        }
        ctx.out.log(format!("presence setup, attempt {attempt}: {missing} subscriptions still incomplete"));
    }
    tasks.abort_all();
    for w in &writers {
        w.close().await;
    }
    if missing != 0 {
        bail!("{missing} subscriptions could not be completed");
    }
    ctx.out.emit(json!({ "users": a.users, "contacts": a.contacts }));
    Ok(())
}

async fn presence(ctx: Arc<Ctx>) -> Result<()> {
    let a = &ctx.a;
    if !a.users.is_multiple_of(a.contacts + 1) {
        bail!("--users must be a multiple of --contacts + 1");
    }
    let mut o = ctx.opts.clone();
    o.presence = false;
    let mut cs = signin::all(&o, users(&ctx, a.first, a.users), a.concurrency).await?;
    // Check the rosters first: a missing subscription would look like lost presence.
    let mut bad = 0;
    for (i, c) in cs.iter_mut().enumerate() {
        let r = c.iq("ro", "<iq type='get' id='ro'><query xmlns='jabber:iq:roster'/></iq>", a.timeout).await?;
        let (lo, hi) = group_of(&ctx, i);
        if mutual(&r) < hi - lo - 1 {
            if bad == 0 {
                ctx.out.log(format!("first incomplete roster ({}): {}", c.user, String::from_utf8_lossy(&r)));
            }
            bad += 1;
        }
    }
    if bad > 0 {
        bail!("{bad} of {} users are missing mutual subscriptions; run presence-setup", cs.len());
    }
    for c in &cs {
        c.writer.send("<presence/>").await?;
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    let extract = Arc::new(|r: &Reader, b: &[u8]| {
        if framer::name(b) != "presence" || framer::attr(b, "type").is_some() {
            return None;
        }
        // Our own presence, echoed back, isn't a delivery to a contact.
        if framer::attr(b, "from").is_some_and(|f| f.starts_with(&format!("{}@", r.user()))) {
            return None;
        }
        framer::child_text(b, "status")
    });
    let mut sw = Sweep { name: "presence", senders: Vec::new(), receivers: Vec::new(), fanout: a.contacts, extract, unit: "deliveries" };
    let n = cs.len();
    for c in cs {
        sw.senders.push(Sender {
            writer: c.writer,
            share: 1.0 / n as f64,
            stanza: Arc::new(|pl| format!("<presence><status>{pl}</status></presence>")),
        });
        sw.receivers.push(c.reader);
    }
    let rates = a.rates.clone();
    for w in sw.run(ctx.clone(), &rates).await {
        w.close().await;
    }
    Ok(())
}

// ---------- mam ----------

/// The number of messages in the archive, or `None` when the server doesn't count (Prosody
/// leaves out RSM `<count/>`).
async fn archive_count(c: &mut Client, timeout: Duration) -> Result<Option<usize>> {
    let r = c
        .iq("cnt", "<iq type='set' id='cnt'><query xmlns='urn:xmpp:mam:2' queryid='cnt'><set xmlns='http://jabber.org/protocol/rsm'><max>0</max></set></query></iq>", timeout)
        .await?;
    if framer::attr(&r, "type").as_deref() != Some("result") {
        bail!("{}", String::from_utf8_lossy(&r));
    }
    Ok(framer::child_text(&r, "count").and_then(|s| s.trim().parse().ok()))
}

/// `--queriers` people, each with `--archive` messages in their history, page back through it
/// `--page` messages at a time, as an app opening a chat does.
async fn mam(ctx: Arc<Ctx>) -> Result<()> {
    let a = &ctx.a;
    let q = a.queriers;
    let cs = signin::all(&ctx.opts, users(&ctx, a.first, 2 * q), a.concurrency).await?;
    let mut it = cs.into_iter();
    let mut readers: Vec<Client> = it.by_ref().take(q).collect();
    let writers: Vec<Client> = it.collect();
    // Top up each archive. Without a count, only --fill always adds messages, so a measurement
    // never grows an archive it can't see.
    let mut filled = 0;
    let mut seen = None;
    for (rd, w) in readers.iter_mut().zip(writers.iter()) {
        let have = archive_count(rd, a.timeout).await.context("mam count")?;
        seen = seen.or(Some(have));
        let start = match (have, a.fill.as_str()) {
            (_, "never") | (None, "auto") => continue,
            (have, _) => have.unwrap_or(0),
        };
        let to = format!("{}@{}", rd.user, a.domain);
        for n in start..a.archive {
            w.writer
                .queue(&format!("<message to='{to}' type='chat'><body>archived message {n} {}</body></message>", "x".repeat(60)))
                .await?;
            filled += 1;
        }
        w.writer.flush().await?;
    }
    if filled > 0 {
        ctx.out.log(format!("added {filled} messages to archives; waiting for them to be stored"));
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
    let seen = match readers.first_mut() {
        Some(r) => archive_count(r, a.timeout).await?,
        None => seen.flatten(),
    };
    signin::close_all(writers).await;

    let measuring = Arc::new(AtomicBool::new(false));
    let stop_at = Instant::now() + a.warmup + a.duration;
    let mut set = JoinSet::new();
    for mut c in readers {
        let (measuring, page, archive, timeout) = (measuring.clone(), a.page, a.archive, a.timeout);
        set.spawn(async move {
            let (mut h, mut queries, mut results, mut short, mut errors) = (Hist::new(), 0u64, 0u64, 0u64, 0u64);
            let mut n = 0u64;
            while Instant::now() < stop_at {
                n += 1;
                let id = format!("q{n}");
                let t = Instant::now();
                let sent = c
                    .writer
                    .send(&format!("<iq type='set' id='{id}'><query xmlns='urn:xmpp:mam:2' queryid='{id}'><set xmlns='http://jabber.org/protocol/rsm'><max>{page}</max><before/></set></query></iq>"))
                    .await;
                if sent.is_err() {
                    errors += 1;
                    break;
                }
                let mut got = 0;
                let ok = loop {
                    let Ok(b) = c.reader.recv_within(timeout).await else { break false };
                    match framer::name(&b) {
                        "message" if framer::contains(&b, "urn:xmpp:mam:2") => got += 1,
                        "iq" if framer::attr(&b, "id").as_deref() == Some(id.as_str()) => {
                            break framer::attr(&b, "type").as_deref() == Some("result");
                        }
                        _ => {}
                    }
                };
                if !ok {
                    errors += 1;
                }
                if measuring.load(Ordering::Relaxed) {
                    h.add(t.elapsed());
                    queries += 1;
                    results += got;
                    if got < page.min(archive) as u64 {
                        short += 1;
                    }
                }
            }
            c.close().await;
            (h, queries, results, short, errors)
        });
    }
    tokio::time::sleep(a.warmup).await;
    measuring.store(true, Ordering::Relaxed);
    let m_start = now_ns();
    let (mut h, mut queries, mut results, mut short, mut errors) = (Hist::new(), 0, 0, 0, 0);
    while let Some(j) = set.join_next().await {
        let (h1, q1, r1, s1, e1) = j.unwrap_or_default();
        h.merge(&h1);
        (queries, results, short, errors) = (queries + q1, results + r1, short + s1, errors + e1);
    }
    let m_end = now_ns();
    ctx.out.measured(m_start, m_end);
    let secs = (m_end - m_start) as f64 / 1e9;
    ctx.out.emit(json!({
        "queriers": q, "archive": a.archive, "archive_seen": seen.map_or(-1, |s| s as i64), "page": a.page,
        "queries_per_s": round1(queries as f64 / secs), "messages_per_s": round1(results as f64 / secs),
        "query_latency": h.summary(), "short_pages": short, "errors": errors, "seconds": round3(secs),
    }));
    Ok(())
}

// ---------- offline ----------

/// `--offline` messages wait for each of `--queriers` signed-out people; then all of them sign
/// in at once. Measures how long until every waiting message has arrived.
async fn offline(ctx: Arc<Ctx>) -> Result<()> {
    let a = &ctx.a;
    let q = a.queriers;
    let mut senders = signin::all(&ctx.opts, users(&ctx, a.first + q, q), a.concurrency).await?;
    let got: Arc<Vec<AtomicI64>> = Arc::new((0..q).map(|_| AtomicI64::new(0)).collect());
    let mut ro = ctx.opts.clone();
    let (prefix, first) = (a.prefix.clone(), a.first);
    let counts = got.clone();
    let tap: Tap = Arc::new(move |user: &str, b: &[u8]| {
        if framer::name(b) == "message" && framer::contains(b, "offline-bench") {
            if let Some(i) = user.strip_prefix(&prefix).and_then(|n| n.parse::<usize>().ok()).and_then(|n| n.checked_sub(first)) {
                if let Some(c) = counts.get(i) {
                    c.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    });
    ro.tap = Some(tap);
    let delivered = SharedHist::default();
    let store = SharedHist::default();
    let mut missing = 0i64;
    let t0 = now_ns();
    for round in 0..a.rounds {
        for g in got.iter() {
            g.store(0, Ordering::Relaxed);
        }
        // Every sender fills its partner's offline queue, then pings: the answer, in the same
        // stream, means the server has taken every message before it.
        let ts = Instant::now();
        let mut set = JoinSet::new();
        for (i, mut s) in senders.drain(..).enumerate() {
            let (to, n, store, dom, timeout) = (ctx.jid(a.first + i), a.offline, store.clone(), a.domain.clone(), a.timeout);
            set.spawn(async move {
                let t = Instant::now();
                for k in 0..n {
                    s.writer
                        .queue(&format!("<message to='{to}' type='chat'><body>offline-bench {k} {}</body></message>", "x".repeat(60)))
                        .await?;
                }
                s.iq("p", &format!("<iq type='get' id='p' to='{dom}'><ping xmlns='urn:xmpp:ping'/></iq>"), timeout).await?;
                store.add(t.elapsed());
                Ok::<_, anyhow::Error>((i, s))
            });
        }
        let mut back = Vec::new();
        while let Some(j) = set.join_next().await {
            match j {
                Ok(Ok(x)) => back.push(x),
                Ok(Err(e)) => bail!("storing offline messages: {e:#}"),
                Err(e) => bail!("{e}"),
            }
        }
        back.sort_by_key(|(i, _)| *i);
        senders = back.into_iter().map(|(_, s)| s).collect();
        let store_secs = ts.elapsed().as_secs_f64();
        tokio::time::sleep(Duration::from_secs(1)).await;
        let mut set = JoinSet::new();
        for i in 0..q {
            let (ro, user, got, delivered, want, timeout) =
                (ro.clone(), ctx.user(a.first + i), got.clone(), delivered.clone(), a.offline as i64, a.timeout);
            set.spawn(async move {
                let t = Instant::now();
                let (mut c, _) = client::connect(&ro, &user).await?;
                let deadline = Instant::now() + timeout;
                while got[i].load(Ordering::Relaxed) < want && Instant::now() < deadline {
                    if c.reader.recv_within(deadline.saturating_duration_since(Instant::now())).await.is_err() {
                        break;
                    }
                }
                if got[i].load(Ordering::Relaxed) >= want {
                    delivered.add(t.elapsed());
                }
                c.close().await;
                Ok::<_, anyhow::Error>(())
            });
        }
        while let Some(j) = set.join_next().await {
            if let Ok(Err(e)) = j {
                ctx.out.log(format!("offline sign-in: {e:#}"));
            }
        }
        missing += got.iter().map(|g| (a.offline as i64 - g.load(Ordering::Relaxed)).max(0)).sum::<i64>();
        ctx.out.log(format!("offline round {round}: stored {} messages in {store_secs:.2}s", q * a.offline));
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    ctx.out.measured(t0, now_ns());
    signin::close_all(senders).await;
    ctx.out.emit(json!({
        "receivers": q, "waiting": a.offline, "rounds": a.rounds,
        "sign_in_to_all_delivered": delivered.get().summary(), "store": store.get().summary(), "missing": missing,
    }));
    Ok(())
}

// ---------- iq ----------

/// `--users` clients each keep `--window` XEP-0199 pings to the server in flight: per-stanza
/// cost without routing.
async fn iq(ctx: Arc<Ctx>) -> Result<()> {
    let a = &ctx.a;
    let cs = signin::all(&ctx.opts, users(&ctx, a.first, a.users), a.concurrency).await?;
    let n = cs.len();
    let measuring = Arc::new(AtomicBool::new(false));
    let count = Counter::default();
    let errors = Arc::new(AtomicI64::new(0));
    let stop_at = Instant::now() + a.warmup + a.duration;
    let mut set = JoinSet::new();
    for mut c in cs {
        let (measuring, count, errors, window, timeout, domain) =
            (measuring.clone(), count.clone(), errors.clone(), a.window, a.timeout, a.domain.clone());
        set.spawn(async move {
            let mut h = Hist::new();
            let ping = |w: client::Writer, domain: String| async move {
                w.send(&format!("<iq type='get' id='{}' to='{domain}'><ping xmlns='urn:xmpp:ping'/></iq>", now_ns())).await
            };
            for _ in 0..window {
                let _ = ping(c.writer.clone(), domain.clone()).await;
            }
            while Instant::now() < stop_at {
                let left = stop_at.saturating_duration_since(Instant::now()) + timeout;
                let Ok(b) = c.reader.recv_within(left).await else {
                    errors.fetch_add(1, Ordering::Relaxed);
                    break;
                };
                if framer::name(&b) != "iq" {
                    continue;
                }
                let Some(ts) = framer::attr(&b, "id").and_then(|s| s.parse::<i64>().ok()) else { continue };
                if framer::attr(&b, "type").as_deref() != Some("result") {
                    errors.fetch_add(1, Ordering::Relaxed);
                }
                if measuring.load(Ordering::Relaxed) {
                    h.add_ns(now_ns() - ts);
                    count.add(1);
                }
                if ping(c.writer.clone(), domain.clone()).await.is_err() {
                    break;
                }
            }
            c.close().await;
            h
        });
    }
    tokio::time::sleep(a.warmup).await;
    let start = count.get();
    measuring.store(true, Ordering::Relaxed);
    let m_start = now_ns();
    let mut all = Hist::new();
    while let Some(h) = set.join_next().await {
        all.merge(&h.unwrap_or_default());
    }
    let m_end = now_ns();
    ctx.out.measured(m_start, m_end);
    let secs = (m_end - m_start) as f64 / 1e9;
    ctx.out.emit(json!({
        "clients": n, "window": a.window, "iq_per_s": round1((count.get() - start) as f64 / secs),
        "round_trip": all.summary(), "errors": errors.load(Ordering::Relaxed), "seconds": round3(secs),
    }));
    Ok(())
}

// ---------- resume ----------

/// `--users` phones with stream management lose their connection and come back with XEP-0198
/// resumption, `--rounds` times. Compared with a full sign-in measured the same way.
async fn resume(ctx: Arc<Ctx>) -> Result<()> {
    let a = &ctx.a;
    let mut o = ctx.opts.clone();
    o.sm = true;
    let r = signin::many(&o, users(&ctx, a.first, a.users), a.concurrency, true).await;
    if r.failures > 0 {
        bail!("sign-in with stream management failed: {}", r.first_error);
    }
    let full = r.total.clone();
    let mut cs: Vec<Client> = r.clients.into_iter().flatten().collect();
    let resumed = SharedHist::default();
    let failures = Arc::new(AtomicI64::new(0));
    let first_error = Arc::new(std::sync::Mutex::new(String::new()));
    let sem = Arc::new(tokio::sync::Semaphore::new(a.concurrency.max(1)));
    let t0 = now_ns();
    for _ in 0..a.rounds {
        let mut set = JoinSet::new();
        for old in cs.drain(..) {
            let Ok(permit) = sem.clone().acquire_owned().await else { break };
            let (o, resumed, failures, first_error) = (o.clone(), resumed.clone(), failures.clone(), first_error.clone());
            set.spawn(async move {
                let (user, id, h, jid) = (old.user.clone(), old.sm_id.clone(), old.reader.sm_in, old.jid.clone());
                drop(old); // vanish without closing the stream, like a phone losing its network
                let out = match client::resume(&o, &user, &id, h, &jid).await {
                    Ok((c, ph)) => {
                        resumed.add(ph.total);
                        Some(c)
                    }
                    Err(e) => {
                        failures.fetch_add(1, Ordering::Relaxed);
                        if let Ok(mut f) = first_error.lock() {
                            if f.is_empty() {
                                *f = format!("{e:#}");
                            }
                        }
                        // A fresh session, so later rounds still run.
                        match client::connect(&o, &user).await {
                            Ok((mut c, _)) => {
                                let _ = c.enable_sm(b"urn:xmpp:sm:3").await;
                                Some(c)
                            }
                            Err(_) => None,
                        }
                    }
                };
                drop(permit);
                out
            });
        }
        while let Some(j) = set.join_next().await {
            if let Ok(Some(c)) = j {
                cs.push(c);
            }
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    ctx.out.measured(t0, now_ns());
    signin::close_all(cs).await;
    let fe = first_error.lock().map(|f| f.clone()).unwrap_or_default();
    ctx.out.emit(json!({
        "users": a.users, "rounds": a.rounds, "resume": resumed.get().summary(), "full_sign_in": full.summary(),
        "failures": failures.load(Ordering::Relaxed), "first_error": fe,
    }));
    Ok(())
}

// ---------- idle ----------

/// `--users` clients sign in and stay connected for `--duration` (the orchestrator reads the
/// server's memory meanwhile).
async fn idle(ctx: Arc<Ctx>) -> Result<()> {
    let a = &ctx.a;
    let r = signin::many(&ctx.opts, users(&ctx, a.first, a.users), a.concurrency, true).await;
    ctx.out.log(format!(
        "{} connected ({} failed) in {:.1}s; holding for {:?}",
        a.users as u64 - r.failures,
        r.failures,
        r.took.as_secs_f64(),
        a.duration
    ));
    let mut writers = Vec::new();
    let mut drains = JoinSet::new();
    for c in r.clients.into_iter().flatten() {
        let (mut rd, w) = (c.reader, c.writer);
        writers.push(w);
        drains.spawn(async move { while rd.recv().await.is_ok() {} });
    }
    eprintln!("IDLE-READY");
    let hold_start = now_ns();
    let stop = Instant::now() + a.duration;
    while Instant::now() < stop {
        tokio::time::sleep(stop.saturating_duration_since(Instant::now()).min(Duration::from_secs(30))).await;
        if Instant::now() < stop {
            for w in &writers {
                let _ = w.send(" ").await;
            }
        }
    }
    ctx.out.measured(hold_start, now_ns());
    for w in &writers {
        w.close().await;
    }
    drains.abort_all();
    ctx.out.emit(json!({
        "users": a.users, "failures": r.failures, "first_error": r.first_error,
        "connect_seconds": round3(r.took.as_secs_f64()), "sign_in": r.total.summary(),
    }));
    Ok(())
}

// ---------- mixed ----------

/// A community server on an ordinary day: `--users` people online send chat messages to random
/// other people (Poisson arrivals, `--rate` a second in total) and their apps ping the server
/// (`--iq-rate`). The orchestrator reports the CPU this costs each server.
async fn mixed(ctx: Arc<Ctx>) -> Result<()> {
    let a = &ctx.a;
    let cs = signin::all(&ctx.opts, users(&ctx, a.first, a.users), a.concurrency).await?;
    let pad = "x".repeat(a.body.saturating_sub(20));
    let measuring = Arc::new(AtomicBool::new(false));
    let (sent, delivered, iqs) = (Counter::default(), Counter::default(), Counter::default());
    let latency = SharedHist::default();
    let mut writers = Vec::new();
    let mut readers = JoinSet::new();
    for c in cs {
        let (mut r, w) = (c.reader, c.writer);
        writers.push(w);
        let (measuring, delivered, iqs, latency) = (measuring.clone(), delivered.clone(), iqs.clone(), latency.clone());
        readers.spawn(async move {
            let mut h = Hist::new();
            while let Ok(b) = r.recv().await {
                match framer::name(&b) {
                    "iq" if framer::attr(&b, "type").as_deref() == Some("result") && measuring.load(Ordering::Relaxed) => iqs.add(1),
                    "message" => {
                        if let (Some(ts), true) = (body_ts(&b), measuring.load(Ordering::Relaxed)) {
                            h.add_ns(now_ns() - ts);
                            delivered.add(1);
                        }
                    }
                    _ => {}
                }
            }
            latency.merge(&h);
        });
    }
    let writers = Arc::new(writers);
    let stop_at = Instant::now() + a.warmup + a.duration;
    // Several generators per kind, so one slow write can't stall the schedule.
    let gens = 8.0;
    let mut set = JoinSet::new();
    for _ in 0..8 {
        for kind in ["message", "iq"] {
            let (writers, measuring, sent, pad, first, domain, prefix) =
                (writers.clone(), measuring.clone(), sent.clone(), pad.clone(), a.first, a.domain.clone(), a.prefix.clone());
            let per_gen = if kind == "message" { a.rate } else { a.iq_rate } / gens;
            set.spawn(async move {
                if per_gen <= 0.0 {
                    return;
                }
                // Absolute times, so timer rounding doesn't add up and lower the rate.
                let mut next = Instant::now();
                loop {
                    let u = (fast_rand(1 << 53) + 1) as f64 / (1u64 << 53) as f64;
                    next += Duration::from_secs_f64(-u.ln() / per_gen);
                    tokio::time::sleep_until(next.into()).await;
                    if next >= stop_at {
                        return;
                    }
                    let w = &writers[fast_rand(writers.len() as u64) as usize];
                    let stanza = if kind == "message" {
                        let to = format!("{prefix}{}@{domain}", first + fast_rand(writers.len() as u64) as usize);
                        if measuring.load(Ordering::Relaxed) {
                            sent.add(1);
                        }
                        format!("<message to='{to}' type='chat'><body>{}|{pad}</body></message>", now_ns())
                    } else {
                        format!("<iq type='get' id='mp' to='{domain}'><ping xmlns='urn:xmpp:ping'/></iq>")
                    };
                    let _ = w.send(&stanza).await;
                }
            });
        }
    }
    tokio::time::sleep(a.warmup).await;
    measuring.store(true, Ordering::Relaxed);
    let m_start = now_ns();
    while set.join_next().await.is_some() {}
    let m_end = now_ns();
    tokio::time::sleep(Duration::from_secs(1)).await; // let the last messages arrive
    measuring.store(false, Ordering::Relaxed);
    ctx.out.measured(m_start, m_end);
    let secs = (m_end - m_start) as f64 / 1e9;
    for w in writers.iter() {
        w.close().await;
    }
    let _ = tokio::time::timeout(Duration::from_secs(10), async { while readers.join_next().await.is_some() {} }).await;
    ctx.out.emit(json!({
        "users": a.users, "offered_per_s": a.rate, "iq_offered_per_s": a.iq_rate,
        "messages_sent": sent.get(), "messages_delivered": delivered.get(),
        "messages_per_s": round1(delivered.get() as f64 / secs), "iq_per_s": round1(iqs.get() as f64 / secs),
        "latency": latency.get().summary(), "seconds": round3(secs),
    }));
    Ok(())
}
