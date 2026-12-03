//! `storm export`: fold finished runtime results into a cell's activity, then
//! write the store's export of it to a file.
use std::path::Path;

use proofstorm_core::EvidenceBundle;
use proofstorm_store::CellExport;

use super::Cells;
use crate::{Error, journal};

impl Cells {
    /// Export a cell's activity. Results the runtime has already finished are
    /// recorded first; an action the runtime can't answer for stays unfinished,
    /// so the export simply stops before it.
    pub async fn export(&self, reference: &str) -> Result<CellExport, Error> {
        let cell = self.resolve(reference)?;
        for operation in self
            .store
            .active_operations(&self.workspace, &cell.instance_id)?
        {
            if let Ok(Some((phase, artifact))) = self.runtime.action_status(&operation).await {
                journal::record(&self.store, &self.workspace, &operation, phase, artifact)?;
            }
        }
        Ok(self
            .store
            .cell_export(&self.workspace, &self.principal, &cell.instance_id)?)
    }
}

/// Write a bundle as one JSON file, replacing `path` only once it is complete.
pub fn write_export(path: &Path, bundle: &EvidenceBundle) -> std::io::Result<()> {
    let directory = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    serde_json::to_writer(&mut file, bundle).map_err(std::io::Error::other)?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}
