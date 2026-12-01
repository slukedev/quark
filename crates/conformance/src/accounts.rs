//! Creating and removing throwaway accounts so every test starts from a clean
//! slate and tests can run in parallel.

use std::sync::Arc;

use anyhow::{Context, bail, ensure};
use tokio::process::Command;

use crate::config::{Config, Provisioning};
use crate::negotiate;
use crate::ns;
use crate::session::{LoginOptions, Session};
use crate::stanza;
use crate::xml::Element;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Account {
    pub localpart: String,
    pub password: String,
    pub domain: String,
}

impl Account {
    /// A fresh random account name. Only lowercase ASCII letters and digits
    /// are used so the name is stable under every preparation profile.
    pub fn random(domain: &str) -> Self {
        Self { localpart: format!("ct{}", crate::random_token(10)), password: crate::random_token(24), domain: domain.to_owned() }
    }

    pub fn bare(&self) -> String {
        format!("{}@{}", self.localpart, self.domain)
    }
}

fn fill(template: &str, a: &Account) -> String {
    template.replace("{user}", &a.localpart).replace("{domain}", &a.domain).replace("{password}", &a.password)
}

async fn run_cmd(cmd: &str) -> anyhow::Result<()> {
    let out = Command::new("sh").arg("-c").arg(cmd).output().await.with_context(|| format!("running {cmd:?}"))?;
    ensure!(
        out.status.success(),
        "provisioning command failed ({}): {cmd}\n{}{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(())
}

/// Registers an account with XEP-0077 before authentication.
pub async fn register_in_band(cfg: Arc<Config>, a: &Account) -> anyhow::Result<Element> {
    let mut s = negotiate::connect_secured(cfg).await?;
    let id = crate::random_token(8);
    let q = Element::new("query", ns::REGISTER)
        .child(Element::new("username", ns::REGISTER).text(&a.localpart))
        .child(Element::new("password", ns::REGISTER).text(&a.password));
    let iq = Element::new("iq", ns::CLIENT).attr("type", "set").attr("id", id.as_str()).child(q);
    s.send(&iq).await?;
    let reply = loop {
        let el = s.next_element().await?;
        if el.get_attr("id") == Some(id.as_str()) {
            break el;
        }
    };
    let _ = s.close().await;
    Ok(reply)
}

pub async fn create(cfg: Arc<Config>, a: &Account) -> anyhow::Result<()> {
    match &cfg.provisioning {
        Provisioning::InBand => {
            let reply = register_in_band(cfg.clone(), a).await?;
            if stanza::kind(&reply) != Some("result") {
                bail!("in-band registration of {} failed; enable XEP-0077 or set XMPP_PROVISION=command: {reply}", a.bare());
            }
            Ok(())
        }
        Provisioning::Command { create, .. } => run_cmd(&fill(create, a)).await,
        Provisioning::Custom(p) => p.create(a).await,
    }
}

pub async fn delete(cfg: Arc<Config>, a: &Account) -> anyhow::Result<()> {
    match &cfg.provisioning {
        Provisioning::InBand => {
            let mut s = Session::login(cfg, a, &LoginOptions::default()).await?;
            let remove = stanza::iq_set(None, Element::new("query", ns::REGISTER).child(Element::new("remove", ns::REGISTER)));
            s.send(&remove.attr("id", crate::random_token(8))).await?;
            // The server may close the stream right away; either outcome is fine.
            let _ = s.recv().await;
            Ok(())
        }
        Provisioning::Command { delete: Some(cmd), .. } => run_cmd(&fill(cmd, a)).await,
        Provisioning::Command { delete: None, .. } => Ok(()),
        Provisioning::Custom(p) => p.delete(a).await,
    }
}
