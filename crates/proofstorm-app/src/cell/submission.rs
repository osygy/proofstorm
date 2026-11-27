//! One durable admission and runtime submission path for cell operations.
use super::Cells;
use crate::{Error, runtime::runtime_action_resource};
use proofstorm_core::{
    Capability, CellInstance, CellOperation, InstancePhase, OperationKind, OperationPhase,
};
use proofstorm_kube::{CellAction, ProofstormCellAction};
use serde::Serialize;

#[derive(Clone, Copy)]
pub(super) struct OperationAdmission<'a> {
    pub experiment_id: &'a str,
    pub session_id: &'a str,
    pub operation_id: &'a str,
    pub idempotency_key: &'a str,
    pub kind: OperationKind,
    pub capability: Capability,
}

impl Cells {
    pub(super) async fn admit_action(
        &self,
        instance: &CellInstance,
        admission: OperationAdmission<'_>,
        request: &impl Serialize,
    ) -> Result<CellOperation, Error> {
        let mut payload = serde_json::to_value(request).map_err(|error| {
            Error::failure(
                format!("operation request serialization failed: {error}"),
                Some(serde_json::json!({"code": "serialization_failed"})),
            )
        })?;
        if let Some(fields) = payload.as_object_mut() {
            fields.remove("idempotency_key");
        }
        let admit = || {
            self.store.create_operation_at_revision(
                &instance.revision_digest,
                &self.workspace,
                &self.principal,
                &instance.id,
                admission.experiment_id,
                admission.session_id,
                admission.operation_id,
                admission.kind,
                &payload,
                admission.idempotency_key,
                admission.capability,
            )
        };
        let mut admitted = admit();
        // An edit stops blocking its components once someone sees it ready. Agent
        // sessions have no background recovery loop, so a ready edit stayed refused
        // until the agent happened to call cell_wait. Look once here instead.
        if updating(&admitted) && self.edit_ready(instance).await {
            self.store.mark_update_applied(
                &self.workspace,
                &instance.id,
                instance.generation,
                Some(&instance.revision_digest),
            )?;
            admitted = admit();
        }
        if updating(&admitted) {
            return Err(Error {
                kind: crate::ErrorKind::Invalid,
                message: "component is scheduled for change and the edit is not ready yet; \
                          cell_wait waits for it, then retry"
                    .into(),
                details: Some(serde_json::json!({
                    "code": "component_updating",
                    "next_tool": "cell_wait",
                })),
            });
        }
        Ok(admitted?)
    }

    /// Runtime status reports ready only for the current desired generation and revision.
    async fn edit_ready(&self, instance: &CellInstance) -> bool {
        self.runtime
            .status(instance.clone())
            .await
            .is_ok_and(|status| status.phase == InstancePhase::Ready)
    }

    pub(super) async fn submit_action(
        &self,
        instance: &CellInstance,
        operation: CellOperation,
        action: CellAction,
    ) -> Result<CellOperation, Error> {
        let resource = runtime_action_resource(
            &self.runtime.control_namespace,
            instance,
            &operation,
            action,
        );
        self.submit_action_resource(instance, operation, resource)
            .await
    }

    pub(super) async fn submit_action_resource(
        &self,
        instance: &CellInstance,
        operation: CellOperation,
        mut resource: ProofstormCellAction,
    ) -> Result<CellOperation, Error> {
        if operation.phase != OperationPhase::Pending {
            return Ok(operation);
        }
        let current =
            self.store
                .operation_for_submission(&self.workspace, &self.principal, &operation.id)?;
        if current.phase != OperationPhase::Pending {
            return Ok(current);
        }
        resource.spec.access_scope = self.store.operation_access_scope(&current)?;
        if let Some(grant) = &resource.spec.access_scope {
            self.runtime.private_access(grant).await?;
            // Publishing permission is asynchronous. Cancellation or revocation
            // during that call must prevent the pending action from being sent.
            let current = self.store.operation_for_submission(
                &self.workspace,
                &self.principal,
                &operation.id,
            )?;
            if current.phase != OperationPhase::Pending {
                return Ok(current);
            }
        }
        self.runtime.apply_action(instance, &resource).await?;
        Ok(self.store.update_operation_phase(
            &self.workspace,
            &operation.id,
            OperationPhase::Running,
        )?)
    }
}

fn updating(admitted: &Result<CellOperation, proofstorm_store::StoreError>) -> bool {
    admitted
        .as_ref()
        .is_err_and(|error| error.code() == "component_updating")
}

pub(super) fn invalid_operation(message: &str) -> Error {
    Error::problem("invalid_operation", message)
}
