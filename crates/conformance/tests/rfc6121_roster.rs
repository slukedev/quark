//! RFC 6121 section 2 (roster management).

use anyhow::{Context, ensure};
use xmpp_conformance::im::{self, expect_push, roster_item, roster_items, subscription};
use xmpp_conformance::{Element, area, conformance_test, ns, require_area, stanza};

fn item(jid: &str) -> Element {
    Element::new("item", ns::ROSTER).attr("jid", jid)
}

fn group(name: &str) -> Element {
    Element::new("group", ns::ROSTER).text(name)
}

fn roster_set(item: Element) -> Element {
    stanza::iq_set(None, stanza::query(ns::ROSTER).child(item))
}

fn groups(item: &Element) -> Vec<String> {
    let mut g: Vec<String> = item.find_all("group", ns::ROSTER).map(Element::text_content).collect();
    g.sort();
    g
}

conformance_test!(new_account_has_an_empty_roster, accounts = 1, |ctx| {
    let mut a = ctx.login(0).await?;
    let resp = a.roster().await?;
    let q = resp.find("query", ns::ROSTER).context("RFC 6121 2.1.4: roster result MUST contain <query/>")?;
    ensure!(q.elements().next().is_none(), "RFC 6121 2.1.4: a new roster must be empty: {resp}");
    if let Some(from) = resp.get_attr("from") {
        ensure!(from == a.bare(), "roster result 'from' must be absent or the bare JID: {resp}");
    }
    Ok(())
});

conformance_test!(roster_set_is_pushed_to_every_interested_resource, accounts = 2, |ctx| {
    let mut r1 = ctx.login(0).await?;
    let mut r2 = ctx.login(0).await?;
    r1.roster().await?;
    r2.roster().await?;
    let contact = ctx.account(1).bare();
    let set = roster_set(item(&contact).attr("name", "Nurse \u{e9}").child(group("Family")).child(group("Servants")));
    let resp = r1.iq(set).await?;
    stanza::expect_result(&resp).context("RFC 6121 2.3.2: server MUST return an IQ result to the setter")?;
    ensure!(resp.find("query", ns::ROSTER).is_none(), "RFC 6121 2.3.2: the roster-set result is empty: {resp}");
    for (label, s) in [("setting resource", &mut r1), ("other resource", &mut r2)] {
        let pushed = expect_push(s, &contact).await.with_context(|| format!("RFC 6121 2.3.2: push to the {label}"))?;
        ensure!(pushed.get_attr("name") == Some("Nurse \u{e9}"), "{label}: name lost in push: {pushed}");
        ensure!(groups(&pushed) == ["Family", "Servants"], "{label}: groups wrong in push: {pushed}");
        ensure!(subscription(&pushed) == "none", "{label}: a new item has subscription none: {pushed}");
    }
    Ok(())
});

conformance_test!(roster_get_returns_stored_items, accounts = 3, |ctx| {
    let mut a = ctx.login(0).await?;
    a.roster().await?;
    let (b, c) = (ctx.account(1).bare(), ctx.account(2).bare());
    a.iq_ok(roster_set(item(&b).attr("name", "Bee").child(group("G1")))).await?;
    a.iq_ok(roster_set(item(&c))).await?;
    let mut fresh = ctx.login(0).await?;
    let resp = fresh.roster().await?;
    let ib = roster_item(&resp, &b).context("item b missing from roster result")?;
    ensure!(ib.get_attr("name") == Some("Bee") && groups(ib) == ["G1"], "item b changed: {ib}");
    ensure!(roster_item(&resp, &c).is_some(), "item c missing from roster result: {resp}");
    ensure!(roster_items(&resp).len() == 2, "unexpected roster size: {resp}");
    for i in roster_items(&resp) {
        ensure!(["none", "to", "from", "both"].contains(&subscription(i)), "RFC 6121 2.1.2.5: invalid subscription value in result: {i}");
    }
    Ok(())
});

conformance_test!(roster_update_replaces_name_and_groups, accounts = 2, |ctx| {
    let mut a = ctx.login(0).await?;
    a.roster().await?;
    let b = ctx.account(1).bare();
    a.iq_ok(roster_set(item(&b).attr("name", "Old").child(group("A")).child(group("B")))).await?;
    expect_push(&mut a, &b).await?;
    a.iq_ok(roster_set(item(&b).attr("name", "New").child(group("C")))).await?;
    let pushed = expect_push(&mut a, &b).await?;
    ensure!(
        pushed.get_attr("name") == Some("New") && groups(&pushed) == ["C"],
        "RFC 6121 2.4.2: an update replaces name and groups, push was {pushed}"
    );
    let resp = a.roster().await?;
    let stored = roster_item(&resp, &b).context("item missing")?;
    ensure!(stored.get_attr("name") == Some("New") && groups(stored) == ["C"], "stored item not updated: {stored}");
    Ok(())
});

conformance_test!(roster_remove_pushes_remove_and_deletes, accounts = 2, |ctx| {
    let mut r1 = ctx.login(0).await?;
    let mut r2 = ctx.login(0).await?;
    r1.roster().await?;
    r2.roster().await?;
    let b = ctx.account(1).bare();
    r1.iq_ok(roster_set(item(&b))).await?;
    expect_push(&mut r1, &b).await?;
    expect_push(&mut r2, &b).await?;
    r1.iq_ok(roster_set(item(&b).attr("subscription", "remove"))).await?;
    for s in [&mut r1, &mut r2] {
        let pushed = expect_push(s, &b).await?;
        ensure!(subscription(&pushed) == "remove", "RFC 6121 2.5.2: removal push must say subscription='remove': {pushed}");
    }
    let resp = r1.roster().await?;
    ensure!(roster_item(&resp, &b).is_none(), "removed item still in roster: {resp}");
    Ok(())
});

conformance_test!(removing_an_unknown_item_gets_item_not_found, accounts = 1, |ctx| {
    let mut a = ctx.login(0).await?;
    let ghost = format!("ghost{}@{}", xmpp_conformance::random_token(6), ctx.cfg.domain);
    let resp = a.iq(roster_set(item(&ghost).attr("subscription", "remove"))).await?;
    stanza::expect_error(&resp, "item-not-found").context("RFC 6121 2.5.3")?;
    Ok(())
});

conformance_test!(roster_set_with_two_items_is_bad_request, accounts = 3, |ctx| {
    let mut a = ctx.login(0).await?;
    let q = stanza::query(ns::ROSTER).child(item(&ctx.account(1).bare())).child(item(&ctx.account(2).bare()));
    let resp = a.iq(stanza::iq_set(None, q)).await?;
    stanza::expect_error(&resp, "bad-request").context("RFC 6121 2.3.3: more than one item")?;
    ensure!(roster_items(&a.roster().await?).is_empty(), "rejected roster set still changed the roster");
    Ok(())
});

conformance_test!(roster_set_with_duplicate_groups_is_bad_request, accounts = 2, |ctx| {
    let mut a = ctx.login(0).await?;
    let resp = a.iq(roster_set(item(&ctx.account(1).bare()).child(group("Dup")).child(group("Dup")))).await?;
    stanza::expect_error(&resp, "bad-request").context("RFC 6121 2.3.3: duplicate group names")?;
    Ok(())
});

conformance_test!(roster_set_with_empty_group_is_not_acceptable, accounts = 2, |ctx| {
    let mut a = ctx.login(0).await?;
    let resp = a.iq(roster_set(item(&ctx.account(1).bare()).child(group("")))).await?;
    stanza::expect_error(&resp, "not-acceptable").context("RFC 6121 2.3.3: empty group name")?;
    Ok(())
});

conformance_test!(roster_set_with_invalid_jid_is_rejected, accounts = 1, |ctx| {
    let mut a = ctx.login(0).await?;
    let bad = format!("has space@{}", ctx.cfg.domain);
    let resp = a.iq(roster_set(item(&bad))).await?;
    stanza::expect_error_in(&resp, &["bad-request", "jid-malformed"])
        .context("RFC 6121 2.3.3 / RFC 7622: an invalid JID in a roster set must be rejected")?;
    Ok(())
});

conformance_test!(roster_set_ignores_client_supplied_subscription_state, accounts = 2, |ctx| {
    let mut a = ctx.login(0).await?;
    a.roster().await?;
    let b = ctx.account(1).bare();
    a.iq_ok(roster_set(item(&b).attr("subscription", "both"))).await?;
    let pushed = expect_push(&mut a, &b).await?;
    ensure!(
        subscription(&pushed) == "none",
        "RFC 6121 2.1.2.5: the server MUST ignore subscription values other than 'remove'; push was {pushed}"
    );
    Ok(())
});

conformance_test!(another_user_cannot_change_my_roster, accounts = 3, |ctx| {
    let mut owner = ctx.login(0).await?;
    let mut intruder = ctx.login(1).await?;
    let target = ctx.account(2).bare();
    let req = stanza::iq_set(Some(&owner.bare()), stanza::query(ns::ROSTER).child(item(&target)));
    let resp = intruder.iq(req).await?;
    ensure!(stanza::kind(&resp) == Some("error"), "SECURITY: another user's roster set was accepted: {resp}");
    let err = stanza::stanza_error(&resp)?;
    ensure!(roster_items(&owner.roster().await?).is_empty(), "SECURITY: the owner's roster changed");
    ensure!(err.condition == "forbidden", "RFC 6121 2.3.3: an unauthorized roster set MUST get <forbidden/>, got <{}/>", err.condition);
    Ok(())
});

conformance_test!(another_user_cannot_read_my_roster, accounts = 3, |ctx| {
    let mut owner = ctx.login(0).await?;
    owner.iq_ok(roster_set(item(&ctx.account(2).bare()).attr("name", "secret"))).await?;
    let mut intruder = ctx.login(1).await?;
    let resp = intruder.iq(stanza::iq_get(Some(&owner.bare()), stanza::query(ns::ROSTER))).await?;
    ensure!(stanza::kind(&resp) == Some("error") && roster_items(&resp).is_empty(), "SECURITY: another user could read the roster: {resp}");
    Ok(())
});

conformance_test!(roster_versioning_round_trip, accounts = 2, |ctx| {
    let mut a = ctx.login(0).await?;
    require_area!(ctx, area::ROSTER_VER, a.stream.feature("ver", ns::ROSTER_VER).is_some());
    let resp = a.iq_ok(stanza::iq_get(None, stanza::query(ns::ROSTER).attr("ver", ""))).await?;
    let v0 = resp
        .find("query", ns::ROSTER)
        .and_then(|q| q.get_attr("ver"))
        .context("RFC 6121 2.6.3: with versioning the result MUST carry 'ver'")?
        .to_owned();
    let b = ctx.account(1).bare();
    a.iq_ok(roster_set(item(&b))).await?;
    let push = a.recv_matching("versioned push", xmpp_conformance::session::roster_push_for(&b)).await?;
    let v1 = push
        .find("query", ns::ROSTER)
        .and_then(|q| q.get_attr("ver"))
        .context("RFC 6121 2.6.3: pushes MUST carry 'ver' when versioning is in use")?
        .to_owned();

    let mut fresh = ctx.login(0).await?;
    let current = fresh.iq_ok(stanza::iq_get(None, stanza::query(ns::ROSTER).attr("ver", v1.as_str()))).await?;
    if let Some(q) = current.find("query", ns::ROSTER) {
        // Full roster instead of "no changes" is allowed, but it must be complete.
        ensure!(roster_item(&current, &b).is_some(), "RFC 6121 2.6.3: a full roster must include the item: {current}");
        let _ = q;
    }
    let mut stale = ctx.login(0).await?;
    let resp = stale.iq_ok(stanza::iq_get(None, stanza::query(ns::ROSTER).attr("ver", v0.as_str()))).await?;
    let got_item_in_result = roster_item(&resp, &b).is_some();
    if !got_item_in_result {
        im::expect_push(&mut stale, &b)
            .await
            .context("RFC 6121 2.6.3: a client holding an older version MUST get the full roster or pushes for the changes")?;
    }
    Ok(())
});
