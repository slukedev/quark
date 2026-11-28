//! SQLite storage. One writer connection and a few readers in WAL mode, used from blocking
//! threads so the async runtime never waits on disk. Each feature owns its tables and brings its
//! own migrations (see [`Migration`]).

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};

use rusqlite::{Connection, OpenFlags};

pub use rusqlite::{params, OptionalExtension};

#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error("database: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("database task failed: {0}")]
    Join(String),
}

/// A feature's schema history: `steps[n]` takes the schema from version n to n+1. Never edit a
/// released step; add a new one.
pub struct Migration {
    pub module: &'static str,
    pub steps: &'static [&'static str],
}

#[derive(Clone)]
pub struct Db {
    inner: Arc<Inner>,
}

struct Inner {
    writer: Mutex<Connection>,
    /// Empty for in-memory databases, which have only the writer.
    readers: Vec<Mutex<Connection>>,
    next: AtomicUsize,
}

const READERS: usize = 4;

/// Locks a connection even after a call panicked while holding it: the panic rolled its
/// transaction back as it unwound, so the connection is fine, and refusing it would stop every
/// later read or write until a restart.
fn lock(m: &Mutex<Connection>) -> MutexGuard<'_, Connection> {
    m.lock().unwrap_or_else(|e| {
        m.clear_poison();
        e.into_inner()
    })
}

fn tune(c: &Connection) -> rusqlite::Result<()> {
    c.busy_timeout(std::time::Duration::from_secs(10))?;
    c.pragma_update(None, "foreign_keys", "ON")?;
    c.pragma_update(None, "synchronous", "NORMAL")?;
    // Prepared statements are cached per connection; the hot queries stay compiled.
    c.set_prepared_statement_cache_capacity(128);
    Ok(())
}

impl Db {
    pub fn open(path: &Path) -> Result<Db, DbError> {
        let writer = Connection::open(path)?;
        writer.pragma_update(None, "journal_mode", "WAL")?;
        tune(&writer)?;
        let mut readers = Vec::with_capacity(READERS);
        for _ in 0..READERS {
            let r = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
            tune(&r)?;
            readers.push(Mutex::new(r));
        }
        Ok(Db { inner: Arc::new(Inner { writer: Mutex::new(writer), readers, next: AtomicUsize::new(0) }) })
    }

    /// A private in-memory database, for tests.
    pub fn memory() -> Result<Db, DbError> {
        let writer = Connection::open_in_memory()?;
        tune(&writer)?;
        Ok(Db { inner: Arc::new(Inner { writer: Mutex::new(writer), readers: Vec::new(), next: AtomicUsize::new(0) }) })
    }

    /// Brings every feature's tables up to date, each in its own transaction.
    pub fn migrate(&self, migrations: &[&Migration]) -> Result<(), DbError> {
        let mut c = lock(&self.inner.writer);
        c.execute_batch("CREATE TABLE IF NOT EXISTS schema_versions (module TEXT PRIMARY KEY, version INTEGER NOT NULL)")?;
        for m in migrations {
            let have: usize = c
                .query_row("SELECT version FROM schema_versions WHERE module = ?1", [m.module], |r| r.get::<_, i64>(0))
                .optional()?
                .map_or(0, |v| usize::try_from(v).unwrap_or(0));
            for (i, step) in m.steps.iter().enumerate().skip(have) {
                let tx = c.transaction()?;
                tx.execute_batch(step)?;
                tx.execute(
                    "INSERT INTO schema_versions (module, version) VALUES (?1, ?2) ON CONFLICT(module) DO UPDATE SET version = excluded.version",
                    params![m.module, (i + 1) as i64],
                )?;
                tx.commit()?;
                tracing::debug!(module = m.module, version = i + 1, "migrated");
            }
        }
        Ok(())
    }

    /// Runs `f` on a read-only connection.
    pub async fn read<T, F>(&self, f: F) -> Result<T, DbError>
    where
        T: Send + 'static,
        F: FnOnce(&Connection) -> rusqlite::Result<T> + Send + 'static,
    {
        let inner = self.inner.clone();
        tokio::task::spawn_blocking(move || {
            if inner.readers.is_empty() {
                let c = lock(&inner.writer);
                return f(&c).map_err(DbError::from);
            }
            // A free reader if there is one, so one slow query doesn't hold up the reads queued
            // behind it; otherwise wait for the next in turn.
            let n = inner.readers.len();
            let start = inner.next.fetch_add(1, Ordering::Relaxed);
            let free = (0..n).find_map(|i| match inner.readers[(start + i) % n].try_lock() {
                Ok(c) => Some(c),
                Err(TryLockError::Poisoned(e)) => {
                    inner.readers[(start + i) % n].clear_poison();
                    Some(e.into_inner())
                }
                Err(TryLockError::WouldBlock) => None,
            });
            let c = match free {
                Some(c) => c,
                None => lock(&inner.readers[start % n]),
            };
            f(&c).map_err(DbError::from)
        })
        .await
        .map_err(|e| DbError::Join(e.to_string()))?
    }

    /// Runs `f` inside a write transaction, committed when it returns Ok.
    pub async fn write<T, F>(&self, f: F) -> Result<T, DbError>
    where
        T: Send + 'static,
        F: FnOnce(&rusqlite::Transaction<'_>) -> rusqlite::Result<T> + Send + 'static,
    {
        let inner = self.inner.clone();
        tokio::task::spawn_blocking(move || {
            let mut c = lock(&inner.writer);
            let tx = c.transaction()?;
            let out = f(&tx)?;
            tx.commit()?;
            Ok(out)
        })
        .await
        .map_err(|e| DbError::Join(e.to_string()))?
    }

    /// Synchronous write for startup and tests (not from async code).
    pub fn write_blocking<T>(&self, f: impl FnOnce(&rusqlite::Transaction<'_>) -> rusqlite::Result<T>) -> Result<T, DbError> {
        let mut c = lock(&self.inner.writer);
        let tx = c.transaction()?;
        let out = f(&tx)?;
        tx.commit()?;
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static M: Migration = Migration { module: "t", steps: &["CREATE TABLE a (x INTEGER)", "ALTER TABLE a ADD COLUMN y TEXT"] };

    #[tokio::test]
    async fn migrations_apply_once_and_in_order() {
        let db = Db::memory().unwrap();
        db.migrate(&[&M]).unwrap();
        db.migrate(&[&M]).unwrap();
        db.write(|t| t.execute("INSERT INTO a (x, y) VALUES (1, 'z')", [])).await.unwrap();
        let y: String = db.read(|c| c.query_row("SELECT y FROM a", [], |r| r.get(0))).await.unwrap();
        assert_eq!(y, "z");
    }

    #[tokio::test]
    async fn a_panic_in_one_call_leaves_the_database_working() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("q.db")).unwrap();
        db.migrate(&[&M]).unwrap();
        let r = db
            .write(|t| {
                t.execute("INSERT INTO a (x) VALUES (1)", [])?;
                panic!("a bug in one module");
                #[allow(unreachable_code)]
                Ok(())
            })
            .await;
        assert!(matches!(r, Err(DbError::Join(_))), "{r:?}");
        for _ in 0..READERS {
            let r: Result<(), DbError> = db.read(|_| panic!("a bug in a read")).await;
            assert!(r.is_err());
        }
        db.write(|t| t.execute("INSERT INTO a (x) VALUES (2)", [])).await.unwrap();
        let xs: Vec<i64> = db.read(|c| c.prepare("SELECT x FROM a")?.query_map([], |r| r.get(0))?.collect()).await.unwrap();
        assert_eq!(xs, [2], "the half-done transaction was rolled back");
    }

    #[tokio::test]
    async fn a_slow_read_doesnt_hold_up_the_others() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("q.db")).unwrap();
        db.migrate(&[&M]).unwrap();
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let d = db.clone();
        let slow = tokio::spawn(async move {
            d.read(move |_| {
                let _ = rx.recv_timeout(std::time::Duration::from_secs(10));
                Ok(())
            })
            .await
        });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        for _ in 0..READERS * 2 {
            let quick = db.read(|c| c.query_row("SELECT 1", [], |r| r.get::<_, i64>(0)));
            assert_eq!(tokio::time::timeout(std::time::Duration::from_secs(2), quick).await.unwrap().unwrap(), 1);
        }
        tx.send(()).unwrap();
        slow.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn file_database_reads_see_writes() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("q.db")).unwrap();
        db.migrate(&[&M]).unwrap();
        db.write(|t| t.execute("INSERT INTO a (x) VALUES (7)", [])).await.unwrap();
        let x: i64 = db.read(|c| c.query_row("SELECT x FROM a", [], |r| r.get(0))).await.unwrap();
        assert_eq!(x, 7);
    }
}
