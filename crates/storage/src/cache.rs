use std::ops::{Deref, DerefMut};
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::Duration;

use anyhow::{Context as _, Result};
use rusqlite::{Connection, OptionalExtension as _, params};

/// How many finished connections one database keeps open for the next caller. A burst of
/// parallel readers opens more, and the ones past this are closed as they come back.
const IDLE: usize = 4;
/// The page cache of each connection, in KiB, which sqlite takes as a negative `cache_size`.
const CACHE_KIB: i64 = 8 * 1024;
/// How large the write-ahead log may stay once a checkpoint emptied it. One large snapshot
/// grows the log for its write, and this hands the space back afterwards.
const LOG_LIMIT: i64 = 16 * 1024 * 1024;

const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS snapshots (
        key TEXT PRIMARY KEY,
        value TEXT NOT NULL,
        saved_at INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS local_files (
        path TEXT PRIMARY KEY,
        parent TEXT NOT NULL,
        mtime INTEGER NOT NULL,
        size INTEGER NOT NULL,
        track TEXT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS local_folders (
        path TEXT PRIMARY KEY,
        parent TEXT NOT NULL,
        mtime INTEGER NOT NULL,
        portrait TEXT
    );
    CREATE TABLE IF NOT EXISTS lyrics (
        key TEXT PRIMARY KEY,
        version INTEGER NOT NULL,
        stored INTEGER NOT NULL,
        value TEXT NOT NULL
    );
    CREATE INDEX IF NOT EXISTS lyrics_stored ON lyrics (stored DESC);";

const READ: &str = "SELECT value FROM snapshots WHERE key = ?";
const WRITE: &str = "INSERT INTO snapshots (key, value, saved_at) VALUES (?, ?, ?)
     ON CONFLICT(key) DO UPDATE SET value = excluded.value, saved_at = excluded.saved_at
     WHERE NOT ? OR excluded.saved_at > snapshots.saved_at";
/// Drops all but the most recently stored lyrics, walking `lyrics_stored` rather than sorting.
const TRIM_LYRICS: &str = "DELETE FROM lyrics WHERE key NOT IN
     (SELECT key FROM lyrics ORDER BY stored DESC LIMIT ?)";

/// The cache every part of the app shares, so they share its connections too.
static STANDARD: LazyLock<Cache> = LazyLock::new(|| {
    let dir = dirs::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("sonora");
    Cache::at(dir.join("cache.sqlite"))
});

/// Stores data Sonora can fetch or reconstruct in the cache directory.
/// Calls borrow independent SQLite connections and use write-ahead logging where available.
#[derive(Clone)]
pub struct Cache {
    file: Arc<File>,
}

impl Cache {
    /// `$XDG_CACHE_HOME/sonora/cache.sqlite` and equivalent on Windows. Every caller gets the same
    /// one, so the file is prepared once and its connections are shared.
    pub fn standard() -> Self {
        STANDARD.clone()
    }

    pub fn at(path: PathBuf) -> Self {
        Self {
            file: Arc::new(File::new(path, SCHEMA, "the cache")),
        }
    }

    /// The value under `key` as `read` makes of it. `read` sees the text where sqlite holds it,
    /// so a snapshot of many megabytes is never copied before it is parsed.
    pub fn read<T>(&self, key: &str, read: impl FnOnce(&str) -> T) -> Result<Option<T>> {
        let connection = self.open()?;
        connection
            .prepare_cached(READ)
            .context("cannot read a cached value")?
            .query_row(params![key], |row| Ok(read(row.get_ref(0)?.as_str()?)))
            .optional()
            .context("cannot read a cached value")
    }

    pub fn write(&self, key: &str, value: &str, saved_at: i64) -> Result<()> {
        self.write_snapshot(key, value, saved_at, false)
    }

    /// A slow background write must not replace a more recent page.
    pub fn write_newer(&self, key: &str, value: &str, saved_at: i64) -> Result<()> {
        self.write_snapshot(key, value, saved_at, true)
    }

    fn write_snapshot(&self, key: &str, value: &str, saved_at: i64, ordered: bool) -> Result<()> {
        let connection = self.open()?;
        connection
            .prepare_cached(WRITE)
            .context("cannot prepare a cached write")?
            .execute(params![key, value, saved_at, ordered])
            .context("cannot write a cached value")?;
        Ok(())
    }

    /// Drops every key under `prefix`, which is how a whole provider is forgotten at once.
    pub fn forget(&self, prefix: &str) -> Result<()> {
        let connection = self.open()?;
        connection
            .execute(
                "DELETE FROM snapshots WHERE key LIKE ? || '%'",
                params![prefix],
            )
            .context("cannot drop cached values")?;
        Ok(())
    }

    /// The lyrics stored under `key` by format `version`, as the json they were written in.
    pub fn lyrics(&self, key: &str, version: u32) -> Result<Option<String>> {
        let connection = self.open()?;
        connection
            .prepare_cached("SELECT value FROM lyrics WHERE key = ? AND version = ?")
            .context("cannot read cached lyrics")?
            .query_row(params![key, version], |row| row.get(0))
            .optional()
            .context("cannot read cached lyrics")
    }

    /// Stores `entries` as `(key, stored_at, json)` in one transaction, then drops all but the
    /// `keep` most recently stored. An entry never replaces one stored after it, so an old
    /// answer moved in late cannot overwrite a newer one.
    pub fn keep_lyrics(
        &self,
        version: u32,
        entries: impl IntoIterator<Item = (String, i64, String)>,
        keep: usize,
    ) -> Result<()> {
        let mut connection = self.open()?;
        let transaction = connection
            .transaction()
            .context("cannot start writing lyrics")?;
        {
            let mut insert = transaction
                .prepare(
                    "INSERT INTO lyrics (key, version, stored, value) VALUES (?, ?, ?, ?)
                     ON CONFLICT(key) DO UPDATE SET version = excluded.version,
                         stored = excluded.stored, value = excluded.value
                     WHERE excluded.stored >= lyrics.stored",
                )
                .context("cannot prepare a lyrics write")?;
            for (key, stored, value) in entries {
                insert
                    .execute(params![key, version, stored, value])
                    .context("cannot write cached lyrics")?;
            }
        }
        transaction
            .execute(TRIM_LYRICS, params![keep as i64])
            .context("cannot trim cached lyrics")?;
        transaction.commit().context("cannot save cached lyrics")
    }

    /// A connection with every cache table in place, lent from the pool until it is dropped. The
    /// local scan index reaches for this directly, the way local playlists do with
    /// [`crate::Database`].
    pub fn open(&self) -> Result<Pooled> {
        self.file.pooled()
    }
}

/// Owns the setup and connection pool for one database file.
/// The first connection creates the directory, attempts to enable WAL and applies the schema.
struct File {
    path: PathBuf,
    schema: &'static str,
    /// Names the database in the errors a caller sees.
    what: &'static str,
    /// `None` until a connection prepared the file, then whether it runs in write-ahead mode.
    prepared: Mutex<Option<bool>>,
    /// Connections a [`Pooled`] gave back, ready for the next caller.
    idle: Mutex<Vec<Connection>>,
}

impl File {
    fn new(path: PathBuf, schema: &'static str, what: &'static str) -> Self {
        Self {
            path,
            schema,
            what,
            prepared: Mutex::new(None),
            idle: Mutex::new(Vec::new()),
        }
    }

    /// A new connection of its own, set up for this file. The first one this process opens
    /// prepares the file, and any other caller waits for that to finish.
    fn connect(&self) -> Result<Connection> {
        let mut prepared = self.prepared.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(ahead) = *prepared {
            drop(prepared);
            let connection = self.open()?;
            configure(&connection, ahead, self.what)?;
            return Ok(connection);
        }
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("cannot create the {} directory", self.what))?;
        }
        let connection = self.open()?;
        // The journal mode is stored in the file, so switching once per process is enough. A
        // switch that fails leaves the rollback journal in place.
        let ahead = match connection
            .pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get::<_, String>(0))
        {
            Ok(mode) if mode.eq_ignore_ascii_case("wal") => true,
            Ok(mode) => {
                log::warn!("storage: {} stays in {mode} journal mode", self.what);
                false
            }
            Err(error) => {
                log::warn!("storage: cannot switch {} to WAL: {error}", self.what);
                false
            }
        };
        connection
            .execute_batch(self.schema)
            .with_context(|| format!("cannot prepare {}", self.what))?;
        configure(&connection, ahead, self.what)?;
        *prepared = Some(ahead);
        Ok(connection)
    }

    /// A connection from the pool, or a new one when every pooled connection is lent out, so
    /// readers on several threads never queue behind one another.
    fn pooled(self: &Arc<Self>) -> Result<Pooled> {
        let idle = self
            .idle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop();
        let connection = match idle {
            Some(connection) => connection,
            None => self.connect()?,
        };
        Ok(Pooled {
            connection: Some(connection),
            file: self.clone(),
        })
    }

    fn open(&self) -> Result<Connection> {
        let connection =
            Connection::open(&self.path).with_context(|| format!("cannot open {}", self.what))?;
        connection
            .busy_timeout(Duration::from_secs(5))
            .with_context(|| format!("cannot configure {}", self.what))?;
        Ok(connection)
    }
}

/// A borrowed connection that sheds cached SQLite pages before returning to the pool.
/// A connection left inside a transaction is closed.
pub struct Pooled {
    connection: Option<Connection>,
    file: Arc<File>,
}

impl Deref for Pooled {
    type Target = Connection;

    fn deref(&self) -> &Connection {
        self.connection.as_ref().expect("a lent connection")
    }
}

impl DerefMut for Pooled {
    fn deref_mut(&mut self) -> &mut Connection {
        self.connection.as_mut().expect("a lent connection")
    }
}

impl Drop for Pooled {
    fn drop(&mut self) {
        let Some(connection) = self.connection.take() else {
            return;
        };
        if !connection.is_autocommit() {
            return;
        }
        if connection.release_memory().is_err() {
            return;
        }
        let mut idle = self
            .file
            .idle
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if idle.len() < IDLE {
            idle.push(connection);
        }
    }
}

/// Sets the per-connection limits and keeps temporary tables and sorts in memory.
/// WAL uses normal sync and caps the size of the log after a checkpoint.
fn configure(connection: &Connection, ahead: bool, what: &str) -> Result<()> {
    let configured = (|| {
        if ahead {
            connection.pragma_update(None, "synchronous", "NORMAL")?;
            connection.pragma_update(None, "journal_size_limit", LOG_LIMIT)?;
        }
        connection.pragma_update(None, "temp_store", "MEMORY")?;
        connection.pragma_update(None, "cache_size", -CACHE_KIB)
    })();
    configured.with_context(|| format!("cannot configure {what}"))
}
