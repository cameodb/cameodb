//! The cluster coordinator: an actor owning the distributed cluster state, and the
//! messages it answers. `messages.rs` holds the wire types; `coordinator.rs` the actor
//! and its handlers; `membership.rs` whom it takes in and whom it refuses; `link.rs` what is owed
//! to each peer and the exchanges that settle it. `schema_change.rs`, `delete_index.rs` and
//! `edits.rs` take a change to every node, from the task that asks for it.

mod coordinator;
mod delete_index;
mod edits;
mod link;
mod membership;
mod messages;
mod schema_change;

#[cfg(test)]
mod tests;

pub use coordinator::*;
pub(crate) use delete_index::delete_index_cluster;
pub(crate) use edits::{MissedNode, send_edit};
pub(crate) use link::{Debt, PeerLinks};
pub use membership::{JOIN_REFUSAL, JOIN_REFUSED};
pub(crate) use membership::{Refusal, live_index_of};
pub use messages::*;
pub(crate) use schema_change::{
    FieldEdit, OwnerChange, SchemaReconciler, change_owner_cluster, change_schema_cluster,
    merge_learned, patch_schema_cluster, tenant_indexes_cluster,
};
