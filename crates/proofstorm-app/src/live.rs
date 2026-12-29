//! What just happened in one cell, for the GUI: one local read, no cluster.
use crate::{Error, cell::Cells, telemetry};
use proofstorm_view::{Activity, LIVE_ACTIONS, LIVE_SECONDS, LiveQuery, LiveView};
use tokio::sync::watch;

impl Cells {
    /// Measured changes are left out for a caller that may not see balances.
    pub(crate) fn live(
        &self,
        query: &LiveQuery,
        measured: &watch::Receiver<telemetry::Snapshot>,
    ) -> Result<LiveView, Error> {
        self.authorize_viewer()?;
        let now_ms = telemetry::now_ms();
        let instance = self
            .store
            .instance(&self.workspace, &self.principal, &query.instance_id)?;
        let revision =
            self.store
                .revision(&self.workspace, &self.principal, &instance.revision_digest)?;
        let since = query.since.max(now_ms / 1000 - LIVE_SECONDS);
        let (operations, truncated) = self.store.activity_since(
            &self.workspace,
            &self.principal,
            &instance.id,
            since,
            LIVE_ACTIONS,
        )?;
        Ok(LiveView {
            now_ms,
            activity: operations
                .into_iter()
                .map(|operation| Activity::in_cell(operation, Some(&revision.cell)))
                .collect(),
            truncated,
            moves: if self.may_see_balances() {
                measured
                    .borrow()
                    .moves(&instance.id, since.saturating_mul(1000))
            } else {
                Vec::new()
            },
        })
    }
}
