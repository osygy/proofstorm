//! Whispers: named private values in a cell's private database. An agent sees
//! its own whispers, those shared with the whole cell, and those shared with it
//! by name. Only the controller reads a value, to put it into a command; nothing
//! here infers what a value means.
use crate::{ident, now, open_db};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WhisperError {
    #[error("whisper storage unavailable")]
    Storage,
    #[error("invalid whisper request")]
    Invalid,
    #[error("no whisper named {0:?}")]
    NotFound(Vec<String>),
    #[error("another agent already shares a whisper named {0:?}")]
    Taken(String),
    #[error("only the agent that saved {0:?} can delete it")]
    NotOwner(String),
    #[error("cell whisper limit reached: {0}")]
    Capacity(&'static str),
}

type Result<T> = std::result::Result<T, WhisperError>;

fn storage<E>(_: E) -> WhisperError {
    WhisperError::Storage
}

/// Per-cell limits. Defaults are sized for large swarms; operators may lower them.
#[derive(Debug, Clone, Copy)]
pub struct WhisperLimits {
    pub count: u64,
    pub bytes: u64,
}

impl Default for WhisperLimits {
    fn default() -> Self {
        Self {
            count: 1_000_000,
            bytes: 256 * 1024 * 1024,
        }
    }
}

/// Who besides its owner can use a whisper.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Audience {
    /// Only the agent that saved it.
    Owner,
    /// Every agent on the cell.
    Cell,
    /// These agents. The owner is always included and need not be named.
    Agents(BTreeSet<String>),
}

/// Most agents one whisper can be shared with by name.
pub const MAX_AUDIENCE: usize = 64;

/// A whisper as agents see it: never its content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WhisperRecord {
    pub name: String,
    /// The agent that saved it.
    pub owner: String,
    pub mine: bool,
    pub shared: bool,
    /// The agents it is shared with by name; empty when it is the whole cell's
    /// or only its owner's.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub shared_with: Vec<String>,
    pub kind: String,
    pub bytes: u64,
    pub sha256: String,
    pub saved_at_unix: u64,
    pub saved_by_operation: String,
    pub uses: u64,
    pub revealed: bool,
}

/// Which whispers a listing keeps besides visibility: `None` keeps all.
#[derive(Debug, Clone, Copy, Default)]
pub struct WhisperFilter<'a> {
    pub kind: Option<&'a str>,
    pub owner: Option<&'a str>,
}

pub struct Whispers {
    db: Connection,
    limits: WhisperLimits,
}

const COLUMNS: &str =
    "name, owner, shared, kind, bytes, sha256, saved_at, operation, uses, revealed,
    (SELECT group_concat(principal) FROM whisper_audience a
     WHERE a.owner=whispers.owner AND a.name=whispers.name)";

/// Whether agent `?1` can use a row of `whispers`: it owns it, or it is shared
/// with the whole cell (shared, with no audience rows), or with `?1` by name.
const VISIBLE: &str = "(owner=?1 OR (shared=1 AND (
    NOT EXISTS (SELECT 1 FROM whisper_audience a
                WHERE a.owner=whispers.owner AND a.name=whispers.name)
    OR EXISTS (SELECT 1 FROM whisper_audience a
               WHERE a.owner=whispers.owner AND a.name=whispers.name AND a.principal=?1))))";

/// Rows after name `?2` that match a [`WhisperFilter`] in `?3` (kind) and `?4` (owner).
const AFTER: &str = "name>?2 AND (?3 IS NULL OR kind=?3) AND (?4 IS NULL OR owner=?4)";

/// SQLite stores integers as i64; every count and size here is non-negative.
fn unsigned(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<u64> {
    u64::try_from(row.get::<_, i64>(index)?).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(
            index,
            rusqlite::types::Type::Integer,
            error.into(),
        )
    })
}

fn signed(value: u64) -> Result<i64> {
    i64::try_from(value).map_err(|_| WhisperError::Invalid)
}

/// The agents a whisper is shared with by name, without its owner.
fn named_agents<'a>(owner: &str, audience: &'a Audience) -> Result<Vec<&'a str>> {
    let Audience::Agents(agents) = audience else {
        return Ok(Vec::new());
    };
    let agents: Vec<&str> = agents
        .iter()
        .map(String::as_str)
        .filter(|agent| *agent != owner)
        .collect();
    if agents.len() > MAX_AUDIENCE || !agents.iter().all(|agent| ident(agent)) {
        return Err(WhisperError::Invalid);
    }
    Ok(agents)
}

/// Replace who a whisper is shared with by name.
fn set_audience(db: &Connection, owner: &str, name: &str, agents: &[&str]) -> Result<()> {
    db.execute(
        "DELETE FROM whisper_audience WHERE owner=?1 AND name=?2",
        params![owner, name],
    )
    .map_err(storage)?;
    for agent in agents {
        db.execute(
            "INSERT OR IGNORE INTO whisper_audience(owner,name,principal) VALUES(?1,?2,?3)",
            params![owner, name, agent],
        )
        .map_err(storage)?;
    }
    Ok(())
}

fn record(principal: &str, row: &rusqlite::Row<'_>) -> rusqlite::Result<WhisperRecord> {
    let mut shared_with: Vec<String> = row
        .get::<_, Option<String>>(10)?
        .map(|names| names.split(',').map(str::to_owned).collect())
        .unwrap_or_default();
    shared_with.sort();
    let owner: String = row.get(1)?;
    Ok(WhisperRecord {
        name: row.get(0)?,
        mine: owner == principal,
        owner,
        shared: row.get(2)?,
        shared_with,
        kind: row.get(3)?,
        bytes: unsigned(row, 4)?,
        sha256: row.get(5)?,
        saved_at_unix: unsigned(row, 6)?,
        saved_by_operation: row.get(7)?,
        uses: unsigned(row, 8)?,
        revealed: row.get(9)?,
    })
}

impl Whispers {
    pub fn open(root: &Path, workspace: &str, cell: &str, limits: WhisperLimits) -> Result<Self> {
        let db = open_db(root, workspace, cell).map_err(storage)?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS whispers (owner TEXT NOT NULL, name TEXT NOT NULL,
                shared INTEGER NOT NULL, kind TEXT NOT NULL, bytes INTEGER NOT NULL,
                sha256 TEXT NOT NULL, saved_at INTEGER NOT NULL, operation TEXT NOT NULL,
                uses INTEGER NOT NULL DEFAULT 0, revealed INTEGER NOT NULL DEFAULT 0,
                body BLOB NOT NULL, PRIMARY KEY (owner, name));
            CREATE UNIQUE INDEX IF NOT EXISTS whispers_shared ON whispers(name) WHERE shared=1;
            CREATE TABLE IF NOT EXISTS whisper_audience (owner TEXT NOT NULL,
                name TEXT NOT NULL, principal TEXT NOT NULL,
                PRIMARY KEY (owner, name, principal));
            CREATE TABLE IF NOT EXISTS whisper_usage (singleton INTEGER PRIMARY KEY
                CHECK(singleton=1), count INTEGER NOT NULL, bytes INTEGER NOT NULL);
            INSERT OR IGNORE INTO whisper_usage VALUES (1, 0, 0);",
        )
        .map_err(storage)?;
        Ok(Self { db, limits })
    }

    /// Whether `owner` may start a command that saves `names`: every name it
    /// doesn't already hold must fit the count cap, and the cell must not be full.
    pub fn room(&self, owner: &str, names: &[&str]) -> Result<()> {
        let (count, bytes, limits) = self.usage()?;
        let mut new = 0;
        for name in names {
            let held: bool = self
                .db
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM whispers WHERE owner=?1 AND name=?2)",
                    params![owner, name],
                    |r| r.get(0),
                )
                .map_err(storage)?;
            new += u64::from(!held);
        }
        if count + new > limits.count {
            return Err(WhisperError::Capacity("whisper count"));
        }
        if bytes >= limits.bytes {
            return Err(WhisperError::Capacity("whisper bytes"));
        }
        Ok(())
    }

    /// Whisper count and bytes in the cell, with its caps.
    pub fn usage(&self) -> Result<(u64, u64, WhisperLimits)> {
        self.db
            .query_row(
                "SELECT count, bytes FROM whisper_usage WHERE singleton=1",
                [],
                |r| Ok((unsigned(r, 0)?, unsigned(r, 1)?)),
            )
            .map(|(count, bytes)| (count, bytes, self.limits))
            .map_err(storage)
    }

    /// Save or replace `owner`'s whisper, with who else can use it. Replacing
    /// keeps the name's owner and replaces its audience; a name shared beyond its
    /// owner stays unique in the cell.
    pub fn save(
        &mut self,
        owner: &str,
        name: &str,
        audience: &Audience,
        kind: &str,
        operation: &str,
        value: &[u8],
    ) -> Result<WhisperRecord> {
        let agents = named_agents(owner, audience)?;
        if !ident(owner)
            || !ident(name)
            || operation.is_empty()
            || operation.len() > 256
            || operation.contains('\0')
            || value.is_empty()
        {
            return Err(WhisperError::Invalid);
        }
        // Naming only yourself shares with no one.
        let shared = matches!(audience, Audience::Cell) || !agents.is_empty();
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage)?;
        if shared {
            let holder: Option<String> = tx
                .query_row(
                    "SELECT owner FROM whispers WHERE name=?1 AND shared=1",
                    [name],
                    |r| r.get(0),
                )
                .optional()
                .map_err(storage)?;
            if holder.is_some_and(|holder| holder != owner) {
                return Err(WhisperError::Taken(name.into()));
            }
        }
        let previous: Option<u64> = tx
            .query_row(
                "SELECT bytes FROM whispers WHERE owner=?1 AND name=?2",
                params![owner, name],
                |r| unsigned(r, 0),
            )
            .optional()
            .map_err(storage)?;
        let (count, bytes): (u64, u64) = tx
            .query_row(
                "SELECT count, bytes FROM whisper_usage WHERE singleton=1",
                [],
                |r| Ok((unsigned(r, 0)?, unsigned(r, 1)?)),
            )
            .map_err(storage)?;
        let size = value.len() as u64;
        let count = count + u64::from(previous.is_none());
        let bytes = bytes - previous.unwrap_or(0) + size;
        // Caps are checked by `room` before a command runs. A save after the
        // command ran is never refused for size: refusing would lose a value the
        // command already made, such as a token a wallet sent.
        let sha256 = format!("{:x}", <sha2::Sha256 as sha2::Digest>::digest(value));
        let saved_at = now().map_err(storage)?;
        tx.execute(
            "INSERT INTO whispers(owner,name,shared,kind,bytes,sha256,saved_at,operation,body)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)
             ON CONFLICT(owner,name) DO UPDATE SET shared=?3, kind=?4, bytes=?5, sha256=?6,
               saved_at=?7, operation=?8, body=?9, uses=0, revealed=0",
            params![
                owner,
                name,
                shared,
                kind,
                signed(size)?,
                sha256,
                signed(saved_at)?,
                operation,
                value
            ],
        )
        .map_err(|error| match error {
            rusqlite::Error::SqliteFailure(failure, _)
                if failure.code == rusqlite::ErrorCode::ConstraintViolation =>
            {
                WhisperError::Taken(name.into())
            }
            _ => WhisperError::Storage,
        })?;
        tx.execute(
            "UPDATE whisper_usage SET count=?1, bytes=?2 WHERE singleton=1",
            params![signed(count)?, signed(bytes)?],
        )
        .map_err(storage)?;
        set_audience(&tx, owner, name, &agents)?;
        let saved = tx
            .query_row(
                &format!("SELECT {COLUMNS} FROM whispers WHERE owner=?1 AND name=?2"),
                params![owner, name],
                |row| record(owner, row),
            )
            .map_err(storage)?;
        tx.commit().map_err(storage)?;
        Ok(saved)
    }

    /// Values for each name: the caller's own whisper first, else one shared with it.
    /// Every missing name is reported together. Reading changes nothing.
    pub fn resolve(
        &self,
        principal: &str,
        names: &BTreeSet<String>,
    ) -> Result<BTreeMap<String, Vec<u8>>> {
        let mut values = BTreeMap::new();
        let mut missing = Vec::new();
        for name in names {
            match self.lookup(principal, name)? {
                Some((_, body)) => {
                    values.insert(name.clone(), body);
                }
                None => missing.push(name.clone()),
            }
        }
        if !missing.is_empty() {
            return Err(WhisperError::NotFound(missing));
        }
        Ok(values)
    }

    /// Count one use of each name, once a command that uses them has started.
    pub fn used(&mut self, principal: &str, names: &BTreeSet<String>) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage)?;
        for name in names {
            tx.execute(
                &format!(
                    "UPDATE whispers SET uses=uses+1 WHERE rowid=(SELECT rowid FROM whispers
                     WHERE name=?2 AND {VISIBLE} ORDER BY owner=?1 DESC LIMIT 1)"
                ),
                params![principal, name],
            )
            .map_err(storage)?;
        }
        tx.commit().map_err(storage)
    }

    /// Whether `name` is shared, with anyone, by an agent other than `owner`.
    pub fn taken(&self, owner: &str, name: &str) -> Result<bool> {
        self.db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM whispers WHERE name=?1 AND shared=1 AND owner<>?2)",
                params![name, owner],
                |r| r.get(0),
            )
            .map_err(storage)
    }

    fn lookup(&self, principal: &str, name: &str) -> Result<Option<(String, Vec<u8>)>> {
        self.db
            .query_row(
                &format!(
                    "SELECT owner, body FROM whispers WHERE name=?2 AND {VISIBLE}
                     ORDER BY owner=?1 DESC LIMIT 1"
                ),
                params![principal, name],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(storage)
    }

    /// Whispers the caller can use that `filter` keeps, by name, after `after`.
    pub fn list(
        &self,
        principal: &str,
        filter: &WhisperFilter<'_>,
        after: &str,
        limit: u32,
    ) -> Result<Vec<WhisperRecord>> {
        let mut statement = self
            .db
            .prepare(&format!(
                "SELECT {COLUMNS} FROM whispers WHERE {VISIBLE} AND {AFTER}
                 ORDER BY name, owner=?1 DESC LIMIT ?5"
            ))
            .map_err(storage)?;
        statement
            .query_map(
                params![principal, after, filter.kind, filter.owner, limit],
                |row| record(principal, row),
            )
            .map_err(storage)?
            .collect::<std::result::Result<_, _>>()
            .map_err(storage)
    }

    /// The same whispers as [`Whispers::list`], each lent with its value to
    /// `visit` until it returns false: a search reads values where they are
    /// kept, one at a time. Reading changes nothing.
    pub fn scan(
        &self,
        principal: &str,
        filter: &WhisperFilter<'_>,
        after: &str,
        mut visit: impl FnMut(WhisperRecord, &[u8]) -> bool,
    ) -> Result<()> {
        let mut statement = self
            .db
            .prepare(&format!(
                "SELECT {COLUMNS}, body FROM whispers WHERE {VISIBLE} AND {AFTER}
                 ORDER BY name, owner=?1 DESC"
            ))
            .map_err(storage)?;
        let mut rows = statement
            .query(params![principal, after, filter.kind, filter.owner])
            .map_err(storage)?;
        while let Some(row) = rows.next().map_err(storage)? {
            let found = record(principal, row).map_err(storage)?;
            let value = row
                .get_ref(11)
                .map_err(storage)?
                .as_blob()
                .map_err(storage)?;
            if !visit(found, value) {
                break;
            }
        }
        Ok(())
    }

    /// One whisper and its value. `reveal` records that the agent saw the raw value.
    pub fn read(
        &mut self,
        principal: &str,
        name: &str,
        reveal: bool,
    ) -> Result<(WhisperRecord, Vec<u8>)> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage)?;
        let found: Option<(String, Vec<u8>)> = tx
            .query_row(
                &format!(
                    "SELECT owner, body FROM whispers WHERE name=?2 AND {VISIBLE}
                     ORDER BY owner=?1 DESC LIMIT 1"
                ),
                params![principal, name],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(storage)?;
        let (owner, body) = found.ok_or_else(|| WhisperError::NotFound(vec![name.into()]))?;
        if reveal {
            tx.execute(
                "UPDATE whispers SET revealed=1 WHERE owner=?1 AND name=?2",
                params![owner, name],
            )
            .map_err(storage)?;
        }
        let found = tx
            .query_row(
                &format!("SELECT {COLUMNS} FROM whispers WHERE owner=?1 AND name=?2"),
                params![owner, name],
                |row| record(principal, row),
            )
            .map_err(storage)?;
        tx.commit().map_err(storage)?;
        Ok((found, body))
    }

    /// Delete the caller's own whisper.
    pub fn delete(&mut self, principal: &str, name: &str) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage)?;
        let bytes: Option<u64> = tx
            .query_row(
                "SELECT bytes FROM whispers WHERE owner=?1 AND name=?2",
                params![principal, name],
                |r| unsigned(r, 0),
            )
            .optional()
            .map_err(storage)?;
        let Some(bytes) = bytes else {
            // Only say someone else owns it when the caller can see it at all.
            let visible: bool = tx
                .query_row(
                    &format!("SELECT EXISTS(SELECT 1 FROM whispers WHERE name=?2 AND {VISIBLE})"),
                    params![principal, name],
                    |r| r.get(0),
                )
                .map_err(storage)?;
            return Err(if visible {
                WhisperError::NotOwner(name.into())
            } else {
                WhisperError::NotFound(vec![name.into()])
            });
        };
        tx.execute(
            "DELETE FROM whispers WHERE owner=?1 AND name=?2",
            params![principal, name],
        )
        .map_err(storage)?;
        tx.execute(
            "DELETE FROM whisper_audience WHERE owner=?1 AND name=?2",
            params![principal, name],
        )
        .map_err(storage)?;
        tx.execute(
            "UPDATE whisper_usage SET count=count-1, bytes=bytes-?1 WHERE singleton=1",
            [signed(bytes)?],
        )
        .map_err(storage)?;
        tx.commit().map_err(storage)
    }

    /// Names the caller can use that are closest to `name`, for a not-found hint.
    pub fn closest(&self, principal: &str, name: &str) -> Result<Vec<String>> {
        let mut statement = self
            .db
            .prepare(&format!(
                "SELECT DISTINCT name FROM whispers WHERE {VISIBLE}
                 ORDER BY (substr(name,1,3)=substr(?2,1,3)) DESC, abs(length(name)-length(?2)), name
                 LIMIT 5"
            ))
            .map_err(storage)?;
        statement
            .query_map(params![principal, name], |r| r.get(0))
            .map_err(storage)?
            .collect::<std::result::Result<_, _>>()
            .map_err(storage)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Everything `principal` can use, first page.
    fn listing(w: &Whispers, principal: &str) -> Vec<WhisperRecord> {
        w.list(principal, &WhisperFilter::default(), "", 10)
            .unwrap()
    }

    fn store(limits: WhisperLimits) -> (tempfile::TempDir, Whispers) {
        let root = tempfile::tempdir().unwrap();
        let whispers =
            Whispers::open(&root.path().join("cell"), "workspace", "cell", limits).unwrap();
        (root, whispers)
    }

    #[test]
    fn agents_see_their_own_and_shared_whispers_only() {
        let (_root, mut w) = store(WhisperLimits::default());
        w.save(
            "alice",
            "tok",
            &Audience::Owner,
            "cashu_token",
            "op-1",
            b"alice-token",
        )
        .unwrap();
        w.save(
            "alice",
            "inv",
            &Audience::Cell,
            "bolt11",
            "op-2",
            b"alice-invoice",
        )
        .unwrap();
        w.save(
            "bob",
            "tok",
            &Audience::Owner,
            "cashu_token",
            "op-3",
            b"bob-token",
        )
        .unwrap();
        let names = |list: Vec<WhisperRecord>| {
            list.into_iter()
                .map(|r| (r.name, r.mine))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            names(listing(&w, "bob")),
            [("inv".to_owned(), false), ("tok".to_owned(), true)]
        );
        let values = w
            .resolve("bob", &BTreeSet::from(["tok".into(), "inv".into()]))
            .unwrap();
        assert_eq!(values["tok"], b"bob-token", "own whisper wins");
        assert_eq!(values["inv"], b"alice-invoice");
        assert_eq!(
            w.resolve("carol", &BTreeSet::from(["tok".into(), "zzz".into()])),
            Err(WhisperError::NotFound(vec!["tok".into(), "zzz".into()]))
        );
        assert_eq!(listing(&w, "alice")[0].uses, 0, "resolving is a read");
        w.used("bob", &BTreeSet::from(["tok".into(), "inv".into()]))
            .unwrap();
        let alice = listing(&w, "alice");
        assert_eq!((alice[0].name.as_str(), alice[0].uses), ("inv", 1));
        assert_eq!(
            (alice[1].name.as_str(), alice[1].uses),
            ("tok", 0),
            "bob used his own tok"
        );
        assert!(w.taken("bob", "inv").unwrap() && !w.taken("alice", "inv").unwrap());
    }

    #[test]
    fn shared_names_are_unique_and_only_owners_delete() {
        let (_root, mut w) = store(WhisperLimits::default());
        w.save("alice", "inv", &Audience::Cell, "bolt11", "op-1", b"one")
            .unwrap();
        assert_eq!(
            w.save("bob", "inv", &Audience::Cell, "bolt11", "op-2", b"two"),
            Err(WhisperError::Taken("inv".into()))
        );
        w.save("bob", "inv", &Audience::Owner, "bolt11", "op-2", b"two")
            .unwrap();
        assert_eq!(
            w.delete("carol", "inv"),
            Err(WhisperError::NotOwner("inv".into()))
        );
        assert_eq!(
            w.delete("carol", "none"),
            Err(WhisperError::NotFound(vec!["none".into()]))
        );
        w.delete("alice", "inv").unwrap();
        assert_eq!(
            w.resolve("carol", &BTreeSet::from(["inv".into()]))
                .unwrap_err(),
            WhisperError::NotFound(vec!["inv".into()])
        );
    }

    #[test]
    fn whispers_shared_by_name_reach_only_those_agents() {
        let (_root, mut w) = store(WhisperLimits::default());
        let bob = Audience::Agents(BTreeSet::from(["bob".into(), "alice".into()]));
        let saved = w
            .save("alice", "tok", &bob, "cashu_token", "op-1", b"alice-token")
            .unwrap();
        assert!(saved.shared, "shared beyond its owner");
        assert_eq!(saved.shared_with, ["bob"], "the owner is implied");
        let one = |name: &str| BTreeSet::from([name.to_owned()]);
        assert_eq!(
            w.resolve("bob", &one("tok")).unwrap()["tok"],
            b"alice-token"
        );
        assert_eq!(
            w.resolve("alice", &one("tok")).unwrap()["tok"],
            b"alice-token"
        );
        assert_eq!(
            w.resolve("carol", &one("tok")),
            Err(WhisperError::NotFound(vec!["tok".into()]))
        );
        assert!(listing(&w, "carol").is_empty());
        assert!(w.closest("carol", "tok").unwrap().is_empty());
        assert_eq!(
            w.read("carol", "tok", true),
            Err(WhisperError::NotFound(vec!["tok".into()]))
        );
        assert_eq!(
            w.delete("carol", "tok"),
            Err(WhisperError::NotFound(vec!["tok".into()])),
            "an agent left out is not told the whisper exists"
        );
        assert_eq!(
            w.delete("bob", "tok"),
            Err(WhisperError::NotOwner("tok".into()))
        );
        let listed = listing(&w, "bob");
        assert_eq!(
            (listed.len(), listed[0].mine, listed[0].shared_with.clone()),
            (1, false, vec!["bob".to_owned()])
        );
        w.used("carol", &one("tok")).unwrap();
        assert_eq!(listing(&w, "alice")[0].uses, 0, "carol used nothing");
        w.used("bob", &one("tok")).unwrap();
        assert_eq!(listing(&w, "alice")[0].uses, 1);

        // A name shared with some agents is still unique in the cell.
        assert_eq!(
            w.save("carol", "tok", &Audience::Cell, "text", "op-2", b"carol"),
            Err(WhisperError::Taken("tok".into()))
        );
        w.save("carol", "tok", &Audience::Owner, "text", "op-2", b"carol")
            .unwrap();
        assert_eq!(w.resolve("carol", &one("tok")).unwrap()["tok"], b"carol");

        // Re-saving replaces the audience; naming only yourself shares with no one.
        let carol = Audience::Agents(BTreeSet::from(["carol".into()]));
        w.save("alice", "tok", &carol, "text", "op-3", b"again")
            .unwrap();
        assert_eq!(
            w.resolve("bob", &one("tok")),
            Err(WhisperError::NotFound(vec!["tok".into()]))
        );
        assert_eq!(
            w.resolve("carol", &one("tok")).unwrap()["tok"],
            b"carol",
            "own first"
        );
        let me = Audience::Agents(BTreeSet::from(["alice".into()]));
        assert!(
            !w.save("alice", "tok", &me, "text", "op-4", b"mine")
                .unwrap()
                .shared
        );
        w.delete("alice", "tok").unwrap();
        let rows: i64 =
            w.db.query_row("SELECT count(*) FROM whisper_audience", [], |r| r.get(0))
                .unwrap();
        assert_eq!(rows, 0, "deleting removes the audience too");

        let crowd = (0..=MAX_AUDIENCE).map(|i| format!("agent-{i}")).collect();
        assert_eq!(
            w.save(
                "alice",
                "big",
                &Audience::Agents(crowd),
                "text",
                "op-5",
                b"x"
            ),
            Err(WhisperError::Invalid)
        );
        let odd = Audience::Agents(BTreeSet::from(["bob carol".into()]));
        assert_eq!(
            w.save("alice", "odd", &odd, "text", "op-6", b"x"),
            Err(WhisperError::Invalid)
        );
    }

    #[test]
    fn limits_count_replacements_once_and_reads_record_reveals() {
        let (_root, mut w) = store(WhisperLimits {
            count: 2,
            bytes: 10,
        });
        w.room("a", &["x"]).unwrap();
        w.save("a", "x", &Audience::Owner, "text", "op-1", b"12345")
            .unwrap();
        w.save("a", "x", &Audience::Owner, "text", "op-2", b"1234567")
            .unwrap();
        w.room("a", &["x", "y"])
            .expect("one new name fits the count cap");
        w.save("a", "y", &Audience::Owner, "text", "op-3", b"123")
            .unwrap();
        assert_eq!(
            w.room("a", &["z"]),
            Err(WhisperError::Capacity("whisper count"))
        );
        assert_eq!(
            w.room("a", &["x"]),
            Err(WhisperError::Capacity("whisper bytes")),
            "a full cell starts no saving command, even a replacement"
        );
        // A command that already ran still saves: a value is never lost to a cap.
        w.save("a", "y", &Audience::Owner, "text", "op-5", b"12345")
            .unwrap();
        assert_eq!(w.usage().unwrap().1, 12);
        w.delete("a", "y").unwrap();
        w.room("a", &["z"]).unwrap();
        w.save("a", "z", &Audience::Owner, "text", "op-6", b"123")
            .unwrap();
        let (seen, value) = w.read("a", "x", true).unwrap();
        assert_eq!(value, b"1234567");
        assert!(seen.revealed && seen.mine);
        assert_eq!(w.closest("a", "xx").unwrap(), ["x", "z"]);
    }

    #[test]
    fn listings_filter_by_kind_and_owner_and_scans_lend_values_in_order() {
        let (_root, mut w) = store(WhisperLimits::default());
        w.save(
            "alice",
            "a-tok",
            &Audience::Cell,
            "cashu_token",
            "op-1",
            b"t1",
        )
        .unwrap();
        w.save("alice", "b-inv", &Audience::Owner, "bolt11", "op-2", b"i1")
            .unwrap();
        w.save(
            "bob",
            "c-tok",
            &Audience::Cell,
            "cashu_token",
            "op-3",
            b"t2",
        )
        .unwrap();
        w.save(
            "bob",
            "d-tok",
            &Audience::Owner,
            "cashu_token",
            "op-4",
            b"t3",
        )
        .unwrap();
        let names = |filter: WhisperFilter<'_>| {
            w.list("alice", &filter, "", 10)
                .unwrap()
                .into_iter()
                .map(|r| (r.name, r.owner))
                .collect::<Vec<_>>()
        };
        let pair = |name: &str, owner: &str| (name.to_owned(), owner.to_owned());
        assert_eq!(
            names(WhisperFilter::default()),
            [
                pair("a-tok", "alice"),
                pair("b-inv", "alice"),
                pair("c-tok", "bob")
            ],
            "bob's own d-tok stays his"
        );
        let tokens = WhisperFilter {
            kind: Some("cashu_token"),
            owner: None,
        };
        assert_eq!(
            names(tokens),
            [pair("a-tok", "alice"), pair("c-tok", "bob")]
        );
        let bobs = WhisperFilter {
            kind: None,
            owner: Some("bob"),
        };
        assert_eq!(names(bobs), [pair("c-tok", "bob")]);

        let mut seen = Vec::new();
        w.scan(
            "alice",
            &WhisperFilter::default(),
            "a-tok",
            |record, value| {
                seen.push((record.name, value.to_vec()));
                seen.is_empty()
            },
        )
        .unwrap();
        assert_eq!(
            seen,
            [("b-inv".to_owned(), b"i1".to_vec())],
            "after a-tok, stopping when told"
        );
        let mut all = Vec::new();
        w.scan("alice", &tokens, "", |record, value| {
            all.push((record.name, value.to_vec()));
            true
        })
        .unwrap();
        assert_eq!(
            all,
            [
                ("a-tok".to_owned(), b"t1".to_vec()),
                ("c-tok".to_owned(), b"t2".to_vec())
            ]
        );
        assert_eq!(listing(&w, "alice")[0].uses, 0, "scanning is a read");
    }
}
