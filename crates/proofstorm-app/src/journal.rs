//! Explicit synchronization of bounded runtime receipts into durable history.
use crate::{Error, Runtime};
use proofstorm_core::{CellOperation, OperationPhase};
use proofstorm_store::Store;

pub fn record(
    store: &Store,
    workspace: &str,
    operation: &CellOperation,
    phase: OperationPhase,
    artifact: serde_json::Value,
) -> Result<CellOperation, Error> {
    store
        .record_operation_result(workspace, &operation.id, phase, artifact)
        .map_err(Error::from)
}
/// Record every finished runtime receipt for one cell's unfinished actions,
/// whichever agent started them. Callers must authorize the read.
pub async fn reconcile(
    runtime: &Runtime,
    store: &Store,
    workspace: &str,
    instance_id: &str,
) -> Result<(), Error> {
    for operation in store.active_operations(workspace, instance_id)? {
        if let Some((phase, artifact)) = runtime.action_status(&operation).await? {
            record(store, workspace, &operation, phase, artifact)?;
        }
    }
    Ok(())
}
