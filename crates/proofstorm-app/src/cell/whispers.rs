//! Whisper reads and deletes: an action the controller answers from the cell's
//! vault, never touching a component.
use super::{Cells, submission::OperationAdmission};
use crate::Error;
use proofstorm_core::{Capability, CellOperation, OperationKind};
use proofstorm_kube::{CellAction, WhisperAction};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WhisperRequest {
    #[serde(rename = "name")]
    pub instance_id: String,
    /// Optional; defaults to this actor's cell run.
    #[serde(default)]
    #[serde(rename = "run_id")]
    pub experiment_id: String,
    #[serde(default)]
    #[serde(skip)]
    pub session_id: String,
    #[serde(rename = "request_id")]
    pub operation_id: String,
    pub action: WhisperAction,
    #[serde(skip)]
    pub idempotency_key: String,
}

impl Cells {
    pub async fn whisper(&self, request: WhisperRequest) -> Result<CellOperation, Error> {
        self.authorize(&[Capability::ComponentExecLive])?;
        let (instance, _) = self.store.operation_context_for(
            &self.workspace,
            &self.principal,
            &request.instance_id,
            &request.operation_id,
            Capability::ComponentExecLive,
        )?;
        let operation = self
            .admit_action(
                &instance,
                OperationAdmission {
                    experiment_id: &request.experiment_id,
                    session_id: &request.session_id,
                    operation_id: &request.operation_id,
                    idempotency_key: &request.idempotency_key,
                    kind: OperationKind::Whisper,
                    capability: Capability::ComponentExecLive,
                },
                &request,
            )
            .await?;
        self.submit_action(&instance, operation, CellAction::Whisper(request.action))
            .await
    }
}
