//! A cell's private store on the controller volume: one 0700 directory per
//! cell, holding its whispers. No value is ever serialized into an action.
use super::{Api, Context, Error, ProofstormCell, ProofstormCellAction, ResourceExt};
use std::{
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::PathBuf,
};

fn failure() -> Error {
    Error::LiveExec("private store unavailable".into())
}
pub(super) fn path(cell: &ProofstormCell) -> Result<PathBuf, Error> {
    if cell.spec.instance_key.is_empty()
        || !cell
            .spec
            .instance_key
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
        || cell.spec.instance_key == "."
        || cell.spec.instance_key == ".."
    {
        return Err(failure());
    }
    let root = PathBuf::from(
        std::env::var("PROOFSTORM_PRIVATE_ROOT")
            .unwrap_or_else(|_| "/var/lib/proofstorm/private".into()),
    );
    if !root.exists() {
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&root)
            .map_err(|_| failure())?;
    }
    let meta = std::fs::symlink_metadata(&root).map_err(|_| failure())?;
    if !meta.is_dir() || meta.permissions().mode() & 0o777 != 0o700 {
        return Err(failure());
    }
    Ok(root.join(&cell.spec.instance_key))
}
pub(super) async fn live_cell(
    action: &ProofstormCellAction,
    context: &Context,
) -> Result<proofstorm_kube::LoadedCell, Error> {
    let cells = Api::<ProofstormCell>::namespaced(
        context.client.clone(),
        &action.namespace().ok_or_else(failure)?,
    );
    let cell = cells.get(&action.spec.cell_name).await?;
    if cell.spec.workspace_id != action.spec.workspace_id
        || cell.spec.instance_key != action.spec.instance_key
        || cell.spec.instance_id != action.spec.instance_id
        || cell.metadata.deletion_timestamp.is_some()
    {
        return Err(failure());
    }
    Ok(context.revisions.loaded(&context.client, cell).await?)
}
/// Remove a closed cell's private store, whispers included.
pub fn remove_closed(cell: &ProofstormCell) -> Result<(), Error> {
    let directory = path(cell)?;
    if directory.exists() {
        std::fs::remove_dir_all(directory).map_err(|_| failure())?;
    }
    Ok(())
}
