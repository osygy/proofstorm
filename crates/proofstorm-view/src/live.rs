//! What just happened in one cell: actions, and changes between two readings.
use crate::Activity;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// How far back the live view goes.
pub const LIVE_SECONDS: i64 = 600;
/// The most actions one live view returns, newest first.
pub const LIVE_ACTIONS: u32 = 500;

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LiveQuery {
    pub instance_id: String,
    /// Unix seconds. Anything older than `LIVE_SECONDS` reads as that limit.
    #[serde(default)]
    pub since: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct LiveView {
    /// The server's clock, so a browser can place these events on its own.
    pub now_ms: i64,
    /// Actions that ran at any time since `since`, newest first, including
    /// everything still unfinished.
    pub activity: Vec<Activity>,
    /// Older actions were left out to stay within `LIVE_ACTIONS`.
    pub truncated: bool,
    /// Measured changes since `since`, oldest first.
    pub moves: Vec<Move>,
}

/// One measured change: what differed between two readings. It never says
/// what caused the change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Move {
    /// Unique across server restarts, and rising.
    pub id: i64,
    /// When the reading before the change was taken.
    pub from_ms: i64,
    /// When the reading that showed the change was taken.
    pub at_ms: i64,
    #[serde(flatten)]
    pub kind: MoveKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum MoveKind {
    /// The net amount a channel's balance shifted, as the receiving side gained it.
    Channel {
        channel: String,
        from: String,
        to: String,
        msat: u64,
    },
    /// A wallet's ecash from one mint rose or fell.
    Ecash {
        wallet: String,
        mint: String,
        sat: u64,
        gained: bool,
    },
    Block {
        component: String,
        before: u64,
        height: u64,
    },
}
