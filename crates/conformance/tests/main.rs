//! The conformance suite as one test binary. Each file is a module, so the
//! server is compiled and linked once.
//!
//! By default every test runs against its own in-process Quark. Set
//! `XMPP_DOMAIN` (see the README) to run the same tests against any other
//! server instead.

use std::sync::Arc;

use futures::FutureExt;
use futures::future::BoxFuture;
use quark_testkit::{Options, TestCa, TestServer};
use xmpp_conformance::Target;
use xmpp_conformance::accounts::Account;
use xmpp_conformance::config::{Config, Profile, Provision, Provisioning};

mod rfc6120_bind;
mod rfc6120_sasl;
mod rfc6120_stanzas;
mod rfc6120_streams;
mod rfc6120_tls;
mod rfc6121_delivery;
mod rfc6121_presence;
mod rfc6121_roster;
mod rfc6121_subscriptions;
mod xep0030_disco;
mod xep0198_stream_management;
mod xep_basic_services;
mod xep_im_extensions;
mod xep_services;

/// Creates accounts straight in the in-process server's storage.
struct QuarkAccounts(Arc<TestServer>);

impl Provision for QuarkAccounts {
    fn create<'a>(&'a self, account: &'a Account) -> BoxFuture<'a, anyhow::Result<()>> {
        self.0.add_user(&account.localpart, &account.password).boxed()
    }

    // The whole server, accounts included, goes away after each test.
    fn delete<'a>(&'a self, _account: &'a Account) -> BoxFuture<'a, anyhow::Result<()>> {
        async { Ok(()) }.boxed()
    }
}

pub(crate) async fn target() -> anyhow::Result<Target> {
    if std::env::var_os("XMPP_DOMAIN").is_some() {
        return Target::from_env();
    }
    let ca = TestCa::new()?;
    let options = Options { certs: vec![ca.issue(quark_testkit::DOMAIN)?], ..Options::default() };
    let server = Arc::new(TestServer::start_with(options).await?);
    // Open sign-up so XEP-0077 registration is exercised too.
    server.set_settings(|s| s.sign_up = quark::settings::SignUp::Open).await?;
    let c2s = server.c2s();
    let mut cfg = Config::new(server.domain(), &c2s.ip().to_string(), c2s.port());
    cfg.direct_tls_port = Some(server.c2s_tls().port());
    cfg.ca_pem = Some(ca.pem());
    // Quark aims at the XEP-0479 (2023) advanced server level, so every
    // extension that level names must be present rather than skipped.
    cfg.profile = Profile::Advanced;
    cfg.provisioning = Provisioning::Custom(Arc::new(QuarkAccounts(server.clone())));
    Ok(Target { cfg: cfg.with_env_overrides()?, keep_alive: Some(Box::new(server)) })
}
