//! An open-loop rate sweep. Senders emit stanzas on a fixed schedule whatever the server does,
//! and latency is measured from when each stanza was due, not when it was written, so a server
//! that falls behind can't hide it by slowing the senders down (no coordinated omission).
//!
//! Each step holds its offered rate for `--warmup` plus `--step`. The sweep stops at the first
//! step that loses stanzas, misses the p99 target, or that the senders couldn't keep up with.

use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;
use tokio::task::JoinSet;

use crate::client::{Reader, Writer};
use crate::stats::{fast_rand, now_ns, round1, round3, unix_ns, Hist, MaxNs};
use crate::Ctx;

const MAX_STEPS: usize = 64;

pub type Extract = Arc<dyn Fn(&Reader, &[u8]) -> Option<String> + Send + Sync>;

pub struct Sender {
    pub writer: Writer,
    /// Fraction of the total offered rate.
    pub share: f64,
    /// Wraps a payload in the stanza to send.
    pub stanza: Arc<dyn Fn(&str) -> String + Send + Sync>,
}

pub struct Sweep {
    pub name: &'static str,
    pub senders: Vec<Sender>,
    pub receivers: Vec<Reader>,
    /// Deliveries expected for each stanza sent.
    pub fanout: usize,
    pub extract: Extract,
    /// What one delivery is, for the output.
    pub unit: &'static str,
}

struct Shared {
    win_start: Vec<AtomicI64>,
    win_end: Vec<AtomicI64>,
    sent: Vec<AtomicI64>,
    recv: Vec<AtomicI64>,
}

fn atomics() -> Vec<AtomicI64> {
    (0..MAX_STEPS).map(|_| AtomicI64::new(0)).collect()
}

/// Reads `s<step>|<due>|...` and the step's window.
fn parse_payload(p: &str) -> Option<(usize, i64)> {
    let rest = p.strip_prefix('s')?;
    let mut it = rest.splitn(3, '|');
    let step = it.next()?.parse().ok()?;
    let due = it.next()?.parse().ok()?;
    (step < MAX_STEPS).then_some((step, due))
}

impl Sweep {
    pub async fn run(self, ctx: Arc<Ctx>, rates: &[f64]) -> Vec<Writer> {
        let sh = Arc::new(Shared { win_start: atomics(), win_end: atomics(), sent: atomics(), recv: atomics() });
        let hists: Vec<Arc<Mutex<Vec<Option<Hist>>>>> =
            (0..self.receivers.len()).map(|_| Arc::new(Mutex::new(vec![None; MAX_STEPS]))).collect();
        let pad = "x".repeat(ctx.a.body.saturating_sub(30));
        let mut readers = JoinSet::new();
        for (mut r, hs) in self.receivers.into_iter().zip(hists.iter().cloned()) {
            let (sh, extract) = (sh.clone(), self.extract.clone());
            readers.spawn(async move {
                while let Ok(b) = r.recv().await {
                    let now = now_ns();
                    let Some((step, due)) = extract(&r, &b).as_deref().and_then(parse_payload) else { continue };
                    if due < sh.win_start[step].load(Ordering::Relaxed) || due >= sh.win_end[step].load(Ordering::Relaxed) {
                        continue;
                    }
                    sh.recv[step].fetch_add(1, Ordering::Relaxed);
                    if let Ok(mut v) = hs.lock() {
                        v[step].get_or_insert_with(Hist::new).add_ns(now - due);
                    }
                }
            });
        }

        let slo = ctx.a.slo;
        let mut best = 0.0;
        for (step, &rate) in rates.iter().enumerate().take(MAX_STEPS) {
            let begin = now_ns() + 200_000_000;
            let ws = begin + ctx.a.warmup.as_nanos() as i64;
            let we = ws + ctx.a.step.as_nanos() as i64;
            sh.win_start[step].store(ws, Ordering::Relaxed);
            sh.win_end[step].store(we, Ordering::Relaxed);
            // How late the senders got against their schedule. Late senders mean the load
            // generator (or a server pushing back on writes) didn't send the offered rate.
            let late = Arc::new(MaxNs::default());
            let mut senders = JoinSet::new();
            for sd in &self.senders {
                let r = rate * sd.share;
                if r <= 0.0 {
                    continue;
                }
                let interval = (1e9 / r) as i64;
                let (w, stanza, sh, late, pad) = (sd.writer.clone(), sd.stanza.clone(), sh.clone(), late.clone(), pad.clone());
                senders.spawn(async move {
                    // Spread the senders' phases so they don't all fire on the same tick.
                    let mut t = begin + fast_rand(interval.max(1) as u64) as i64;
                    while t < we {
                        let now = now_ns();
                        if t > now {
                            if w.flush().await.is_err() {
                                return;
                            }
                            tokio::time::sleep(Duration::from_nanos((t - now) as u64)).await;
                        }
                        if w.queue(&stanza(&format!("s{step}|{t}|{pad}"))).await.is_err() {
                            return;
                        }
                        if t >= ws {
                            sh.sent[step].fetch_add(1, Ordering::Relaxed);
                            late.record(now_ns() - t);
                        }
                        t += interval;
                    }
                    let _ = w.flush().await;
                });
            }
            while senders.join_next().await.is_some() {}
            let secs = (we - ws) as f64 / 1e9;
            let want = sh.sent[step].load(Ordering::Relaxed) * self.fanout as i64;
            // Drain: wait for stragglers, up to 5 s past the latency target.
            let deadline = now_ns() + 5_000_000_000 + (slo * 1e6) as i64;
            while sh.recv[step].load(Ordering::Relaxed) < want && now_ns() < deadline {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            let mut h = Hist::new();
            for hs in &hists {
                if let Ok(v) = hs.lock() {
                    if let Some(x) = &v[step] {
                        h.merge(x);
                    }
                }
            }
            let got = sh.recv[step].load(Ordering::Relaxed);
            let (lost, extra) = if want >= got { (want - got, 0) } else { (0, got - want) };
            let p99 = h.quantile(0.99) / 1000.0;
            let late_ms = late.get() as f64 / 1e6;
            let pass = lost == 0 && got > 0 && p99 <= slo && late_ms <= slo;
            let sent = sh.sent[step].load(Ordering::Relaxed);
            ctx.out.emit(json!({
                "kind": "step", "step": step, "offered_per_s": rate, "sent_per_s": round1(sent as f64 / secs),
                "delivered_per_s": round1(got as f64 / secs), "fanout": self.fanout, "unit": self.unit,
                "sent": sent, "delivered": got, "lost": lost, "extra": extra, "senders_late_ms": round3(late_ms),
                "latency": h.summary(), "slo_p99_ms": slo, "pass": pass,
                "window_start_ns": unix_ns(ws), "window_end_ns": unix_ns(we),
            }));
            ctx.out.log(format!(
                "{} step {step}: offered {rate}/s, delivered {:.0} {}/s, p99 {p99:.2} ms, lost {lost}, extra {extra}, pass={pass}",
                self.name,
                got as f64 / secs,
                self.unit
            ));
            if !pass {
                break;
            }
            best = rate;
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        ctx.out.emit(json!({
            "kind": "summary", "max_rate_per_s": best, "fanout": self.fanout, "unit": self.unit,
            "max_deliveries_per_s": best * self.fanout as f64, "slo_p99_ms": slo,
        }));
        readers.abort_all();
        self.senders.into_iter().map(|s| s.writer).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payloads_should_carry_step_and_due_time() {
        assert_eq!(parse_payload("s3|123456789|xxxx"), Some((3, 123_456_789)));
        assert_eq!(parse_payload("s64|1|x"), None);
        assert_eq!(parse_payload("hello"), None);
    }
}
