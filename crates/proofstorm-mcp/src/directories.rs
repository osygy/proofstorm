//! The environment read request and the bounded build directory.
use crate::{CallToolResult, ErrorData, ProofstormMcp, developer_result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub use proofstorm_view::DirectoryQuery;

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EnvironmentRequest {
    #[serde(flatten)]
    pub cells: proofstorm_app::environment::EnvironmentReadQuery,
}

impl ProofstormMcp {
    pub(super) fn candidate_directory(
        &self,
        query: &DirectoryQuery,
    ) -> Result<CallToolResult, ErrorData> {
        developer_result(
            proofstorm_app::candidate::directory(
                &self.store,
                &self.workspace,
                &self.principal,
                query,
                crate::MAX_AGENT_RESPONSE_BYTES,
            )
            .map_err(crate::app_error)?,
        )
    }
}
