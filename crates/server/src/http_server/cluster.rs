//! What a change to the whole cluster starts with: who holds a part of it, and how it stands.

use tracing::Instrument;

use crate::cluster_coordinator::{DeleteTargets, GetDeleteTargets, GetStatus};
use crate::distributed::ClusterStatus;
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

/// Run a change to several nodes to its end, on a task of its own.
///
/// A request's own future is dropped when its client hangs up or its time is up. A change dropped
/// between two nodes leaves them different, and nothing knows of it that could finish it.
pub(super) async fn to_the_end<T: Send + 'static>(
    change: impl Future<Output = T> + Send + 'static,
) -> Result<T, AppError> {
    tokio::spawn(change.in_current_span())
        .await
        .map_err(|err| AppError::from(anyhow::anyhow!("the change did not finish: {err}")))
}

/// [`cluster_targets`], with the cluster's status for a change that counts its members.
pub(super) async fn cluster_targets_and_status(
    state: &AppState,
) -> Result<(DeleteTargets, Option<ClusterStatus>), AppError> {
    let targets = cluster_targets(state).await?;
    Ok((targets, state.coordinator.ask(GetStatus).await.ok()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// A client that hangs up takes its request with it, not the change it asked for.
    #[tokio::test]
    async fn a_change_outlives_its_request() {
        let (done, is_done) = tokio::sync::oneshot::channel();
        let request = to_the_end(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            done.send(()).unwrap();
        });
        let hung_up = tokio::time::timeout(Duration::from_millis(20), request).await;
        assert!(hung_up.is_err(), "the request ended first");
        let is_done = tokio::time::timeout(Duration::from_secs(5), is_done).await;
        assert!(is_done.is_ok_and(|done| done.is_ok()));
    }
}
