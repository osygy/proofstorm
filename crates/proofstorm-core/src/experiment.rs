use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ExperimentPhase {
    #[default]
    Active,
    Closed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Experiment {
    pub id: String,
    pub workspace_id: String,
    pub instance_id: String,
    pub owner_principal_id: String,
    pub phase: ExperimentPhase,
    pub created_at_unix: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_at_unix: Option<i64>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SessionPhase {
    #[default]
    Active,
    Finished,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Session {
    pub id: String,
    pub workspace_id: String,
    pub experiment_id: String,
    pub instance_id: String,
    pub principal_id: String,
    pub phase: SessionPhase,
    pub started_at_unix: i64,
    pub last_activity_at_unix: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at_unix: Option<i64>,
}
