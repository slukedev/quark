//! Reading releases from GitHub: tagged releases for the stable track, and the rolling `edge`
//! pre-release (.github/workflows/edge.yml) for the edge track. Answers are kept with their
//! ETag, so asking again costs GitHub's rate limit nothing when nothing changed.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use semver::Version;
use serde::{Deserialize, Serialize};

use super::stamp::{self, Build, Channel};
use super::UpdateError;

pub(super) const API_TIMEOUT: Duration = Duration::from_secs(20);
const API_MAX: u64 = 4 << 20;
const NOTES_MAX: usize = 20_000;
/// The rolling pre-release CI publishes every commit on main to.
pub const EDGE_TAG: &str = "edge";
/// Commits listed between the running build and the edge build.
pub const COMMITS_MAX: usize = 20;
/// Where GitHub serves release downloads from, after redirects.
const GITHUB_HOSTS: &[&str] =
    &["github.com", "api.github.com", "objects.githubusercontent.com", "release-assets.githubusercontent.com", "codeload.github.com"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asset {
    pub name: String,
    pub url: String,
    pub size: u64,
}

/// A build Quark could update to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub tag: String,
    pub build: Build,
    pub notes: Option<String>,
    pub url: Option<String>,
    pub published: Option<i64>,
    pub assets: Vec<Asset>,
    /// The archive and checksum names for each target, when they don't follow the tag
    /// (edge builds name theirs after the commit).
    pub archives: Option<HashMap<String, String>>,
    pub sums: String,
}

impl Release {
    pub fn version(&self) -> &Version {
        &self.build.version
    }

    pub fn archive_name(&self, target: &str) -> Option<String> {
        match &self.archives {
            Some(m) => m.get(target).cloned(),
            None => Some(archive_name(&self.tag, target)),
        }
    }

    pub fn asset(&self, name: &str) -> Option<&Asset> {
        self.assets.iter().find(|a| a.name == name)
    }

    /// Why this release can't be installed on `target`, if it can't.
    pub fn missing(&self, target: &str) -> Option<String> {
        match self.archive_name(target) {
            Some(n) if self.asset(&n).is_some() => {}
            _ => return Some(format!("This build has nothing for {target} yet.")),
        }
        self.asset(&self.sums).is_none().then(|| "This build has no checksums, so it can't be checked.".to_string())
    }
}

/// The archive name for `tag` and `target` (.github/workflows/build.yml).
pub fn archive_name(tag: &str, target: &str) -> String {
    format!("quark-{tag}-{target}.tar.gz")
}

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    html_url: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

fn assets(list: Vec<GhAsset>) -> Vec<Asset> {
    list.into_iter().map(|a| Asset { name: a.name, url: a.browser_download_url, size: a.size }).collect()
}

fn https(u: Option<String>) -> Option<String> {
    u.filter(|u| u.starts_with("https://"))
}

/// The stable releases in a GitHub API answer: tagged versions that aren't drafts or
/// pre-releases. The `edge` pre-release and tags that aren't versions are left out.
pub fn parse_releases(json: &[u8]) -> Result<Vec<Release>, UpdateError> {
    let list: Vec<GhRelease> = serde_json::from_slice(json).map_err(|e| UpdateError::Network(format!("unexpected answer ({e})")))?;
    Ok(list
        .into_iter()
        .filter(|r| !r.draft && !r.prerelease && r.tag_name != EDGE_TAG)
        .filter_map(|r| {
            let version = Version::parse(r.tag_name.trim().trim_start_matches('v')).ok().filter(|v| v.pre.is_empty())?;
            Some(Release {
                build: Build { version, commit: None, time: None, channel: Channel::Stable },
                tag: r.tag_name,
                notes: r.body.map(|b| b.chars().take(NOTES_MAX).collect()),
                url: https(r.html_url),
                published: r.published_at.as_deref().and_then(parse_rfc3339),
                assets: assets(r.assets),
                archives: None,
                sums: "SHA256SUMS".into(),
            })
        })
        .collect())
}

/// The newest stable release, if any.
pub fn newest(releases: &[Release]) -> Option<&Release> {
    releases.iter().max_by(|a, b| a.version().cmp(b.version()))
}

/// What edge.yml writes into the edge release's notes, inside an HTML comment so the page
/// doesn't show it. Replacing the notes is one request, so a reader sees one build or the
/// next, never half of each.
#[derive(Debug, Deserialize)]
struct Manifest {
    commit: String,
    version: String,
    time: i64,
    archives: HashMap<String, String>,
    sums: String,
}

const MARK: &str = "<!-- quark-edge ";

fn safe_name(n: &str) -> bool {
    !n.is_empty() && n.len() <= 200 && n.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

/// The edge build in the `edge` release's API answer.
pub fn parse_edge(json: &[u8]) -> Result<Release, UpdateError> {
    let r: GhRelease = serde_json::from_slice(json).map_err(|e| UpdateError::Network(format!("unexpected answer ({e})")))?;
    let body = r.body.unwrap_or_default();
    let bad = || UpdateError::Network("the edge release doesn't describe its build".into());
    let start = body.find(MARK).ok_or_else(bad)? + MARK.len();
    let end = body[start..].find("-->").ok_or_else(bad)? + start;
    let m: Manifest = serde_json::from_str(body[start..end].trim()).map_err(|_| bad())?;
    let version = Version::parse(&m.version).map_err(|_| bad())?;
    if !stamp::valid_commit(&m.commit) || m.time <= 0 || !safe_name(&m.sums) || !m.archives.values().all(|n| safe_name(n)) {
        return Err(bad());
    }
    let commit = m.commit.to_ascii_lowercase();
    Ok(Release {
        tag: r.tag_name,
        notes: None,
        url: https(r.html_url),
        published: r.published_at.as_deref().and_then(parse_rfc3339),
        assets: assets(r.assets),
        archives: Some(m.archives),
        sums: m.sums,
        build: Build { version, commit: Some(commit), time: Some(m.time), channel: Channel::Edge },
    })
}

/// One commit between the running build and the edge build.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Commit {
    pub sha: String,
    pub title: String,
    pub url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Comparison {
    /// Newest first, at most [`COMMITS_MAX`].
    pub commits: Vec<Commit>,
    pub total: u32,
    pub url: Option<String>,
}

/// GitHub's compare answer, as the commit list the dashboard shows.
pub fn parse_compare(json: &[u8]) -> Option<Comparison> {
    #[derive(Deserialize)]
    struct C {
        #[serde(default)]
        html_url: Option<String>,
        #[serde(default)]
        total_commits: u32,
        #[serde(default)]
        commits: Vec<GhCommit>,
    }
    #[derive(Deserialize)]
    struct GhCommit {
        sha: String,
        #[serde(default)]
        html_url: Option<String>,
        commit: Inner,
    }
    #[derive(Deserialize)]
    struct Inner {
        message: String,
    }
    let c: C = serde_json::from_slice(json).ok()?;
    let commits = c
        .commits
        .into_iter()
        .rev()
        .filter(|x| stamp::valid_commit(&x.sha))
        .take(COMMITS_MAX)
        .map(|x| Commit {
            title: x.commit.message.lines().next().unwrap_or_default().trim().chars().take(140).collect(),
            sha: x.sha.to_ascii_lowercase(),
            url: https(x.html_url),
        })
        .collect();
    Some(Comparison { commits, total: c.total_commits, url: https(c.html_url) })
}

/// `2026-01-31T12:00:00Z` (what GitHub sends) as ms since the epoch.
pub fn parse_rfc3339(s: &str) -> Option<i64> {
    let s = s.trim().strip_suffix('Z')?;
    let (date, time) = s.split_once('T')?;
    let mut d = date.split('-').map(str::parse::<i64>);
    let (y, m, day) = (d.next()?.ok()?, d.next()?.ok()?, d.next()?.ok()?);
    let time = time.split('.').next()?;
    let mut t = time.split(':').map(str::parse::<i64>);
    let (hh, mm, ss) = (t.next()?.ok()?, t.next()?.ok()?, t.next()?.ok()?);
    if !(1..=12).contains(&m) || !(1..=31).contains(&day) || hh > 23 || mm > 59 || ss > 60 {
        return None;
    }
    // Days from civil (Howard Hinnant's algorithm).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(((days * 86_400) + hh * 3600 + mm * 60 + ss) * 1000)
}

fn host_of(url: &str) -> Option<String> {
    reqwest::Url::parse(url).ok()?.host_str().map(str::to_ascii_lowercase)
}

/// Whether a download may come from `url`: GitHub, or the host `releases_url` names (a mirror
/// or a test server), over HTTPS unless that host is loopback.
pub fn allowed_url(url: &str, releases_url: &str) -> bool {
    let Ok(u) = reqwest::Url::parse(url) else { return false };
    let Some(host) = u.host_str().map(str::to_ascii_lowercase) else { return false };
    let own = host_of(releases_url);
    let loopback = own.as_deref() == Some("127.0.0.1") && host == "127.0.0.1";
    (u.scheme() == "https" || (loopback && u.scheme() == "http"))
        && (GITHUB_HOSTS.contains(&host.as_str()) || own.as_deref() == Some(&host))
}

/// One HTTPS client for every update request: rustls, no cookies, redirects only to GitHub's
/// download hosts (or the configured releases host).
pub fn client(releases_url: &str) -> Result<reqwest::Client, UpdateError> {
    let local = releases_url.starts_with("http://127.0.0.1");
    let base = releases_url.to_string();
    reqwest::Client::builder()
        .user_agent(concat!("quark/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(60))
        .https_only(!local)
        .redirect(reqwest::redirect::Policy::custom(move |a| {
            if a.previous().len() >= 5 {
                a.error("too many redirects")
            } else if allowed_url(a.url().as_str(), &base) {
                a.follow()
            } else {
                a.error("a redirect to a host that isn't GitHub's")
            }
        }))
        .build()
        .map_err(super::failed)
}

/// An error with its causes ("error sending request: ... invalid peer certificate").
pub fn chain(e: &dyn std::error::Error) -> String {
    let mut out = e.to_string();
    let mut cur = e.source();
    while let Some(c) = cur {
        out.push_str(": ");
        out.push_str(&c.to_string());
        cur = c.source();
    }
    out
}

/// Answers kept with their ETags, and when GitHub said to stop asking for a while.
#[derive(Default)]
pub struct Cache {
    etags: Mutex<HashMap<String, (String, Vec<u8>)>>,
    until: Mutex<Option<Instant>>,
}

const KEEP_ANSWERS: usize = 16;

impl Cache {
    /// Why not to ask GitHub now, if it asked us to wait.
    pub fn waiting(&self) -> Option<Duration> {
        let until = (*self.until.lock())?;
        until.checked_duration_since(Instant::now()).filter(|d| !d.is_zero())
    }

    /// GETs a JSON API answer, sending the ETag of the answer kept for it, if any.
    pub async fn get_json(&self, c: &reqwest::Client, url: &str) -> Result<Vec<u8>, UpdateError> {
        if let Some(d) = self.waiting() {
            return Err(UpdateError::Network(format!("GitHub asked to wait; trying again in {} minutes", d.as_secs().div_ceil(60))));
        }
        let kept = self.etags.lock().get(url).cloned();
        let mut req = c.get(url).header(reqwest::header::ACCEPT, "application/vnd.github+json").timeout(API_TIMEOUT);
        if let Some((etag, _)) = &kept {
            req = req.header(reqwest::header::IF_NONE_MATCH, etag);
        }
        let r = req.send().await.map_err(|e| UpdateError::Network(chain(&e.without_url())))?;
        let status = r.status();
        if status == reqwest::StatusCode::NOT_MODIFIED {
            if let Some((_, body)) = kept {
                return Ok(body);
            }
        }
        if status == reqwest::StatusCode::TOO_MANY_REQUESTS
            || (status == reqwest::StatusCode::FORBIDDEN && r.headers().get("x-ratelimit-remaining").is_some_and(|v| v == "0"))
        {
            let wait = rate_limit_wait(r.headers());
            *self.until.lock() = Some(Instant::now() + wait);
            return Err(UpdateError::Network(format!(
                "GitHub's rate limit was reached; trying again in {} minutes",
                wait.as_secs().div_ceil(60)
            )));
        }
        if status == reqwest::StatusCode::NOT_FOUND {
            return Err(UpdateError::NotFound);
        }
        if !status.is_success() {
            return Err(UpdateError::Network(format!("GitHub answered {status}")));
        }
        let etag = r.headers().get(reqwest::header::ETAG).and_then(|v| v.to_str().ok()).map(str::to_string);
        let body = read_limited(r, API_MAX).await?;
        if let Some(etag) = etag {
            let mut m = self.etags.lock();
            if m.len() >= KEEP_ANSWERS && !m.contains_key(url) {
                m.clear();
            }
            m.insert(url.to_string(), (etag, body.clone()));
        }
        Ok(body)
    }
}

/// How long GitHub wants us to wait. `x-ratelimit-reset` is a time on GitHub's clock, so it
/// is measured against GitHub's own `Date`, not ours: a server with a wrong clock waits right.
fn rate_limit_wait(h: &reqwest::header::HeaderMap) -> Duration {
    let num = |k: &str| h.get(k).and_then(|v| v.to_str().ok()).and_then(|v| v.trim().parse::<u64>().ok());
    let secs = num("retry-after").or_else(|| {
        let reset = num("x-ratelimit-reset")?;
        let now = h.get(reqwest::header::DATE).and_then(|v| v.to_str().ok()).and_then(|d| httpdate::parse_http_date(d).ok())?;
        let now = now.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
        Some(reset.saturating_sub(now))
    });
    Duration::from_secs(secs.unwrap_or(15 * 60).clamp(60, 3600))
}

/// A response body, refusing anything bigger than `max`.
pub async fn read_limited(mut r: reqwest::Response, max: u64) -> Result<Vec<u8>, UpdateError> {
    if r.content_length().is_some_and(|n| n > max) {
        return Err(UpdateError::Refused(format!("The download is larger than {} MB.", (max >> 20).max(1))));
    }
    let mut buf = Vec::new();
    while let Some(chunk) = r.chunk().await.map_err(|e| UpdateError::Network(chain(&e)))? {
        if buf.len() as u64 + chunk.len() as u64 > max {
            return Err(UpdateError::Refused(format!("The download is larger than {} MB.", (max >> 20).max(1))));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stable_releases_leave_out_drafts_prereleases_and_edge() {
        let json = br#"[
            {"tag_name":"v0.3.0","draft":false,"prerelease":false,"html_url":"https://github.com/slukedev/quark/releases/tag/v0.3.0",
             "body":"Notes","published_at":"2026-03-01T12:30:00Z",
             "assets":[{"name":"SHA256SUMS","browser_download_url":"https://x.test/s","size":10}]},
            {"tag_name":"v0.4.0","draft":true,"prerelease":false},
            {"tag_name":"edge","draft":false,"prerelease":true},
            {"tag_name":"v0.5.0-rc.1","draft":false,"prerelease":true},
            {"tag_name":"0.3.1-beta.2","draft":false,"prerelease":false},
            {"tag_name":"v0.2.9","draft":false,"prerelease":false,"html_url":"javascript:alert(1)"}
        ]"#;
        let rs = parse_releases(json).unwrap();
        assert_eq!(rs.iter().map(|r| r.tag.as_str()).collect::<Vec<_>>(), ["v0.3.0", "v0.2.9"]);
        assert_eq!(rs[0].published, Some(1_772_368_200_000));
        assert_eq!(rs[0].url.as_deref(), Some("https://github.com/slukedev/quark/releases/tag/v0.3.0"));
        assert_eq!(rs[1].url, None, "the dashboard links to it, so only https");
        assert_eq!(newest(&rs).unwrap().tag, "v0.3.0");
        assert!(parse_releases(b"{\"message\":\"API rate limit exceeded\"}").is_err());
    }

    fn edge_json(body: &str) -> Vec<u8> {
        serde_json::json!({
            "tag_name": "edge", "prerelease": true, "html_url": "https://github.com/slukedev/quark/releases/tag/edge",
            "body": body, "published_at": "2026-11-01T00:00:00Z",
            "assets": [
                { "name": "quark-edge-aaaaaaa-x86_64-unknown-linux-gnu.tar.gz", "browser_download_url": "https://github.com/a", "size": 1 },
                { "name": "SHA256SUMS-edge-aaaaaaa", "browser_download_url": "https://github.com/s", "size": 1 }
            ]
        })
        .to_string()
        .into_bytes()
    }

    #[test]
    fn the_edge_manifest_names_the_commit_and_its_files() {
        let commit = "A".repeat(40);
        let body = format!(
            "Built from main.\n\n<!-- quark-edge {{\"commit\":\"{commit}\",\"version\":\"0.3.0\",\"time\":1764300000,\
             \"archives\":{{\"x86_64-unknown-linux-gnu\":\"quark-edge-aaaaaaa-x86_64-unknown-linux-gnu.tar.gz\",\
             \"aarch64-unknown-linux-gnu\":\"quark-edge-aaaaaaa-aarch64-unknown-linux-gnu.tar.gz\"}},\"sums\":\"SHA256SUMS-edge-aaaaaaa\"}} -->\n"
        );
        let r = parse_edge(&edge_json(&body)).unwrap();
        assert_eq!(r.build.commit.as_deref(), Some("a".repeat(40).as_str()));
        assert_eq!((r.build.time, r.build.channel), (Some(1_764_300_000), Channel::Edge));
        assert_eq!(r.missing("x86_64-unknown-linux-gnu"), None);
        assert!(r.missing("aarch64-unknown-linux-gnu").unwrap().contains("nothing for aarch64"), "listed, but not uploaded");
        assert!(r.missing("riscv64gc-unknown-linux-gnu").is_some());

        assert!(parse_edge(&edge_json("no manifest")).is_err());
        let traversal = body.replace("SHA256SUMS-edge-aaaaaaa", "../SHA256SUMS");
        assert!(parse_edge(&edge_json(&traversal)).is_err(), "file names are plain");
        let short = body.replace(&commit, "aaaaaaa");
        assert!(parse_edge(&edge_json(&short)).is_err(), "the full commit");
    }

    #[test]
    fn compare_answers_become_a_short_newest_first_list() {
        let commits: Vec<_> = (0..30)
            .map(|i| {
                serde_json::json!({ "sha": format!("{i:040x}"), "html_url": format!("https://github.com/c/{i}"),
                "commit": { "message": format!("Commit {i}\n\nDetails") } })
            })
            .collect();
        let json = serde_json::json!({ "html_url": "https://github.com/cmp", "total_commits": 30, "commits": commits }).to_string();
        let c = parse_compare(json.as_bytes()).unwrap();
        assert_eq!((c.commits.len(), c.total), (COMMITS_MAX, 30));
        assert_eq!(c.commits[0].title, "Commit 29");
        assert_eq!(c.commits[0].sha, format!("{:040x}", 29));
    }

    #[test]
    fn downloads_only_come_from_github_or_the_configured_host() {
        let gh = "https://api.github.com/repos/slukedev/quark/releases";
        assert!(allowed_url("https://github.com/slukedev/quark/releases/download/v1/x.tar.gz", gh));
        assert!(allowed_url("https://release-assets.githubusercontent.com/x", gh));
        assert!(!allowed_url("http://github.com/x", gh), "never plain HTTP");
        assert!(!allowed_url("https://evil.test/x", gh));
        assert!(!allowed_url("https://github.com.evil.test/x", gh));
        assert!(allowed_url("https://mirror.test/x", "https://mirror.test/releases"));
        assert!(allowed_url("http://127.0.0.1:9/x", "http://127.0.0.1:9/releases"));
        assert!(!allowed_url("http://127.0.0.1:9/x", gh));
    }

    #[test]
    fn rate_limits_are_read_on_githubs_clock() {
        let mut h = reqwest::header::HeaderMap::new();
        h.insert("x-ratelimit-reset", "1000000600".parse().unwrap());
        h.insert(
            reqwest::header::DATE,
            httpdate::fmt_http_date(std::time::UNIX_EPOCH + Duration::from_secs(1_000_000_000)).parse().unwrap(),
        );
        assert_eq!(rate_limit_wait(&h), Duration::from_secs(600));
        h.insert("retry-after", "5".parse().unwrap());
        assert_eq!(rate_limit_wait(&h), Duration::from_secs(60), "at least a minute");
        assert_eq!(rate_limit_wait(&reqwest::header::HeaderMap::new()), Duration::from_secs(900));
    }

    #[test]
    fn rfc3339_dates() {
        assert_eq!(parse_rfc3339("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_rfc3339("2000-03-01T00:00:01.5Z"), Some(951_868_801_000));
        assert_eq!(parse_rfc3339("2026-13-01T00:00:00Z"), None);
        assert_eq!(parse_rfc3339("2026-01-01T00:00:00+02:00"), None);
    }
}
