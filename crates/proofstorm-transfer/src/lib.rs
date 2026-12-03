//! A cell's private store: whispers, the named values agents save from one
//! command and use in another. One 0700 directory and 0600 SQLite file per cell,
//! bound to exactly one workspace and cell. It never interprets a value.
#![allow(
    clippy::missing_errors_doc,
    reason = "all APIs return static, non-payload Error diagnostics"
)]

mod whispers;
pub use whispers::{
    Audience, MAX_AUDIENCE, WhisperError, WhisperFilter, WhisperLimits, WhisperRecord, Whispers,
};

use std::{
    fs::{self, OpenOptions},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

use rusqlite::{Connection, params};

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("private store unavailable")]
    Storage,
    #[error("invalid transfer request")]
    Invalid,
    #[error("transfer access denied or reference unavailable")]
    Access,
    #[error("transfer capacity unavailable")]
    Capacity,
    #[error("transfer identity or native operation conflict")]
    Conflict,
    #[error("transfer phase does not permit this operation")]
    Phase,
    #[error("payload capture incomplete; native outcome requires reconciliation")]
    Capture,
    #[error("payload integrity check failed")]
    Integrity,
    #[error("private payload delivery interrupted")]
    Delivery,
}

type Result<T> = std::result::Result<T, Error>;

fn ident(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
}

fn now() -> Result<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|t| t.as_secs())
        .map_err(|_| Error::Storage)
}

fn private_directory(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() && m.permissions().mode() & 0o777 == 0o700 => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new()
                .mode(0o700)
                .create(path)
                .map_err(|_| Error::Storage)
        }
        Err(_) | Ok(_) => Err(Error::Storage),
    }
}

/// Open a cell's private database: a 0700 directory, a 0600 file, and an identity
/// row that binds it to exactly one workspace and cell.
pub(crate) fn open_db(root: &Path, workspace: &str, cell: &str) -> Result<Connection> {
    if !ident(workspace) || !ident(cell) {
        return Err(Error::Invalid);
    }
    private_directory(root)?;
    let path = root.join("private.sqlite3");
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
    {
        Ok(_) => (),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            let m = fs::symlink_metadata(&path).map_err(|_| Error::Storage)?;
            if !m.is_file() || m.permissions().mode() & 0o777 != 0o600 {
                return Err(Error::Storage);
            }
        }
        Err(_) => return Err(Error::Storage),
    }
    let db = Connection::open(path).map_err(|_| Error::Storage)?;
    db.busy_timeout(std::time::Duration::from_secs(5))
        .map_err(|_| Error::Storage)?;
    db.execute_batch("PRAGMA journal_mode=DELETE; PRAGMA synchronous=FULL; PRAGMA secure_delete=ON;
        CREATE TABLE IF NOT EXISTS identity (singleton INTEGER PRIMARY KEY CHECK(singleton=1), workspace TEXT NOT NULL, cell TEXT NOT NULL, closed INTEGER NOT NULL DEFAULT 0);")
        .map_err(|_| Error::Storage)?;
    db.execute(
        "INSERT OR IGNORE INTO identity(singleton,workspace,cell) VALUES(1,?1,?2)",
        params![workspace, cell],
    )
    .map_err(|_| Error::Storage)?;
    let identity: (String, String) = db
        .query_row(
            "SELECT workspace,cell FROM identity WHERE singleton=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(|_| Error::Storage)?;
    if identity != (workspace.to_owned(), cell.to_owned()) {
        return Err(Error::Access);
    }
    Ok(db)
}
