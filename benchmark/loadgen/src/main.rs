//! xmppbench: the load generator behind Quark's comparison with ejabberd and Prosody.
//!
//! Every client signs in the way a chat app does (TCP, STARTTLS, TLS 1.3, SASL, bind, initial
//! presence) and every measurement is checked: lost or late stanzas are counted, not ignored.
//! Each scenario prints one JSON line per result. See benchmark/METHOD.md.

mod client;
mod framer;
mod scenarios;
mod scram;
mod signin;
mod stats;
mod sweep;

use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use clap::{ArgAction, Parser};

use crate::client::Options;
use crate::stats::Output;

fn parse_duration(s: &str) -> Result<Duration, String> {
    let s = s.trim();
    let (num, unit) = s.split_at(s.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(s.len()));
    let v: f64 = num.parse().map_err(|_| format!("bad duration {s:?}"))?;
    let secs = match unit {
        "ms" => v / 1000.0,
        "s" | "" => v,
        "m" => v * 60.0,
        _ => return Err(format!("bad duration unit in {s:?} (use ms, s or m)")),
    };
    Ok(Duration::from_secs_f64(secs))
}

#[derive(Parser, Debug, Clone)]
#[command(version, about = "XMPP load generator for comparing servers")]
pub struct Args {
    /// Server host:port (the STARTTLS port).
    #[arg(long, default_value = "127.0.0.1:5222")]
    pub addr: String,
    #[arg(long, default_value = "localhost")]
    pub domain: String,
    /// Users are <prefix><n>@<domain>.
    #[arg(long, default_value = "bench")]
    pub prefix: String,
    #[arg(long, default_value = "benchpass")]
    pub password: String,
    /// auto (strongest SCRAM offered) | PLAIN | SCRAM-SHA-1 | SCRAM-SHA-256 | SCRAM-SHA-512
    #[arg(long, default_value = "auto")]
    pub mech: String,
    /// STARTTLS (false: plaintext, for diagnosis only).
    #[arg(long, default_value_t = true, action = ArgAction::Set)]
    pub tls: bool,
    /// Network timeout for a sign-in.
    #[arg(long, default_value = "30s", value_parser = parse_duration)]
    pub timeout: Duration,
    /// Name for this run in the JSON output.
    #[arg(long, default_value = "")]
    pub label: String,
    /// Also append JSON result lines to this file.
    #[arg(long)]
    pub json: Option<String>,
    /// login | pingpong | rate | muc | presence | presence-setup | mam | offline | iq | resume | idle | mixed
    #[arg(long, default_value = "login")]
    pub scenario: String,

    /// First user number.
    #[arg(long, default_value_t = 1)]
    pub first: usize,
    /// login, idle, mixed, resume, iq, presence: number of clients.
    #[arg(long, default_value_t = 1000)]
    pub users: usize,
    /// Sign-ins running at once.
    #[arg(long, default_value_t = 50)]
    pub concurrency: usize,

    /// pingpong, rate: sender/receiver pairs.
    #[arg(long, default_value_t = 10)]
    pub pairs: usize,
    /// pingpong, iq: requests in flight per client.
    #[arg(long, default_value_t = 1)]
    pub window: usize,
    #[arg(long, default_value = "20s", value_parser = parse_duration)]
    pub duration: Duration,
    /// Traffic before measuring starts.
    #[arg(long, default_value = "3s", value_parser = parse_duration)]
    pub warmup: Duration,
    /// Message body size in bytes.
    #[arg(long, default_value_t = 100)]
    pub body: usize,

    /// rate, muc, presence: offered rates to step through, per second, comma separated.
    #[arg(long, value_delimiter = ',')]
    pub rates: Vec<f64>,
    /// rate, muc, presence: measured time per step.
    #[arg(long, default_value = "10s", value_parser = parse_duration)]
    pub step: Duration,
    /// rate, muc, presence: a step passes when p99 is under this many ms and nothing is lost.
    #[arg(long, default_value_t = 100.0)]
    pub slo: f64,

    #[arg(long, default_value_t = 10)]
    pub rooms: usize,
    #[arg(long, default_value_t = 20)]
    pub members: usize,
    #[arg(long, default_value = "")]
    pub muc_domain: String,

    /// presence: contacts per user (users form groups of contacts+1).
    #[arg(long, default_value_t = 20)]
    pub contacts: usize,

    /// mam: messages in each querier's archive.
    #[arg(long, default_value_t = 1000)]
    pub archive: usize,
    /// mam, offline: clients querying or receiving.
    #[arg(long, default_value_t = 20)]
    pub queriers: usize,
    /// mam: messages per page.
    #[arg(long, default_value_t = 50)]
    pub page: usize,
    /// mam: top archives up to --archive: auto (when the server reports a count) | always | never
    #[arg(long, default_value = "auto")]
    pub fill: String,
    /// offline: messages waiting for each receiver.
    #[arg(long, default_value_t = 50)]
    pub offline: usize,
    /// offline, resume: rounds.
    #[arg(long, default_value_t = 3)]
    pub rounds: usize,

    /// mixed: chat messages per second across all users.
    #[arg(long, default_value_t = 200.0)]
    pub rate: f64,
    /// mixed: pings per second across all users.
    #[arg(long, default_value_t = 50.0)]
    pub iq_rate: f64,
}

/// Everything a scenario needs.
pub struct Ctx {
    pub a: Args,
    pub out: Output,
    pub opts: Options,
}

impl Ctx {
    pub fn user(&self, n: usize) -> String {
        format!("{}{n}", self.a.prefix)
    }
    pub fn jid(&self, n: usize) -> String {
        format!("{}{n}@{}", self.a.prefix, self.a.domain)
    }
}

fn main() -> Result<()> {
    let a = Args::parse();
    let opts = Options {
        addr: a.addr.clone(),
        domain: a.domain.clone(),
        password: a.password.clone(),
        mech: a.mech.clone(),
        resource: "bench".into(),
        tls: a.tls,
        sm: false,
        presence: true,
        timeout: a.timeout,
        tap: None,
        tls_config: client::tls_config()?,
    };
    let out = Output::new(a.label.clone(), a.scenario.clone(), a.json.clone());
    let ctx = Arc::new(Ctx { a, out, opts });
    // One worker per CPU the process may use (taskset limits it).
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    rt.block_on(Box::pin(scenarios::run(ctx)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_should_parse_go_style() {
        assert_eq!(parse_duration("15s"), Ok(Duration::from_secs(15)));
        assert_eq!(parse_duration("500ms"), Ok(Duration::from_millis(500)));
        assert_eq!(parse_duration("2m"), Ok(Duration::from_secs(120)));
        assert_eq!(parse_duration("0s"), Ok(Duration::ZERO));
        assert!(parse_duration("3h").is_err());
    }

    #[test]
    fn the_command_line_should_parse() {
        Args::command_line_is_valid();
    }

    impl Args {
        fn command_line_is_valid() {
            use clap::CommandFactory;
            Args::command().debug_assert();
        }
    }
}
