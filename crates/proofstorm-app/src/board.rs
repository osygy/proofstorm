//! The operator's view of a cell's board, for the GUI: every post with who it
//! is shared with, as `storm export` holds them. Reading here records nothing;
//! agents' own reads are recorded by their tools.
use crate::{Error, cell::Cells};
use proofstorm_core::board::{BoardFilter, BoardHeader, BoardPart, BoardPost, validate_topic};
use proofstorm_store::{BoardReader, Store};
use proofstorm_view::{
    BoardPostQuery, BoardPostView, BoardQuery, BoardView, MAX_BOARD_PAGE, MAX_BOARD_QUERY_CHARS,
    MAX_BOARD_TOPICS,
};

/// Most posts one search reads before it says where to go on.
const SEARCH_SCAN: usize = 500;

impl Cells {
    /// One page of a cell's board, newest first, with the board's topics.
    pub fn board(&self, query: &BoardQuery) -> Result<BoardView, Error> {
        if !(1..=MAX_BOARD_PAGE).contains(&query.limit) {
            return Err(Error::problem(
                "board_page_invalid",
                format!("limit is 1..={MAX_BOARD_PAGE}"),
            ));
        }
        if let Some(topic) = &query.topic {
            validate_topic(topic, "topic")
                .map_err(|message| Error::problem("board_filter_invalid", message))?;
        }
        let text = query.query.as_deref().map(str::trim).unwrap_or_default();
        if text.chars().count() > MAX_BOARD_QUERY_CHARS {
            return Err(Error::problem(
                "board_query_invalid",
                format!("query is at most {MAX_BOARD_QUERY_CHARS} characters"),
            ));
        }
        self.store
            .instance(&self.workspace, &self.principal, &query.instance_id)?;
        let reader = BoardReader::Operator(&self.principal);
        let (total, topics) = self.store.board_topics(
            &self.workspace,
            reader,
            &query.instance_id,
            MAX_BOARD_TOPICS,
        )?;
        let filter = BoardFilter {
            topic: query.topic.clone(),
            audience: query.audience,
            ..BoardFilter::default()
        };
        let (posts, next_before) = if text.is_empty() {
            self.store.board_headers(
                &self.workspace,
                reader,
                &query.instance_id,
                &filter,
                query.before,
                query.limit,
            )?
        } else {
            search(
                &self.store,
                &self.workspace,
                reader,
                query,
                &filter,
                &text.to_lowercase(),
            )?
        };
        Ok(BoardView {
            total,
            topics,
            posts,
            next_before,
        })
    }

    /// One post whole, its thread oldest first, and the agents that read it.
    pub fn board_post(&self, query: &BoardPostQuery) -> Result<BoardPostView, Error> {
        let reader = BoardReader::Operator(&self.principal);
        let (header, post) =
            self.store
                .board_post_read(&self.workspace, reader, &query.instance_id, query.post)?;
        let (mut thread, _) = self.store.board_headers(
            &self.workspace,
            reader,
            &query.instance_id,
            &BoardFilter {
                thread: Some(header.thread),
                ..BoardFilter::default()
            },
            None,
            MAX_BOARD_PAGE,
        )?;
        thread.reverse();
        let read_by = self.store.board_readers(
            &self.workspace,
            &self.principal,
            &query.instance_id,
            query.post,
        )?;
        Ok(BoardPostView {
            header,
            parts: post.parts,
            thread,
            read_by,
        })
    }
}

/// Posts whose title, topic, author or parts hold `needle`, newest first.
/// Reads at most [`SEARCH_SCAN`] posts, and says where to go on when it stops
/// before the board's end.
fn search(
    store: &Store,
    workspace: &str,
    reader: BoardReader<'_>,
    query: &BoardQuery,
    filter: &BoardFilter,
    needle: &str,
) -> Result<(Vec<BoardHeader>, Option<u64>), Error> {
    let mut found = Vec::new();
    let mut scanned = 0;
    let mut before = query.before;
    loop {
        let (posts, next) =
            store.board_posts(workspace, reader, &query.instance_id, filter, before, 50)?;
        let count = posts.len();
        for (index, (header, post)) in posts.into_iter().enumerate() {
            let number = header.post;
            if holds(&header, &post, needle) {
                found.push(header);
            }
            scanned += 1;
            before = Some(number);
            let more = index + 1 < count || next.is_some();
            if found.len() >= query.limit as usize || scanned >= SEARCH_SCAN {
                return Ok((found, more.then_some(number)));
            }
        }
        if next.is_none() {
            return Ok((found, None));
        }
    }
}

fn holds(header: &BoardHeader, post: &BoardPost, needle: &str) -> bool {
    [&header.title, &header.topic, &header.author]
        .into_iter()
        .cloned()
        .chain(post.parts.iter().map(BoardPart::text))
        .any(|text| text.to_lowercase().contains(needle))
}
