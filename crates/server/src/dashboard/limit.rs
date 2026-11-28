//! Sign-in throttling for the dashboard: failures per address and per account, with a wait that
//! doubles after each failure past a free allowance. Fixed capacity: the least recently failed
//! keys are forgotten first, so a flood of addresses can't grow memory.

use std::hash::Hash;
use std::net::IpAddr;
use std::num::NonZeroUsize;
use std::time::{Duration, Instant};

use lru::LruCache;
use parking_lot::Mutex;

#[derive(Debug, Clone, Copy)]
struct Entry {
    failures: u32,
    last: Instant,
    until: Option<Instant>,
}

/// How a [`Backoff`] treats one kind of key.
#[derive(Debug, Clone, Copy)]
pub struct Policy {
    /// Failures allowed before waits start.
    pub free: u32,
    /// The first wait; each further failure doubles it.
    pub base: Duration,
    pub max: Duration,
    /// Failures are forgotten this long after the last one.
    pub forget: Duration,
}

pub struct Backoff<K: Hash + Eq> {
    map: Mutex<LruCache<K, Entry>>,
    policy: Policy,
}

impl<K: Hash + Eq> Backoff<K> {
    pub fn new(capacity: NonZeroUsize, policy: Policy) -> Self {
        Backoff { map: Mutex::new(LruCache::new(capacity)), policy }
    }

    /// How long `key` must still wait, if at all.
    pub fn wait(&self, key: &K, now: Instant) -> Option<Duration> {
        let mut m = self.map.lock();
        let e = m.peek(key)?;
        if now.saturating_duration_since(e.last) >= self.policy.forget {
            m.pop(key);
            return None;
        }
        e.until.and_then(|u| u.checked_duration_since(now)).filter(|d| !d.is_zero())
    }

    /// Records a failure; returns the wait it starts, if any.
    pub fn fail(&self, key: K, now: Instant) -> Option<Duration> {
        let p = self.policy;
        let mut m = self.map.lock();
        let e = m.get_or_insert_mut(key, || Entry { failures: 0, last: now, until: None });
        if now.saturating_duration_since(e.last) >= p.forget {
            *e = Entry { failures: 0, last: now, until: None };
        }
        e.failures = e.failures.saturating_add(1);
        e.last = now;
        let over = e.failures.saturating_sub(p.free);
        if over == 0 {
            return None;
        }
        let wait = p.base.saturating_mul(1u32 << (over - 1).min(20)).min(p.max);
        e.until = Some(now + wait);
        Some(wait)
    }

    pub fn clear(&self, key: &K) {
        self.map.lock().pop(key);
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.map.lock().len()
    }
}

/// IPv4 addresses one by one; IPv6 by /64, since one host usually has a whole /64.
pub fn ip_key(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(v6) => IpAddr::V6(std::net::Ipv6Addr::from(u128::from(v6) & !u128::from(u64::MAX))),
        v4 => v4,
    }
}

/// The dashboard's sign-in limits: per address, per account, and checks at once (each one
/// hashes a password, so a flood from many addresses can't hold every hashing slot that chat
/// apps signing in need too).
pub struct Limits {
    pub by_ip: Backoff<IpAddr>,
    pub by_account: Backoff<(String, String)>,
    pub checks: std::sync::Arc<tokio::sync::Semaphore>,
}

const CAPACITY: NonZeroUsize = NonZeroUsize::new(16_384).expect("a non-zero capacity");

impl Default for Limits {
    fn default() -> Self {
        Limits {
            by_ip: Backoff::new(
                CAPACITY,
                Policy { free: 5, base: Duration::from_secs(2), max: Duration::from_secs(15 * 60), forget: Duration::from_secs(60 * 60) },
            ),
            // Gentler, since anyone can make an account wait by failing on purpose: enough to
            // stop guessing, short enough that the owner gets back in soon.
            by_account: Backoff::new(
                CAPACITY,
                Policy { free: 10, base: Duration::from_secs(2), max: Duration::from_secs(5 * 60), forget: Duration::from_secs(60 * 60) },
            ),
            checks: std::sync::Arc::new(tokio::sync::Semaphore::new(
                std::thread::available_parallelism().map_or(2, |n| n.get()).div_ceil(2).max(1),
            )),
        }
    }
}

impl Limits {
    /// The longer of the two waits, when either applies.
    pub fn wait(&self, ip: IpAddr, account: &(String, String), now: Instant) -> Option<Duration> {
        let a = self.by_ip.wait(&ip_key(ip), now);
        let b = self.by_account.wait(account, now);
        a.max(b)
    }

    pub fn fail(&self, ip: IpAddr, account: (String, String), now: Instant) {
        self.by_ip.fail(ip_key(ip), now);
        self.by_account.fail(account, now);
    }

    /// A right password: the account's count starts over. The address keeps its count, so one
    /// account someone knows doesn't wipe out their guesses at others.
    pub fn succeeded(&self, account: &(String, String)) {
        self.by_account.clear(account);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy() -> Policy {
        Policy { free: 2, base: Duration::from_secs(1), max: Duration::from_secs(8), forget: Duration::from_secs(100) }
    }

    #[test]
    fn waits_start_after_the_free_failures_and_double_up_to_the_cap() {
        let b = Backoff::new(NonZeroUsize::new(8).unwrap(), policy());
        let t = Instant::now();
        assert_eq!(b.fail("k", t), None);
        assert_eq!(b.fail("k", t), None);
        assert_eq!(b.wait(&"k", t), None);
        let waits: Vec<_> = (0..6).map(|_| b.fail("k", t).unwrap().as_secs()).collect();
        assert_eq!(waits, [1, 2, 4, 8, 8, 8]);
        assert_eq!(b.wait(&"k", t + Duration::from_secs(3)), Some(Duration::from_secs(5)));
        assert_eq!(b.wait(&"k", t + Duration::from_secs(8)), None, "the wait is over");
    }

    #[test]
    fn failures_are_forgotten_after_a_quiet_period() {
        let b = Backoff::new(NonZeroUsize::new(8).unwrap(), policy());
        let t = Instant::now();
        for _ in 0..5 {
            b.fail("k", t);
        }
        let later = t + Duration::from_secs(100);
        assert_eq!(b.wait(&"k", later), None);
        assert_eq!(b.fail("k", later), None, "counting starts over");
    }

    #[test]
    fn memory_stays_bounded_under_a_flood_of_keys() {
        let b = Backoff::new(NonZeroUsize::new(64).unwrap(), policy());
        let t = Instant::now();
        for i in 0..10_000u32 {
            b.fail(i, t);
        }
        assert_eq!(b.len(), 64);
        assert_eq!(b.fail(9_999, t), None, "its first failure is remembered");
        assert!(b.fail(9_999, t).is_some(), "the third failure starts a wait");
        assert_eq!(b.fail(0, t), None, "the oldest key was forgotten and starts over");
    }

    #[test]
    fn ipv6_addresses_in_one_network_share_a_count() {
        assert_eq!(ip_key("2001:db8::1".parse().unwrap()), ip_key("2001:db8::ffff:2".parse().unwrap()));
        assert_ne!(ip_key("2001:db8:0:1::1".parse().unwrap()), ip_key("2001:db8:0:2::1".parse().unwrap()));
        assert_eq!(ip_key("::ffff:192.0.2.1".parse().unwrap()), "192.0.2.1".parse::<IpAddr>().unwrap());
    }

    #[test]
    fn a_right_password_clears_the_account_but_not_the_address() {
        let l = Limits::default();
        let t = Instant::now();
        let ip: IpAddr = "192.0.2.9".parse().unwrap();
        let acct = ("a.test".to_string(), "sam".to_string());
        for _ in 0..11 {
            l.fail(ip, acct.clone(), t);
        }
        assert!(l.by_account.wait(&acct, t).is_some());
        l.succeeded(&acct);
        assert!(l.by_account.wait(&acct, t).is_none());
        assert!(l.by_ip.wait(&ip, t).is_some());
    }
}
