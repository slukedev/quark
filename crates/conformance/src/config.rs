//! Suite configuration: read from `XMPP_*` environment variables for an
//! external server, or built in code for a server the test binary starts.
//!
//! See the README for the full list. Only `XMPP_DOMAIN` is required.

use std::collections::BTreeSet;
use std::env;
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, bail};
use futures::future::BoxFuture;

use crate::accounts::Account;

/// Creates and removes accounts directly on a server the test binary runs.
pub trait Provision: Send + Sync {
    fn create<'a>(&'a self, account: &'a Account) -> BoxFuture<'a, anyhow::Result<()>>;
    fn delete<'a>(&'a self, account: &'a Account) -> BoxFuture<'a, anyhow::Result<()>>;
}

/// How test accounts are created and removed.
#[derive(Clone)]
pub enum Provisioning {
    /// XEP-0077 in-band registration and cancellation.
    InBand,
    /// Shell commands with `{user}`, `{domain}` and `{password}` placeholders.
    Command { create: String, delete: Option<String> },
    /// Code supplied by the test binary.
    Custom(Arc<dyn Provision>),
}

impl fmt::Debug for Provisioning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Provisioning::InBand => f.write_str("InBand"),
            Provisioning::Command { create, delete } => f.debug_struct("Command").field("create", create).field("delete", delete).finish(),
            Provisioning::Custom(_) => f.write_str("Custom"),
        }
    }
}

impl Provisioning {
    pub fn is_in_band(&self) -> bool {
        matches!(self, Provisioning::InBand)
    }
}

/// Which optional extensions are treated as mandatory. Tests for an optional
/// extension the server does not advertise are skipped unless the extension
/// is required by the profile or named in `XMPP_REQUIRE`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Profile {
    /// RFC 6120, RFC 6121, RFC 7590 and XEP-0030 only.
    Core,
    /// XEP-0479 "IM Server" (core plus vCard, Carbons, group chat, upload).
    Im,
    /// XEP-0479 "Advanced IM Server" plus "Mobile Server".
    Advanced,
}

/// Names for optional areas, used by `XMPP_REQUIRE` and `XMPP_SKIP`.
pub mod area {
    pub const PING: &str = "xep0199";
    pub const VERSION: &str = "xep0092";
    pub const REGISTER: &str = "xep0077";
    pub const VCARD: &str = "xep0054";
    pub const OFFLINE: &str = "xep0160";
    pub const SM: &str = "xep0198";
    pub const CARBONS: &str = "xep0280";
    pub const BLOCKING: &str = "xep0191";
    pub const MAM: &str = "xep0313";
    pub const CSI: &str = "xep0352";
    pub const MUC: &str = "xep0045";
    pub const UPLOAD: &str = "xep0363";
    pub const EXTDISCO: &str = "xep0215";
    pub const COMPONENT: &str = "xep0114";
    pub const DIRECT_TLS: &str = "xep0368";
    pub const ROSTER_VER: &str = "rosterver";
    pub const PRE_APPROVAL: &str = "preapproval";
    pub const SCRAM_PLUS: &str = "scram-plus";
    pub const SCRAM_SHA256: &str = "scram-sha256";
}

impl Profile {
    fn required_areas(self) -> &'static [&'static str] {
        use area::*;
        match self {
            Profile::Core => &[],
            Profile::Im => &[VCARD, CARBONS, MUC, UPLOAD],
            Profile::Advanced => &[VCARD, CARBONS, MUC, UPLOAD, BLOCKING, SM, MAM, CSI, EXTDISCO, DIRECT_TLS],
        }
    }
}

#[derive(Clone, Debug)]
pub struct Config {
    pub domain: String,
    pub host: String,
    pub port: u16,
    pub direct_tls_port: Option<u16>,
    pub ca_file: Option<PathBuf>,
    /// Trusted roots as PEM text, in addition to `ca_file`.
    pub ca_pem: Option<String>,
    pub tls_insecure: bool,
    pub timeout: Duration,
    /// How long a negative test waits to be confident nothing arrives.
    pub silence: Duration,
    pub provisioning: Provisioning,
    pub profile: Profile,
    pub require: BTreeSet<String>,
    pub skip: BTreeSet<String>,
    pub component: Option<ComponentConfig>,
    pub log_traffic: bool,
    /// Skip SHOULD-level checks and test only MUST-level behavior.
    pub only_must: bool,
}

#[derive(Clone, Debug)]
pub struct ComponentConfig {
    pub host: String,
    pub port: u16,
    pub name: String,
    pub secret: String,
}

fn var(name: &str) -> Option<String> {
    env::var(name).ok().map(|v| v.trim().to_owned()).filter(|v| !v.is_empty())
}

fn flag(name: &str) -> bool {
    matches!(var(name).as_deref(), Some("1" | "true" | "yes" | "on"))
}

fn list(name: &str) -> BTreeSet<String> {
    var(name).map(|v| v.split(',').map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()).collect()).unwrap_or_default()
}

fn parse_port(name: &str) -> anyhow::Result<Option<u16>> {
    var(name).map(|v| v.parse().with_context(|| format!("{name} is not a port number"))).transpose()
}

impl Config {
    /// Defaults for a server at `host:port` serving `domain`: core profile,
    /// in-band registration, Web PKI roots.
    pub fn new(domain: &str, host: &str, port: u16) -> Self {
        Self {
            domain: domain.to_ascii_lowercase(),
            host: host.to_owned(),
            port,
            direct_tls_port: None,
            ca_file: None,
            ca_pem: None,
            tls_insecure: false,
            timeout: Duration::from_secs(5),
            silence: Duration::from_millis(750),
            provisioning: Provisioning::InBand,
            profile: Profile::Core,
            require: BTreeSet::new(),
            skip: BTreeSet::new(),
            component: None,
            log_traffic: false,
            only_must: false,
        }
    }

    /// Applies the settings that make sense for any target: timing, logging,
    /// `XMPP_ONLY_MUST`, `XMPP_REQUIRE` and `XMPP_SKIP`.
    pub fn with_env_overrides(mut self) -> anyhow::Result<Self> {
        let ms = |name: &str| -> anyhow::Result<Option<Duration>> {
            var(name).map(|v| v.parse().map(Duration::from_millis)).transpose().with_context(|| format!("{name} must be milliseconds"))
        };
        if let Some(t) = ms("XMPP_TIMEOUT_MS")? {
            self.timeout = t;
        }
        if let Some(t) = ms("XMPP_SILENCE_MS")? {
            self.silence = t;
        }
        self.log_traffic |= flag("XMPP_LOG_TRAFFIC");
        self.only_must |= flag("XMPP_ONLY_MUST");
        self.require.extend(list("XMPP_REQUIRE"));
        self.skip.extend(list("XMPP_SKIP"));
        Ok(self)
    }

    pub fn from_env() -> anyhow::Result<Self> {
        let domain = var("XMPP_DOMAIN")
            .context("XMPP_DOMAIN is not set; the conformance suite needs a running server (see README)")?
            .to_ascii_lowercase();
        let host = var("XMPP_HOST").unwrap_or_else(|| domain.clone());
        let ms = |name: &str, default: u64| -> anyhow::Result<Duration> {
            Ok(Duration::from_millis(
                var(name).map(|v| v.parse()).transpose().with_context(|| format!("{name} must be milliseconds"))?.unwrap_or(default),
            ))
        };
        let provisioning = match var("XMPP_PROVISION").as_deref().unwrap_or("ibr") {
            "ibr" => Provisioning::InBand,
            "command" => Provisioning::Command {
                create: var("XMPP_PROVISION_CREATE_CMD").context("XMPP_PROVISION=command needs XMPP_PROVISION_CREATE_CMD")?,
                delete: var("XMPP_PROVISION_DELETE_CMD"),
            },
            other => bail!("XMPP_PROVISION must be 'ibr' or 'command', got {other:?}"),
        };
        let profile = match var("XMPP_PROFILE").as_deref().unwrap_or("core") {
            "core" => Profile::Core,
            "im" => Profile::Im,
            "advanced" => Profile::Advanced,
            other => bail!("XMPP_PROFILE must be core, im or advanced, got {other:?}"),
        };
        let component = match (var("XMPP_COMPONENT_NAME"), var("XMPP_COMPONENT_SECRET")) {
            (Some(name), Some(secret)) => Some(ComponentConfig {
                host: var("XMPP_COMPONENT_HOST").unwrap_or_else(|| host.clone()),
                port: parse_port("XMPP_COMPONENT_PORT")?.unwrap_or(5347),
                name: name.to_ascii_lowercase(),
                secret,
            }),
            (None, None) => None,
            _ => bail!("set both XMPP_COMPONENT_NAME and XMPP_COMPONENT_SECRET, or neither"),
        };
        Ok(Self {
            port: parse_port("XMPP_PORT")?.unwrap_or(5222),
            direct_tls_port: parse_port("XMPP_DIRECT_TLS_PORT")?,
            ca_file: var("XMPP_CA_FILE").map(PathBuf::from),
            ca_pem: None,
            tls_insecure: flag("XMPP_TLS_INSECURE"),
            timeout: ms("XMPP_TIMEOUT_MS", 5000)?,
            silence: ms("XMPP_SILENCE_MS", 750)?,
            provisioning,
            profile,
            require: list("XMPP_REQUIRE"),
            skip: list("XMPP_SKIP"),
            component,
            log_traffic: flag("XMPP_LOG_TRAFFIC"),
            only_must: flag("XMPP_ONLY_MUST"),
            domain,
            host,
        })
    }

    /// Whether an optional area must be present for the run to pass.
    pub fn is_required(&self, area: &str) -> bool {
        !self.skip.contains(area) && (self.require.contains(area) || self.profile.required_areas().contains(&area))
    }

    pub fn is_skipped(&self, area: &str) -> bool {
        self.skip.contains(area)
    }
}
