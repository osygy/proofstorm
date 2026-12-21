//! What each component runs and how to use it, from the cell's published revision.
use super::{CellView, Cells};
use crate::{Error, ErrorKind, environment::component_details};
use proofstorm_core::{
    CatalogResponse, CellSpec, ComponentKind, ComponentStatus, LockEntry, ResolvedLock,
};
use proofstorm_store::{CellHandle, CellHandlePhase};
use proofstorm_view::ComponentDetails;
use serde::Serialize;

/// One component's implementation and the build it resolved to.
#[derive(Debug, Clone, Serialize)]
pub struct ComponentBuild {
    pub id: String,
    pub kind: ComponentKind,
    pub implementation: String,
    pub details: ComponentDetails,
}

/// One component up close: its build, its observed status and the catalog's notes.
#[derive(Debug, Serialize)]
pub struct ComponentReport {
    pub cell: CellHandle,
    pub component: ComponentBuild,
    /// Null until the runtime has reported this component.
    pub status: Option<ComponentStatus>,
    pub usage_notes: Vec<String>,
}

/// What `up` would create for a name that has no cell. Nothing is saved.
#[derive(Debug, Serialize)]
pub struct NewCellPreview {
    pub new_cell: String,
    pub components: Vec<ComponentBuild>,
    pub link_count: usize,
}

impl Cells {
    /// Whether `up` would create this cell rather than edit one.
    pub fn is_new(&self, name: &str) -> Result<bool, Error> {
        match self.resolve(name) {
            Ok(handle) => Ok(handle.phase == CellHandlePhase::Closed),
            Err(error) if error.kind == ErrorKind::Missing => Ok(true),
            Err(error) => Err(error),
        }
    }

    /// Check a new cell as `up` does, without saving or starting anything.
    pub fn preview_new(&self, name: &str, spec: &CellSpec) -> Result<NewCellPreview, Error> {
        let catalog = self
            .store
            .effective_catalog(&self.workspace, &self.principal)?;
        let mut spec = spec.clone();
        name.clone_into(&mut spec.name);
        let (cell, lock) = resolve_new(&spec, &catalog)?;
        if let Some(shortfall) = proofstorm_kube::quota_shortfall(&cell, &lock) {
            return Err(Error::problem("quota_too_small", shortfall));
        }
        Ok(NewCellPreview {
            new_cell: cell.name.clone(),
            components: builds(&cell, &lock, &[]),
            link_count: cell.links.len(),
        })
    }

    /// The builds behind an inspected cell; empty when it has no instance.
    pub fn component_builds(&self, view: &CellView) -> Result<Vec<ComponentBuild>, Error> {
        let Some(runtime) = &view.runtime else {
            return Ok(Vec::new());
        };
        let revision = match self.store.revision(
            &self.workspace,
            &self.principal,
            &runtime.instance.revision_digest,
        ) {
            Ok(revision) => revision,
            // Removal purges the cell's history.
            Err(proofstorm_store::StoreError::NotFound { .. }) => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        };
        Ok(builds(&revision.cell, &revision.lock, &runtime.components))
    }

    pub async fn component_report(
        &self,
        name: &str,
        component: &str,
    ) -> Result<ComponentReport, Error> {
        let cell = self.resolve(name)?;
        let instance = self.instance(&cell)?;
        let revision =
            self.store
                .revision(&self.workspace, &self.principal, &instance.revision_digest)?;
        let Some(spec) = revision.cell.components.iter().find(|c| c.id == component) else {
            let ids: Vec<&str> = revision
                .cell
                .components
                .iter()
                .map(|c| c.id.as_str())
                .collect();
            return Err(Error::problem(
                "component_not_found",
                format!(
                    "{component:?} is not in cell {}; its components are {}",
                    cell.name,
                    ids.join(", ")
                ),
            ));
        };
        let statuses = match self.runtime.status(instance).await {
            Ok(status) => status.components,
            Err(error) if error.kind == ErrorKind::Missing => Vec::new(),
            Err(error) => return Err(error),
        };
        let catalog = self
            .store
            .effective_catalog(&self.workspace, &self.principal)?;
        let build = builds(&revision.cell, &revision.lock, &statuses)
            .into_iter()
            .find(|build| build.id == component)
            .ok_or_else(|| {
                Error::problem(
                    "revision_integrity_error",
                    format!("published revision has no lock entry for component {component:?}"),
                )
            })?;
        let version = &build.details.resolved_version;
        // A candidate whose build was removed since is described by its implementation.
        let entry = catalog
            .entries
            .iter()
            .find(|e| e.id == build.implementation && e.version == *version)
            .or_else(|| {
                catalog
                    .entries
                    .iter()
                    .find(|e| e.id == build.implementation)
            });
        let usage_notes = entry
            .into_iter()
            .flat_map(|entry| &entry.runtime_endpoints)
            .filter(|endpoint| endpoint.applies_to(&spec.config))
            .flat_map(|endpoint| endpoint.limitations.iter().cloned())
            .collect();
        Ok(ComponentReport {
            cell,
            status: statuses.into_iter().find(|status| status.id == component),
            component: build,
            usage_notes,
        })
    }
}

/// The checks a cell must pass before `up` creates it.
pub(super) fn resolve_new(
    spec: &CellSpec,
    catalog: &CatalogResponse,
) -> Result<(CellSpec, ResolvedLock), Error> {
    let invalid = |message: String| Error::problem("cell_invalid", message);
    let report = proofstorm_core::validate_cell(spec);
    if !report.valid {
        return Err(invalid(
            serde_json::to_string(&report.issues).unwrap_or_default(),
        ));
    }
    let cell = proofstorm_core::resolve_effective_cell(spec, catalog).map_err(invalid)?;
    proofstorm_core::validate_new_cell_versions(&cell, catalog).map_err(invalid)?;
    let lock = proofstorm_core::resolve_lock(&cell, catalog).map_err(invalid)?;
    Ok((cell, lock))
}

fn builds(
    cell: &CellSpec,
    lock: &ResolvedLock,
    statuses: &[ComponentStatus],
) -> Vec<ComponentBuild> {
    let entries: std::collections::HashMap<&str, &LockEntry> = lock
        .entries
        .iter()
        .map(|entry| (entry.component_id.as_str(), entry))
        .collect();
    let statuses: std::collections::HashMap<&str, &ComponentStatus> = statuses
        .iter()
        .map(|status| (status.id.as_str(), status))
        .collect();
    cell.components
        .iter()
        .filter_map(|component| {
            let entry = entries.get(component.id.as_str())?;
            let running = statuses.get(component.id.as_str()).is_some_and(|status| {
                status.ready && status.observed_rollout_digest == entry.rollout_digest
            });
            Some(ComponentBuild {
                id: component.id.clone(),
                kind: component.kind,
                implementation: component.implementation.clone(),
                details: component_details(entry, component, running),
            })
        })
        .collect()
}
