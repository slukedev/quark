//! Accounts and their credentials. Passwords are never stored: only SCRAM keys (RFC 5802) for
//! SHA-1, SHA-256 and SHA-512, derived once with PBKDF2, which also serve PLAIN sign-ins.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use hmac::{Hmac, Mac};
use parking_lot::Mutex;
use rand::Rng;
use serde::Serialize;
use sha1::Sha1;
use sha2::{Digest, Sha256, Sha512};
use subtle::ConstantTimeEq;
use tokio::sync::Semaphore;

use crate::db::{params, Db, DbError, Migration, OptionalExtension};

pub static MIGRATION: Migration = Migration {
    module: "accounts",
    steps: &[
        "CREATE TABLE accounts (
        host TEXT NOT NULL,
        user TEXT NOT NULL,
        role TEXT NOT NULL DEFAULT 'member',
        enabled INTEGER NOT NULL DEFAULT 1,
        created INTEGER NOT NULL,
        password_changed INTEGER NOT NULL,
        last_active INTEGER,
        salt BLOB NOT NULL,
        iterations INTEGER NOT NULL,
        sha1_stored BLOB NOT NULL, sha1_server BLOB NOT NULL,
        sha256_stored BLOB NOT NULL, sha256_server BLOB NOT NULL,
        sha512_stored BLOB NOT NULL, sha512_server BLOB NOT NULL,
        PRIMARY KEY (host, user)
    ) WITHOUT ROWID",
        // A salt and iteration count per hash, for imported keys that came with their own
        // (Prosody's SHA-1 keys next to another server's SHA-256 ones). NULL: the shared `salt`
        // and `iterations`, which Quark's own keys always use.
        "ALTER TABLE accounts ADD COLUMN sha1_salt BLOB;
         ALTER TABLE accounts ADD COLUMN sha1_iterations INTEGER;
         ALTER TABLE accounts ADD COLUMN sha256_salt BLOB;
         ALTER TABLE accounts ADD COLUMN sha256_iterations INTEGER;
         ALTER TABLE accounts ADD COLUMN sha512_salt BLOB;
         ALTER TABLE accounts ADD COLUMN sha512_iterations INTEGER;",
    ],
};

/// PBKDF2 rounds for new passwords. Clients cache the salted password, so this is paid once per
/// device, not per sign-in.
pub const ITERATIONS: u32 = 10_000;

/// PBKDF2 rounds accepted from imported keys. Below this the keys are too weak to keep; above
/// it, one PLAIN sign-in would hold a hashing slot for seconds or hours (4 billion rounds), so a
/// few attempts would stall every sign-in on the server.
pub const IMPORT_ITERATIONS: std::ops::RangeInclusive<u32> = 1_000..=1_000_000;

/// Why imported keys with `n` rounds aren't taken.
pub fn iterations_refused(n: u32) -> String {
    format!(
        "The SCRAM keys use {n} hashing rounds; Quark takes {} to {}. Ask the person to set a new password instead.",
        IMPORT_ITERATIONS.start(),
        IMPORT_ITERATIONS.end()
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Member,
    Admin,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Member => "member",
            Role::Admin => "admin",
        }
    }
    fn parse(s: &str) -> Role {
        if s == "admin" {
            Role::Admin
        } else {
            Role::Member
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScramHash {
    Sha1,
    Sha256,
    Sha512,
}

impl ScramHash {
    pub fn mechanism(self) -> &'static str {
        match self {
            ScramHash::Sha1 => "SCRAM-SHA-1",
            ScramHash::Sha256 => "SCRAM-SHA-256",
            ScramHash::Sha512 => "SCRAM-SHA-512",
        }
    }

    /// The prefix of this hash's columns in `accounts`.
    fn column(self) -> &'static str {
        match self {
            ScramHash::Sha1 => "sha1",
            ScramHash::Sha256 => "sha256",
            ScramHash::Sha512 => "sha512",
        }
    }

    pub fn hmac(self, key: &[u8], data: &[u8]) -> Vec<u8> {
        macro_rules! mac {
            ($h:ty) => {{
                let mut m = <Hmac<$h> as Mac>::new_from_slice(key).expect("HMAC takes keys of any length");
                m.update(data);
                m.finalize().into_bytes().to_vec()
            }};
        }
        match self {
            ScramHash::Sha1 => mac!(Sha1),
            ScramHash::Sha256 => mac!(Sha256),
            ScramHash::Sha512 => mac!(Sha512),
        }
    }

    pub fn hash(self, data: &[u8]) -> Vec<u8> {
        match self {
            ScramHash::Sha1 => Sha1::digest(data).to_vec(),
            ScramHash::Sha256 => Sha256::digest(data).to_vec(),
            ScramHash::Sha512 => Sha512::digest(data).to_vec(),
        }
    }

    pub fn salted_password(self, password: &[u8], salt: &[u8], iterations: u32) -> Vec<u8> {
        match self {
            ScramHash::Sha1 => pbkdf2::pbkdf2_hmac_array::<Sha1, 20>(password, salt, iterations).to_vec(),
            ScramHash::Sha256 => pbkdf2::pbkdf2_hmac_array::<Sha256, 32>(password, salt, iterations).to_vec(),
            ScramHash::Sha512 => pbkdf2::pbkdf2_hmac_array::<Sha512, 64>(password, salt, iterations).to_vec(),
        }
    }

    /// (StoredKey, ServerKey) for a salted password.
    pub fn keys(self, salted: &[u8]) -> (Vec<u8>, Vec<u8>) {
        let client_key = self.hmac(salted, b"Client Key");
        (self.hash(&client_key), self.hmac(salted, b"Server Key"))
    }
}

/// What SCRAM needs to check a client without the password.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScramCredentials {
    pub salt: Vec<u8>,
    pub iterations: u32,
    pub stored_key: Vec<u8>,
    pub server_key: Vec<u8>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountInfo {
    pub user: String,
    pub role: Role,
    pub enabled: bool,
    pub created: i64,
    pub password_changed: i64,
    pub last_active: Option<i64>,
}

#[derive(Debug, thiserror::Error)]
pub enum AccountError {
    #[error("There's already an account called {0}.")]
    Exists(String),
    #[error("{0} doesn't exist.")]
    NotFound(String),
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    Db(#[from] DbError),
}

struct Derived {
    salt: Vec<u8>,
    keys: [(Vec<u8>, Vec<u8>); 3],
}

/// Sets keys freshly derived for every hash with one salt (`?3`) and count (`?4`), StoredKey and
/// ServerKey from `?5` on in [`HASHES`] order; imported per-hash salts no longer apply.
const NEW_KEYS: &str = "salt = ?3, iterations = ?4, sha1_stored = ?5, sha1_server = ?6, sha256_stored = ?7, sha256_server = ?8,
    sha512_stored = ?9, sha512_server = ?10, sha1_salt = NULL, sha1_iterations = NULL, sha256_salt = NULL,
    sha256_iterations = NULL, sha512_salt = NULL, sha512_iterations = NULL";

/// The hashes every account has keys for, in column order.
pub const HASHES: [ScramHash; 3] = [ScramHash::Sha1, ScramHash::Sha256, ScramHash::Sha512];

/// An account's SCRAM keys as stored, for XEP-0227 export and import. Each hash has its own
/// salt and iteration count (imports may bring different ones; Quark's own keys share one). A
/// hash without keys (an import from a server that only kept SHA-1) can't be used to sign in;
/// the first password sign-in (PLAIN or the dashboard) or a new password fills them in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredKeys {
    /// The keys for each of [`HASHES`], in that order.
    pub keys: [Option<ScramCredentials>; 3],
}

/// Facts about an account an import carries over.
#[derive(Debug, Clone)]
pub struct Imported {
    pub role: Role,
    pub enabled: bool,
    /// When it was made, ms since the epoch (now when unknown).
    pub created: Option<i64>,
}

/// Keys for a password, without the length rules new passwords follow (an import keeps the
/// password people already use). Slow: call it on a blocking thread.
pub fn keys_for(password: &str) -> StoredKeys {
    let d = derive(password);
    StoredKeys {
        keys: d.keys.map(|(stored_key, server_key)| {
            Some(ScramCredentials { salt: d.salt.clone(), iterations: ITERATIONS, stored_key, server_key })
        }),
    }
}

fn derive(password: &str) -> Derived {
    let mut salt = vec![0u8; 16];
    rand::rng().fill_bytes(&mut salt);
    let pw = saslprep(password);
    let keys = HASHES.map(|h| h.keys(&h.salted_password(pw.as_bytes(), &salt, ITERATIONS)));
    Derived { salt, keys }
}

/// SASLprep (RFC 4013) when the password needs it; plain ASCII passes through untouched.
pub fn saslprep(s: &str) -> std::borrow::Cow<'_, str> {
    if s.bytes().all(|b| (0x21..0x7f).contains(&b)) {
        return std::borrow::Cow::Borrowed(s);
    }
    stringprep::saslprep(s).unwrap_or(std::borrow::Cow::Borrowed(s))
}

/// Usernames people can type: lowercase letters, digits, `.`, `_`, `-`, up to 64.
pub fn valid_username(u: &str) -> bool {
    let b = u.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && b[0].is_ascii_alphanumeric()
        && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"._-".contains(c))
}

/// Who chooses a password.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetBy {
    /// The account's owner (signing up, changing their own) or the admin API: held to the
    /// domain's minimum length when one is set (the `minPassword` setting).
    Owner,
    /// An admin creating or resetting someone's account from a chat app (XEP-0133): their call,
    /// whatever the minimum.
    Admin,
}

/// Refuses passwords nobody could sign in with: empty, longer than 1 KB, or with characters
/// chat apps can't send. Any length rule comes on top ([`check_length`]).
pub fn check_password(p: &str) -> Result<(), AccountError> {
    if p.is_empty() {
        return Err(AccountError::Invalid("The password can't be empty.".into()));
    }
    if p.len() > 1024 || p.chars().any(|c| c.is_control()) {
        return Err(AccountError::Invalid("That password has characters chat apps can't send.".into()));
    }
    Ok(())
}

/// [`check_password`], then the minimum length `min` (in characters) when whoever chose the
/// password is held to it.
pub fn check_length(p: &str, by: SetBy, min: Option<u32>) -> Result<(), AccountError> {
    check_password(p)?;
    match (by, min) {
        (SetBy::Owner, Some(min)) if p.chars().count() < min as usize => {
            Err(AccountError::Invalid(format!("Passwords here are at least {min} characters.")))
        }
        _ => Ok(()),
    }
}

#[derive(Clone)]
pub struct Accounts {
    db: Db,
    /// PBKDF2 runs allowed at once. Each takes a CPU for milliseconds; without a cap a flood of
    /// sign-ups or PLAIN sign-ins fills the blocking pool the database needs too.
    slots: Arc<Semaphore>,
    /// Which accounts exist, so routing a message or IQ to a bare JID doesn't ask the database.
    known: Arc<Mutex<Known>>,
}

/// Usernames by host, filled from the database on first use. It's only ever loaded or changed
/// while holding the database's writer (inside `db.write`), the same lock every account insert
/// and delete takes, so it can't miss one that commits while it loads.
#[derive(Default)]
struct Known {
    loaded: bool,
    users: HashMap<String, HashSet<String>>,
}

impl Known {
    fn insert(&mut self, host: &str, user: &str) {
        if self.loaded {
            self.users.entry(host.to_string()).or_default().insert(user.to_string());
        }
    }
    fn remove(&mut self, host: &str, user: &str) {
        if let Some(set) = self.users.get_mut(host) {
            set.remove(user);
        }
    }
    fn contains(&self, host: &str, user: &str) -> bool {
        self.users.get(host).is_some_and(|s| s.contains(user))
    }
}

impl Accounts {
    pub fn new(db: Db) -> Self {
        Self::with_slots(db, std::thread::available_parallelism().map_or(2, |n| n.get()).clamp(1, 16))
    }

    pub(crate) fn with_slots(db: Db, slots: usize) -> Self {
        Accounts { db, slots: Arc::new(Semaphore::new(slots)), known: Arc::default() }
    }

    /// Runs password hashing on a blocking thread once a slot is free. The slot goes with the
    /// work, so a caller that gives up waiting doesn't let another run start early.
    async fn hashing<T: Send + 'static>(&self, f: impl FnOnce() -> T + Send + 'static) -> Result<T, DbError> {
        let slot = self.slots.clone().acquire_owned().await.map_err(|e| DbError::Join(e.to_string()))?;
        tokio::task::spawn_blocking(move || {
            let _slot = slot;
            f()
        })
        .await
        .map_err(|e| DbError::Join(e.to_string()))
    }

    /// Makes an account. The password only has to pass [`check_password`]: a domain's minimum
    /// length is checked by the callers that know who chose it (`modules::register`).
    pub async fn create(&self, host: &str, user: &str, password: &str, role: Role) -> Result<(), AccountError> {
        if !valid_username(user) {
            return Err(AccountError::Invalid(
                "Usernames use lowercase letters, numbers, dots, dashes or underscores, starting with a letter or number.".into(),
            ));
        }
        check_password(password)?;
        let jid = format!("{user}@{host}");
        // A taken name is refused before hashing: trying names that exist must stay cheap. The
        // insert below still settles a race between two sign-ups for one name.
        if self.exists(host, user).await? {
            return Err(AccountError::Exists(jid));
        }
        let pw = password.to_string();
        let d = self.hashing(move || derive(&pw)).await?;
        let (host, user) = (host.to_string(), user.to_string());
        let now = quark_core::time::now_ms();
        let known = self.known.clone();
        let inserted = self
            .db
            .write(move |t| {
                let n = t.execute(
                    "INSERT INTO accounts (host, user, role, enabled, created, password_changed, salt, iterations,
                        sha1_stored, sha1_server, sha256_stored, sha256_server, sha512_stored, sha512_server)
                     VALUES (?1, ?2, ?3, 1, ?4, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12) ON CONFLICT DO NOTHING",
                    params![
                        host,
                        user,
                        role.as_str(),
                        now,
                        d.salt,
                        ITERATIONS,
                        d.keys[0].0,
                        d.keys[0].1,
                        d.keys[1].0,
                        d.keys[1].1,
                        d.keys[2].0,
                        d.keys[2].1
                    ],
                )?;
                if n > 0 {
                    known.lock().insert(&host, &user);
                }
                Ok(n)
            })
            .await?;
        if inserted == 0 {
            return Err(AccountError::Exists(jid));
        }
        Ok(())
    }

    /// Whether the account exists. From memory after the first call, which loads every
    /// username (routing asks this for each message and IQ to a bare JID).
    pub async fn exists(&self, host: &str, user: &str) -> Result<bool, DbError> {
        {
            let k = self.known.lock();
            if k.loaded {
                return Ok(k.contains(host, user));
            }
        }
        let (h, u) = (host.to_string(), user.to_string());
        let known = self.known.clone();
        // Under the writer lock (see `Known`), so no insert or delete lands between the read
        // and the cache being marked loaded.
        self.db
            .write(move |t| {
                let mut k = known.lock();
                if !k.loaded {
                    let mut st = t.prepare_cached("SELECT host, user FROM accounts")?;
                    let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
                    let mut users: HashMap<String, HashSet<String>> = HashMap::new();
                    for r in rows {
                        let (h, u) = r?;
                        users.entry(h).or_default().insert(u);
                    }
                    k.users = users;
                    k.loaded = true;
                }
                Ok(k.contains(&h, &u))
            })
            .await
    }

    pub async fn info(&self, host: &str, user: &str) -> Result<Option<AccountInfo>, DbError> {
        let (h, u) = (host.to_string(), user.to_string());
        self.db
            .read(move |c| {
                c.query_row(
                    "SELECT user, role, enabled, created, password_changed, last_active FROM accounts WHERE host = ?1 AND user = ?2",
                    params![h, u],
                    row_info,
                )
                .optional()
            })
            .await
    }

    pub async fn list(&self, host: &str) -> Result<Vec<AccountInfo>, DbError> {
        let h = host.to_string();
        self.db
            .read(move |c| {
                let mut st = c.prepare_cached(
                    "SELECT user, role, enabled, created, password_changed, last_active FROM accounts WHERE host = ?1 ORDER BY user",
                )?;
                let rows = st.query_map([h], row_info)?;
                rows.collect()
            })
            .await
    }

    pub async fn count(&self, host: &str) -> Result<u64, DbError> {
        let h = host.to_string();
        self.db
            .read(move |c| c.query_row("SELECT COUNT(*) FROM accounts WHERE host = ?1", [h], |r| r.get::<_, i64>(0)).map(|n| n as u64))
            .await
    }

    /// The keys for `hash` and whether the account is on: None when there's no such account,
    /// `Some((None, _))` when it has no keys for this hash (an import).
    pub async fn scram(&self, host: &str, user: &str, hash: ScramHash) -> Result<Option<(Option<ScramCredentials>, bool)>, DbError> {
        let (h, u) = (host.to_string(), user.to_string());
        let sql = format!("SELECT {}, enabled FROM accounts WHERE host = ?1 AND user = ?2", key_columns(hash));
        self.db.read(move |c| c.query_row(&sql, params![h, u], |r| Ok((credentials(r, 0)?, r.get::<_, bool>(4)?))).optional()).await
    }

    /// The stored keys and whether the account is on.
    async fn stored_keys(&self, host: &str, user: &str) -> Result<Option<(StoredKeys, bool)>, DbError> {
        let (h, u) = (host.to_string(), user.to_string());
        let sql = format!("SELECT {}, enabled FROM accounts WHERE host = ?1 AND user = ?2", HASHES.map(key_columns).join(", "));
        self.db
            .read(move |c| {
                c.query_row(&sql, params![h, u], |r| {
                    Ok((StoredKeys { keys: [credentials(r, 0)?, credentials(r, 4)?, credentials(r, 8)?] }, r.get::<_, bool>(12)?))
                })
                .optional()
            })
            .await
    }

    /// An account's keys, for export.
    pub async fn keys(&self, host: &str, user: &str) -> Result<Option<StoredKeys>, DbError> {
        Ok(self.stored_keys(host, user).await?.map(|(k, _)| k))
    }

    /// Creates an account from imported keys (XEP-0227), keeping its role, state and age.
    pub async fn create_with_keys(&self, host: &str, user: &str, k: &StoredKeys, a: &Imported) -> Result<(), AccountError> {
        if !valid_username(user) {
            return Err(AccountError::Invalid(format!("\"{user}\" isn't a username Quark can use.")));
        }
        // The strongest hash's salt and count fill the shared columns; every hash keeps its own.
        let Some(strongest) = k.keys.iter().rev().flatten().next() else {
            return Err(AccountError::Invalid("The SCRAM keys are incomplete.".into()));
        };
        for c in k.keys.iter().flatten() {
            if c.salt.is_empty() || c.iterations == 0 || c.stored_key.is_empty() || c.server_key.is_empty() {
                return Err(AccountError::Invalid("The SCRAM keys are incomplete.".into()));
            }
            if !IMPORT_ITERATIONS.contains(&c.iterations) {
                return Err(AccountError::Invalid(iterations_refused(c.iterations)));
            }
        }
        let (host, user) = (host.to_string(), user.to_string());
        let jid = format!("{user}@{host}");
        let now = quark_core::time::now_ms();
        let created = a.created.filter(|&t| t > 0).unwrap_or(now);
        let (salt, iterations, role, enabled) = (strongest.salt.clone(), strongest.iterations, a.role, a.enabled);
        // A hash without keys stores empty ones (the columns can't be NULL) and no salt.
        let [k1, k256, k512] = k.keys.clone().map(|c| match c {
            Some(c) => (Some(c.salt), Some(c.iterations), c.stored_key, c.server_key),
            None => (None, None, Vec::new(), Vec::new()),
        });
        let known = self.known.clone();
        let inserted = self
            .db
            .write(move |t| {
                let n = t.execute(
                    "INSERT INTO accounts (host, user, role, enabled, created, password_changed, salt, iterations,
                        sha1_salt, sha1_iterations, sha1_stored, sha1_server, sha256_salt, sha256_iterations, sha256_stored, sha256_server,
                        sha512_salt, sha512_iterations, sha512_stored, sha512_server)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20) ON CONFLICT DO NOTHING",
                    params![
                        host,
                        user,
                        role.as_str(),
                        enabled,
                        created,
                        now,
                        salt,
                        iterations,
                        k1.0,
                        k1.1,
                        k1.2,
                        k1.3,
                        k256.0,
                        k256.1,
                        k256.2,
                        k256.3,
                        k512.0,
                        k512.1,
                        k512.2,
                        k512.3
                    ],
                )?;
                if n > 0 {
                    known.lock().insert(&host, &user);
                }
                Ok(n)
            })
            .await?;
        if inserted == 0 {
            return Err(AccountError::Exists(jid));
        }
        Ok(())
    }

    /// Fills in keys an import lacked, from a password just checked; the password stays the same.
    async fn complete_keys(&self, host: &str, user: &str, password: &str) -> Result<(), DbError> {
        let pw = password.to_string();
        let d = self.hashing(move || derive(&pw)).await?;
        let (h, u) = (host.to_string(), user.to_string());
        self.db
            .write(move |t| {
                t.execute(
                    &format!("UPDATE accounts SET {NEW_KEYS} WHERE host = ?1 AND user = ?2"),
                    params![h, u, d.salt, ITERATIONS, d.keys[0].0, d.keys[0].1, d.keys[1].0, d.keys[1].1, d.keys[2].0, d.keys[2].1],
                )
            })
            .await
            .map(|_| ())
    }

    /// Checks a password (PLAIN, in-band password change). Constant time in the comparison.
    /// Imported accounts may have only some hashes' keys: one present is checked (SHA-256 first,
    /// with its own salt), and a match fills in the rest.
    /// False for a disabled account, whatever the password.
    pub async fn verify_password(&self, host: &str, user: &str, password: &str) -> Result<bool, DbError> {
        Ok(self.password_state(host, user, password).await? == Some(true))
    }

    /// Checks a password whether or not the account is enabled: `Some(enabled)` when it is
    /// right, None when it is wrong or there's no such account. For SASL, which may only say
    /// "disabled" to someone who proved they know the password.
    pub async fn password_state(&self, host: &str, user: &str, password: &str) -> Result<Option<bool>, DbError> {
        let Some((k, enabled)) = self.stored_keys(host, user).await? else {
            return Ok(None);
        };
        let Some((h, c)) = [1, 2, 0].into_iter().find_map(|i| k.keys[i].clone().map(|c| (HASHES[i], c))) else {
            return Ok(None);
        };
        // Keys stored before imports were checked could carry any count; hashing an absurd one
        // would hold a slot for as long as it takes, so such a password can only be reset.
        if c.iterations > *IMPORT_ITERATIONS.end() {
            tracing::warn!(%host, %user, iterations = c.iterations, "refusing a password check with too many hashing rounds; reset the password");
            return Ok(None);
        }
        let pw = password.to_string();
        let ok = self
            .hashing(move || {
                let (stored, server) = h.keys(&h.salted_password(saslprep(&pw).as_bytes(), &c.salt, c.iterations));
                bool::from(stored.ct_eq(&c.stored_key) & server.ct_eq(&c.server_key))
            })
            .await?;
        if ok && k.keys.iter().any(Option::is_none) {
            self.complete_keys(host, user, password).await?;
        }
        Ok(ok.then_some(enabled))
    }

    /// [`Accounts::password_state`] that takes as long for an account that doesn't exist as for
    /// a wrong password, so timing doesn't tell which names are taken (the dashboard sign-in).
    pub async fn check_sign_in(&self, host: &str, user: &str, password: &str) -> Result<Option<bool>, DbError> {
        if valid_username(user) && self.exists(host, user).await? {
            return self.password_state(host, user, password).await;
        }
        let pw = password.to_string();
        self.hashing(move || {
            let h = ScramHash::Sha256;
            let _ = h.keys(&h.salted_password(saslprep(&pw).as_bytes(), b"quark-no-such-account", ITERATIONS));
        })
        .await?;
        Ok(None)
    }

    /// Sets a new password, which only has to pass [`check_password`], like [`Accounts::create`].
    pub async fn set_password(&self, host: &str, user: &str, password: &str) -> Result<(), AccountError> {
        check_password(password)?;
        let pw = password.to_string();
        let d = self.hashing(move || derive(&pw)).await?;
        let (h, u) = (host.to_string(), user.to_string());
        let now = quark_core::time::now_ms();
        let n = self
            .db
            .write(move |t| {
                t.execute(
                    &format!("UPDATE accounts SET {NEW_KEYS}, password_changed = ?11 WHERE host = ?1 AND user = ?2"),
                    params![h, u, d.salt, ITERATIONS, d.keys[0].0, d.keys[0].1, d.keys[1].0, d.keys[1].1, d.keys[2].0, d.keys[2].1, now],
                )
            })
            .await?;
        if n == 0 {
            return Err(AccountError::NotFound(format!("{user}@{host}")));
        }
        Ok(())
    }

    pub async fn set_role(&self, host: &str, user: &str, role: Role) -> Result<(), AccountError> {
        self.update(host, user, "role", role.as_str().to_string()).await
    }

    pub async fn set_enabled(&self, host: &str, user: &str, enabled: bool) -> Result<(), AccountError> {
        self.update(host, user, "enabled", enabled).await
    }

    async fn update<V: rusqlite::ToSql + Send + 'static>(
        &self,
        host: &str,
        user: &str,
        col: &'static str,
        v: V,
    ) -> Result<(), AccountError> {
        let (h, u) = (host.to_string(), user.to_string());
        let sql = format!("UPDATE accounts SET {col} = ?3 WHERE host = ?1 AND user = ?2");
        let n = self.db.write(move |t| t.execute(&sql, params![h, u, v])).await?;
        if n == 0 {
            return Err(AccountError::NotFound(format!("{user}@{host}")));
        }
        Ok(())
    }

    pub async fn touch(&self, host: &str, user: &str, at: i64) -> Result<(), DbError> {
        let (h, u) = (host.to_string(), user.to_string());
        self.db
            .write(move |t| t.execute("UPDATE accounts SET last_active = ?3 WHERE host = ?1 AND user = ?2", params![h, u, at]))
            .await
            .map(|_| ())
    }

    /// Deletes the account; tables that reference it go with it (`ON DELETE CASCADE`).
    pub async fn delete(&self, host: &str, user: &str) -> Result<bool, DbError> {
        let (h, u) = (host.to_string(), user.to_string());
        let known = self.known.clone();
        self.db
            .write(move |t| {
                let n = t.execute("DELETE FROM accounts WHERE host = ?1 AND user = ?2", params![h, u])?;
                known.lock().remove(&h, &u);
                Ok(n > 0)
            })
            .await
    }
}

/// The four columns [`credentials`] reads for `hash`: its own salt and iteration count, else the
/// shared ones.
fn key_columns(hash: ScramHash) -> String {
    let c = hash.column();
    format!("COALESCE({c}_salt, salt), COALESCE({c}_iterations, iterations), {c}_stored, {c}_server")
}

/// One hash's keys from [`key_columns`] starting at `i`; None when there are none (an import
/// stores empty keys for a hash it didn't bring).
fn credentials(r: &rusqlite::Row<'_>, i: usize) -> rusqlite::Result<Option<ScramCredentials>> {
    let c = ScramCredentials { salt: r.get(i)?, iterations: r.get(i + 1)?, stored_key: r.get(i + 2)?, server_key: r.get(i + 3)? };
    Ok((!c.stored_key.is_empty() && !c.server_key.is_empty()).then_some(c))
}

fn row_info(r: &rusqlite::Row<'_>) -> rusqlite::Result<AccountInfo> {
    Ok(AccountInfo {
        user: r.get(0)?,
        role: Role::parse(&r.get::<_, String>(1)?),
        enabled: r.get(2)?,
        created: r.get(3)?,
        password_changed: r.get(4)?,
        last_active: r.get(5)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn accounts() -> Accounts {
        let db = Db::memory().unwrap();
        db.migrate(&[&MIGRATION]).unwrap();
        Accounts::new(db)
    }

    #[tokio::test]
    async fn create_verify_and_change_password() {
        let a = accounts().await;
        a.create("a.test", "sam", "correct horse", Role::Member).await.unwrap();
        assert!(a.verify_password("a.test", "sam", "correct horse").await.unwrap());
        assert!(!a.verify_password("a.test", "sam", "wrong horse!").await.unwrap());
        a.set_password("a.test", "sam", "battery staple").await.unwrap();
        assert!(a.verify_password("a.test", "sam", "battery staple").await.unwrap());
    }

    #[tokio::test]
    async fn any_password_but_an_empty_one_works() {
        let a = accounts().await;
        assert!(matches!(a.create("a.test", "sam", "", Role::Member).await, Err(AccountError::Invalid(_))));
        assert!(!a.exists("a.test", "sam").await.unwrap());
        a.create("a.test", "sam", "x", Role::Member).await.unwrap();
        assert!(a.verify_password("a.test", "sam", "x").await.unwrap());
        assert!(!a.verify_password("a.test", "sam", "y").await.unwrap());
        assert!(matches!(a.set_password("a.test", "sam", "").await, Err(AccountError::Invalid(_))));
        assert!(matches!(a.set_password("a.test", "sam", "a\nb").await, Err(AccountError::Invalid(_))));
        a.set_password("a.test", "sam", "é").await.unwrap();
        assert!(a.verify_password("a.test", "sam", "é").await.unwrap());
    }

    #[test]
    fn a_minimum_length_holds_owners_to_it_and_counts_characters() {
        let invalid = |r: Result<(), AccountError>| matches!(r, Err(AccountError::Invalid(_)));
        assert!(check_length("x", SetBy::Owner, None).is_ok(), "no minimum");
        assert!(invalid(check_length("", SetBy::Owner, None)));
        assert!(invalid(check_length("", SetBy::Admin, None)));
        assert!(invalid(check_length("seven77", SetBy::Owner, Some(8))));
        assert!(check_length("eight888", SetBy::Owner, Some(8)).is_ok());
        assert!(check_length("ééééé", SetBy::Owner, Some(5)).is_ok(), "characters, not bytes");
        assert!(check_length("x", SetBy::Admin, Some(8)).is_ok(), "admins in chat apps choose for themselves");
        assert!(invalid(check_length("", SetBy::Admin, Some(8))));
    }

    #[tokio::test]
    async fn exists_follows_creates_and_deletes() {
        let a = accounts().await;
        a.create("a.test", "sam", "correct horse", Role::Member).await.unwrap();
        assert!(a.exists("a.test", "sam").await.unwrap());
        assert!(!a.exists("b.test", "sam").await.unwrap());
        assert!(a.known.lock().loaded, "answered from memory from now on");
        a.create("a.test", "kim", "correct horse", Role::Member).await.unwrap();
        assert!(a.exists("a.test", "kim").await.unwrap());
        let mut k = keys_for("pw for an import");
        k.keys[0] = None;
        let imported = Imported { role: Role::Member, enabled: true, created: None };
        a.create_with_keys("b.test", "lee", &k, &imported).await.unwrap();
        assert!(a.exists("b.test", "lee").await.unwrap());
        assert!(a.delete("a.test", "sam").await.unwrap());
        assert!(!a.exists("a.test", "sam").await.unwrap());
    }

    #[tokio::test]
    async fn duplicate_is_refused() {
        let a = accounts().await;
        a.create("a.test", "sam", "correct horse", Role::Member).await.unwrap();
        assert!(matches!(a.create("a.test", "sam", "correct horse", Role::Member).await, Err(AccountError::Exists(_))));
    }

    #[tokio::test]
    async fn imported_sha1_keys_sign_in_and_fill_in_the_rest() {
        let a = accounts().await;
        let mut k = keys_for("old pw");
        k.keys[1] = None;
        k.keys[2] = None;
        let facts = Imported { role: Role::Admin, enabled: true, created: Some(1_000) };
        a.create_with_keys("a.test", "kim", &k, &facts).await.unwrap();
        let info = a.info("a.test", "kim").await.unwrap().unwrap();
        assert_eq!((info.role, info.created), (Role::Admin, 1_000));
        assert!(a.scram("a.test", "kim", ScramHash::Sha256).await.unwrap().is_some_and(|(c, _)| c.is_none()));
        assert!(a.scram("a.test", "kim", ScramHash::Sha1).await.unwrap().is_some_and(|(c, _)| c.is_some()));
        assert!(!a.verify_password("a.test", "kim", "wrong pw").await.unwrap());
        assert!(a.verify_password("a.test", "kim", "old pw").await.unwrap());
        assert!(a.keys("a.test", "kim").await.unwrap().unwrap().keys.iter().all(Option::is_some));
        assert!(a.verify_password("a.test", "kim", "old pw").await.unwrap());
        assert!(matches!(a.create_with_keys("a.test", "kim", &k, &facts).await, Err(AccountError::Exists(_))));
    }

    #[tokio::test]
    async fn imported_keys_keep_a_salt_and_count_per_hash() {
        let a = accounts().await;
        // SHA-1 keys with their own salt and count (Prosody), SHA-256 ones from elsewhere.
        let sha1 = |pw: &str| {
            let (salt, iterations) = (b"prosody-salt".to_vec(), 4096);
            let (stored_key, server_key) = ScramHash::Sha1.keys(&ScramHash::Sha1.salted_password(pw.as_bytes(), &salt, iterations));
            ScramCredentials { salt, iterations, stored_key, server_key }
        };
        let mut k = keys_for("old pw");
        k.keys[0] = Some(sha1("old pw"));
        k.keys[2] = None;
        let facts = Imported { role: Role::Member, enabled: true, created: None };
        a.create_with_keys("a.test", "kim", &k, &facts).await.unwrap();
        assert_eq!(a.keys("a.test", "kim").await.unwrap().unwrap(), k, "exported as imported");
        let c1 = a.scram("a.test", "kim", ScramHash::Sha1).await.unwrap().unwrap().0.unwrap();
        assert_eq!((c1.salt, c1.iterations), (b"prosody-salt".to_vec(), 4096));
        let c256 = a.scram("a.test", "kim", ScramHash::Sha256).await.unwrap().unwrap().0.unwrap();
        assert_eq!(c256, *k.keys[1].as_ref().unwrap());
        assert!(matches!(a.scram("a.test", "kim", ScramHash::Sha512).await.unwrap(), Some((None, true))), "the account, without keys");
        assert!(a.scram("a.test", "nobody", ScramHash::Sha512).await.unwrap().is_none());
        // A password sign-in fills in SHA-512, and every hash then shares a new salt.
        assert!(a.verify_password("a.test", "kim", "old pw").await.unwrap());
        let now = a.keys("a.test", "kim").await.unwrap().unwrap();
        let salts: HashSet<_> = now.keys.iter().map(|c| c.as_ref().unwrap().salt.clone()).collect();
        assert_eq!(salts.len(), 1);
        assert_eq!(now.keys[0].as_ref().unwrap().iterations, ITERATIONS);
    }

    #[tokio::test]
    async fn accounts_from_before_per_hash_salts_still_sign_in() {
        let db = Db::memory().unwrap();
        let first = Migration { module: "accounts", steps: &MIGRATION.steps[..1] };
        db.migrate(&[&first]).unwrap();
        Accounts::new(db.clone()).create("a.test", "sam", "correct horse", Role::Member).await.unwrap();
        db.migrate(&[&MIGRATION]).unwrap();
        let a = Accounts::new(db);
        assert!(a.verify_password("a.test", "sam", "correct horse").await.unwrap());
        for h in HASHES {
            let (c, enabled) = a.scram("a.test", "sam", h).await.unwrap().unwrap();
            assert!(enabled && c.is_some_and(|c| c.iterations == ITERATIONS && c.salt.len() == 16), "{h:?}");
        }
    }

    #[tokio::test]
    async fn absurd_iteration_counts_are_refused_on_import_and_never_hashed() {
        let a = accounts().await;
        let facts = Imported { role: Role::Member, enabled: true, created: None };
        let mut k = keys_for("old pw");
        k.keys[0].as_mut().unwrap().iterations = 4_000_000_000;
        assert!(matches!(a.create_with_keys("a.test", "kim", &k, &facts).await, Err(AccountError::Invalid(_))));
        // One stored before imports were checked: a PLAIN check refuses it instead of hashing.
        k.keys[0].as_mut().unwrap().iterations = 1_000;
        a.create_with_keys("a.test", "kim", &k, &facts).await.unwrap();
        a.db.write(|t| t.execute("UPDATE accounts SET sha256_iterations = 4000000000 WHERE user = 'kim'", [])).await.unwrap();
        let check = a.password_state("a.test", "kim", "old pw");
        let r = tokio::time::timeout(std::time::Duration::from_secs(5), check).await.expect("answered without hashing");
        assert_eq!(r.unwrap(), None);
    }

    #[tokio::test]
    async fn taken_names_are_refused_without_hashing() {
        let db = Db::memory().unwrap();
        db.migrate(&[&MIGRATION]).unwrap();
        Accounts::new(db.clone()).create("a.test", "sam", "correct horse", Role::Member).await.unwrap();
        // No hashing slots at all: anything that hashes waits forever.
        let a = Accounts::with_slots(db, 0);
        let wait = std::time::Duration::from_millis(300);
        let taken = tokio::time::timeout(wait, a.create("a.test", "sam", "correct horse", Role::Member)).await;
        assert!(matches!(taken, Ok(Err(AccountError::Exists(_)))), "{taken:?}");
        assert!(tokio::time::timeout(wait, a.create("a.test", "kim", "correct horse", Role::Member)).await.is_err());
    }

    #[tokio::test]
    async fn disabled_account_fails_password_check() {
        let a = accounts().await;
        a.create("a.test", "sam", "correct horse", Role::Member).await.unwrap();
        a.set_enabled("a.test", "sam", false).await.unwrap();
        assert!(!a.verify_password("a.test", "sam", "correct horse").await.unwrap());
    }

    #[test]
    fn usernames() {
        assert!(valid_username("sam.r-2_x"));
        assert!(!valid_username("Sam"));
        assert!(!valid_username(".sam"));
        assert!(!valid_username(""));
    }

    #[test]
    fn scram_sha1_matches_rfc5802_vector() {
        // RFC 5802 §5: user "user", password "pencil".
        let salt = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, "QSXCR+Q6sek8bf92").unwrap();
        let h = ScramHash::Sha1;
        let salted = h.salted_password(b"pencil", &salt, 4096);
        let (_, server_key) = h.keys(&salted);
        let auth = "n=user,r=fyko+d2lbbFgONRv9qkxdawL,r=fyko+d2lbbFgONRv9qkxdawL3rfcNHYJY1ZVvWVs7j,s=QSXCR+Q6sek8bf92,i=4096,c=biws,r=fyko+d2lbbFgONRv9qkxdawL3rfcNHYJY1ZVvWVs7j";
        let sig = h.hmac(&server_key, auth.as_bytes());
        assert_eq!(base64::Engine::encode(&base64::engine::general_purpose::STANDARD, sig), "rmF9pqV8S7suAoZWja4dJRkFsKQ=");
    }
}
