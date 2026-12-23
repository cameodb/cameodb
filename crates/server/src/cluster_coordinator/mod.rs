//! The cluster coordinator: an actor owning the distributed cluster state, and the
//! messages it answers. `messages.rs` holds the wire types; `coordinator.rs` the actor
//! and its handlers.

mod coordinator;
mod messages;
mod schema_change;
mod texts;

#[cfg(test)]
mod tests;

pub use coordinator::*;
pub use messages::*;
pub(crate) use schema_change::{
    FieldEdit, OwnerChange, SchemaReconciler, change_owner_cluster, change_schema_cluster,
    merge_learned, patch_schema_cluster, sweep_schemas, tenant_indexes_cluster,
};
pub(crate) use texts::{send_text, sweep_texts};
