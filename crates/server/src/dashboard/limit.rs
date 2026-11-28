//! Sign-in throttling for the dashboard: failures per address, and per account when the
//! `lockout` setting is on, with a wait that doubles after each failure past a free allowance.
//! Fixed capacity: the least recently failed keys are forgotten first, so a flood of addresses
//! can't grow memory.

use std::hash::Hash;
use std::net::IpAddr;
use std::num::NonZeroUsize;
use std::time::{Duration, Instant};

use lru::LruCache;
use parking_lot::Mutex;

use crate::settings::Lockout;

#[derive(Debug, Clone, Copy)]
struct Entry {
    failures: u32,
    last: Instant,
    until: Option<Instant>,
}

/// How a [`Backoff`] treats a key.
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

impl Policy {
    /// Every address: after 5 failures from one (an IPv6 /64 counts as one), up to 15 minutes.
    pub const BY_IP: Policy =
        Policy { free: 5, base: Duration::from_secs(2), max: Duration::from_secs(15 * 60), forget: Duration::from_secs(60 * 60) };

    /// One account, as its domain's `lockout` setting says, when that's on.
    pub fn lockout(l: &Lockout) -> Option<Policy> {
        let max = Duration::from_secs(u64::from(l.minutes.max(1)) * 60);
        // Failures stay counted at least as long as the longest wait, so no wait is cut short.
        l.on.then_some(Policy { free: l.tries, base: Duration::from_secs(2), max, forget: max.max(Duration::from_secs(60 * 60)) })
    }
}

pub struct Backoff<K: Hash + Eq> {
    map: Mutex<LruCache<K, Entry>>,
}

impl<K: Hash + Eq> Backoff<K> {
    pub fn new(capacity: NonZeroUsize) -> Self {
        Backoff { map: Mutex::new(LruCache::new(capacity)) }
    }

    /// How long `key` must still wait, if at all. Never longer than the policy's longest wait,
    /// so lowering it applies to waits already running.
    pub fn wait(&self, key: &K, p: &Policy, now: Instant) -> Option<Duration> {
        let mut m = self.map.lock();
        let e = m.peek(key)?;
        if now.saturating_duration_since(e.last) >= p.forget {
            m.pop(key);
            return None;
        }
        e.until.and_then(|u| u.checked_duration_since(now)).filter(|d| !d.is_zero()).map(|d| d.min(p.max))
    }

    /// Records a failure; returns the wait it starts, if any.
    pub fn fail(&self, key: K, p: &Policy, now: Instant) -> Option<Duration> {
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

/// The dashboard's sign-in limits: per address always, per account when the domain's `lockout`
/// setting is on, and checks at once (each one hashes a password, so a flood from many
/// addresses can't hold every hashing slot that chat apps signing in need too).
pub struct Limits {
    pub by_ip: Backoff<IpAddr>,
    pub by_account: Backoff<(String, String)>,
    pub checks: std::sync::Arc<tokio::sync::Semaphore>,
}

const CAPACITY: NonZeroUsize = NonZeroUsize::new(16_384).expect("a non-zero capacity");

impl Default for Limits {
    fn default() -> Self {
        Limits {
            by_ip: Backoff::new(CAPACITY),
            by_account: Backoff::new(CAPACITY),
            checks: std::sync::Arc::new(tokio::sync::Semaphore::new(
                std::thread::available_parallelism().map_or(2, |n| n.get()).div_ceil(2).max(1),
            )),
        }
    }
}

impl Limits {
    /// The longer of the two waits, when either applies. `lockout`: the setting of the account's
    /// domain, None when that domain isn't served here.
    pub fn wait(&self, ip: IpAddr, account: &(String, String), lockout: Option<&Lockout>, now: Instant) -> Option<Duration> {
        let a = self.by_ip.wait(&crate::s2s::ip_key(ip), &Policy::BY_IP, now);
        let b = lockout.and_then(Policy::lockout).and_then(|p| self.by_account.wait(account, &p, now));
        a.max(b)
    }

    pub fn fail(&self, ip: IpAddr, account: (String, String), lockout: Option<&Lockout>, now: Instant) {
        self.by_ip.fail(crate::s2s::ip_key(ip), &Policy::BY_IP, now);
        if let Some(p) = lockout.and_then(Policy::lockout) {
            self.by_account.fail(account, &p, now);
        }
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

    const P: Policy = Policy { free: 2, base: Duration::from_secs(1), max: Duration::from_secs(8), forget: Duration::from_secs(100) };

    #[test]
    fn waits_start_after_the_free_failures_and_double_up_to_the_cap() {
        let b = Backoff::new(NonZeroUsize::new(8).unwrap());
        let t = Instant::now();
        assert_eq!(b.fail("k", &P, t), None);
        assert_eq!(b.fail("k", &P, t), None);
        assert_eq!(b.wait(&"k", &P, t), None);
        let waits: Vec<_> = (0..6).map(|_| b.fail("k", &P, t).unwrap().as_secs()).collect();
        assert_eq!(waits, [1, 2, 4, 8, 8, 8]);
        assert_eq!(b.wait(&"k", &P, t + Duration::from_secs(3)), Some(Duration::from_secs(5)));
        assert_eq!(b.wait(&"k", &P, t + Duration::from_secs(8)), None, "the wait is over");
    }

    #[test]
    fn failures_are_forgotten_after_a_quiet_period() {
        let b = Backoff::new(NonZeroUsize::new(8).unwrap());
        let t = Instant::now();
        for _ in 0..5 {
            b.fail("k", &P, t);
        }
        let later = t + Duration::from_secs(100);
        assert_eq!(b.wait(&"k", &P, later), None);
        assert_eq!(b.fail("k", &P, later), None, "counting starts over");
    }

    #[test]
    fn memory_stays_bounded_under_a_flood_of_keys() {
        let b = Backoff::new(NonZeroUsize::new(64).unwrap());
        let t = Instant::now();
        for i in 0..10_000u32 {
            b.fail(i, &P, t);
        }
        assert_eq!(b.len(), 64);
        assert_eq!(b.fail(9_999, &P, t), None, "its first failure is remembered");
        assert!(b.fail(9_999, &P, t).is_some(), "the third failure starts a wait");
        assert_eq!(b.fail(0, &P, t), None, "the oldest key was forgotten and starts over");
    }

    fn acct(user: &str) -> (String, String) {
        ("a.test".to_string(), user.to_string())
    }

    #[test]
    fn with_the_lockout_off_only_addresses_wait() {
        let l = Limits::default();
        let t = Instant::now();
        let off = Lockout::default();
        assert!(!off.on);
        // Many addresses, one account: no address has to wait, nor does a fresh one.
        for i in 0..50u8 {
            l.fail(IpAddr::from([192, 0, 2, i]), acct("sam"), Some(&off), t);
            assert_eq!(l.wait(IpAddr::from([198, 51, 100, i]), &acct("sam"), Some(&off), t), None, "try {i}");
        }
        assert_eq!(l.by_account.len(), 0, "nothing is kept per account");
        // One address still waits after its own failures, whatever account it tries next.
        let ip = IpAddr::from([203, 0, 113, 1]);
        for _ in 0..6 {
            l.fail(ip, acct("sam"), Some(&off), t);
        }
        assert_eq!(l.wait(ip, &acct("kim"), Some(&off), t), Some(Duration::from_secs(2)));
        assert_eq!(l.wait(ip, &acct("kim"), None, t), Some(Duration::from_secs(2)), "an unknown domain too");
    }

    #[test]
    fn with_the_lockout_on_one_account_waits_as_configured() {
        let l = Limits::default();
        let t = Instant::now();
        let on = Lockout { on: true, tries: 3, minutes: 1 };
        for i in 0..3u8 {
            l.fail(IpAddr::from([192, 0, 2, i]), acct("sam"), Some(&on), t);
        }
        let fresh = IpAddr::from([198, 51, 100, 7]);
        assert_eq!(l.wait(fresh, &acct("sam"), Some(&on), t), None, "3 wrong passwords are free");
        l.fail(IpAddr::from([192, 0, 2, 3]), acct("sam"), Some(&on), t);
        assert_eq!(l.wait(fresh, &acct("sam"), Some(&on), t), Some(Duration::from_secs(2)), "the 4th starts a wait");
        for i in 4..12u8 {
            l.fail(IpAddr::from([192, 0, 2, i]), acct("sam"), Some(&on), t);
        }
        assert_eq!(l.wait(fresh, &acct("sam"), Some(&on), t), Some(Duration::from_secs(60)), "doubling stops at a minute");
        assert_eq!(l.wait(fresh, &acct("kim"), Some(&on), t), None, "other accounts don't wait");
        assert_eq!(l.wait(fresh, &acct("sam"), Some(&Lockout { on: false, ..on }), t), None, "turning it off lifts the wait");

        // A right password clears the account but not the address.
        let ip = IpAddr::from([203, 0, 113, 1]);
        for _ in 0..6 {
            l.fail(ip, acct("sam"), Some(&on), t);
        }
        l.succeeded(&acct("sam"));
        assert_eq!(l.wait(fresh, &acct("sam"), Some(&on), t), None);
        assert!(l.wait(ip, &acct("sam"), Some(&on), t).is_some());
    }

    #[test]
    fn a_long_lockout_is_not_forgotten_before_it_ends() {
        let p = Policy::lockout(&Lockout { on: true, tries: 1, minutes: 1440 }).unwrap();
        let b = Backoff::new(NonZeroUsize::new(8).unwrap());
        let t = Instant::now();
        for _ in 0..30 {
            b.fail("k", &p, t);
        }
        let hours = |h: u64| t + Duration::from_secs(h * 3600);
        assert!(b.wait(&"k", &p, hours(2)).is_some(), "still waiting past the hour addresses are forgotten in");
        assert_eq!(b.wait(&"k", &p, hours(24)), None);
    }
}
