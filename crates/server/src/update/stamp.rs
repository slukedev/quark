//! What a build is: its version, and for builds made by CI the commit and its time
//! (crates/server/build.rs). Edge builds share a version with the release before them, so the
//! commit is what tells two of them apart, and the commit time which came later.

use std::sync::OnceLock;

use semver::Version;
use serde::{Deserialize, Serialize};

/// The track a binary was built for. `Dev` is a local build: no CI stamped it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Channel {
    Stable,
    Edge,
    Dev,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Build {
    pub version: Version,
    /// 40 lowercase hex characters.
    pub commit: Option<String>,
    /// The commit's time, seconds since the epoch.
    pub time: Option<i64>,
    pub channel: Channel,
}

impl Build {
    pub fn short(&self) -> Option<&str> {
        self.commit.as_deref().map(|c| &c[..7])
    }

    /// Whether this build is `commit` (a full hash or a prefix of at least 7).
    pub fn is_commit(&self, commit: &str) -> bool {
        commit.len() >= 7 && self.commit.as_deref().is_some_and(|c| c.starts_with(&commit.to_ascii_lowercase()))
    }

    /// One line for logs and messages: `0.3.0`, or `0.3.0 (edge 1a2b3c4)`.
    pub fn label(&self) -> String {
        match (self.channel, self.short()) {
            (Channel::Edge, Some(c)) => format!("{} (edge {c})", self.version),
            (Channel::Dev, Some(c)) => format!("{} (dev {c})", self.version),
            (Channel::Dev, None) => format!("{} (dev)", self.version),
            _ => self.version.to_string(),
        }
    }
}

pub fn valid_commit(c: &str) -> bool {
    c.len() == 40 && c.bytes().all(|b| b.is_ascii_hexdigit())
}

/// This binary's build.
pub fn this() -> &'static Build {
    static THIS: OnceLock<Build> = OnceLock::new();
    THIS.get_or_init(|| {
        let commit = Some(env!("QUARK_COMMIT")).filter(|c| valid_commit(c)).map(str::to_ascii_lowercase);
        Build {
            version: Version::parse(env!("CARGO_PKG_VERSION")).unwrap_or_else(|_| Version::new(0, 0, 0)),
            time: commit.as_ref().and_then(|_| env!("QUARK_COMMIT_TIME").parse().ok()),
            commit,
            channel: match env!("QUARK_BUILD_CHANNEL") {
                "stable" => Channel::Stable,
                "edge" => Channel::Edge,
                _ => Channel::Dev,
            },
        }
    })
}

/// What `quark build-info` prints: one JSON line other binaries (the image's entrypoint, an
/// update's test run) read.
pub fn info_line() -> String {
    let b = this();
    serde_json::json!({
        "version": b.version.to_string(),
        "commit": b.commit,
        "time": b.time,
        "channel": b.channel,
        "target": super::TARGET,
    })
    .to_string()
}

/// Reads another binary's `quark build-info`.
pub fn parse_info(text: &str) -> Option<Build> {
    #[derive(Deserialize)]
    struct Line {
        version: String,
        commit: Option<String>,
        time: Option<i64>,
        channel: Channel,
    }
    let l: Line = serde_json::from_str(text.trim()).ok()?;
    let commit = l.commit.filter(|c| valid_commit(c)).map(|c| c.to_ascii_lowercase());
    Some(Build { version: Version::parse(&l.version).ok()?, time: commit.as_ref().and(l.time), commit, channel: l.channel })
}

/// Whether `candidate` is newer than `current`. Never true for an older version, or for the
/// same commit. With the same version, the later commit wins; a build that doesn't know its
/// commit (a local build) counts as older than any CI build of its version, and a release
/// without commit details (from the releases list) as no newer than the same version.
pub fn newer(candidate: &Build, current: &Build) -> bool {
    if candidate.version < current.version {
        return false;
    }
    if let (Some(a), Some(b)) = (&candidate.commit, &current.commit) {
        if a == b {
            return false;
        }
    }
    if candidate.version > current.version {
        return true;
    }
    match (candidate.time, current.time) {
        (Some(a), Some(b)) => a > b,
        (Some(_), None) => current.commit.is_none(),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b(v: &str, commit: Option<char>, time: Option<i64>, channel: Channel) -> Build {
        Build { version: Version::parse(v).unwrap(), commit: commit.map(|c| c.to_string().repeat(40)), time, channel }
    }

    #[test]
    fn versions_and_commits_compare_without_ever_going_back() {
        let edge = |v, c, t| b(v, Some(c), Some(t), Channel::Edge);
        let stable = |v| b(v, None, None, Channel::Stable);
        assert!(newer(&edge("0.3.0", 'b', 200), &edge("0.3.0", 'a', 100)), "a later commit of the same version");
        assert!(!newer(&edge("0.3.0", 'a', 100), &edge("0.3.0", 'b', 200)), "an earlier commit is a downgrade");
        assert!(!newer(&edge("0.3.0", 'a', 300), &edge("0.3.0", 'a', 100)), "the same commit is never an update");
        assert!(!newer(&edge("0.2.9", 'b', 900), &edge("0.3.0", 'a', 100)), "an older version, whatever its date");
        assert!(newer(&edge("0.4.0", 'b', 50), &edge("0.3.0", 'a', 100)), "a newer version, even with a skewed clock");
        assert!(newer(&stable("0.3.1"), &edge("0.3.0", 'a', 100)));
        assert!(!newer(&stable("0.3.0"), &edge("0.3.0", 'a', 100)), "switching tracks doesn't go back to the release");
        assert!(!newer(&stable("0.3.0"), &stable("0.3.0")));
        assert!(newer(&edge("0.3.0", 'a', 100), &b("0.3.0", None, None, Channel::Dev)), "a local build gives way to CI");
        assert!(!newer(&edge("0.2.0", 'a', 100), &b("0.3.0", None, None, Channel::Dev)));
        assert!(newer(&edge("0.3.0", 'a', 100), &b("0.3.0-rc.1", None, None, Channel::Dev)), "a final version beats its candidates");
    }

    #[test]
    fn build_info_round_trips_and_rejects_odd_commits() {
        let line = info_line();
        assert_eq!(parse_info(&line).as_ref(), Some(this()));
        let odd = r#"{"version":"1.0.0","commit":"../../etc","time":5,"channel":"edge"}"#;
        let p = parse_info(odd).unwrap();
        assert_eq!((p.commit, p.time), (None, None), "no commit, so no time either");
        assert!(parse_info("quark 1.0.0").is_none());
        let full = format!(r#"{{"version":"1.0.0","commit":"{}","time":5,"channel":"stable"}}"#, "AB".repeat(20));
        let p = parse_info(&full).unwrap();
        assert_eq!(p.commit.as_deref(), Some("ab".repeat(20).as_str()));
        assert!(p.is_commit("abababa") && p.is_commit(&"AB".repeat(20)) && !p.is_commit("abab"));
        assert_eq!(p.label(), "1.0.0");
    }
}
