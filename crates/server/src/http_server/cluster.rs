//! What a change to the whole cluster starts with: who holds a part of it, and how it stands.

use crate::ClusterStatus;
use crate::cluster_coordinator::{DeleteTargets, GetDeleteTargets, GetStatus};
use crate::http_server::error::AppError;
use crate::state::AppState;

/// The members a change is sent to. A coordinator that does not answer is a `503`: nothing was sent
/// yet, so the same request is the one to send again.
pub(super) async fn cluster_targets(state: &AppState) -> Result<DeleteTargets, AppError> {
    state.coordinator.ask(GetDeleteTargets).await.map_err(|err| {
        AppError::service_unavailable(format!(
            "the cluster coordinator did not answer, and nothing was done: {err}. Send the same \
             request again"
        ))
    })
}

/// [`cluster_targets`], with the cluster's status for a change that counts its members.
pub(super) async fn cluster_targets_and_status(
    state: &AppState,
) -> Result<(DeleteTargets, Option<ClusterStatus>), AppError> {
    let targets = cluster_targets(state).await?;
    Ok((targets, state.coordinator.ask(GetStatus).await.ok()))
}
