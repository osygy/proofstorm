//! A cell's board. A post is a `board_post` action whose request is the post;
//! `board_posts` and `board_audience` index it for listing and search, written
//! in the same transaction. Every read returns only posts the caller is in the
//! audience of.
use super::{Capability, CellOperation, Finished, Store, StoreError, operation_artifact, params};
use proofstorm_core::{
    OperationKind,
    board::{Audience, BoardFilter, BoardHeader, BoardPost, PART_READS, PartKind},
    digest_json,
};
use proofstorm_view::{BoardReadBy, BoardTopic};
use rusqlite::{Connection, OptionalExtension};

/// Most posts on one cell's board.
pub const MAX_BOARD_POSTS: u64 = 100_000;
/// Most post bytes on one cell's board.
pub const MAX_BOARD_BYTES: u64 = 256 * 1024 * 1024;

/// One page of a board, newest first, and the number to continue below when
/// there are more.
pub type BoardPage<T> = (Vec<T>, Option<u64>);

pub(super) fn initialize_schema(db: &Connection) -> Result<(), StoreError> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS board_posts(
           workspace_id TEXT NOT NULL, action_id TEXT NOT NULL, instance_id TEXT NOT NULL,
           post INTEGER NOT NULL, author TEXT NOT NULL, topic TEXT NOT NULL,
           thread INTEGER NOT NULL, share_all INTEGER NOT NULL, kinds TEXT NOT NULL,
           bytes INTEGER NOT NULL, header_json TEXT NOT NULL,
           PRIMARY KEY(workspace_id, action_id),
           UNIQUE(workspace_id, instance_id, post),
           FOREIGN KEY(workspace_id, action_id) REFERENCES actions(workspace_id, id) ON DELETE CASCADE);
         CREATE TABLE IF NOT EXISTS board_audience(
           workspace_id TEXT NOT NULL, instance_id TEXT NOT NULL, post INTEGER NOT NULL,
           principal_id TEXT NOT NULL,
           PRIMARY KEY(workspace_id, instance_id, post, principal_id));",
    )?;
    Ok(())
}

/// Posts `?2` may read in cell `?1` of the workspace bound as `?3`: its own,
/// the cell's, and those shared with it by name.
const VISIBLE: &str = "p.workspace_id=?3 AND p.instance_id=?1 AND (p.author=?2 OR p.share_all=1
    OR EXISTS(SELECT 1 FROM board_audience a WHERE a.workspace_id=p.workspace_id
              AND a.instance_id=p.instance_id AND a.post=p.post AND a.principal_id=?2))";
/// Every post in cell `?1` of the workspace bound as `?3`.
const EVERY: &str = "p.workspace_id=?3 AND p.instance_id=?1";

/// Whose view of a board a read takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoardReader<'a> {
    /// An agent sees the posts in its audience. Needs `board.read`.
    Agent(&'a str),
    /// The operator sees every post, as `storm export` holds them, and needs
    /// what an export needs. Only the operator's own transports read this way.
    Operator(&'a str),
}

impl<'a> BoardReader<'a> {
    const fn principal(self) -> &'a str {
        match self {
            Self::Agent(principal) | Self::Operator(principal) => principal,
        }
    }

    /// Which posts this reader sees, as SQL over `board_posts p`.
    const fn scope(self) -> &'static str {
        match self {
            Self::Agent(_) => VISIBLE,
            Self::Operator(_) => EVERY,
        }
    }

    fn authorize(self, store: &Store, workspace: &str) -> Result<(), StoreError> {
        match self {
            Self::Agent(principal) => store.authorize(workspace, principal, Capability::BoardRead),
            Self::Operator(principal) => {
                store.authorize(workspace, principal, Capability::ActivityRead)?;
                store.authorize(workspace, principal, Capability::ArtifactRead)
            }
        }
    }
}

/// A post number as SQLite stores it; larger than any sequence when too big.
fn sql_number(number: Option<u64>) -> Option<i64> {
    number.map(|number| i64::try_from(number).unwrap_or(i64::MAX))
}

fn refused(code: &'static str, message: impl Into<String>) -> StoreError {
    StoreError::Board {
        code,
        message: message.into(),
    }
}

impl Store {
    /// Record `post` as `principal`'s `board_post` action `action_id` and
    /// index it. Its number is the action's sequence. A retry with the same ID
    /// and post returns the first record.
    pub fn board_post(
        &self,
        workspace: &str,
        principal: &str,
        instance_id: &str,
        action_id: &str,
        post: &BoardPost,
    ) -> Result<(CellOperation, BoardHeader), StoreError> {
        post.validate()
            .map_err(|message| refused("board_post_invalid", message))?;
        let request = serde_json::to_value(post)?;
        let hash = digest_json(&request);
        let bytes = u64::try_from(serde_json::to_vec(&request)?.len()).unwrap_or(u64::MAX);
        let result = serde_json::json!({
            "hash": hash, "bytes": bytes,
            "audience": post.audience(), "share_with": post.share_with,
        });
        let attach = |db: &Connection| {
            index(
                db,
                workspace,
                principal,
                instance_id,
                action_id,
                post,
                &hash,
                bytes,
            )
        };
        let operation = self.create_operation_inner(
            workspace,
            principal,
            instance_id,
            action_id,
            OperationKind::BoardPost,
            &request,
            action_id,
            Capability::BoardPost,
            None,
            Some(Finished {
                artifact: operation_artifact(result)?,
                attach: &attach,
            }),
        )?;
        let header: String = self.lock()?.query_row(
            "SELECT header_json FROM board_posts WHERE workspace_id=?1 AND action_id=?2",
            params![workspace, operation.id],
            |row| row.get(0),
        )?;
        Ok((operation, serde_json::from_str(&header)?))
    }

    /// Headers of the posts `reader` sees on a cell's board, newest
    /// first, below `before` when given. Also returns the number to continue
    /// below when there are more.
    pub fn board_headers(
        &self,
        workspace: &str,
        reader: BoardReader<'_>,
        instance_id: &str,
        filter: &BoardFilter,
        before: Option<u64>,
        limit: u32,
    ) -> Result<BoardPage<BoardHeader>, StoreError> {
        let (posts, next) =
            self.board_page(workspace, reader, instance_id, filter, before, limit, false)?;
        Ok((posts.into_iter().map(|(header, _)| header).collect(), next))
    }

    /// Like [`Store::board_headers`], with each post whole, for search.
    pub fn board_posts(
        &self,
        workspace: &str,
        reader: BoardReader<'_>,
        instance_id: &str,
        filter: &BoardFilter,
        before: Option<u64>,
        limit: u32,
    ) -> Result<BoardPage<(BoardHeader, BoardPost)>, StoreError> {
        let (posts, next) =
            self.board_page(workspace, reader, instance_id, filter, before, limit, true)?;
        let posts = posts
            .into_iter()
            .map(|(header, post)| {
                post.map(|post| (header, post))
                    .ok_or(StoreError::Validation(
                        "a board post lost its request".into(),
                    ))
            })
            .collect::<Result<_, _>>()?;
        Ok((posts, next))
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "the two public pages differ only in whether bodies come along"
    )]
    fn board_page(
        &self,
        workspace: &str,
        reader: BoardReader<'_>,
        instance_id: &str,
        filter: &BoardFilter,
        before: Option<u64>,
        limit: u32,
        bodies: bool,
    ) -> Result<BoardPage<(BoardHeader, Option<BoardPost>)>, StoreError> {
        reader.authorize(self, workspace)?;
        if !(1..=200).contains(&limit) {
            return Err(refused(
                "board_page_invalid",
                "a board page holds 1..=200 posts",
            ));
        }
        let db = self.lock()?;
        let body = if bodies { "x.request_json" } else { "NULL" };
        let scope = reader.scope();
        let sql = format!(
            "SELECT p.header_json, {body} FROM board_posts p
               JOIN actions x ON x.workspace_id=p.workspace_id AND x.id=p.action_id
             WHERE {scope}
               AND (?4 IS NULL OR p.post<?4) AND (?5 IS NULL OR p.post>?5)
               AND (?6 IS NULL OR p.topic=?6 OR substr(p.topic,1,length(?6)+1)=?6||'/')
               AND (?7 IS NULL OR p.author=?7) AND (?8 IS NULL OR p.thread=?8)
               AND (?9 IS NULL OR instr(p.kinds, ','||?9||',')>0)
               AND (?11 IS NULL OR json_extract(p.header_json, '$.audience')=?11)
             ORDER BY p.post DESC LIMIT ?10"
        );
        let rows = db
            .prepare(&sql)?
            .query_map(
                params![
                    instance_id,
                    reader.principal(),
                    workspace,
                    sql_number(before),
                    sql_number(filter.after),
                    filter.topic,
                    filter.author,
                    sql_number(filter.thread),
                    filter.kind.map(PartKind::as_str),
                    limit + 1,
                    filter.audience.map(Audience::as_str),
                ],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
            )?
            .collect::<Result<Vec<_>, _>>()?;
        let more = rows.len() > limit as usize;
        let posts = rows
            .into_iter()
            .take(limit as usize)
            .map(|(header, body)| {
                Ok((
                    serde_json::from_str::<BoardHeader>(&header)?,
                    body.map(|body| serde_json::from_str::<BoardPost>(&body))
                        .transpose()?,
                ))
            })
            .collect::<Result<Vec<_>, StoreError>>()?;
        let next = more
            .then(|| posts.last().map(|(header, _)| header.post))
            .flatten();
        Ok((posts, next))
    }

    /// One post `reader` may read, whole. Any other post is not found.
    pub fn board_post_read(
        &self,
        workspace: &str,
        reader: BoardReader<'_>,
        instance_id: &str,
        post: u64,
    ) -> Result<(BoardHeader, BoardPost), StoreError> {
        reader.authorize(self, workspace)?;
        let not_found = || StoreError::NotFound {
            resource: "board post",
            id: post.to_string(),
        };
        let number = i64::try_from(post).map_err(|_| not_found())?;
        let db = self.lock()?;
        let (header, request): (String, String) = db
            .query_row(
                &format!(
                    "SELECT p.header_json, x.request_json FROM board_posts p
                     JOIN actions x ON x.workspace_id=p.workspace_id AND x.id=p.action_id
                     WHERE {} AND p.post=?4",
                    reader.scope()
                ),
                params![instance_id, reader.principal(), workspace, number],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?
            .ok_or_else(not_found)?;
        Ok((
            serde_json::from_str(&header)?,
            serde_json::from_str(&request)?,
        ))
    }

    /// How many posts `reader` sees on a cell's board, and how many under
    /// each topic, by topic, at most `limit` topics.
    pub fn board_topics(
        &self,
        workspace: &str,
        reader: BoardReader<'_>,
        instance_id: &str,
        limit: u32,
    ) -> Result<(u64, Vec<BoardTopic>), StoreError> {
        reader.authorize(self, workspace)?;
        let db = self.lock()?;
        let scope = reader.scope();
        let total: i64 = db.query_row(
            &format!("SELECT COUNT(*) FROM board_posts p WHERE {scope}"),
            params![instance_id, reader.principal(), workspace],
            |row| row.get(0),
        )?;
        let topics = db
            .prepare(&format!(
                "SELECT p.topic, COUNT(*) FROM board_posts p WHERE {scope}
                 GROUP BY p.topic ORDER BY p.topic LIMIT ?4"
            ))?
            .query_map(
                params![instance_id, reader.principal(), workspace, limit],
                |row| {
                    Ok(BoardTopic {
                        topic: row.get(0)?,
                        posts: row.get::<_, i64>(1)?.unsigned_abs(),
                    })
                },
            )?
            .collect::<Result<_, _>>()?;
        Ok((total.unsigned_abs(), topics))
    }

    /// The agents that read post `post`'s parts (`board_read`, `board_copy`),
    /// first reader first. Only the operator sees this: an agent never sees
    /// another agent's reads.
    pub fn board_readers(
        &self,
        workspace: &str,
        operator: &str,
        instance_id: &str,
        post: u64,
    ) -> Result<Vec<BoardReadBy>, StoreError> {
        BoardReader::Operator(operator).authorize(self, workspace)?;
        let tools = PART_READS.map(|tool| format!("'{tool}'")).join(",");
        let db = self.lock()?;
        let readers = db
            .prepare(&format!(
                "SELECT x.principal_id, COUNT(*), MIN(x.accepted_at), MAX(x.accepted_at)
                 FROM actions x, json_each(x.artifact_json, '$.content.posts') j
                 WHERE x.workspace_id=?1 AND x.instance_id=?2 AND x.kind_json=?3
                   AND json_extract(x.request_json, '$.tool') IN ({tools})
                   AND json_extract(j.value, '$.post')=?4
                 GROUP BY x.principal_id ORDER BY MIN(x.accepted_at), x.principal_id"
            ))?
            .query_map(
                params![
                    workspace,
                    instance_id,
                    serde_json::to_string(&OperationKind::BoardRead)?,
                    sql_number(Some(post))
                ],
                |row| {
                    Ok(BoardReadBy {
                        principal_id: row.get(0)?,
                        reads: row.get::<_, i64>(1)?.unsigned_abs(),
                        first_read_at_unix: row.get(2)?,
                        last_read_at_unix: row.get(3)?,
                    })
                },
            )?
            .collect::<Result<_, _>>()?;
        Ok(readers)
    }
}

/// Index a post inside its action's admission: its number is the action's
/// sequence, a reply joins its parent's thread, and a full board refuses it.
#[allow(
    clippy::too_many_arguments,
    reason = "every value is part of the one post being admitted"
)]
fn index(
    db: &Connection,
    workspace: &str,
    principal: &str,
    instance_id: &str,
    action_id: &str,
    post: &BoardPost,
    hash: &str,
    bytes: u64,
) -> Result<(), StoreError> {
    let (number, posted_at): (i64, i64) = db.query_row(
        "SELECT sequence, accepted_at FROM actions WHERE workspace_id=?1 AND id=?2",
        params![workspace, action_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let thread = match post.reply_to {
        None => number,
        Some(parent) => db
            .query_row(
                &format!("SELECT p.thread FROM board_posts p WHERE {VISIBLE} AND p.post=?4"),
                params![
                    instance_id,
                    principal,
                    workspace,
                    i64::try_from(parent).unwrap_or(i64::MAX)
                ],
                |row| row.get(0),
            )
            .optional()?
            .ok_or_else(|| {
                refused(
                    "board_reply_unknown",
                    format!("reply_to {parent} is not a post you can read on this board"),
                )
            })?,
    };
    let (count, used): (i64, i64) = db.query_row(
        "SELECT COUNT(*), COALESCE(SUM(bytes),0) FROM board_posts WHERE workspace_id=?1 AND instance_id=?2",
        params![workspace, instance_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if count.unsigned_abs() >= MAX_BOARD_POSTS || used.unsigned_abs() + bytes > MAX_BOARD_BYTES {
        return Err(refused(
            "board_full",
            format!(
                "this cell's board holds {count} posts and {used} bytes; the most is {MAX_BOARD_POSTS} posts and {MAX_BOARD_BYTES} bytes"
            ),
        ));
    }
    let header = BoardHeader {
        post: number.unsigned_abs(),
        author: principal.to_owned(),
        topic: post.topic.clone(),
        title: post.title.clone(),
        audience: post.audience(),
        share_with: post.share_with.clone(),
        reply_to: post.reply_to,
        thread: thread.unsigned_abs(),
        parts: post.summaries(),
        bytes,
        hash: hash.to_owned(),
        posted_at_unix: posted_at,
    };
    let kinds = post.parts.iter().fold(String::from(","), |kinds, part| {
        format!("{kinds}{},", part.kind.as_str())
    });
    db.execute(
        "INSERT INTO board_posts VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
        params![
            workspace,
            action_id,
            instance_id,
            number,
            principal,
            post.topic,
            thread,
            post.share,
            kinds,
            i64::try_from(bytes).unwrap_or(i64::MAX),
            serde_json::to_string(&header)?
        ],
    )?;
    for name in &post.share_with {
        db.execute(
            "INSERT OR IGNORE INTO board_audience VALUES(?1,?2,?3,?4)",
            params![workspace, instance_id, number, name],
        )?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "board_tests.rs"]
mod tests;
