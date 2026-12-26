//! Cluster State Machine
//!
//! Defines the state machine for cluster health and readiness tracking.

use serde::{Deserialize, Serialize};

/// Simplified cluster state - derived from active node count
/// State changes only via message events (PeerDiscovered/PeerLost)
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum ClusterState {
    /// Cluster operational (all expected nodes active)
    Active {
        generation: u64,
        active_nodes: usize,
        total_expected: usize,
    },

    /// One node inactive (Yellow state)
    Degraded {
        active_nodes: usize,
        inactive_nodes: usize,
    },

    /// More than one node inactive (Red state)
    Failed { reason: String },
}

impl ClusterState {
    /// The state of a cluster of `total` nodes, of which `active` are there.
    pub fn of(generation: u64, active: usize, total: usize) -> Self {
        match total.saturating_sub(active) {
            0 => Self::Active {
                generation,
                active_nodes: active,
                total_expected: total,
            },
            1 => Self::Degraded {
                active_nodes: active,
                inactive_nodes: 1,
            },
            missing => Self::Failed {
                reason: format!("{active} of {total} nodes active, {missing} missing"),
            },
        }
    }

    /// As health reports it.
    pub fn health(&self) -> &'static str {
        match self {
            Self::Active { .. } => "green",
            Self::Degraded { .. } => "yellow",
            Self::Failed { .. } => "red",
        }
    }
}

impl Default for ClusterState {
    fn default() -> Self {
        Self::Failed {
            reason: "Unknown".to_string(),
        }
    }
}
