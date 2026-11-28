//! Dashboard sessions in SQLite. The token is 256 random bits shown once to the browser; only
//! its SHA-256 is stored, so a copy of the database doesn't sign anyone in.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use rand::RngCore;
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::db::{params, Db, DbError, Migration, OptionalExtension};

pub static MIGRATION: Migration = Migration {
    module: "dashboard",
    steps: &["CREATE TABLE dashboard_sessions (
        id TEXT PRIMARY KEY,
        token_hash BLOB NOT NULL UNIQUE,
        host TEXT NOT NULL,
        user TEXT NOT NULL,
        created INTEGER NOT NULL,
        last_seen INTEGER NOT NULL,
        -- Idle expiry, pushed forward while the session is used; never past `ends`.
        expires INTEGER NOT NULL,
        ends INTEGER NOT NULL,
        ua TEXT,
        FOREIGN KEY (host, user) REFERENCES accounts(host, user) ON DELETE CASCADE
    ) WITHOUT ROWID;
    CREATE INDEX dashboard_sessions_by_user ON dashboard_sessions (host, user, created);
    CREATE INDEX dashboard_sessions_by_expiry ON dashboard_sessions (expires);"],
};

/// Sessions one account may have; signing in once more ends the oldest.
pub const MAX_PER_USER: i64 = 10;
/// How often `last_seen` is written while a session is in use.
const TOUCH_EVERY_MS: i64 = 60_000;
const UA_MAX: usize = 200;

/// A new session's token, for the browser, and its public id.
pub struct Issued {
    pub token: String,
    pub id: String,
    pub expires: i64,
}

/// A session found by its token.
#[derive(Debug, Clone)]
pub struct Found {
    pub id: String,
    pub host: String,
    pub user: String,
    pub expires: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Listed {
    pub id: String,
    pub created: i64,
    pub last_seen: i64,
    pub ua: Option<String>,
    pub current: bool,
}

pub fn hash(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

/// Tokens we hand out are 43 URL-safe characters; anything else never reaches the database.
pub fn plausible(token: &str) -> bool {
    token.len() == 43 && token.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn random(bytes: usize) -> String {
    let mut raw = vec![0u8; bytes];
    rand::thread_rng().fill_bytes(&mut raw);
    URL_SAFE_NO_PAD.encode(raw)
}

fn clean_ua(ua: Option<&str>) -> Option<String> {
    let ua: String = ua?.chars().filter(|c| !c.is_control()).take(UA_MAX).collect();
    Some(ua.trim().to_string()).filter(|u| !u.is_empty())
}

/// Starts a session for an account that just proved its password.
pub async fn create(db: &Db, host: &str, user: &str, ua: Option<&str>, idle_ms: i64, max_ms: i64, now: i64) -> Result<Issued, DbError> {
    let token = random(32);
    let id = random(12);
    let (h, u, ua, digest, sid) = (host.to_string(), user.to_string(), clean_ua(ua), hash(&token), id.clone());
    let ends = now + max_ms;
    let expires = (now + idle_ms).min(ends);
    db.write(move |t| {
        t.execute(
            "INSERT INTO dashboard_sessions (id, token_hash, host, user, created, last_seen, expires, ends, ua)
             VALUES (?1, ?2, ?3, ?4, ?5, ?5, ?6, ?7, ?8)",
            params![sid, digest, h, u, now, expires, ends, ua],
        )?;
        t.execute(
            "DELETE FROM dashboard_sessions WHERE host = ?1 AND user = ?2 AND id NOT IN
               (SELECT id FROM dashboard_sessions WHERE host = ?1 AND user = ?2 ORDER BY created DESC, id LIMIT ?3)",
            params![h, u, MAX_PER_USER],
        )?;
        Ok(())
    })
    .await?;
    Ok(Issued { token, id, expires })
}

/// The live session behind a token, its idle expiry pushed forward. None when the token is
/// unknown, expired, or its account is turned off.
pub async fn find(db: &Db, token: &str, idle_ms: i64, now: i64) -> Result<Option<Found>, DbError> {
    if !plausible(token) {
        return Ok(None);
    }
    let digest = hash(token);
    let row = db
        .read(move |c| {
            c.query_row(
                "SELECT s.id, s.host, s.user, s.expires, s.ends, s.last_seen FROM dashboard_sessions s
                 JOIN accounts a ON a.host = s.host AND a.user = s.user
                 WHERE s.token_hash = ?1 AND a.enabled = 1",
                [digest],
                |r| {
                    Ok((
                        Found { id: r.get(0)?, host: r.get(1)?, user: r.get(2)?, expires: r.get(3)? },
                        r.get::<_, i64>(4)?,
                        r.get::<_, i64>(5)?,
                    ))
                },
            )
            .optional()
        })
        .await?;
    let Some((mut found, ends, last_seen)) = row else { return Ok(None) };
    if found.expires <= now || ends <= now {
        return Ok(None);
    }
    if now - last_seen >= TOUCH_EVERY_MS {
        let expires = (now + idle_ms).min(ends);
        let id = found.id.clone();
        db.write(move |t| t.execute("UPDATE dashboard_sessions SET last_seen = ?2, expires = ?3 WHERE id = ?1", params![id, now, expires]))
            .await?;
        found.expires = expires;
    }
    Ok(Some(found))
}

/// Ends one session of an account. False when it wasn't one of theirs.
pub async fn revoke(db: &Db, host: &str, user: &str, id: &str) -> Result<bool, DbError> {
    let (h, u, i) = (host.to_string(), user.to_string(), id.to_string());
    db.write(move |t| t.execute("DELETE FROM dashboard_sessions WHERE host = ?1 AND user = ?2 AND id = ?3", params![h, u, i]))
        .await
        .map(|n| n > 0)
}

/// Ends every session of an account but `keep`. Returns how many ended.
pub async fn revoke_all(db: &Db, host: &str, user: &str, keep: Option<&str>) -> Result<usize, DbError> {
    let (h, u, k) = (host.to_string(), user.to_string(), keep.unwrap_or_default().to_string());
    db.write(move |t| t.execute("DELETE FROM dashboard_sessions WHERE host = ?1 AND user = ?2 AND id != ?3", params![h, u, k])).await
}

pub async fn list(db: &Db, host: &str, user: &str, current: &str, now: i64) -> Result<Vec<Listed>, DbError> {
    let (h, u, cur) = (host.to_string(), user.to_string(), current.to_string());
    db.read(move |c| {
        let mut st = c.prepare_cached(
            "SELECT id, created, last_seen, ua FROM dashboard_sessions
             WHERE host = ?1 AND user = ?2 AND expires > ?3 AND ends > ?3 ORDER BY created DESC",
        )?;
        let rows = st.query_map(params![h, u, now], |r| {
            let id: String = r.get(0)?;
            Ok(Listed { current: id == cur, id, created: r.get(1)?, last_seen: r.get(2)?, ua: r.get(3)? })
        })?;
        rows.collect()
    })
    .await
}

/// Removes expired sessions. Returns how many.
pub async fn sweep(db: &Db, now: i64) -> Result<usize, DbError> {
    db.write(move |t| t.execute("DELETE FROM dashboard_sessions WHERE expires <= ?1 OR ends <= ?1", [now])).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounts::{Accounts, Role};

    const H: i64 = 3_600_000;

    async fn db() -> Db {
        let db = Db::memory().unwrap();
        db.migrate(&[&crate::accounts::MIGRATION, &MIGRATION]).unwrap();
        let a = Accounts::new(db.clone());
        a.create("a.test", "sam", "correct horse", Role::Member).await.unwrap();
        db
    }

    #[tokio::test]
    async fn only_the_hash_is_stored_and_the_token_finds_the_session() {
        let db = db().await;
        let s = create(&db, "a.test", "sam", Some("Firefox\n"), 12 * H, 168 * H, 1_000).await.unwrap();
        assert!(plausible(&s.token));
        let stored: Vec<u8> = db.read(|c| c.query_row("SELECT token_hash FROM dashboard_sessions", [], |r| r.get(0))).await.unwrap();
        assert_eq!(stored, hash(&s.token));
        let f = find(&db, &s.token, 12 * H, 2_000).await.unwrap().unwrap();
        assert_eq!((f.user.as_str(), f.id), ("sam", s.id));
        assert!(find(&db, &format!("{}x", &s.token[1..]), 12 * H, 2_000).await.unwrap().is_none());
        assert_eq!(list(&db, "a.test", "sam", "", 2_000).await.unwrap()[0].ua.as_deref(), Some("Firefox"));
    }

    #[tokio::test]
    async fn sessions_expire_when_idle_and_after_the_absolute_cap() {
        let db = db().await;
        let s = create(&db, "a.test", "sam", None, 12 * H, 30 * H, 0).await.unwrap();
        assert!(find(&db, &s.token, 12 * H, 12 * H).await.unwrap().is_none(), "idle for the whole lifetime");
        let s = create(&db, "a.test", "sam", None, 12 * H, 30 * H, 0).await.unwrap();
        // Used every 10 hours, it lives on until the absolute cap.
        for t in [10, 20, 29] {
            assert!(find(&db, &s.token, 12 * H, t * H).await.unwrap().is_some(), "{t}h");
        }
        assert!(find(&db, &s.token, 12 * H, 30 * H).await.unwrap().is_none());
        assert_eq!(sweep(&db, 30 * H).await.unwrap(), 2);
    }

    #[tokio::test]
    async fn each_account_keeps_its_newest_sessions_only() {
        let db = db().await;
        let first = create(&db, "a.test", "sam", None, H, H, 0).await.unwrap();
        for i in 1..=MAX_PER_USER {
            create(&db, "a.test", "sam", None, H, H, i).await.unwrap();
        }
        assert!(find(&db, &first.token, H, 100).await.unwrap().is_none(), "the oldest went");
        assert_eq!(list(&db, "a.test", "sam", "", 100).await.unwrap().len(), MAX_PER_USER as usize);
    }

    #[tokio::test]
    async fn sessions_end_with_the_account_or_when_it_is_off() {
        let db = db().await;
        let a = Accounts::new(db.clone());
        let s = create(&db, "a.test", "sam", None, H, H, 0).await.unwrap();
        a.set_enabled("a.test", "sam", false).await.unwrap();
        assert!(find(&db, &s.token, H, 1).await.unwrap().is_none());
        a.set_enabled("a.test", "sam", true).await.unwrap();
        assert!(find(&db, &s.token, H, 1).await.unwrap().is_some());
        a.delete("a.test", "sam").await.unwrap();
        let n: i64 = db.read(|c| c.query_row("SELECT COUNT(*) FROM dashboard_sessions", [], |r| r.get(0))).await.unwrap();
        assert_eq!(n, 0);
    }

    #[tokio::test]
    async fn revoking_all_can_keep_the_current_one() {
        let db = db().await;
        let keep = create(&db, "a.test", "sam", None, H, H, 0).await.unwrap();
        let other = create(&db, "a.test", "sam", None, H, H, 1).await.unwrap();
        assert_eq!(revoke_all(&db, "a.test", "sam", Some(&keep.id)).await.unwrap(), 1);
        assert!(find(&db, &other.token, H, 2).await.unwrap().is_none());
        assert!(find(&db, &keep.token, H, 2).await.unwrap().is_some());
        assert!(!revoke(&db, "a.test", "kim", &keep.id).await.unwrap(), "only the owner can end it");
        assert!(revoke(&db, "a.test", "sam", &keep.id).await.unwrap());
    }
}
