//! Pure inspection and explicit synchronization of recorded activity.
use super::{Activity, CellView, Cells, now};
use crate::{Error, ErrorKind, journal};
use proofstorm_core::Capability;
use proofstorm_store::CellHandlePhase;
use proofstorm_view::Page;

/// How many actions and agents one inspection shows.
const PAGE: u32 = 20;

impl Cells {
    /// Pure observation: no jobs, or journal synchronization.
    pub async fn inspect(&self, name: &str, after_sequence: u64) -> Result<CellView, Error> {
        self.authorize(&[Capability::CellStatus, Capability::ActivityRead])?;
        let cell = self.resolve(name)?;
        let instance = match self.instance(&cell) {
            Ok(instance) => Some(instance),
            Err(error) if error.kind == ErrorKind::Missing => None,
            Err(error) => return Err(error),
        };
        let instance_key = instance
            .as_ref()
            .map(|instance| instance.instance_key.clone());
        let desired_generation = instance.as_ref().map(|instance| instance.generation);
        let recorded = instance.is_some();
        let runtime = match instance {
            Some(instance) => match self.runtime.status(instance.clone()).await {
                Ok(status) => Some(status),
                Err(e) if e.kind == ErrorKind::Missing && cell.phase == CellHandlePhase::Closed => {
                    Some(self.runtime.verify_absent(instance).await?)
                }
                Err(e) if e.kind == ErrorKind::Missing => None,
                Err(e) => return Err(e),
            },
            None => None,
        };
        let (agents, activity) = if recorded {
            let (items, next_cursor) = self.store.agents(
                &self.workspace,
                &self.principal,
                &cell.instance_id,
                "",
                PAGE,
            )?;
            let activity = self
                .store
                .activity(
                    &self.workspace,
                    &self.principal,
                    &cell.instance_id,
                    after_sequence,
                    PAGE,
                )?
                .into_iter()
                .map(Activity::from)
                .collect::<Vec<_>>();
            (Page { items, next_cursor }, activity)
        } else {
            (
                Page {
                    items: Vec::new(),
                    next_cursor: None,
                },
                Vec::new(),
            )
        };
        let next_sequence = activity
            .last()
            .filter(|_| activity.len() == PAGE as usize)
            .map(|item| item.sequence);
        Ok(CellView {
            cell,
            instance_key,
            desired_generation,
            reconciliation_error: None,
            runtime,
            agents,
            activity,
            next_sequence,
            observed_at_unix: now(),
            history_file: None,
        })
    }

    /// Record the results the runtime has finished for this cell's unfinished
    /// actions, whichever agent started them.
    pub async fn sync(&self, name: &str) -> Result<(), Error> {
        self.authorize(&[Capability::ArtifactRead, Capability::ActivityRead])?;
        let cell = self.resolve(name)?;
        if matches!(self.instance(&cell), Err(error) if error.kind == ErrorKind::Missing) {
            return Ok(());
        }
        journal::reconcile(
            &self.runtime,
            &self.store,
            &self.workspace,
            &cell.instance_id,
        )
        .await
    }
}
