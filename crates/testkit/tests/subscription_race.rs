//! Crossing subscription requests (RFC 6121 §3): two accounts ask each other at the same moment
//! and each approves the request it receives. Both must end with `subscription='both'`; an
//! approval must never be mistaken for a pre-approval (§3.4) because the crossing request's
//! pending state was lost.

use std::time::Duration;

use quark_testkit::quark_core::{ns, Element};
use quark_testkit::{presence, Client, TestServer, DOMAIN};

const PW: &str = "password1";
/// Accounts that all ask each other at once: every pair crosses.
const USERS: usize = 8;

fn bare(u: usize) -> String {
    format!("user{u}@{DOMAIN}")
}

/// Approves every request that arrives until the stream has been quiet for a while.
async fn approve_all(mut c: Client) -> anyhow::Result<Client> {
    while let Some(e) = c.recv_within(Duration::from_millis(1500)).await? {
        if e.name() == "presence" && e.attr("type") == Some("subscribe") {
            let from = e.attr("from").unwrap_or_default().to_string();
            c.send(&presence(Some(&from), Some("subscribed"))).await?;
        } else if e.is("iq", ns::CLIENT) && e.attr("type") == Some("set") {
            c.answer(&e).await?;
        }
    }
    Ok(c)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn crossing_requests_approved_on_receipt_end_both_ways() -> anyhow::Result<()> {
    let s = TestServer::start().await?;
    let mut clients = Vec::new();
    for u in 0..USERS {
        s.add_user(&format!("user{u}"), PW).await?;
    }
    for u in 0..USERS {
        clients.push(s.online(&format!("user{u}"), PW, "bench").await?);
    }

    // Every request goes out before anyone reads, so each pair's requests cross.
    for (u, c) in clients.iter_mut().enumerate() {
        for v in (0..USERS).filter(|&v| v != u) {
            c.send(&presence(Some(&bare(v)), Some("subscribe"))).await?;
        }
    }
    let tasks: Vec<_> = clients.into_iter().map(|c| tokio::spawn(approve_all(c))).collect();

    let mut wrong = Vec::new();
    for (u, t) in tasks.into_iter().enumerate() {
        let mut c = t.await??;
        let r = c.iq_get(None, Element::new("query", ns::ROSTER)).await?;
        let q = r.get_child("query", ns::ROSTER).expect("roster result");
        let items: Vec<&Element> = q.children().filter(|i| i.is("item", ns::ROSTER)).collect();
        assert_eq!(items.len(), USERS - 1, "user{u} has everyone else in the roster: {q}");
        for it in items {
            if it.attr("subscription") != Some("both") || it.attr("approved").is_some() || it.attr("ask").is_some() {
                wrong.push(format!("user{u}: {it}"));
            }
        }
    }
    assert!(wrong.is_empty(), "items not 'both' after crossing requests:\n{}", wrong.join("\n"));
    Ok(())
}
