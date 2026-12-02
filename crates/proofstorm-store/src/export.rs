//! One cell's whole recorded activity as an evidence bundle (`storm export`).
use std::{collections::BTreeSet, path::PathBuf};

use proofstorm_core::{
    Capability, CellInstance, EVIDENCE_API_VERSION, EvidenceAction, EvidenceArtifact,
    EvidenceBundle, EvidenceBundleContent, EvidenceCell, OperationPhase,
    workspace::evidence::WorkspaceEvidence,
};

use super::{OptionalExtension, Store, StoreError, params};

/// How many unfinished actions an export names when it stops early.
pub const STILL_RUNNING_LIMIT: usize = 16;

/// A cell's exported activity and why it stopped where it did.
#[derive(Debug, Clone)]
pub struct CellExport {
    pub bundle: EvidenceBundle,
    /// The first unfinished actions after `through_sequence`, at most
    /// [`STILL_RUNNING_LIMIT`]. Empty when every recorded action is finished.
    /// Kept out of the bundle, so admitting a new action never changes it.
    pub still_running: Vec<String>,
}

impl Store {
    /// Export a cell's activity from sequence 1 up to, not including, its first
    /// pending or running action, with every recorded result, the revisions
    /// those actions used and the cell's workspace captures. This is the
    /// operator's view: author-only records are included in full.
    ///
    /// Callers fold finished runtime results into the store first; the store
    /// never asks the runtime.
    pub fn cell_export(
        &self,
        workspace: &str,
        principal: &str,
        reference: &str,
    ) -> Result<CellExport, StoreError> {
        self.authorize(workspace, principal, Capability::ExperimentRead)?;
        self.authorize(workspace, principal, Capability::ArtifactRead)?;
        let cell = self.resolve_cell(workspace, principal, reference)?;
        self.export_instance(workspace, cell.name, cell.instance_id)
    }

    /// The export saved to the history directory just before `instance` is
    /// purged, with the cell's name (its instance ID when it has none). Like the
    /// purge it precedes, it is lifecycle-only and checks no permission.
    pub fn history_export(
        &self,
        instance: &CellInstance,
    ) -> Result<(String, CellExport), StoreError> {
        let workspace = &instance.workspace_id;
        let name: Option<String> = self
            .lock()?
            .query_row(
                "SELECT name FROM cell_handles WHERE workspace_id=?1 AND instance_id=?2",
                params![workspace, instance.id],
                |row| row.get(0),
            )
            .optional()?;
        let name = name.unwrap_or_else(|| instance.id.clone());
        let export = self.export_instance(workspace, name.clone(), instance.id.clone())?;
        Ok((name, export))
    }

    /// Where removed cells' history files go: `history/` beside the database
    /// file. None for an in-memory store.
    pub fn history_directory(&self) -> Result<Option<PathBuf>, StoreError> {
        Ok(self
            .lock()?
            .path()
            .filter(|path| !path.is_empty())
            .and_then(|path| PathBuf::from(path).parent().map(|dir| dir.join("history"))))
    }

    fn export_instance(
        &self,
        workspace: &str,
        name: String,
        instance_id: String,
    ) -> Result<CellExport, StoreError> {
        let ids = {
            let connection = self.lock()?;
            let mut statement = connection.prepare(
                "SELECT id FROM actions WHERE workspace_id = ?1 AND instance_id = ?2
                 ORDER BY sequence ASC",
            )?;
            statement
                .query_map(params![workspace, instance_id], |row| {
                    row.get::<_, String>(0)
                })?
                .collect::<Result<Vec<_>, _>>()?
        };
        let mut actions = Vec::new();
        let mut still_running = Vec::new();
        let mut stopped = false;
        for id in ids {
            let operation = self.operation_unchecked(workspace, &id)?;
            let unfinished = matches!(
                operation.phase,
                OperationPhase::Pending | OperationPhase::Running
            );
            if unfinished {
                stopped = true;
                still_running.push(operation.id);
                if still_running.len() == STILL_RUNNING_LIMIT {
                    break;
                }
            } else if !stopped {
                actions.push(operation);
            }
        }
        let through_sequence = actions.last().map_or(0, |action| action.sequence);
        let artifacts = actions
            .iter()
            .filter_map(|action| {
                action.artifact.clone().map(|artifact| EvidenceArtifact {
                    operation_id: action.id.clone(),
                    sequence: action.sequence,
                    kind: action.kind,
                    artifact,
                })
            })
            .collect();
        let workspace_captures =
            self.instance_captures(workspace, &instance_id, through_sequence)?;
        let revisions = actions
            .iter()
            .map(|action| action.revision_digest.as_str())
            .chain(
                workspace_captures
                    .iter()
                    .map(|capture| capture.content.revision_digest.as_str()),
            )
            .filter(|digest| !digest.is_empty())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .map(|digest| self.revision_unchecked(workspace, digest))
            .collect::<Result<Vec<_>, _>>()?;
        let content = EvidenceBundleContent {
            api_version: EVIDENCE_API_VERSION.to_owned(),
            workspace_id: workspace.to_owned(),
            cell: EvidenceCell { name, instance_id },
            through_sequence,
            activity: actions.iter().map(EvidenceAction::from).collect(),
            artifacts,
            revisions,
            workspace_captures,
        };
        Ok(CellExport {
            bundle: EvidenceBundle::from_content(content),
            still_running,
        })
    }

    /// The bulk content of every capture action through the horizon, in
    /// activity order.
    fn instance_captures(
        &self,
        workspace: &str,
        instance_id: &str,
        through_sequence: u64,
    ) -> Result<Vec<WorkspaceEvidence>, StoreError> {
        let connection = self.lock()?;
        let mut query = connection.prepare(
            "SELECT w.evidence_json FROM workspace_evidence w
             JOIN actions a ON a.workspace_id = w.workspace_id AND a.id = w.capture_id
             WHERE w.workspace_id = ?1 AND w.instance_id = ?2 AND a.sequence <= ?3
             ORDER BY a.sequence",
        )?;
        let rows = query.query_map(
            params![
                workspace,
                instance_id,
                super::sql_version(through_sequence)?
            ],
            |row| row.get::<_, String>(0),
        )?;
        rows.map(|row| Ok(serde_json::from_str(&row?)?)).collect()
    }
}
