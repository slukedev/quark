//! Per-domain chat settings, the same shape as Gluon's `ChatSettings`. Stored in the database and
//! applied live: every part of the server reads them through [`crate::server::Host::settings`].

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SignUp {
    /// Only admins make accounts.
    Closed,
    /// People with an invite link (XEP-0401) can make one.
    Invite,
    /// Anyone can register in-band (XEP-0077).
    Open,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum History {
    #[serde(rename = "off")]
    Off,
    #[serde(rename = "1w")]
    Week,
    #[serde(rename = "1m")]
    Month,
    #[serde(rename = "3m")]
    Quarter,
    #[serde(rename = "1y")]
    Year,
    #[serde(rename = "never")]
    Forever,
}

impl History {
    /// How long archived messages are kept, in milliseconds; None keeps them for good.
    pub fn keep_ms(self) -> Option<i64> {
        const DAY: i64 = 86_400_000;
        match self {
            History::Off => Some(0),
            History::Week => Some(7 * DAY),
            History::Month => Some(31 * DAY),
            History::Quarter => Some(92 * DAY),
            History::Year => Some(366 * DAY),
            History::Forever => None,
        }
    }
    pub fn on(self) -> bool {
        self != History::Off
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WhoCreates {
    Everyone,
    Admins,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Groups {
    pub on: bool,
    pub host: String,
    pub who_creates: WhoCreates,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Files {
    pub on: bool,
    pub host: String,
    pub max_mb: u32,
    pub keep_days: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Calls {
    pub on: bool,
    pub host: String,
}

/// The push app server (XEP-0357) on its own subdomain: phones register with it, and servers
/// publish to it to wake them through the gateway in the config file (`[push_gateway]`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct PushServer {
    pub on: bool,
    /// Empty until filled in with `push.<domain>` ([`Settings::validate`]).
    pub host: String,
    /// Accounts on other servers may register their devices too, not only this domain's.
    pub federated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Settings {
    pub sign_up: SignUp,
    pub history: History,
    pub groups: Groups,
    pub files: Files,
    /// Push notifications (XEP-0357).
    pub push: bool,
    /// Server-to-server links.
    pub federation: bool,
    /// WebSocket (RFC 7395) and BOSH (XEP-0206).
    pub web: bool,
    pub calls: Calls,
    /// Off unless turned on; settings saved before it existed read as off.
    #[serde(default)]
    pub push_server: PushServer,
    /// A message every new account gets.
    pub welcome: Option<String>,
    /// The admin contact (XEP-0157), a bare JID.
    pub contact: Option<String>,
}

impl Settings {
    pub fn defaults(domain: &str) -> Settings {
        Settings {
            sign_up: SignUp::Invite,
            history: History::Quarter,
            groups: Groups { on: true, host: format!("rooms.{domain}"), who_creates: WhoCreates::Everyone },
            files: Files { on: true, host: format!("upload.{domain}"), max_mb: 100, keep_days: 30 },
            push: true,
            federation: true,
            web: true,
            calls: Calls { on: true, host: domain.to_string() },
            push_server: PushServer { on: false, host: format!("push.{domain}"), federated: false },
            welcome: None,
            contact: None,
        }
    }

    /// Checks values that serde can't (component hosts, sizes, the contact address) and stores
    /// the component hosts in their normalized form, since that's the form stanzas are routed by
    /// (`Rooms.Example.com` would otherwise never match a `to`).
    pub fn validate(&mut self, domain: &str) -> Result<(), String> {
        self.fill_in(domain);
        self.normalize_hosts()?;
        for (what, h) in [("group chats", &self.groups.host), ("files", &self.files.host), ("push server", &self.push_server.host)] {
            if h == domain {
                return Err(format!("The {what} address must differ from {domain}, e.g. rooms.{domain}."));
            }
        }
        let on = self.component_hosts();
        for (i, (what, h)) in on.iter().enumerate() {
            if let Some((other, _)) = on[i + 1..].iter().find(|(_, o)| o == h) {
                return Err(format!("The {what} and the {other} need different addresses."));
            }
        }
        if self.files.max_mb == 0 || self.files.max_mb > 10_240 {
            return Err("The file size limit must be between 1 MB and 10 GB.".into());
        }
        if self.files.keep_days > 36_500 {
            return Err("Files can be kept for at most 100 years.".into());
        }
        if let Some(c) = &self.contact {
            let j =
                quark_core::Jid::parse(c.trim_start_matches("xmpp:")).map_err(|_| format!("The contact \"{c}\" isn't a chat address."))?;
            if j.node().is_none() {
                return Err(format!("The contact \"{c}\" needs a name before the @."));
            }
        }
        if let Some(w) = &self.welcome {
            if w.len() > 4096 {
                return Err("The welcome message is too long (4 KB at most).".into());
            }
        }
        Ok(())
    }

    /// Fills in what settings saved by an older version leave out.
    pub fn fill_in(&mut self, domain: &str) {
        if self.push_server.host.is_empty() {
            self.push_server.host = format!("push.{domain}");
        }
    }

    /// The subdomains of the components that are on, with what each is for.
    pub fn component_hosts(&self) -> Vec<(&'static str, &str)> {
        [
            ("group chats", self.groups.on, &self.groups.host),
            ("files", self.files.on, &self.files.host),
            ("push server", self.push_server.on, &self.push_server.host),
        ]
        .into_iter()
        .filter(|(_, on, _)| *on)
        .map(|(what, _, h)| (what, h.as_str()))
        .collect()
    }

    /// Puts the component hosts in normalized form (RFC 7622 §3.2: lowercase, prepared).
    pub fn normalize_hosts(&mut self) -> Result<(), String> {
        for (what, h) in
            [("group chats", &mut self.groups.host), ("files", &mut self.files.host), ("push server", &mut self.push_server.host)]
        {
            let j = quark_core::Jid::domain_jid(h).map_err(|_| format!("The {what} address \"{h}\" isn't a valid domain."))?;
            *h = j.domain().to_string();
        }
        Ok(())
    }

    /// Fills in fields left out of a partial settings object.
    pub fn merged(mut self, p: &PartialSettings) -> Settings {
        if let Some(v) = p.sign_up {
            self.sign_up = v;
        }
        if let Some(v) = p.history {
            self.history = v;
        }
        if let Some(v) = &p.groups {
            self.groups = v.clone();
        }
        if let Some(v) = &p.files {
            self.files = v.clone();
        }
        if let Some(v) = p.push {
            self.push = v;
        }
        if let Some(v) = p.federation {
            self.federation = v;
        }
        if let Some(v) = p.web {
            self.web = v;
        }
        if let Some(v) = &p.calls {
            self.calls = v.clone();
        }
        if let Some(v) = &p.push_server {
            self.push_server = v.clone();
        }
        if let Some(v) = &p.welcome {
            self.welcome = Some(v.clone()).filter(|s| !s.is_empty());
        }
        if let Some(v) = &p.contact {
            self.contact = Some(v.clone()).filter(|s| !s.is_empty());
        }
        self
    }
}

/// Settings in the config file: any subset, in snake_case or camelCase.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PartialSettings {
    #[serde(default, alias = "signUp")]
    pub sign_up: Option<SignUp>,
    #[serde(default)]
    pub history: Option<History>,
    #[serde(default)]
    pub groups: Option<Groups>,
    #[serde(default)]
    pub files: Option<Files>,
    #[serde(default)]
    pub push: Option<bool>,
    #[serde(default)]
    pub federation: Option<bool>,
    #[serde(default)]
    pub web: Option<bool>,
    #[serde(default)]
    pub calls: Option<Calls>,
    #[serde(default, alias = "pushServer")]
    pub push_server: Option<PushServer>,
    #[serde(default)]
    pub welcome: Option<String>,
    #[serde(default)]
    pub contact: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gluon_shape_round_trips() {
        let json = r#"{"signUp":"invite","history":"3m","groups":{"on":true,"host":"rooms.a.test","whoCreates":"everyone"},
            "files":{"on":true,"host":"upload.a.test","maxMb":100,"keepDays":30},"push":true,"federation":true,"web":false,
            "calls":{"on":false,"host":"a.test"},"welcome":null,"contact":null}"#;
        let s: Settings = serde_json::from_str(json).unwrap();
        assert_eq!(s.history, History::Quarter);
        let back: serde_json::Value = serde_json::to_value(&s).unwrap();
        assert_eq!(back["groups"]["whoCreates"], "everyone");
        assert_eq!(back["files"]["maxMb"], 100);
    }

    #[test]
    fn validate_refuses_same_host() {
        let mut s = Settings::defaults("a.test");
        s.groups.host = "a.test".into();
        assert!(s.validate("a.test").is_err());
        let mut s = Settings::defaults("a.test");
        s.groups.host = "A.Test".into();
        assert!(s.validate("a.test").is_err(), "the same domain in other letters");
    }

    #[test]
    fn validate_stores_normalized_hosts() {
        let mut s = Settings::defaults("a.test");
        s.groups.host = "Rooms.A.Test".into();
        s.files.host = "UPLOAD.a.test".into();
        s.validate("a.test").unwrap();
        assert_eq!(s.groups.host, "rooms.a.test");
        assert_eq!(s.files.host, "upload.a.test");
        s.files.host = "Rooms.a.test".into();
        assert!(s.validate("a.test").is_err(), "the same host in other letters");
    }

    #[test]
    fn the_push_server_is_off_and_filled_in_for_settings_saved_without_it() {
        let json = r#"{"signUp":"invite","history":"3m","groups":{"on":true,"host":"rooms.a.test","whoCreates":"everyone"},
            "files":{"on":true,"host":"upload.a.test","maxMb":100,"keepDays":30},"push":true,"federation":true,"web":false,
            "calls":{"on":false,"host":"a.test"},"welcome":null,"contact":null}"#;
        let mut s: Settings = serde_json::from_str(json).unwrap();
        assert!(!s.push_server.on);
        s.validate("a.test").unwrap();
        assert_eq!(s.push_server.host, "push.a.test");
        assert_eq!(Settings::defaults("a.test").push_server.host, "push.a.test");

        s.push_server = PushServer { on: true, host: "Upload.A.test".into(), federated: false };
        assert!(s.validate("a.test").is_err(), "the push server can't share the files address");
        s.files.on = false;
        s.validate("a.test").unwrap();
        assert_eq!(s.push_server.host, "upload.a.test");
    }

    #[test]
    fn merged_overrides_given_fields_only() {
        let p = PartialSettings { sign_up: Some(SignUp::Open), ..Default::default() };
        let s = Settings::defaults("a.test").merged(&p);
        assert_eq!(s.sign_up, SignUp::Open);
        assert_eq!(s.history, History::Quarter);
    }
}
