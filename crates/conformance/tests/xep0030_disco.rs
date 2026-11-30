//! XEP-0030 (Service Discovery), required by the XEP-0479 core suite.

use std::collections::BTreeSet;

use anyhow::{Context, ensure};
use xmpp_conformance::{conformance_test, disco, ns, stanza};

conformance_test!(server_identity_and_features, accounts = 1, |ctx| {
    let mut a = ctx.login(0).await?;
    let info = disco::info(&mut a, Some(&ctx.cfg.domain), None).await?;
    ensure!(
        info.identities.iter().any(|i| i.category == "server"),
        "XEP-0030 / registry: a server MUST have an identity of category 'server': {:?}",
        info.identities
    );
    ctx.should(info.has_identity("server", "im"), format!("an IM server should identify as server/im: {:?}", info.identities))?;
    ensure!(info.has_feature(ns::DISCO_INFO), "XEP-0030 3.1: every entity MUST support disco#info: {:?}", info.features);
    Ok(())
});

conformance_test!(features_and_identities_are_unique, accounts = 1, |ctx| {
    let mut a = ctx.login(0).await?;
    let info = disco::info(&mut a, Some(&ctx.cfg.domain), None).await?;
    // XEP-0030 3.1 forbids identities that share category, type and
    // xml:lang but differ in name. Plain repeats are only untidy.
    for (i, x) in info.identities.iter().enumerate() {
        for y in &info.identities[i + 1..] {
            ensure!(
                !(x.category == y.category && x.kind == y.kind && x.lang == y.lang && x.name != y.name),
                "XEP-0030 3.1: identities with the same category/type/xml:lang MUST NOT have different names: {x:?} vs {y:?}"
            );
        }
    }
    let features: BTreeSet<_> = info.features.iter().collect();
    ctx.should(features.len() == info.features.len(), format!("duplicate <feature/> vars: {:?}", info.features))?;
    let ids: BTreeSet<_> = info.identities.iter().collect();
    ctx.should(ids.len() == info.identities.len(), format!("duplicate identities: {:?}", info.identities))
});

conformance_test!(server_items_are_well_formed, accounts = 1, |ctx| {
    let mut a = ctx.login(0).await?;
    for item in disco::items(&mut a, Some(&ctx.cfg.domain)).await? {
        ensure!(xmpp_conformance::Jid::parse(&item.jid).is_some(), "XEP-0030 4.2: item jid {:?} is not a JID", item.jid);
    }
    Ok(())
});

conformance_test!(unknown_node_gets_item_not_found, accounts = 1, |ctx| {
    let mut a = ctx.login(0).await?;
    let req = stanza::iq_get(Some(&ctx.cfg.domain), stanza::query(ns::DISCO_INFO).attr("node", "urn:example:no-such-node"));
    let resp = a.iq(req).await?;
    let err = stanza::stanza_error(&resp).context("XEP-0030 3.1: a query for an unknown node must get an error")?;
    ctx.should(
        err.condition == "item-not-found",
        format!("XEP-0030 3.1: an unknown node SHOULD get <item-not-found/>, got <{}/>", err.condition),
    )
});

conformance_test!(result_echoes_requested_node, accounts = 1, |ctx| {
    // XEP-0030 3.1: a result for a node MUST echo the node attribute. Use the
    // first node the server itself lists, if any.
    let mut a = ctx.login(0).await?;
    let domain = ctx.cfg.domain.clone();
    let Some(item) = disco::items(&mut a, Some(&domain)).await?.into_iter().find(|i| i.node.is_some()) else {
        eprintln!("SKIP {}: the server lists no nodes", ctx.name);
        return Ok(());
    };
    let node = item.node.clone().context("checked")?;
    let resp = a.iq(stanza::iq_get(Some(&item.jid), stanza::query(ns::DISCO_INFO).attr("node", node.as_str()))).await?;
    if stanza::kind(&resp) == Some("result") {
        let q = resp.find("query", ns::DISCO_INFO).context("no query")?;
        ensure!(q.get_attr("node") == Some(node.as_str()), "XEP-0030 3.1: node not echoed: {resp}");
    }
    Ok(())
});

conformance_test!(account_disco_info_is_answered_by_the_server, accounts = 1, |ctx| {
    let mut a = ctx.login(0).await?;
    let bare = a.bare();
    let resp = a.iq(stanza::iq_get(Some(&bare), stanza::query(ns::DISCO_INFO))).await?;
    // XEP-0030 3.1: MUST reply with a result or an error, SHOULD be a result.
    if stanza::kind(&resp) == Some("error") {
        stanza::stanza_error(&resp)?;
        return ctx.should(false, format!("XEP-0030 3.1: account disco#info SHOULD return a result: {resp}"));
    }
    let info = disco::DiscoInfo::parse(&resp)?;
    ctx.should(
        info.has_identity("account", "registered"),
        format!("XEP-0030 registry: an account should identify as account/registered: {:?}", info.identities),
    )
});
