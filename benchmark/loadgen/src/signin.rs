//! Signing in many clients at once.

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{bail, Result};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use crate::client::{self, Client, Options, Phases};
use crate::stats::Hist;

#[derive(Default)]
pub struct SignIns {
    /// In user order; `None` where a sign-in failed (or `keep` was false).
    pub clients: Vec<Option<Client>>,
    pub total: Hist,
    pub tcp: Hist,
    pub tls: Hist,
    pub auth: Hist,
    pub bind: Hist,
    pub presence: Hist,
    pub failures: u64,
    pub first_error: String,
    pub took: Duration,
    pub mech: String,
    pub hash_misses: u64,
}

impl SignIns {
    fn record(&mut self, ph: &Phases) {
        self.total.add(ph.total);
        self.tcp.add(ph.tcp);
        self.tls.add(ph.tls);
        self.auth.add(ph.auth);
        self.bind.add(ph.bind);
        self.presence.add(ph.presence);
        if ph.client_hash > Duration::ZERO {
            self.hash_misses += 1;
        }
    }
}

/// Signs in `users[0..]`, `conc` at a time.
pub async fn many(o: &Options, users: Vec<String>, conc: usize, keep: bool) -> SignIns {
    let sem = Arc::new(Semaphore::new(conc.max(1)));
    let mut set = JoinSet::new();
    let n = users.len();
    let start = Instant::now();
    for (i, user) in users.into_iter().enumerate() {
        let Ok(permit) = sem.clone().acquire_owned().await else { break };
        let o = o.clone();
        set.spawn(async move {
            let r = client::connect(&o, &user).await;
            drop(permit);
            (i, r)
        });
    }
    let mut out = SignIns { clients: (0..n).map(|_| None).collect(), ..Default::default() };
    while let Some(joined) = set.join_next().await {
        let Ok((i, r)) = joined else {
            out.failures += 1;
            continue;
        };
        match r {
            Ok((c, ph)) => {
                out.record(&ph);
                if out.mech.is_empty() {
                    out.mech = c.mech.clone();
                }
                if keep {
                    out.clients[i] = Some(c);
                } else {
                    c.close().await;
                }
            }
            Err(e) => {
                out.failures += 1;
                if out.first_error.is_empty() {
                    out.first_error = format!("{e:#}");
                }
            }
        }
    }
    out.took = start.elapsed();
    if out.failures > 0 {
        eprintln!("{} of {n} sign-ins failed; first error: {}", out.failures, out.first_error);
    }
    out
}

/// Signs everyone in or fails: a measurement with missing clients would be wrong.
pub async fn all(o: &Options, users: Vec<String>, conc: usize) -> Result<Vec<Client>> {
    let n = users.len();
    let r = many(o, users, conc, true).await;
    if r.failures > 0 {
        bail!("{} of {n} clients could not sign in: {}", r.failures, r.first_error);
    }
    Ok(r.clients.into_iter().flatten().collect())
}

pub async fn close_all(cs: Vec<Client>) {
    let mut set = JoinSet::new();
    for c in cs {
        set.spawn(c.close());
    }
    while set.join_next().await.is_some() {}
}
