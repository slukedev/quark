//! RFC 6121 helpers: roster parsing and subscription handshakes.

use anyhow::{Context, ensure};

use crate::ns;
use crate::session::{Session, presence_from, roster_push_for};
use crate::stanza;
use crate::xml::Element;

/// The roster `<item/>` for `jid` in a roster result or push.
pub fn roster_item<'a>(iq: &'a Element, jid: &str) -> Option<&'a Element> {
    iq.find("query", ns::ROSTER)?.find_all("item", ns::ROSTER).find(|i| i.get_attr("jid") == Some(jid))
}

pub fn roster_items(iq: &Element) -> Vec<&Element> {
    iq.find("query", ns::ROSTER).map(|q| q.find_all("item", ns::ROSTER).collect()).unwrap_or_default()
}

pub fn subscription(item: &Element) -> &str {
    item.get_attr("subscription").unwrap_or("none")
}

/// Waits for a roster push about `jid` and checks the push rules of RFC 6121
/// section 2.1.6.
pub async fn expect_push(s: &mut Session, jid: &str) -> anyhow::Result<Element> {
    let push = s.recv_matching(&format!("roster push for {jid}"), roster_push_for(jid)).await?;
    if let Some(from) = push.get_attr("from") {
        ensure!(from == s.bare(), "RFC 6121 2.1.6: a roster push must have no 'from' or the user's bare JID, got {push}");
    }
    ensure!(crate::im::roster_items(&push).len() == 1, "RFC 6121 2.1.6: a roster push MUST contain exactly one item: {push}");
    Ok(roster_item(&push, jid).context("item vanished")?.clone())
}

/// Waits for a push for `jid` whose subscription state is `state`, skipping
/// intermediate pushes.
pub async fn expect_push_state(s: &mut Session, jid: &str, state: &str) -> anyhow::Result<Element> {
    loop {
        let item = expect_push(s, jid).await?;
        if subscription(&item) == state {
            return Ok(item);
        }
    }
}

/// `user` subscribes to `contact` and `contact` approves. Both must be
/// online and interested (roster requested).
pub async fn subscribe(user: &mut Session, contact: &mut Session) -> anyhow::Result<()> {
    let (u, c) = (user.bare(), contact.bare());
    user.send(&stanza::presence_to(&c, Some("subscribe"))).await?;
    contact
        .recv_matching("subscription request", presence_from(&u, Some("subscribe")))
        .await
        .context("RFC 6121 3.1.3: the contact must receive the request from the user's bare JID")?;
    contact.send(&stanza::presence_to(&u, Some("subscribed"))).await?;
    user.recv_matching("subscription approval", presence_from(&c, Some("subscribed"))).await?;
    loop {
        let item = expect_push(user, &c).await?;
        if matches!(subscription(&item), "to" | "both") {
            break;
        }
    }
    loop {
        let item = expect_push(contact, &u).await?;
        if matches!(subscription(&item), "from" | "both") {
            break;
        }
    }
    Ok(())
}

/// Establishes a mutual ("both") subscription.
pub async fn befriend(a: &mut Session, b: &mut Session) -> anyhow::Result<()> {
    subscribe(a, b).await?;
    subscribe(b, a).await?;
    a.clear_queue();
    b.clear_queue();
    Ok(())
}
