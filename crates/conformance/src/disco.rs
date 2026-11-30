//! Service Discovery (XEP-0030) helpers.

use anyhow::{bail, ensure};

use crate::ns;
use crate::session::Session;
use crate::stanza;
use crate::xml::Element;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Identity {
    pub category: String,
    pub kind: String,
    pub name: Option<String>,
    pub lang: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct DiscoInfo {
    pub identities: Vec<Identity>,
    pub features: Vec<String>,
    pub forms: Vec<Element>,
    pub raw: Option<Element>,
}

impl DiscoInfo {
    pub fn has_feature(&self, var: &str) -> bool {
        self.features.iter().any(|f| f == var)
    }

    pub fn has_identity(&self, category: &str, kind: &str) -> bool {
        self.identities.iter().any(|i| i.category == category && i.kind == kind)
    }

    /// Parses a disco#info result, enforcing the required attributes.
    pub fn parse(resp: &Element) -> anyhow::Result<Self> {
        stanza::expect_result(resp)?;
        let Some(q) = resp.find("query", ns::DISCO_INFO) else {
            bail!("disco#info result has no <query/>: {resp}");
        };
        let mut info = DiscoInfo { raw: Some(resp.clone()), ..Self::default() };
        for i in q.find_all("identity", ns::DISCO_INFO) {
            let (Some(category), Some(kind)) = (i.get_attr("category"), i.get_attr("type")) else {
                bail!("XEP-0030: <identity/> MUST have 'category' and 'type': {resp}");
            };
            info.identities.push(Identity {
                category: category.to_owned(),
                kind: kind.to_owned(),
                name: i.get_attr("name").map(str::to_owned),
                lang: i.get_attr("xml:lang").map(str::to_owned),
            });
        }
        for f in q.find_all("feature", ns::DISCO_INFO) {
            let Some(var) = f.get_attr("var") else {
                bail!("XEP-0030: <feature/> MUST have a 'var': {resp}");
            };
            info.features.push(var.to_owned());
        }
        info.forms = q.find_all("x", ns::DATA_FORMS).cloned().collect();
        ensure!(!info.identities.is_empty(), "XEP-0030: every entity MUST have at least one identity: {resp}");
        Ok(info)
    }
}

pub async fn info(s: &mut Session, to: Option<&str>, node: Option<&str>) -> anyhow::Result<DiscoInfo> {
    let resp = s.iq(stanza::iq_get(to, stanza::query(ns::DISCO_INFO).attr_opt("node", node))).await?;
    DiscoInfo::parse(&resp)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub jid: String,
    pub node: Option<String>,
    pub name: Option<String>,
}

pub async fn items(s: &mut Session, to: Option<&str>) -> anyhow::Result<Vec<Item>> {
    let resp = s.iq_ok(stanza::iq_get(to, stanza::query(ns::DISCO_ITEMS))).await?;
    let Some(q) = resp.find("query", ns::DISCO_ITEMS) else {
        bail!("disco#items result has no <query/>: {resp}");
    };
    q.find_all("item", ns::DISCO_ITEMS)
        .map(|i| {
            let Some(jid) = i.get_attr("jid") else {
                bail!("XEP-0030: <item/> MUST have a 'jid': {resp}");
            };
            Ok(Item { jid: jid.to_owned(), node: i.get_attr("node").map(str::to_owned), name: i.get_attr("name").map(str::to_owned) })
        })
        .collect()
}

/// Finds a service on the server whose identity matches, via disco#items.
pub async fn find_service(s: &mut Session, category: &str, kind: &str) -> anyhow::Result<Option<String>> {
    let domain = s.cfg.domain.clone();
    let mut candidates = vec![domain.clone()];
    candidates.extend(items(s, Some(&domain)).await?.into_iter().map(|i| i.jid));
    for jid in candidates {
        if let Ok(info) = info(s, Some(&jid), None).await
            && info.has_identity(category, kind)
        {
            return Ok(Some(jid));
        }
    }
    Ok(None)
}
