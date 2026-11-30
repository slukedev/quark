//! vCard4 over raw IQs (XEP-0292 before version 0.12): `<vcard xmlns='urn:ietf:params:xml:ns:vcard-4.0'/>`
//! got from and set on an account's bare JID. Version 0.12 dropped this for the `urn:xmpp:vcard4`
//! PEP node alone, but TigaseSwift (Beagle IM, Siskin) still loads and saves its profile editor
//! this way. Both are served from that node, with its access rules, so PEP clients and these see
//! the same card. Nothing is advertised: current XEP-0292 defines no feature for this.

use std::sync::Arc;

use quark_core::stanza::{iq_result, IqType};
use quark_core::{ns, Element, StanzaError};

use super::iq::{access, Opts, SINGLETON_ID};
use super::store::{self, Owner};
use super::{db_err, Origin, State};
use crate::modules::roster;
use crate::modules::{ok, IqCtx, IqReply, IqResult};

/// The PEP node XEP-0292 keeps the card in.
pub const NODE: &str = "urn:xmpp:vcard4";

fn empty() -> Element {
    Element::new("vcard", ns::VCARD4)
}

impl State {
    pub(super) async fn vcard4_iq(self: &Arc<Self>, cx: &IqCtx<'_>) -> IqResult {
        let Some(o) = Owner::of(cx.to) else { return Err(StanzaError::service_unavailable()) };
        if !cx.payload.is("vcard", ns::VCARD4) {
            return Err(StanzaError::bad_request());
        }
        let requester = cx.from.to_bare();
        let is_owner = requester == o.jid();
        match cx.kind {
            IqType::Get => {
                let (oo, r) = (o.clone(), requester.to_string());
                let found = cx
                    .srv
                    .db
                    .read(move |c| {
                        let Some(cfg) = store::node(c, &oo, NODE)? else { return Ok(None) };
                        let aff = if is_owner { None } else { store::affiliation(c, &oo, NODE, &r)? };
                        // An expired card (`pubsub#item_expire`) is gone, as for an items request.
                        let now = quark_core::time::now_ms();
                        let item = store::last_item(c, &oo, NODE)?.filter(|i| cfg.live(i.updated, now));
                        Ok(Some((cfg, aff, item)))
                    })
                    .await
                    .map_err(db_err)?;
                let Some((cfg, aff, item)) = found else {
                    // The owner gets an empty card to fill in; others what an items request on
                    // the missing node gets.
                    return if is_owner { ok(empty()) } else { Err(StanzaError::item_not_found().with_text("There's no such node.")) };
                };
                if !is_owner {
                    let contact = if aff.is_none() && matches!(cfg.access, super::config::Access::Presence | super::config::Access::Roster)
                    {
                        roster::item(cx.srv, &o.host, &o.user, &requester).await.map_err(db_err)?
                    } else {
                        None
                    };
                    access(&cfg, false, contact.as_ref(), aff)?;
                }
                ok(item.and_then(|i| i.payload()).filter(|p| p.is("vcard", ns::VCARD4)).unwrap_or_else(empty))
            }
            IqType::Set if is_owner => {
                // Published as a client would: the item XEP-0292 calls "current".
                let published = self.store_item(cx.srv, &o, NODE, SINGLETON_ID.to_string(), cx.payload.clone(), Opts::None).await?;
                crate::router::reply(cx.srv, cx.session, iq_result(cx.iq)).await;
                // Not the bookmarks node, so there's no bookmark list this session was sent.
                self.after_publish(cx.srv, &o, &published, Origin::Client { bookmarks_seen: None }).await;
                Ok(IqReply::Handled)
            }
            IqType::Set => Err(StanzaError::forbidden().with_text("Only the account itself can change its profile.")),
            _ => Err(StanzaError::bad_request()),
        }
    }
}
