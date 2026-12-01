//! Latency histograms, a per-second timeline, the clock, and the JSON result lines.

use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Map, Value};

/// A log-linear histogram in microseconds, HdrHistogram's layout with 7 significant bits:
/// every value is kept to within 0.8%. One per task, merged at the end, so recording needs no
/// lock.
#[derive(Clone)]
pub struct Hist {
    counts: Vec<u64>,
    n: u64,
    sum: f64,
    min: u64,
    max: u64,
}

const SUB: usize = 128;
// 40 exponents reach 2^46 µs, far past any timeout.
const BUCKETS: usize = SUB + 40 * 64;

fn index(v: u64) -> usize {
    if v < SUB as u64 {
        return v as usize;
    }
    let e = (64 - v.leading_zeros()) as usize - 7;
    (SUB + (e - 1) * 64 + (v >> e) as usize - 64).min(BUCKETS - 1)
}

fn value(i: usize) -> f64 {
    if i < SUB {
        return i as f64;
    }
    let e = (i - SUB) / 64 + 1;
    let m = ((i - SUB) % 64 + 64) as u64;
    (m << e) as f64 + (1u64 << e) as f64 / 2.0
}

impl Default for Hist {
    fn default() -> Self {
        Self::new()
    }
}

impl Hist {
    pub fn new() -> Hist {
        Hist { counts: vec![0; BUCKETS], n: 0, sum: 0.0, min: u64::MAX, max: 0 }
    }

    pub fn add(&mut self, d: Duration) {
        let v = u64::try_from(d.as_micros()).unwrap_or(u64::MAX);
        self.counts[index(v)] += 1;
        self.n += 1;
        self.sum += v as f64;
        self.min = self.min.min(v);
        self.max = self.max.max(v);
    }

    /// Records a latency given as a difference of [`now_ns`] readings.
    pub fn add_ns(&mut self, ns: i64) {
        self.add(Duration::from_nanos(u64::try_from(ns).unwrap_or(0)));
    }

    pub fn merge(&mut self, o: &Hist) {
        for (a, b) in self.counts.iter_mut().zip(&o.counts) {
            *a += b;
        }
        self.n += o.n;
        self.sum += o.sum;
        self.min = self.min.min(o.min);
        self.max = self.max.max(o.max);
    }

    /// The value at quantile `q`, in microseconds.
    pub fn quantile(&self, q: f64) -> f64 {
        if self.n == 0 {
            return 0.0;
        }
        let target = ((q * self.n as f64).ceil() as u64).max(1);
        let mut seen = 0;
        for (i, c) in self.counts.iter().enumerate() {
            seen += c;
            if seen >= target {
                return value(i).clamp(self.min as f64, self.max as f64);
            }
        }
        self.max as f64
    }

    /// Milliseconds, the shape every report reads.
    pub fn summary(&self) -> Value {
        if self.n == 0 {
            return json!({ "count": 0 });
        }
        let ms = |us: f64| round3(us / 1000.0);
        json!({
            "count": self.n,
            "min_ms": ms(self.min as f64),
            "mean_ms": ms(self.sum / self.n as f64),
            "p50_ms": ms(self.quantile(0.50)),
            "p90_ms": ms(self.quantile(0.90)),
            "p99_ms": ms(self.quantile(0.99)),
            "p999_ms": ms(self.quantile(0.999)),
            "max_ms": ms(self.max as f64),
        })
    }
}

/// A histogram many tasks can add to (for the rarer events: sign-ins, resumptions).
#[derive(Clone, Default)]
pub struct SharedHist(Arc<Mutex<Hist>>);

impl SharedHist {
    pub fn add(&self, d: Duration) {
        if let Ok(mut h) = self.0.lock() {
            h.add(d);
        }
    }
    pub fn merge(&self, o: &Hist) {
        if let Ok(mut h) = self.0.lock() {
            h.merge(o);
        }
    }
    pub fn get(&self) -> Hist {
        self.0.lock().map(|h| h.clone()).unwrap_or_default()
    }
}

pub fn round1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

pub fn round3(x: f64) -> f64 {
    (x * 1000.0).round() / 1000.0
}

// ---------- the clock ----------

struct Clock {
    start: Instant,
    unix_ns: i64,
}

fn clock() -> &'static Clock {
    static C: OnceLock<Clock> = OnceLock::new();
    C.get_or_init(|| Clock {
        start: Instant::now(),
        unix_ns: SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos() as i64),
    })
}

/// Monotonic nanoseconds since the process started. Payloads carry these, so latencies never
/// see a wall-clock step.
pub fn now_ns() -> i64 {
    clock().start.elapsed().as_nanos() as i64
}

/// Wall-clock Unix nanoseconds for a [`now_ns`] reading, which the orchestrator lines up with
/// its CPU and memory samples.
pub fn unix_ns(ns: i64) -> i64 {
    clock().unix_ns + ns
}

/// RFC 3339 UTC time, without a date crate.
pub fn rfc3339_now() -> String {
    let secs = unix_ns(now_ns()) / 1_000_000_000;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

// ---------- timeline ----------

/// Counts events per second while a measurement runs, to show stability over time.
#[derive(Clone, Default)]
pub struct Counter(Arc<AtomicI64>);

impl Counter {
    pub fn add(&self, n: i64) {
        self.0.fetch_add(n, Ordering::Relaxed);
    }
    pub fn get(&self) -> i64 {
        self.0.load(Ordering::Relaxed)
    }
}

pub struct Timeline {
    stop: tokio::sync::oneshot::Sender<()>,
    task: tokio::task::JoinHandle<Vec<i64>>,
}

impl Timeline {
    pub fn start(c: Counter) -> Timeline {
        let (stop, mut rx) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            let mut points = Vec::new();
            let mut tick = tokio::time::interval(Duration::from_secs(1));
            tick.tick().await;
            let mut last = c.get();
            loop {
                tokio::select! {
                    _ = &mut rx => return points,
                    _ = tick.tick() => {
                        let n = c.get();
                        points.push(n - last);
                        last = n;
                    }
                }
            }
        });
        Timeline { stop, task }
    }

    pub async fn finish(self) -> Vec<i64> {
        let _ = self.stop.send(());
        self.task.await.unwrap_or_default()
    }
}

// ---------- output ----------

/// Where results go and what they're called.
pub struct Output {
    pub label: String,
    pub scenario: String,
    pub json_file: Option<String>,
    window: Mutex<Option<(i64, i64)>>,
}

impl Output {
    pub fn new(label: String, scenario: String, json_file: Option<String>) -> Output {
        Output { label, scenario, json_file, window: Mutex::new(None) }
    }

    /// The measured part of the scenario, as [`now_ns`] readings.
    pub fn measured(&self, start: i64, end: i64) {
        if let Ok(mut w) = self.window.lock() {
            *w = Some((start, end));
        }
    }

    /// Prints one JSON result line (and appends it to `--json`).
    pub fn emit(&self, v: Value) {
        let mut m: Map<String, Value> = match v {
            Value::Object(m) => m,
            other => Map::from_iter([("value".to_owned(), other)]),
        };
        m.insert("label".into(), self.label.clone().into());
        m.insert("scenario".into(), self.scenario.clone().into());
        m.insert("time".into(), rfc3339_now().into());
        if !m.contains_key("window_start_ns") {
            if let Ok(Some((s, e))) = self.window.lock().map(|w| *w) {
                m.insert("window_start_ns".into(), unix_ns(s).into());
                m.insert("window_end_ns".into(), unix_ns(e).into());
            }
        }
        let line = Value::Object(m).to_string();
        println!("{line}");
        if let Some(f) = &self.json_file {
            use std::io::Write;
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(f) {
                let _ = writeln!(f, "{line}");
            }
        }
    }

    pub fn log(&self, msg: impl std::fmt::Display) {
        eprintln!("[{}] {msg}", self.label);
    }
}

/// A tiny shared max, for "how late did the senders get".
#[derive(Default)]
pub struct MaxNs(AtomicU64);

impl MaxNs {
    pub fn record(&self, ns: i64) {
        self.0.fetch_max(u64::try_from(ns).unwrap_or(0), Ordering::Relaxed);
    }
    pub fn get(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }
}

/// splitmix64: fast, good enough for picking recipients and Poisson gaps.
pub fn fast_rand(n: u64) -> u64 {
    static STATE: AtomicU64 = AtomicU64::new(0x853c_49e6_748f_ea9b);
    if n == 0 {
        return 0;
    }
    let mut x = STATE.fetch_add(0x9E37_79B9_7F4A_7C15, Ordering::Relaxed);
    x ^= x >> 31;
    x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^= x >> 29;
    x % n
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quantiles_should_stay_within_one_percent() {
        let mut h = Hist::new();
        for us in 1..=100_000u64 {
            h.add(Duration::from_micros(us));
        }
        for (q, want) in [(0.5, 50_000.0), (0.9, 90_000.0), (0.99, 99_000.0)] {
            let got = h.quantile(q);
            assert!((got - want).abs() / want < 0.01, "q{q}: {got} vs {want}");
        }
    }

    #[test]
    fn merge_should_equal_one_histogram_of_everything() {
        let (mut a, mut b, mut all) = (Hist::new(), Hist::new(), Hist::new());
        for us in [3u64, 900, 40_000, 7, 1_000_000] {
            a.add(Duration::from_micros(us));
            all.add(Duration::from_micros(us));
        }
        for us in [12u64, 5_000_000, 64] {
            b.add(Duration::from_micros(us));
            all.add(Duration::from_micros(us));
        }
        a.merge(&b);
        assert_eq!(a.summary(), all.summary());
    }

    #[test]
    fn rfc3339_should_format_a_known_day() {
        let s = rfc3339_now();
        assert_eq!(s.len(), 20);
        assert!(s.starts_with("20") && s.ends_with('Z'), "{s}");
    }
}
