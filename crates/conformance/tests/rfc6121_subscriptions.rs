//! RFC 6121 section 3 (presence subscriptions) and Appendix A.

use anyhow::{Context, ensure};
use xmpp_conformance::im::{self, expect_push_state, roster_item, subscription};
use xmpp_conformance::session::presence_from;
use xmpp_conformance::{area, conformance_test, ns, require_area, stanza};

conformance_test!(subscription_handshake_moves_through_the_states, accounts = 2, |ctx| {
    let mut user = ctx.online(0, 0).await?;
    let mut contact = ctx.online(1, 0).await?;
    let (u, c) = (user.bare(), contact.bare());

    user.send(&stanza::presence_to(&c, Some("subscribe")).attr("id", "sub1")).await?;
    let pending = im::expect_push(&mut user, &c).await.context("RFC 6121 3.1.2: user's server MUST push the pending item")?;
    ensure!(subscription(&pending) == "none", "RFC 6121 3.1.2: pending item has subscription none: {pending}");
    ctx.should(
        pending.get_attr("ask") == Some("subscribe"),
        format!("RFC 6121 2.1.2.2: server SHOULD mark pending-out with ask='subscribe': {pending}"),
    )?;

    let req = contact
        .recv_matching("subscribe", presence_from(&u, Some("subscribe")))
        .await
        .context("RFC 6121 3.1.2: request MUST be stamped with the user's bare JID")?;
    ensure!(req.get_attr("to").is_none_or(|t| t == c), "RFC 6121 8.5.2.1.2: 'to' MUST NOT be rewritten: {req}");

    contact.send(&stanza::presence_to(&u, Some("subscribed"))).await?;
    expect_push_state(&mut contact, &u, "from").await.context("RFC 6121 3.1.5: contact gets subscription='from'")?;
    expect_push_state(&mut user, &c, "to").await.context("RFC 6121 3.1.6: user gets subscription='to'")?;
    ensure!(
        user.has_queued(presence_from(&c, Some("subscribed"))),
        "RFC 6121 3.1.6: the approval (stamped with the contact's bare JID) MUST be delivered before the roster push"
    );
    user.recv_matching("subscribed", presence_from(&c, Some("subscribed"))).await?;
    let contact_full = contact.full();
    user.recv_matching("contact's presence", presence_from(&contact_full, None))
        .await
        .context("RFC 6121 3.1.5: contact's server MUST send presence from each available resource")?;

    contact.send(&stanza::presence_to(&u, Some("subscribe"))).await?;
    user.recv_matching("reverse subscribe", presence_from(&c, Some("subscribe"))).await?;
    user.send(&stanza::presence_to(&c, Some("subscribed"))).await?;
    expect_push_state(&mut user, &c, "both").await.context("Appendix A: mutual subscription is 'both'")?;
    expect_push_state(&mut contact, &u, "both").await?;

    let roster = user.roster().await?;
    let item = roster_item(&roster, &c).context("contact missing from roster")?;
    ensure!(subscription(item) == "both", "stored state must be 'both': {item}");
    Ok(())
});

conformance_test!(subscription_request_to_full_jid_is_stamped_bare, accounts = 2, |ctx| {
    let mut user = ctx.online(0, 0).await?;
    let mut contact = ctx.online(1, 0).await?;
    let u = user.bare();
    user.send(&stanza::presence_to(&contact.full(), Some("subscribe"))).await?;
    contact
        .recv_matching("subscribe from bare JID", presence_from(&u, Some("subscribe")))
        .await
        .context("RFC 6121 3.1.2: subscription requests are stamped with the bare JID")?;
    Ok(())
});

conformance_test!(pending_request_is_delivered_when_contact_comes_online, accounts = 2, |ctx| {
    let mut user = ctx.online(0, 0).await?;
    let u = user.bare();
    user.send(&stanza::presence_to(&ctx.account(1).bare(), Some("subscribe"))).await?;
    user.barrier().await?;
    let mut contact = ctx.login(1).await?;
    contact.roster().await?;
    contact.send(&stanza::presence()).await?;
    contact
        .recv_matching("stored subscription request", presence_from(&u, Some("subscribe")))
        .await
        .context("RFC 6121 3.1.3: a request for an offline contact MUST be delivered when it becomes available")?;
    Ok(())
});

conformance_test!(server_never_auto_approves, accounts = 2, |ctx| {
    let mut user = ctx.online(0, 0).await?;
    let mut contact = ctx.online(1, 0).await?;
    let c = contact.bare();
    user.send(&stanza::presence_to(&c, Some("subscribe"))).await?;
    contact.recv_matching("subscribe", presence_from(&user.bare(), Some("subscribe"))).await?;
    user.expect_none("an approval the contact never sent (RFC 6121 3.1.3 rule 1)", presence_from(&c, Some("subscribed"))).await
});

conformance_test!(repeat_request_from_subscribed_user_changes_nothing, accounts = 2, |ctx| {
    // Appendix A.2.1: a repeat "subscribe" in state "To" is routed with no
    // state change. A.3.1: the contact's server SHOULD NOT deliver it and
    // SHOULD auto-reply "subscribed". 3.1.6: with nothing pending, the
    // user's server MUST silently ignore that reply.
    let mut user = ctx.online(0, 0).await?;
    let mut contact = ctx.online(1, 0).await?;
    im::subscribe(&mut user, &mut contact).await?;
    user.clear_queue();
    contact.clear_queue();
    let (u, c) = (user.bare(), contact.bare());
    user.send(&stanza::presence_to(&c, Some("subscribe"))).await?;
    user.barrier().await?;
    contact.barrier().await?;
    user.expect_none(
        "a 'subscribed' with no pending request (RFC 6121 3.1.6: MUST silently ignore)",
        presence_from(&c, Some("subscribed")),
    )
    .await?;
    let roster = user.roster().await?;
    let item = roster_item(&roster, &c).context("contact vanished from the roster")?;
    ensure!(
        subscription(item) == "to" && item.get_attr("ask").is_none(),
        "RFC 6121 A.2.1: a repeat subscribe in state 'To' MUST NOT change the state: {item}"
    );
    let asked_again = contact
        .expect_none("a repeat request from an approved user (RFC 6121 A.3.1: SHOULD NOT deliver)", presence_from(&u, Some("subscribe")))
        .await;
    ctx.should(asked_again.is_ok(), format!("{:?}", asked_again.err()))
});

conformance_test!(unsubscribe_updates_both_rosters_and_sends_unavailable, accounts = 2, |ctx| {
    let mut user = ctx.online(0, 0).await?;
    let mut contact = ctx.online(1, 0).await?;
    im::subscribe(&mut user, &mut contact).await?;
    user.clear_queue();
    contact.clear_queue();
    let (u, c) = (user.bare(), contact.bare());
    let contact_full = contact.full();

    user.send(&stanza::presence_to(&c, Some("unsubscribe"))).await?;
    expect_push_state(&mut user, &c, "none").await.context("RFC 6121 3.3.2: user's item goes to 'none'")?;
    expect_push_state(&mut contact, &u, "none").await.context("RFC 6121 3.3.3: contact's item goes to 'none'")?;
    ensure!(
        contact.has_queued(presence_from(&u, Some("unsubscribe"))),
        "RFC 6121 3.3.3: the unsubscribe MUST be delivered to the contact before the roster push"
    );
    user.recv_matching("unavailable from contact", presence_from(&contact_full, Some("unavailable")))
        .await
        .context("RFC 6121 3.3.3: contact's server MUST send unavailable presence from each resource")?;
    Ok(())
});

conformance_test!(cancelling_a_subscription_sends_unavailable_then_unsubscribed, accounts = 2, |ctx| {
    let mut user = ctx.online(0, 0).await?;
    let mut contact = ctx.online(1, 0).await?;
    im::subscribe(&mut user, &mut contact).await?;
    user.clear_queue();
    contact.clear_queue();
    let (u, c) = (user.bare(), contact.bare());
    let contact_full = contact.full();

    contact.send(&stanza::presence_to(&u, Some("unsubscribed"))).await?;
    expect_push_state(&mut contact, &u, "none").await.context("RFC 6121 3.2.2")?;
    user.recv_matching("unsubscribed", presence_from(&c, Some("unsubscribed")))
        .await
        .context("RFC 6121 3.2.2: the cancellation MUST be delivered, stamped with the bare JID")?;
    ensure!(
        user.has_queued(presence_from(&contact_full, Some("unavailable"))),
        "RFC 6121 3.2.2: unavailable presence from the contact's resources MUST arrive before 'unsubscribed'"
    );
    expect_push_state(&mut user, &c, "none").await.context("RFC 6121 3.2.3")?;
    Ok(())
});

conformance_test!(removing_a_contact_cancels_both_directions, accounts = 2, |ctx| {
    let mut a = ctx.online(0, 0).await?;
    let mut b = ctx.online(1, 0).await?;
    im::befriend(&mut a, &mut b).await?;
    let (abare, bbare) = (a.bare(), b.bare());
    let remove = stanza::iq_set(
        None,
        stanza::query(ns::ROSTER)
            .child(xmpp_conformance::Element::new("item", ns::ROSTER).attr("jid", bbare.as_str()).attr("subscription", "remove")),
    );
    a.iq_ok(remove).await?;
    b.recv_matching("unsubscribe", presence_from(&abare, Some("unsubscribe")))
        .await
        .context("RFC 6121 2.5.2: removing a mutual contact MUST send 'unsubscribe'")?;
    b.recv_matching("unsubscribed", presence_from(&abare, Some("unsubscribed")))
        .await
        .context("RFC 6121 2.5.2: removing a mutual contact MUST send 'unsubscribed'")?;
    expect_push_state(&mut b, &abare, "none").await?;
    Ok(())
});

conformance_test!(subscription_to_nonexistent_account_is_ignored_or_refused, accounts = 1, |ctx| {
    // RFC 6121 8.5.1 says the contact's server silently ignores it, while
    // 3.1.2 has the user's server return an error. Either is accepted,
    // but an error must be well formed and nothing else may come back.
    let mut user = ctx.online(0, 0).await?;
    let ghost = format!("ghost{}@{}", xmpp_conformance::random_token(8), ctx.cfg.domain);
    user.send(&stanza::presence_to(&ghost, Some("subscribe")).attr("id", "ghost-sub")).await?;
    user.barrier().await?;
    user.expect_none("an approval from an account that does not exist", |e| {
        e.get_attr("from") == Some(ghost.as_str()) && stanza::kind(e) == Some("subscribed")
    })
    .await?;
    if let Some(err) = user.queued().find(|e| e.get_attr("id") == Some("ghost-sub")).cloned() {
        stanza::stanza_error(&err)?;
    }
    Ok(())
});

conformance_test!(unsolicited_subscribed_is_ignored, accounts = 2, |ctx| {
    // RFC 6121 3.1.6: 'subscribed' without a pending request is ignored and
    // must not create a subscription.
    let mut user = ctx.online(0, 0).await?;
    let mut contact = ctx.online(1, 0).await?;
    contact.send(&stanza::presence_to(&user.bare(), Some("subscribed"))).await?;
    contact.barrier().await?;
    let roster = user.roster().await?;
    if let Some(item) = roster_item(&roster, &contact.bare()) {
        ensure!(!matches!(subscription(item), "to" | "both"), "RFC 6121 3.1.6: unsolicited 'subscribed' created a subscription: {item}");
    }
    Ok(())
});

conformance_test!(pre_approval_lets_a_later_request_through, accounts = 2, |ctx| {
    let mut contact = ctx.online(1, 0).await?;
    require_area!(ctx, area::PRE_APPROVAL, contact.stream.feature("sub", ns::PRE_APPROVAL).is_some());
    let mut user = ctx.online(0, 0).await?;
    let (u, c) = (user.bare(), contact.bare());
    contact.send(&stanza::presence_to(&u, Some("subscribed"))).await?;
    let item = im::expect_push(&mut contact, &u).await.context("RFC 6121 3.4.2: pre-approval MUST create a roster push")?;
    ensure!(subscription(&item) == "none", "pre-approval does not create a subscription: {item}");
    ctx.should(item.get_attr("approved") == Some("true"), format!("RFC 6121 3.4.2: item SHOULD carry approved='true': {item}"))?;

    user.send(&stanza::presence_to(&c, Some("subscribe"))).await?;
    contact
        .expect_none("a subscribe request that was pre-approved (RFC 6121 3.4.2: MUST NOT deliver)", presence_from(&u, Some("subscribe")))
        .await?;
    // RFC 6121 3.1.3 rule 2: auto-reply for a pre-approval is a SHOULD.
    let approved = user.recv_matching("auto-approval", presence_from(&c, Some("subscribed"))).await.is_ok();
    ctx.should(approved, "RFC 6121 3.1.3: a pre-approved request SHOULD be approved without asking the contact")?;
    if approved {
        expect_push_state(&mut contact, &u, "from").await?;
    }
    Ok(())
});
