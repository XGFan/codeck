//! SQLite index: a disposable mirror cache in the app's Caches folder (ADR-0003).
//! Opened with WAL and `synchronous=NORMAL`; rebuilt when `PRAGMA user_version` or
//! `meta.data_root` differ, except for the additive v18 → v19 change below.

pub mod reader;
pub mod schema;
pub mod text;
pub mod writer;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::{Mutex, RwLock};
use rusqlite::functions::FunctionFlags;
use rusqlite::{Connection, OpenFlags, OptionalExtension};

use crate::error::{CoreError, CoreResult};
use schema::{DDL, DROP_ALL, SCHEMA_VERSION};
use transcript::pricing::{PriceTable, Usage};

const READ_POOL_MAX: usize = 4;

/// Writer connection + read pool.
#[derive(Debug)]
pub struct Index {
    pub path: PathBuf,
    /// Read-only ([`Index::open_read_only`]): SQLite refuses every write made through it.
    writer: Mutex<Connection>,
    readers: Mutex<Vec<Connection>>,
    read_only: bool,
}

impl Index {
    /// Opens (or recreates) the index at `path` for `data_root`. An incompatible version or
    /// root mismatch, or an unreadable file, deletes `index.sqlite*` and starts over (ADR-0003).
    /// `prices` backs the `cv_cost` SQL function on the writer connection.
    pub fn open(
        path: &Path,
        data_root: &Path,
        prices: Arc<RwLock<PriceTable>>,
    ) -> CoreResult<Self> {
        let root = data_root.display().to_string();
        let conn = match open_valid(path, &root) {
            Ok(Some((mut conn, version))) => {
                if version == 18 {
                    upgrade_usage(&mut conn)?;
                }
                conn
            }
            Ok(None) | Err(_) => {
                delete_db_files(path);
                let conn = open_conn(path)?;
                create(&conn, &root)?;
                conn
            }
        };
        register_cost_fn(&conn, prices)?;
        conn.create_scalar_function(
            "cv_han_pairs",
            1,
            FunctionFlags::SQLITE_UTF8
                | FunctionFlags::SQLITE_DETERMINISTIC
                | FunctionFlags::SQLITE_INNOCUOUS,
            |ctx| Ok(text::han_pairs(ctx.get_raw(0).as_str()?)),
        )?;
        Ok(Index {
            path: path.to_path_buf(),
            writer: Mutex::new(conn),
            readers: Mutex::new(Vec::new()),
            read_only: false,
        })
    }

    /// Opens an existing index without changing anything: no directory, database, journal mode
    /// or `user_version` is created or written, and a missing index or one built by another
    /// version or for another data root is an error, not a rebuild.
    pub fn open_read_only(path: &Path, data_root: &Path) -> CoreResult<Self> {
        if !path.is_file() {
            return Err(CoreError::IndexUnavailable("索引不存在".into()));
        }
        let conn = open_read_only_conn(path)?;
        let version: u32 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if version != SCHEMA_VERSION {
            return Err(CoreError::IndexUnavailable(
                "索引版本与 CLI 不一致，请升级 CoDeck".into(),
            ));
        }
        let stored_root = meta_value(&conn, "data_root")?;
        if stored_root.as_deref() != Some(data_root.display().to_string().as_str()) {
            return Err(CoreError::IndexUnavailable(
                "索引对应的数据目录与当前不一致".into(),
            ));
        }
        Ok(Index {
            path: path.to_path_buf(),
            writer: Mutex::new(conn),
            readers: Mutex::new(Vec::new()),
            read_only: true,
        })
    }

    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    /// Runs `f` with the (single) writer connection.
    pub fn write<T>(&self, f: impl FnOnce(&mut Connection) -> CoreResult<T>) -> CoreResult<T> {
        let mut conn = self.writer.lock();
        f(&mut conn)
    }

    /// Runs `f` with a pooled read connection.
    pub fn read<T>(&self, f: impl FnOnce(&Connection) -> CoreResult<T>) -> CoreResult<T> {
        let pooled = self.readers.lock().pop();
        let conn = match pooled {
            Some(c) => c,
            None if self.read_only => open_read_only_conn(&self.path)?,
            None => open_conn(&self.path)?,
        };
        let out = f(&conn);
        let mut pool = self.readers.lock();
        if pool.len() < READ_POOL_MAX {
            pool.push(conn);
        }
        out
    }

    /// Drops every table and recreates the schema in place (readers keep working).
    pub fn reset(&self) -> CoreResult<()> {
        self.write(|conn| {
            let root = meta_value(conn, "data_root")?.unwrap_or_default();
            conn.execute_batch(&format!("BEGIN; {DROP_ALL} COMMIT;"))?;
            create(conn, &root)?;
            conn.execute_batch("VACUUM;")?;
            Ok(())
        })
    }
}

/// See [`writer::COST_EXPR`].
fn register_cost_fn(conn: &Connection, prices: Arc<RwLock<PriceTable>>) -> CoreResult<()> {
    conn.create_scalar_function("cv_cost", 8, FunctionFlags::SQLITE_UTF8, move |ctx| {
        let model: Option<String> = ctx.get(0)?;
        let tok = |i| ctx.get::<i64>(i).map(|v| v.max(0) as f64);
        let fast = ctx.get::<i64>(6)? != 0;
        let usage = Usage::from_tokens(tok(1)?, tok(2)?, tok(3)?, tok(4)?, tok(5)?, fast);
        Ok(prices.read().cost(model.as_deref(), &usage, ctx.get(7)?))
    })?;
    Ok(())
}

fn open_conn(path: &Path) -> CoreResult<Connection> {
    let conn = Connection::open(path)?;
    conn.busy_timeout(Duration::from_secs(10))?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "temp_store", "MEMORY")?;
    Ok(conn)
}

/// A connection that cannot write. Without a `-wal` file (no writer has the index open) it is
/// opened immutable, because SQLite would otherwise create `-wal` and `-shm` next to the database
/// even for a read-only connection; a writer starting during that read may give it an inconsistent
/// view, which ends with the command.
fn open_read_only_conn(path: &Path) -> CoreResult<Connection> {
    let mut wal = path.as_os_str().to_owned();
    wal.push("-wal");
    let immutable = if Path::new(&wal).exists() {
        ""
    } else {
        "&immutable=1"
    };
    // `%`, `?` and `#` are the characters a SQLite URI path gives a meaning to.
    let file = path
        .display()
        .to_string()
        .replace('%', "%25")
        .replace('?', "%3f")
        .replace('#', "%23");
    let conn = Connection::open_with_flags(
        format!("file:{file}?mode=ro{immutable}"),
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(Duration::from_secs(10))?;
    conn.pragma_update(None, "temp_store", "MEMORY")?;
    Ok(conn)
}

fn meta_value(conn: &Connection, key: &str) -> CoreResult<Option<String>> {
    Ok(conn
        .query_row("SELECT value FROM meta WHERE key=?1", [key], |r| r.get(0))
        .optional()?)
}

/// Opens an existing compatible index with its version only if the data root matches.
fn open_valid(path: &Path, root: &str) -> CoreResult<Option<(Connection, u32)>> {
    if !path.exists() {
        return Ok(None);
    }
    let conn = open_conn(path)?;
    let version: u32 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version != SCHEMA_VERSION && !(version == 18 && SCHEMA_VERSION == 19) {
        return Ok(None);
    }
    let stored_root = meta_value(&conn, "data_root")?;
    Ok((stored_root.as_deref() == Some(root)).then_some((conn, version)))
}

/// A replaced ledger can leave requests only in the v18 index. Keep them and the replay
/// position. Run outside `open_valid`: an ALTER failure must roll back, not trigger deletion.
fn upgrade_usage(conn: &mut Connection) -> CoreResult<()> {
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    // Another writer might have upgraded it before we got the lock.
    let version: u32 = tx.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version == 18 {
        tx.execute_batch(
            "ALTER TABLE api_requests ADD COLUMN canonical_model TEXT;
             ALTER TABLE api_requests ADD COLUMN estimated_cost REAL;",
        )?;
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    } else if version != SCHEMA_VERSION {
        return Err(CoreError::Internal("索引版本在升级时已变化".into()));
    }
    tx.commit()?;
    Ok(())
}

fn create(conn: &Connection, root: &str) -> CoreResult<()> {
    conn.execute_batch(&format!("BEGIN; {DDL} COMMIT;"))?;
    conn.execute(
        "INSERT INTO meta(key, value) VALUES ('data_root', ?1)",
        [root],
    )?;
    conn.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    Ok(())
}

#[allow(clippy::disallowed_methods, reason = "the app's own cache")]
fn delete_db_files(path: &Path) {
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let mut p = path.as_os_str().to_owned();
        p.push(suffix);
        let _ = std::fs::remove_file(PathBuf::from(p));
    }
}
