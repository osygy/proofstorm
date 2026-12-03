//! The operator's view of a cell's board: every post, with who it is shared
//! with, as `storm export` holds them. Reading here records nothing.
use proofstorm_core::board::{Audience, BoardHeader, BoardPart};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Most posts one board page holds.
pub const MAX_BOARD_PAGE: u32 = 200;
/// Most topics a board view counts.
pub const MAX_BOARD_TOPICS: u32 = 1000;
/// Longest search text.
pub const MAX_BOARD_QUERY_CHARS: usize = 200;

/// Which posts of a cell's board to show. Every field but the cell narrows it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct BoardQuery {
    pub instance_id: String,
    /// A topic or topic folder: `mint` covers `mint` and `mint/...`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audience: Option<Audience>,
    /// Text to find in titles and parts, ignoring case.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    /// Only posts numbered below this.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before: Option<u64>,
    #[schemars(range(min = 1, max = 200))]
    pub limit: u32,
}

impl Default for BoardQuery {
    fn default() -> Self {
        Self {
            instance_id: String::new(),
            topic: None,
            audience: None,
            query: None,
            before: None,
            limit: 50,
        }
    }
}

/// How many posts carry one topic.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub struct BoardTopic {
    pub topic: String,
    pub posts: u64,
}

/// One page of a cell's board, newest first.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub struct BoardView {
    /// Every post on the board, before any filter.
    pub total: u64,
    /// Posts per topic, by topic, before any filter.
    pub topics: Vec<BoardTopic>,
    pub posts: Vec<BoardHeader>,
    /// Ask again with `before` set to this for older posts. A search stops
    /// after reading a bounded number of posts, so it can say this with
    /// no hits on the page.
    pub next_before: Option<u64>,
}

/// An agent that read a post's parts, and when.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub struct BoardReadBy {
    pub principal_id: String,
    pub reads: u64,
    pub first_read_at_unix: i64,
    pub last_read_at_unix: i64,
}

/// Which post to open.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BoardPostQuery {
    pub instance_id: String,
    pub post: u64,
}

/// One post whole, its thread, and who read it.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct BoardPostView {
    pub header: BoardHeader,
    pub parts: Vec<BoardPart>,
    /// The thread's posts, oldest first, this one among them.
    pub thread: Vec<BoardHeader>,
    /// Agents that read this post's parts with `board_read` or `board_copy`.
    /// Listings and searches are not counted.
    pub read_by: Vec<BoardReadBy>,
}
