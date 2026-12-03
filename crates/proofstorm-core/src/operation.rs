use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OperationKind {
    NodeStart,
    NodeStop,
    NodeRestart,
    ComponentStart,
    ComponentStop,
    ComponentRestart,
    // Legacy workflow kinds remain readable in immutable journals. Executable
    // actions use ComponentExecLive for all peer/channel interactions.
    BootstrapLiquidity,
    PeerConnect,
    PeerDisconnect,
    ChannelOpen,
    ChannelPolicySet,
    ChannelClose,
    ChannelForceClose,
    ChannelRebalance,
    NetworkPartition,
    NetworkDelay,
    NetworkLoss,
    NetworkHeal,
    // Historical only; initialization and funding now use ComponentExecLive.
    WalletInitialize,
    // Historical only; wallet observations now use ComponentExecLive.
    WalletBalance,
    // Historical only.
    WalletFund,
    // Historical journal kinds; executable wallet workflows have been retired.
    WalletInvoice,
    WalletPay,
    // Historical journal entries only; claims now use native execution.
    WalletQuoteClaim,
    // Historical journal entries only; recovery now uses native execution.
    WalletMeltQuoteRefresh,
    // Historical only; minting and self-swap are separate native executions.
    WalletRoundTrip,
    // Historical wallet accounting receipt.
    ConservationOracle,
    ReachabilityOracle,
    ComponentForensics,
    ComponentExecLive,
    // List, peek at or delete whispers; the controller answers from the vault.
    Whisper,
    ComponentLogs,
    AuthenticationConformance,
    AuthenticationProtectedSpend,
    AuthenticationReplay,
    // A workspace task snapshot Proofstorm records itself; never sent to the
    // runtime. The bulk content is exported with the cell's activity.
    WorkspaceCapture,
    // A post on the cell's board; the request is the post. Recorded locally.
    BoardPost,
    // A board listing, search or read, with the posts it returned. Recorded locally.
    BoardRead,
}

impl OperationKind {
    /// Kinds whose request and result only the agent that made them may read:
    /// a whisper answer can hold a revealed value or names shared with that agent
    /// alone, and a post or board read can hold what only its audience may see
    /// (board tools are the way to posts, and they check the audience). Other
    /// agents still see that it happened, by whom and when; exports keep it whole.
    #[must_use]
    pub const fn author_only(self) -> bool {
        matches!(self, Self::Whisper | Self::BoardPost | Self::BoardRead)
    }

    /// Kinds that act on no component, so a pending component update never
    /// holds them back.
    #[must_use]
    pub const fn touches_no_component(self) -> bool {
        matches!(
            self,
            Self::ComponentLogs | Self::BoardPost | Self::BoardRead
        )
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OperationPhase {
    #[default]
    Pending,
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CellOperation {
    /// Immutable configuration captured atomically at admission.
    #[serde(default)]
    pub revision_digest: String,
    pub id: String,
    pub workspace_id: String,
    pub instance_id: String,
    pub principal_id: String,
    /// Monotonic across this cell, including every agent's operations.
    pub sequence: u64,
    pub kind: OperationKind,
    /// Permission that authorized the operation, e.g. `component.logs`.
    // Published as a plain string so receipts don't repeat the whole capability enum.
    #[schemars(with = "String")]
    pub capability: crate::Capability,
    pub resource_name: String,
    pub request_digest: String,
    pub request: Value,
    pub phase: OperationPhase,
    pub accepted_at_unix: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at_unix: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at_unix: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact: Option<OperationArtifact>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OperationArtifact {
    pub media_type: String,
    pub digest: String,
    pub byte_length: u32,
    pub content: Value,
}
