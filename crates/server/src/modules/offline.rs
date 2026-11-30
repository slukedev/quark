//! Offline messages (XEP-0160): kept while every device is away, handed over at the next
//! sign-in with a delay stamp, and dropped after a while.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use quark_core::{ns, Element};

use super::{Flow, Module, StanzaCtx};
use crate::db::{params, Migration};
use crate::server::{Host, Server};
use crate::sessions::SessionHandle;

pub static MIGRATION: Migration = Migration {
    module: "offline",
    steps: &[
        "CREATE TABLE offline (
        id INTEGER PRIMARY KEY,
        host TEXT NOT NULL,
        user TEXT NOT NULL,
        stamp INTEGER NOT NULL,
        xml TEXT NOT NULL,
        FOREIGN KEY (host, user) REFERENCES accounts(host, user) ON DELETE CASCADE
    );
    CREATE INDEX offline_by_user ON offline (host, user, id);",
        // The devices (SASL2 user-agent ids) that have bound with Bind2, so a new one can be
        // told from one that catches up from the archive.
        "CREATE TABLE offline_devices (
        host TEXT NOT NULL,
        user TEXT NOT NULL,
        agent TEXT NOT NULL,
        seen INTEGER NOT NULL,
        PRIMARY KEY (host, user, agent),
        FOREIGN KEY (host, user) REFERENCES accounts(host, user) ON DELETE CASCADE
    ) WITHOUT ROWID",
    ],
};

/// Messages kept per account; the oldest go first.
const MAX_PER_ACCOUNT: i64 = 1_000;
const KEEP_MS: i64 = 30 * 86_400_000;
/// Devices remembered per account (any client can make up ids); the one seen longest ago is
/// forgotten first, and would get offline messages once more if it came back.
const MAX_DEVICES: i64 = 64;

/// Whether the device `agent` has had its offline messages handled before (see
/// [`device_handled`]), and so catches up from the archive. When that can't be told (a database
/// error), it has: the device is then assumed to catch up from the archive, as XEP-0386 §3.2
/// expects. Only looks: a device is noted once a session of it got its messages, so a first
/// connection that drops before then doesn't cost the next one its messages.
pub async fn known_device(srv: &Server, host: &str, user: &str, agent: &str) -> bool {
    let (h, u, a) = (host.to_string(), user.to_string(), agent.to_string());
    let r = srv
        .db
        .read(move |c| {
            c.query_row(
                "SELECT EXISTS(SELECT 1 FROM offline_devices WHERE host = ?1 AND user = ?2 AND agent = ?3)",
                params![h, u, a],
                |r| r.get(0),
            )
        })
        .await;
    r.unwrap_or_else(|e| {
        tracing::warn!(error = %e, "couldn't look up a device signing in");
        true
    })
}

/// Notes that a session of the device `agent` had its offline messages handled, so its next
/// Bind2 sign-in catches up from the archive. Keeps [`MAX_DEVICES`] per account.
async fn device_handled(srv: &Server, host: &str, user: &str, agent: &str) {
    let (h, u, a, now) = (host.to_string(), user.to_string(), agent.to_string(), quark_core::time::now_ms());
    let r = srv
        .db
        .write(move |t| {
            let updated =
                t.execute("UPDATE offline_devices SET seen = ?4 WHERE host = ?1 AND user = ?2 AND agent = ?3", params![h, u, a, now])?;
            if updated == 0 {
                t.execute("INSERT INTO offline_devices (host, user, agent, seen) VALUES (?1, ?2, ?3, ?4)", params![h, u, a, now])?;
                t.execute(
                    "DELETE FROM offline_devices WHERE host = ?1 AND user = ?2 AND agent NOT IN
                       (SELECT agent FROM offline_devices WHERE host = ?1 AND user = ?2 ORDER BY seen DESC, agent LIMIT ?3)",
                    params![h, u, MAX_DEVICES],
                )?;
            }
            Ok(())
        })
        .await;
    if let Err(e) = r {
        tracing::warn!(error = %e, "couldn't note a device signing in");
    }
}

/// Messages worth keeping: something a person reads, or an explicit `<store/>` hint.
pub fn storable(msg: &Element) -> bool {
    if msg.has_child("no-store", ns::HINTS) || msg.has_child("no-permanent-store", ns::HINTS) {
        return false;
    }
    if !matches!(msg.attr("type"), None | Some("chat" | "normal")) {
        return false;
    }
    msg.has_child("body", ns::CLIENT)
        || msg.has_child("store", ns::HINTS)
        || msg.has_child("encrypted", ns::OMEMO)
        || msg.has_child("encrypted", "urn:xmpp:omemo:2")
        || msg.has_child("x", "jabber:x:conference")
        || msg.get_child("x", ns::MUC_USER).is_some_and(|x| x.has_child("invite", ns::MUC_USER))
}

/// Hands stored messages to a session that just came online, oldest first. A Bind2 session from
/// a device seen before gets them from the archive instead (XEP-0386 §3.2), so those are only
/// cleared; messages the archive doesn't have (history off, or the account's archive
/// preferences) are still sent. A device's first Bind2 session gets them all (see
/// [`known_device`]), and only then is the device noted as having had them.
pub async fn flush(srv: &Arc<Server>, host: &Arc<Host>, session: &Arc<SessionHandle>) {
    let Some(user) = session.jid.node().map(str::to_string) else { return };
    let h = host.domain.clone();
    let account = user.clone();
    let rows: Vec<(i64, i64, String)> = match srv
        .db
        .write(move |t| {
            let mut st = t.prepare_cached("DELETE FROM offline WHERE host = ?1 AND user = ?2 RETURNING id, stamp, xml")?;
            let rows = st.query_map(params![h, user], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            rows.collect()
        })
        .await
    {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(error = %e, "couldn't read offline messages");
            return;
        }
    };
    let mut rows: Vec<(i64, i64, Element)> =
        rows.into_iter().filter_map(|(id, stamp, xml)| Some((id, stamp, Element::parse(&xml).ok()?))).collect();
    rows.sort_by_key(|r| r.0);
    let bare = session.jid.to_bare();
    let archived = if session.info.bind2 && host.settings().history.on() {
        let ids = rows.iter().filter_map(|(_, _, m)| archive_id(m, &bare)).collect();
        super::mam::archived(srv, &bare, ids).await
    } else {
        Default::default()
    };
    let mut fetched = false;
    for (_, stamp, mut m) in rows {
        if archive_id(&m, &bare).is_some_and(|id| archived.contains(&id)) {
            continue;
        }
        // Delivered with the `to` it was sent with (RFC 6121 §8.5.2.1.1).
        if m.attr("to").is_none() {
            m.set_attr("to", bare.to_string());
        }
        if !m.has_child("delay", ns::DELAY) {
            m.append(quark_core::stanza::delay(&host.domain, stamp));
        }
        fetched |= session.send(m);
    }
    if fetched {
        super::push::offline_fetched(srv, session).await;
    }
    // Handed to the session (with stream management, ones it never acknowledges are handed back
    // when it ends), or there were none: the device's next Bind2 sign-in catches up from the
    // archive.
    if let Some(agent) = &session.info.device {
        device_handled(srv, &host.domain, &account, agent).await;
    }
}

/// The id our archive gave a message for this account (XEP-0359), if it was archived.
fn archive_id(msg: &Element, account: &quark_core::Jid) -> Option<String> {
    let by = account.to_string();
    msg.children().find(|c| c.is("stanza-id", ns::SID) && c.attr("by") == Some(by.as_str())).and_then(|c| c.attr("id")).map(str::to_string)
}

pub struct Offline;

#[async_trait]
impl Module for Offline {
    fn name(&self) -> &'static str {
        "offline"
    }
    fn migrations(&self) -> Vec<&'static Migration> {
        vec![&MIGRATION]
    }
    fn snapshot_names(&self, _host: &Host) -> Vec<&'static str> {
        vec!["offline"]
    }
    fn server_features(&self, _host: &Host) -> Vec<&'static str> {
        vec!["msgoffline"]
    }

    fn start(&self, srv: &Arc<Server>) {
        let db = srv.db.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(3600));
            loop {
                tick.tick().await;
                let cutoff = quark_core::time::now_ms() - KEEP_MS;
                if let Err(e) = db.write(move |t| t.execute("DELETE FROM offline WHERE stamp < ?1", [cutoff])).await {
                    tracing::warn!(error = %e, "offline message expiry failed");
                }
            }
        });
    }

    async fn message_undelivered(&self, cx: &StanzaCtx<'_>, msg: &Element) -> Flow {
        if !storable(msg) {
            return Flow::Continue;
        }
        let Some(user) = cx.to.node().map(str::to_string) else { return Flow::Continue };
        let h = cx.host.domain.clone();
        let xml = msg.to_xml();
        let now = quark_core::time::now_ms();
        let r = cx
            .srv
            .db
            .write(move |t| {
                t.execute("INSERT INTO offline (host, user, stamp, xml) VALUES (?1, ?2, ?3, ?4)", params![h, user, now, xml])?;
                t.execute(
                    "DELETE FROM offline WHERE host = ?1 AND user = ?2 AND id NOT IN (SELECT id FROM offline WHERE host = ?1 AND user = ?2 ORDER BY id DESC LIMIT ?3)",
                    params![h, user, MAX_PER_ACCOUNT],
                )
            })
            .await;
        match r {
            Ok(_) => Flow::Stop,
            Err(e) => {
                tracing::warn!(error = %e, "couldn't store an offline message");
                Flow::Continue
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn devices_are_noted_once_handled_and_bounded_per_account() {
        let dir = tempfile::tempdir().unwrap();
        let srv = crate::run::test_server(dir.path(), "");
        srv.accounts.create("a.test", "sam", "pencil-pencil", crate::accounts::Role::Member).await.unwrap();
        assert!(!known_device(&srv, "a.test", "sam", "phone").await);
        assert!(!known_device(&srv, "a.test", "sam", "phone").await, "looking doesn't note it");
        device_handled(&srv, "a.test", "sam", "phone").await;
        assert!(known_device(&srv, "a.test", "sam", "phone").await);
        for i in 0..MAX_DEVICES + 10 {
            device_handled(&srv, "a.test", "sam", &format!("d{i}")).await;
        }
        let n: i64 = srv.db.read(|c| c.query_row("SELECT COUNT(*) FROM offline_devices", [], |r| r.get(0))).await.unwrap();
        assert_eq!(n, MAX_DEVICES);
    }

    #[test]
    fn stores_bodies_but_not_chat_states_or_no_store() {
        assert!(storable(&Element::parse("<message xmlns='jabber:client' type='chat'><body>hi</body></message>").unwrap()));
        assert!(!storable(
            &Element::parse("<message xmlns='jabber:client' type='chat'><active xmlns='http://jabber.org/protocol/chatstates'/></message>")
                .unwrap()
        ));
        assert!(!storable(
            &Element::parse("<message xmlns='jabber:client'><body>x</body><no-store xmlns='urn:xmpp:hints'/></message>").unwrap()
        ));
        assert!(!storable(&Element::parse("<message xmlns='jabber:client' type='headline'><body>x</body></message>").unwrap()));
    }
}
