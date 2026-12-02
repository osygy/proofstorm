//! A capture is a local action in the cell's activity; its bulk content is
//! written in the same transaction and purged with the cell.
use super::{
    Capability, CellOperation, Connection, Finished, OptionalExtension, Store, StoreError,
    operation_artifact, params,
};
use proofstorm_core::{OperationKind, workspace::evidence::WorkspaceEvidence};

pub(super) fn initialize_schema(db: &Connection) -> Result<(), StoreError> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS workspace_evidence(workspace_id TEXT NOT NULL,capture_id TEXT NOT NULL,instance_id TEXT NOT NULL,principal_id TEXT NOT NULL,request_digest TEXT NOT NULL,evidence_json TEXT NOT NULL,PRIMARY KEY(workspace_id,capture_id),FOREIGN KEY(workspace_id,capture_id) REFERENCES actions(workspace_id,id) ON DELETE CASCADE);")?;
    Ok(())
}

/// A recorded capture: its action (sequence, receipt) and its bulk content.
pub type RecordedCapture = (CellOperation, WorkspaceEvidence);

impl Store {
    /// The capture already recorded under `capture_id`, if any. A different
    /// agent or request under the same ID is an idempotency conflict.
    pub fn workspace_capture(
        &self,
        workspace: &str,
        principal: &str,
        capture_id: &str,
        request_digest: &str,
    ) -> Result<Option<RecordedCapture>, StoreError> {
        self.authorize(workspace, principal, Capability::ExperimentRead)?;
        self.authorize(workspace, principal, Capability::ArtifactRead)?;
        let found = stored(&*self.lock()?, workspace, capture_id)?;
        found
            .map(|(owner, digest, evidence)| {
                if owner != principal || digest != request_digest {
                    return Err(StoreError::IdempotencyConflict {
                        key: capture_id.into(),
                    });
                }
                Ok((self.operation_unchecked(workspace, capture_id)?, evidence))
            })
            .transpose()
    }

    /// Record a capture as the capturing agent's `workspace_capture` action,
    /// with `request` as its request and `receipt` as its result, and store
    /// the bulk content in the same transaction. Admission refuses a closing
    /// cell and a cell whose revision is no longer the one captured. A retry
    /// returns the first record.
    pub fn record_workspace_capture(
        &self,
        workspace: &str,
        principal: &str,
        request: &serde_json::Value,
        receipt: &serde_json::Value,
        evidence: &WorkspaceEvidence,
    ) -> Result<RecordedCapture, StoreError> {
        self.authorize(workspace, principal, Capability::ExperimentRead)?;
        self.authorize(workspace, principal, Capability::ArtifactRead)?;
        evidence
            .validate()
            .map_err(|error| StoreError::Validation(error.into()))?;
        let content = &evidence.content;
        let request_digest = &content.snapshot.capture_request_digest;
        if content.principal_id != principal {
            return Err(StoreError::Validation("capture principal mismatch".into()));
        }
        if let Some(previous) =
            self.workspace_capture(workspace, principal, &content.capture_id, request_digest)?
        {
            return Ok(previous);
        }
        let attach = |db: &Connection| -> Result<(), StoreError> {
            let key: String = db.query_row(
                "SELECT instance_key FROM instances WHERE workspace_id=?1 AND id=?2",
                params![workspace, content.instance_id],
                |row| row.get(0),
            )?;
            if key != content.instance_key {
                return Err(StoreError::Validation(
                    "capture belongs to another cell incarnation".into(),
                ));
            }
            db.execute(
                "INSERT INTO workspace_evidence VALUES(?1,?2,?3,?4,?5,?6)",
                params![
                    workspace,
                    content.capture_id,
                    content.instance_id,
                    principal,
                    request_digest,
                    serde_json::to_string(evidence)?
                ],
            )?;
            Ok(())
        };
        let operation = self.create_operation_inner(
            workspace,
            principal,
            &content.instance_id,
            "",
            "",
            &content.capture_id,
            OperationKind::WorkspaceCapture,
            request,
            &content.capture_id,
            Capability::ComponentExecLive,
            Some(&content.revision_digest),
            Some(Finished {
                artifact: operation_artifact(receipt.clone())?,
                attach: &attach,
            }),
        )?;
        // A concurrent retry may have recorded first; return what is stored.
        let (_, _, stored) = stored(&*self.lock()?, workspace, &content.capture_id)?.ok_or(
            StoreError::NotFound {
                resource: "workspace capture",
                id: content.capture_id.clone(),
            },
        )?;
        Ok((operation, stored))
    }
}

fn stored(
    db: &Connection,
    workspace: &str,
    capture_id: &str,
) -> Result<Option<(String, String, WorkspaceEvidence)>, StoreError> {
    let row: Option<(String, String, String)> = db
        .query_row(
            "SELECT principal_id,request_digest,evidence_json FROM workspace_evidence WHERE workspace_id=?1 AND capture_id=?2",
            params![workspace, capture_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    row.map(|(owner, digest, encoded)| Ok((owner, digest, serde_json::from_str(&encoded)?)))
        .transpose()
}
