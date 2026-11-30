//! Test harness: the server under test, per-test accounts, cleanup that
//! runs even when a test panics, and gating for optional extensions.

use std::any::Any;
use std::future::Future;
use std::panic::{AssertUnwindSafe, resume_unwind};
use std::sync::Arc;

use anyhow::bail;
use futures::FutureExt;

use crate::accounts::{self, Account};
use crate::config::Config;
use crate::negotiate;
use crate::session::{LoginOptions, Session};
use crate::stream::XmppStream;

/// The server a test runs against.
pub struct Target {
    pub cfg: Config,
    /// Kept alive for the whole test, for example an in-process server.
    pub keep_alive: Option<Box<dyn Any + Send + Sync>>,
}

impl Target {
    /// An external server described by `XMPP_*` environment variables.
    pub fn from_env() -> anyhow::Result<Target> {
        Ok(Target { cfg: Config::from_env()?, keep_alive: None })
    }
}

pub struct Ctx {
    pub cfg: Arc<Config>,
    pub accounts: Vec<Account>,
    pub name: &'static str,
}

impl Ctx {
    pub fn account(&self, i: usize) -> &Account {
        &self.accounts[i]
    }

    /// Logs in account `i` with a random resource. No presence is sent.
    pub async fn login(&self, i: usize) -> anyhow::Result<Session> {
        self.login_with(i, &LoginOptions::resource(format!("r{}", crate::random_token(6)))).await
    }

    pub async fn login_with(&self, i: usize, opts: &LoginOptions) -> anyhow::Result<Session> {
        Session::login(self.cfg.clone(), self.account(i), opts).await
    }

    /// Logs in, fetches the roster and sends initial presence, like a normal
    /// IM client.
    pub async fn online(&self, i: usize, priority: i8) -> anyhow::Result<Session> {
        let mut s = self.login(i).await?;
        s.roster().await?;
        s.go_online(priority).await?;
        Ok(s)
    }

    /// A plain TCP connection with nothing sent yet.
    pub async fn tcp(&self) -> anyhow::Result<XmppStream> {
        Ok(XmppStream::connect(self.cfg.clone()).await?)
    }

    /// A stream with STARTTLS completed.
    pub async fn secured(&self) -> anyhow::Result<XmppStream> {
        Ok(negotiate::connect_secured(self.cfg.clone()).await?)
    }

    /// Decides whether to run the tests of an optional area. Returns
    /// `Ok(false)` (after logging a skip) when the area is absent and not
    /// required, and an error when it is absent but required.
    pub fn area(&self, area: &str, present: bool) -> anyhow::Result<bool> {
        if self.cfg.is_skipped(area) {
            eprintln!("SKIP {}: {area} is listed in XMPP_SKIP", self.name);
            return Ok(false);
        }
        if present {
            return Ok(true);
        }
        if self.cfg.is_required(area) {
            bail!("{area} is required by XMPP_PROFILE/XMPP_REQUIRE but the server does not advertise it");
        }
        eprintln!("SKIP {}: server does not advertise {area}", self.name);
        Ok(false)
    }

    /// A SHOULD-level assertion: fails unless `XMPP_ONLY_MUST=1`, in which
    /// case it only logs.
    pub fn should(&self, ok: bool, msg: impl std::fmt::Display) -> anyhow::Result<()> {
        if ok {
            return Ok(());
        }
        if self.cfg.only_must {
            eprintln!("NOTE {}: SHOULD-level deviation tolerated: {msg}", self.name);
            return Ok(());
        }
        bail!("SHOULD-level requirement not met (set XMPP_ONLY_MUST=1 to tolerate): {msg}")
    }

    /// Whether SHOULD-level checks run (they are off with `XMPP_ONLY_MUST=1`).
    pub fn should_level(&self) -> bool {
        if self.cfg.only_must {
            eprintln!("SKIP {}: SHOULD-level check, XMPP_ONLY_MUST is set", self.name);
            return false;
        }
        true
    }
}

/// Runs one conformance test with `n_accounts` fresh accounts.
/// Runs one conformance test against `target` with `n_accounts` fresh
/// accounts.
pub async fn run<T, F, Fut>(name: &'static str, n_accounts: usize, target: T, f: F)
where
    T: Future<Output = anyhow::Result<Target>>,
    F: FnOnce(Ctx) -> Fut,
    Fut: Future<Output = anyhow::Result<()>>,
{
    let Target { cfg, keep_alive } = match target.await {
        Ok(t) => t,
        Err(e) => panic!("{name}: could not reach the server under test: {e:#}"),
    };
    let cfg = Arc::new(cfg);
    let accounts: Vec<Account> = (0..n_accounts).map(|_| Account::random(&cfg.domain)).collect();
    let created = futures::future::join_all(accounts.iter().map(|a| accounts::create(cfg.clone(), a))).await;
    for (a, r) in accounts.iter().zip(&created) {
        if let Err(e) = r {
            panic!("{name}: could not provision test account {}: {e:#}", a.bare());
        }
    }
    let ctx = Ctx { cfg: cfg.clone(), accounts: accounts.clone(), name };
    let outcome = AssertUnwindSafe(f(ctx)).catch_unwind().await;
    let removed = futures::future::join_all(accounts.iter().map(|a| accounts::delete(cfg.clone(), a))).await;
    for (a, r) in accounts.iter().zip(removed) {
        if let Err(e) = r {
            eprintln!("warning: {name}: could not remove test account {}: {e:#}", a.bare());
        }
    }
    drop(keep_alive);
    match outcome {
        Ok(Ok(())) => {}
        Ok(Err(e)) => panic!("{name} failed: {e:?}"),
        Err(p) => resume_unwind(p),
    }
}

/// Declares a live conformance test. The body gets a [`Ctx`] named by the
/// closure parameter and returns `anyhow::Result<()>`. The test binary must
/// define `async fn target() -> anyhow::Result<Target>` at its root; it picks
/// the server for each test.
///
/// ```ignore
/// conformance_test!(roster_starts_empty, accounts = 1, |ctx| {
///     let mut a = ctx.login(0).await?;
///     a.roster().await?;
///     Ok(())
/// });
/// ```
#[macro_export]
#[expect(clippy::crate_in_macro_def, reason = "`crate::target` is the calling test binary's choice of server")]
macro_rules! conformance_test {
    ($(#[$meta:meta])* $name:ident, accounts = $n:expr, |$ctx:ident| $body:block) => {
        $(#[$meta])*
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn $name() {
            $crate::harness::run(stringify!($name), $n, crate::target(), |$ctx: $crate::harness::Ctx| async move {
                let result: ::anyhow::Result<()> = async { $body }.await;
                result
            })
            .await;
        }
    };
}

/// Returns early from a test when an optional area should not be tested.
#[macro_export]
macro_rules! require_area {
    ($ctx:expr, $area:expr, $present:expr) => {
        if !$ctx.area($area, $present)? {
            return Ok(());
        }
    };
}

/// Returns early from a SHOULD-level test when `XMPP_ONLY_MUST` is set.
#[macro_export]
macro_rules! should_level {
    ($ctx:expr) => {
        if !$ctx.should_level() {
            return Ok(());
        }
    };
}
