//! `/_keys`, `/_tenants` and `/_groups` — mint and revoke keys, with no tenant or in one, and
//! keep the groups of indexes their scopes name.
//!
//! The handlers decide who may ask; [`crate::tenants::TenantStore`] decides what the files
//! become. The route table already required `key-manage`; here a caller is held to its
//! `allowed_tenants`, and a caller bounded by it to its tenants — never the keys file — and to
//! index scopes under its tenants' own names. A caller with its own `allowed_indexes` grants
//! no index outside them, to a key or to a tenant. A tenant administrator — a `provisioner`
//! carrying `tenant` (R9) — reads its tenant and mints, re-scopes and revokes its keys; what
//! widens a reach (the tenant's settings, which indexes it owns, groups, keys with no tenant)
//! stays the provisioning service's.

use axum::{
    Extension, Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::Value as JsonValue;

use crate::auth::IndexGroups;
use crate::authz::{AuditedQuery, Authz};
use crate::cluster_coordinator::{OperationType, OwnerChange};
use crate::http_server::error::AppError;
use crate::node::ClientOp;
use crate::ratelimit::Rate;
use crate::state::AppState;
use crate::tenants::{GroupSpec, KeyPatch, KeySpec, TenantError, TenantSpec, TenantView};
use storage::IndexSchema;

/// `GET /_tenants` — every tenant the caller may manage, managed by the node or not.
pub(super) async fn list_tenants_handler(
    State(state): State<AppState>,
    authz: Option<Extension<Authz>>,
) -> Json<JsonValue> {
    let tenants = state
        .tenants
        .list(|tenant| may_manage(authz.as_deref(), tenant));
    Json(serde_json::json!({ "tenants": tenants }))
}

/// `GET /_tenants/{tenant}` — its settings, its keys, the indexes it owns, and its usage on
/// this node: the index count and their bytes, as the quotas count them.
pub(super) async fn get_tenant_handler(
    Path(tenant): Path<String>,
    State(state): State<AppState>,
    authz: Option<Extension<Authz>>,
) -> Result<Json<JsonValue>, AppError> {
    check_tenant(authz.as_deref(), &tenant)?;
    let view = state.tenants.get(&tenant).map_err(to_app_error)?;
    let owned = owned_index_sizes(&state, &tenant).await?;
    let bytes: u64 = owned.iter().map(|(_, bytes)| bytes).sum();
    let indexes: Vec<String> = owned.into_iter().map(|(name, _)| name).collect();
    let mut value = with_indexes(view, indexes);
    value["usage"] = serde_json::json!({
        "indexes": value["indexes"].as_array().map_or(0, Vec::len),
        "bytes": bytes,
    });
    Ok(Json(value))
}

/// `PUT /_tenants/{tenant}` — create the tenant, or change its quota, its index scope and its
/// read shares.
pub(super) async fn put_tenant_handler(
    Path(tenant): Path<String>,
    State(state): State<AppState>,
    authz: Option<Extension<Authz>>,
    headers: HeaderMap,
    Json(spec): Json<TenantSpec>,
) -> Result<Response, AppError> {
    check_tenant(authz.as_deref(), &tenant)?;
    check_not_administrator(authz.as_deref(), "a tenant's settings")?;
    // A caller bounded to some tenants is bounded to their namespaces too: otherwise a partner
    // could give one of its tenants a scope reaching another company's indexes.
    if let Some(Authz::Key(entry)) = authz.as_deref()
        && entry.is_tenant_scoped()
        && let Some(outside) = spec
            .allowed_indexes
            .iter()
            .flatten()
            .find(|pattern| !pattern.trim().starts_with(&format!("{tenant}-")))
    {
        return Err(AppError::forbidden(format!(
            "allowed_indexes '{outside}' is outside '{tenant}-': a key bounded by allowed_tenants \
             scopes a tenant to indexes named after it"
        )));
    }
    // A new tenant with no list is scoped to `{tenant}-*`; an update without one keeps its own.
    let scope = match &spec.allowed_indexes {
        Some(list) => Some(list.clone()),
        None if state.tenants.get(&tenant).is_err() => {
            Some(crate::auth::default_tenant_scope(&tenant))
        }
        None => None,
    };
    if let Some(scope) = scope {
        // The scope is reached with a key's whole role, so the caller's read shares are not its
        // to give here, its own tenant's or not.
        check_grant(
            authz.as_deref(),
            Some(&scope),
            &state.tenants.groups(),
            None,
        )?;
    }
    // Read shares reach past the tenant's scope, so they are held to the caller's own: a
    // service shares only what it may grant, and a partner bounded by allowed_tenants shares
    // nothing unless its own allowed_indexes say what (R10).
    if let Some(shares) = spec
        .read_shares
        .as_ref()
        .filter(|list| list.iter().any(|share| !share.trim().is_empty()))
    {
        if let Some(Authz::Key(entry)) = authz.as_deref()
            && entry.is_tenant_scoped()
            && !entry.is_index_scoped()
        {
            return Err(AppError::forbidden(
                "a key bounded by allowed_tenants sets read_shares only within its own \
                 allowed_indexes, and this key has none",
            ));
        }
        check_grant(
            authz.as_deref(),
            Some(shares),
            &state.tenants.groups(),
            Some(&tenant),
        )?;
    }
    let view = state
        .tenants
        .put_tenant(
            &tenant,
            spec,
            if_match(&headers)?,
            calling_key(authz.as_deref()),
        )
        .await
        .map_err(to_app_error)?;
    let audited = format!("revision={}", view.revision.unwrap_or_default());
    Ok(audited_json(
        Json(serde_json::to_value(view).unwrap_or_default()),
        audited,
    ))
}

/// `DELETE /_tenants/{tenant}` — the tenant and every key it has. Refused while it owns an
/// index: its data would stay, counted against nobody and reachable by no key of its own.
pub(super) async fn delete_tenant_handler(
    Path(tenant): Path<String>,
    State(state): State<AppState>,
    authz: Option<Extension<Authz>>,
    headers: HeaderMap,
) -> Result<StatusCode, AppError> {
    check_tenant(authz.as_deref(), &tenant)?;
    check_not_administrator(authz.as_deref(), "removing a tenant")?;
    let indexes = owned_indexes_in_cluster(&state, &tenant).await?;
    if !indexes.is_empty() {
        return Err(AppError::with_status(
            StatusCode::CONFLICT,
            format!(
                "tenant '{tenant}' owns {} index(es) ({}); drop them with \
                 DELETE /api/{{index}}?delete_schema=true first",
                indexes.len(),
                indexes.join(", ")
            ),
        ));
    }
    state
        .tenants
        .delete_tenant(&tenant, if_match(&headers)?)
        .await
        .map_err(to_app_error)?;
    Ok(StatusCode::NO_CONTENT)
}

/// `PUT /_tenants/{tenant}/indexes/{index}` — give an index no tenant owns to `tenant` (R7):
/// made before the tenant existed, or by a key with no tenant, it is counted and listed as the
/// tenant's from now on. The gate has already held the caller to the index, as on every
/// `{index}` route; the index must lie in the tenant's own scope too.
pub(super) async fn adopt_index_handler(
    Path((tenant, index)): Path<(String, String)>,
    State(state): State<AppState>,
    authz: Option<Extension<Authz>>,
) -> Result<Response, AppError> {
    check_tenant(authz.as_deref(), &tenant)?;
    check_not_administrator(authz.as_deref(), "which indexes a tenant owns")?;
    state
        .tenants
        .check_adoptable(&tenant, &index)
        .map_err(to_app_error)?;
    set_owner(&state, index, OwnerChange::Adopt(tenant)).await
}

/// `DELETE /_tenants/{tenant}/indexes/{index}` — take an index from `tenant` (R7). The index
/// and its documents stay, owned by nobody, ready to be adopted by another tenant.
pub(super) async fn release_index_handler(
    Path((tenant, index)): Path<(String, String)>,
    State(state): State<AppState>,
    authz: Option<Extension<Authz>>,
) -> Result<Response, AppError> {
    check_tenant(authz.as_deref(), &tenant)?;
    check_not_administrator(authz.as_deref(), "which indexes a tenant owns")?;
    set_owner(&state, index, OwnerChange::Release(tenant)).await
}

/// Move `index`'s owner on every node, made to the schema the cluster holds: the one schema
/// change that moves it.
async fn set_owner(
    state: &AppState,
    index: String,
    change: OwnerChange,
) -> Result<Response, AppError> {
    let found = state
        .router
        .route_and_handle(
            ClientOp::FindSchemaInCluster {
                index: index.clone(),
            },
            None,
            OperationType::Read,
        )
        .await
        .map_err(AppError::from_route)?;
    if found.is_null() {
        return Err(AppError::index_not_found(format!(
            "index '{index}' does not exist"
        )));
    }
    let base: IndexSchema = serde_json::from_value(found)
        .map_err(|e| AppError::from(anyhow::anyhow!("Failed to read the schema found: {e}")))?;
    let targets = state
        .coordinator
        .ask(crate::cluster_coordinator::GetDeleteTargets)
        .await
        .map_err(|e| AppError::from(anyhow::anyhow!("Failed to reach the cluster: {e}")))?;
    let status = state
        .coordinator
        .ask(crate::cluster_coordinator::GetStatus)
        .await
        .ok();
    let owner = change.owner_after().unwrap_or("").to_string();
    let result =
        crate::cluster_coordinator::change_owner_cluster(targets, status, index, base, change)
            .await
            .map_err(AppError::from_route)?;
    if result["acknowledged"].as_bool() == Some(false) {
        let reason = result["reason"].as_str().unwrap_or("refused");
        return Err(AppError::with_status(StatusCode::CONFLICT, reason));
    }
    Ok(audited_json(Json(result), format!("owner={owner}")))
}

/// `POST /_tenants/{tenant}/keys` — mint a key. With `POST /_keys`, the one response that
/// ever carries one.
pub(super) async fn create_tenant_key_handler(
    Path(tenant): Path<String>,
    State(state): State<AppState>,
    authz: Option<Extension<Authz>>,
    headers: HeaderMap,
    Json(spec): Json<KeySpec>,
) -> Result<Response, AppError> {
    check_tenant(authz.as_deref(), &tenant)?;
    check_divided_rates(&state, authz.as_deref(), &tenant, spec.limits.as_ref())?;
    if spec.role == crate::auth::Role::Provisioner
        && let Some(caller) = calling_key(authz.as_deref())
    {
        // A malformed expiry is the store's to refuse, with its own reason.
        let until = spec.expires_at.as_deref().map(crate::auth::parse_expiry);
        if !matches!(until, Some(Err(_))) {
            crate::tenants::check_successor(caller, until.and_then(Result::ok))
                .map_err(to_app_error)?;
        }
    }
    // A key with no list of its own reaches what its tenant does: its scope, and its read shares.
    match &spec.allowed_indexes {
        Some(list) => check_grant(
            authz.as_deref(),
            Some(list),
            &state.tenants.groups(),
            Some(&tenant),
        )?,
        None => {
            let view = state.tenants.get(&tenant).map_err(to_app_error)?;
            check_grant(
                authz.as_deref(),
                view.reach().as_deref(),
                &state.tenants.groups(),
                Some(&tenant),
            )?;
        }
    }
    let minted = state
        .tenants
        .create_tenant_key(&tenant, spec, if_match(&headers)?)
        .await
        .map_err(to_app_error)?;
    let audited = format!("key_id={} revision={}", minted.key_id, minted.revision);
    let mut response = audited_json(
        Json(serde_json::to_value(&minted).unwrap_or_default()),
        audited,
    );
    *response.status_mut() = StatusCode::CREATED;
    Ok(response)
}

/// `DELETE /_tenants/{tenant}/keys/{key_id}` — revoke one key, from its next request on.
pub(super) async fn revoke_tenant_key_handler(
    Path((tenant, key_id)): Path<(String, String)>,
    State(state): State<AppState>,
    authz: Option<Extension<Authz>>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    check_tenant(authz.as_deref(), &tenant)?;
    let view = state
        .tenants
        .revoke_tenant_key(&tenant, &key_id, if_match(&headers)?)
        .await
        .map_err(to_app_error)?;
    let audited = format!("revision={}", view.revision.unwrap_or_default());
    Ok(audited_json(
        Json(serde_json::to_value(view).unwrap_or_default()),
        audited,
    ))
}

/// `PATCH /_tenants/{tenant}/keys/{key_id}` — change one of a tenant's keys in place: its
/// `allowed_indexes` (R9), within the tenant's scope and the caller's own, and whether it is
/// suspended and when it expires (R11).
pub(super) async fn update_tenant_key_handler(
    Path((tenant, key_id)): Path<(String, String)>,
    State(state): State<AppState>,
    authz: Option<Extension<Authz>>,
    headers: HeaderMap,
    Json(patch): Json<KeyPatch>,
) -> Result<Response, AppError> {
    check_tenant(authz.as_deref(), &tenant)?;
    check_patch(
        authz.as_deref(),
        &key_id,
        &patch,
        &state.tenants.groups(),
        Some(&tenant),
    )?;
    check_divided_rates(
        &state,
        authz.as_deref(),
        &tenant,
        patch.limits.as_ref().and_then(Option::as_ref),
    )?;
    let view = state
        .tenants
        .update_tenant_key(
            &tenant,
            &key_id,
            patch,
            if_match(&headers)?,
            calling_key(authz.as_deref()),
        )
        .await
        .map_err(to_app_error)?;
    let audited = format!(
        "key_id={key_id} revision={}",
        view.revision.unwrap_or_default()
    );
    Ok(audited_json(
        Json(serde_json::to_value(view).unwrap_or_default()),
        audited,
    ))
}

/// `GET /_keys` — the keys the node manages with no tenant.
pub(super) async fn list_keys_handler(
    State(state): State<AppState>,
    authz: Option<Extension<Authz>>,
) -> Result<Json<JsonValue>, AppError> {
    check_unbounded(authz.as_deref())?;
    let view = state.tenants.list_keys().map_err(to_app_error)?;
    Ok(Json(serde_json::to_value(view).unwrap_or_default()))
}

/// `POST /_keys` — mint a key with no tenant, scoped by its own `allowed_indexes`.
pub(super) async fn create_key_handler(
    State(state): State<AppState>,
    authz: Option<Extension<Authz>>,
    headers: HeaderMap,
    Json(spec): Json<KeySpec>,
) -> Result<Response, AppError> {
    check_unbounded(authz.as_deref())?;
    check_grant(
        authz.as_deref(),
        spec.allowed_indexes.as_deref(),
        &state.tenants.groups(),
        None,
    )?;
    let minted = state
        .tenants
        .create_key(spec, if_match(&headers)?)
        .await
        .map_err(to_app_error)?;
    let audited = format!("key_id={} revision={}", minted.key_id, minted.revision);
    let mut response = audited_json(
        Json(serde_json::to_value(&minted).unwrap_or_default()),
        audited,
    );
    *response.status_mut() = StatusCode::CREATED;
    Ok(response)
}

/// `PATCH /_keys/{key_id}` — change a key in place: its `allowed_indexes`, so a subscription
/// change reaches the key its holder already has, and whether it is suspended and when it
/// expires (R11). Each holds from the key's next request on.
pub(super) async fn update_key_handler(
    Path(key_id): Path<String>,
    State(state): State<AppState>,
    authz: Option<Extension<Authz>>,
    headers: HeaderMap,
    Json(patch): Json<KeyPatch>,
) -> Result<Response, AppError> {
    check_unbounded(authz.as_deref())?;
    check_patch(
        authz.as_deref(),
        &key_id,
        &patch,
        &state.tenants.groups(),
        None,
    )?;
    let view = state
        .tenants
        .update_key(
            &key_id,
            patch,
            if_match(&headers)?,
            calling_key(authz.as_deref()),
        )
        .await
        .map_err(to_app_error)?;
    let audited = format!("key_id={key_id} revision={}", view.revision);
    Ok(audited_json(
        Json(serde_json::to_value(view).unwrap_or_default()),
        audited,
    ))
}

/// `DELETE /_keys/{key_id}` — revoke a key with no tenant, from its next request on.
pub(super) async fn revoke_key_handler(
    Path(key_id): Path<String>,
    State(state): State<AppState>,
    authz: Option<Extension<Authz>>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    check_unbounded(authz.as_deref())?;
    let view = state
        .tenants
        .revoke_key(&key_id, if_match(&headers)?)
        .await
        .map_err(to_app_error)?;
    let audited = format!("revision={}", view.revision);
    Ok(audited_json(
        Json(serde_json::to_value(view).unwrap_or_default()),
        audited,
    ))
}

/// `GET /_groups` — every group the caller's own scope covers, and the groups file's revision.
/// A scoped caller sees no group reaching past its scope, as `/_indexes` lists no index
/// outside it.
pub(super) async fn list_groups_handler(
    State(state): State<AppState>,
    authz: Option<Extension<Authz>>,
) -> Result<Json<JsonValue>, AppError> {
    check_unbounded_groups(authz.as_deref())?;
    let groups = state.tenants.groups();
    let mut view = state.tenants.list_groups();
    view.groups
        .retain(|group| check_group_reach(authz.as_deref(), &group.group, &groups).is_ok());
    Ok(Json(serde_json::to_value(view).unwrap_or_default()))
}

/// `GET /_groups/{group}` — the group as written, and what it reaches.
pub(super) async fn get_group_handler(
    Path(group): Path<String>,
    State(state): State<AppState>,
    authz: Option<Extension<Authz>>,
) -> Result<Json<JsonValue>, AppError> {
    check_unbounded_groups(authz.as_deref())?;
    let view = state.tenants.get_group(&group).map_err(to_app_error)?;
    check_group_reach(authz.as_deref(), &group, &state.tenants.groups())?;
    Ok(Json(serde_json::to_value(view).unwrap_or_default()))
}

/// `PUT /_groups/{group}` — create the group, or replace its list. Every key, tenant and group
/// naming it reaches the new list from the reload the write makes.
pub(super) async fn put_group_handler(
    Path(group): Path<String>,
    State(state): State<AppState>,
    authz: Option<Extension<Authz>>,
    headers: HeaderMap,
    Json(spec): Json<GroupSpec>,
) -> Result<Response, AppError> {
    check_unbounded_groups(authz.as_deref())?;
    let groups = state.tenants.groups();
    // The group as it stands and as it would become, both inside the caller's own scope: a
    // portal scoped to `@catalog` cannot grow `catalog`, or any group it does not wholly reach.
    if state.tenants.get_group(&group).is_ok() {
        check_group_reach(authz.as_deref(), &group, &groups)?;
    }
    check_grant(authz.as_deref(), Some(&spec.indexes), &groups, None)?;
    let view = state
        .tenants
        .put_group(&group, spec, if_match(&headers)?)
        .await
        .map_err(to_app_error)?;
    let audited = format!("revision={}", view.revision.unwrap_or_default());
    Ok(audited_json(
        Json(serde_json::to_value(view).unwrap_or_default()),
        audited,
    ))
}

/// `DELETE /_groups/{group}` — remove a group nothing names any more. One still named is `409`,
/// naming the keys, tenants and groups that name it.
pub(super) async fn delete_group_handler(
    Path(group): Path<String>,
    State(state): State<AppState>,
    authz: Option<Extension<Authz>>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    check_unbounded_groups(authz.as_deref())?;
    if state.tenants.get_group(&group).is_ok() {
        check_group_reach(authz.as_deref(), &group, &state.tenants.groups())?;
    }
    let view = state
        .tenants
        .delete_group(&group, if_match(&headers)?)
        .await
        .map_err(to_app_error)?;
    let audited = format!("revision={}", view.revision);
    Ok(audited_json(
        Json(serde_json::to_value(view).unwrap_or_default()),
        audited,
    ))
}

/// Whether everything `group` reaches lies inside the caller's own scope: the condition for a
/// scoped caller to see or change it.
fn check_group_reach(
    authz: Option<&Authz>,
    group: &str,
    groups: &IndexGroups,
) -> Result<(), AppError> {
    check_grant(authz, Some(&[format!("@{group}")]), groups, None)
}

/// A key bounded by `allowed_tenants` manages those tenants and nothing else: a key with no
/// tenant would reach whatever indexes it names, past every tenant the caller is held to. A
/// group reaches keys of every tenant, so it is outside them too.
fn check_unbounded(authz: Option<&Authz>) -> Result<(), AppError> {
    check_unbounded_for(authz, "keys with no tenant are")
}

/// The same refusal on the group routes.
fn check_unbounded_groups(authz: Option<&Authz>) -> Result<(), AppError> {
    check_unbounded_for(authz, "groups, which reach keys of every tenant, are")
}

fn check_unbounded_for(authz: Option<&Authz>, outside: &str) -> Result<(), AppError> {
    match authz {
        Some(Authz::Key(entry)) if entry.administers().is_some() => {
            Err(AppError::forbidden(format!(
                "this key administers tenant '{}' alone; {outside} outside it",
                entry.administers().unwrap_or_default()
            )))
        }
        Some(Authz::Key(entry)) if entry.is_tenant_scoped() => Err(AppError::forbidden(format!(
            "this key manages only its allowed_tenants; {outside} outside them"
        ))),
        _ => Ok(()),
    }
}

/// A tenant administrator manages its tenant's keys, and nothing that widens a reach:
/// `what` is the provisioning service's (R9, decision 19).
fn check_not_administrator(authz: Option<&Authz>, what: &str) -> Result<(), AppError> {
    match authz {
        Some(Authz::Key(entry)) if let Some(tenant) = entry.administers() => {
            Err(AppError::forbidden(format!(
                "this key administers tenant '{tenant}''s keys; {what} is the provisioning \
                 service's to change"
            )))
        }
        _ => Ok(()),
    }
}

/// The key a request came with, if it came with one.
fn calling_key(authz: Option<&Authz>) -> Option<&crate::auth::KeyEntry> {
    match authz {
        Some(Authz::Key(entry)) => Some(entry),
        _ => None,
    }
}

/// What a key patch is held to before the key it names is read: a new list within the caller's
/// own scope, and no suspension of the calling key itself nor any change to its expiry (R11).
/// The first two would lock its holder out with no key left to undo it, and an expiry its holder
/// may put off or remove bounds nothing.
fn check_patch(
    authz: Option<&Authz>,
    key_id: &str,
    patch: &KeyPatch,
    groups: &IndexGroups,
    tenant: Option<&str>,
) -> Result<(), AppError> {
    if let Some(list) = &patch.allowed_indexes {
        check_grant(authz, Some(list), groups, tenant)?;
    }
    if let Some(Authz::Key(entry)) = authz
        && entry.key_id() == key_id
        && patch.bars_itself()
    {
        return Err(AppError::forbidden(
            "a key does not suspend itself, nor set, change or remove its own expiry. Use \
             another key that manages this one",
        ));
    }
    Ok(())
}

/// A tenant's administrator divides its tenant's allowance among its keys (R12, decision 19): a
/// key's rate lies within the tenant's, or, for a meter the tenant leaves out or sets to `0`,
/// within the node's default. Raising a key past either is the provisioning service's.
fn check_divided_rates(
    state: &AppState,
    authz: Option<&Authz>,
    tenant: &str,
    limits: Option<&crate::ratelimit::RateLimits>,
) -> Result<(), AppError> {
    let (Some(Authz::Key(entry)), Some(limits)) = (authz, limits) else {
        return Ok(());
    };
    if entry.administers().is_none() {
        return Ok(());
    }
    // A malformed stanza is the store's to refuse, with its own reason.
    let Ok(own) = limits.rates() else {
        return Ok(());
    };
    let shared = state
        .tenants
        .get(tenant)
        .ok()
        .and_then(|view| view.limits)
        .and_then(|limits| limits.rates().ok())
        .unwrap_or_default();
    let defaults = state.rate_limiter.defaults();
    let ceiling = crate::ratelimit::MeterRates {
        tools: shared.tools.filter(Rate::enabled).or(defaults.tools),
        writes: shared.writes.filter(Rate::enabled).or(defaults.writes),
    };
    match own.first_past(&ceiling) {
        Some(past) => Err(AppError::forbidden(format!(
            "a tenant's administrator divides its tenant's allowance: limits {past}, the \
             tenant's or else the node's default. A rate past it is the provisioning service's \
             to give"
        ))),
        None => Ok(()),
    }
}

/// A caller with its own `allowed_indexes` grants only indexes within them: a portal scoped
/// to its product's indexes cannot hand out keys to every other index on the node. `tenant` is
/// the one the grant stays in; see [`crate::auth::KeyEntry::grant_outside`].
fn check_grant(
    authz: Option<&Authz>,
    grant: Option<&[String]>,
    groups: &IndexGroups,
    tenant: Option<&str>,
) -> Result<(), AppError> {
    let Some(Authz::Key(entry)) = authz else {
        return Ok(());
    };
    match entry.grant_outside(grant, groups, tenant) {
        Some(outside) => Err(AppError::forbidden(format!(
            "this key grants only indexes within its own allowed_indexes ({}); {outside} is \
             outside them",
            entry.scope_summary()
        ))),
        None => Ok(()),
    }
}

/// With authentication off there is no caller to bound, as on every other route.
fn may_manage(authz: Option<&Authz>, tenant: &str) -> bool {
    match authz {
        Some(Authz::Key(entry)) => entry.allows_tenant(tenant),
        _ => true,
    }
}

fn check_tenant(authz: Option<&Authz>, tenant: &str) -> Result<(), AppError> {
    if may_manage(authz, tenant) {
        Ok(())
    } else {
        Err(AppError::forbidden(format!(
            "this key is not permitted to manage tenant '{tenant}'"
        )))
    }
}

/// `If-Match: 3` or `If-Match: "3"` — the revision the caller last saw.
fn if_match(headers: &HeaderMap) -> Result<Option<u64>, AppError> {
    let Some(value) = headers.get(axum::http::header::IF_MATCH) else {
        return Ok(None);
    };
    value
        .to_str()
        .ok()
        .map(|v| v.trim().trim_matches('"'))
        .and_then(|v| v.parse().ok())
        .map(Some)
        .ok_or_else(|| {
            AppError::bad_request("If-Match must be a tenant revision, e.g. If-Match: 3")
        })
}

/// The indexes whose schema names `tenant` as owner on any node of the cluster: what removing
/// the tenant would leave without one.
async fn owned_indexes_in_cluster(state: &AppState, tenant: &str) -> Result<Vec<String>, AppError> {
    let targets = state
        .coordinator
        .ask(crate::cluster_coordinator::GetDeleteTargets)
        .await
        .map_err(|e| AppError::from(anyhow::anyhow!("Failed to reach the cluster: {}", e)))?;
    let status = state
        .coordinator
        .ask(crate::cluster_coordinator::GetStatus)
        .await
        .ok();
    crate::cluster_coordinator::tenant_indexes_cluster(targets, status, tenant)
        .await
        .map_err(AppError::from_route)
}

/// The indexes on this node whose schema names `tenant` as owner, each with its bytes here —
/// Tantivy and redb, what the byte quota counts.
async fn owned_index_sizes(state: &AppState, tenant: &str) -> Result<Vec<(String, u64)>, AppError> {
    let listing = list_indexes(state, true).await?;
    Ok(owned_in(&listing, tenant)
        .filter_map(|index| {
            let name = index["name"].as_str()?.to_string();
            Some((name, index["total_size_bytes"].as_u64().unwrap_or(0)))
        })
        .collect())
}

async fn list_indexes(state: &AppState, include_data_size: bool) -> Result<JsonValue, AppError> {
    state
        .router
        .route_and_handle(
            ClientOp::ListIndexes { include_data_size },
            None,
            OperationType::Read,
        )
        .await
        .map_err(AppError::from_route)
}

fn owned_in<'a>(listing: &'a JsonValue, tenant: &'a str) -> impl Iterator<Item = &'a JsonValue> {
    listing["indexes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(move |index| index["tenant"].as_str() == Some(tenant))
}

fn with_indexes(view: TenantView, indexes: Vec<String>) -> JsonValue {
    let mut value = serde_json::to_value(view).unwrap_or_default();
    value["indexes"] = serde_json::json!(indexes);
    value
}

/// The response, carrying for the audit trail what the path does not say — the key minted,
/// the revision written. Never the key.
fn audited_json(body: Json<JsonValue>, audited: String) -> Response {
    let mut response = body.into_response();
    response.extensions_mut().insert(AuditedQuery(audited));
    response
}

fn to_app_error(err: TenantError) -> AppError {
    let message = err.to_string();
    match err {
        TenantError::NotConfigured(_)
        | TenantError::NotManaged { .. }
        | TenantError::ForeignFile(_)
        | TenantError::InUse(_) => AppError::with_status(StatusCode::CONFLICT, message),
        TenantError::InvalidName(_)
        | TenantError::InvalidGroupName(_)
        | TenantError::Refused(_)
        | TenantError::OutsideScope(_) => AppError::bad_request(message),
        TenantError::NotFound(_) => AppError::not_found("tenant_not_found", message),
        TenantError::GroupNotFound(_) => AppError::not_found("group_not_found", message),
        TenantError::KeyNotFound { .. } => AppError::not_found("key_not_found", message),
        TenantError::RevisionMismatch { .. } => {
            AppError::with_status(StatusCode::PRECONDITION_FAILED, message)
        }
        TenantError::Forbidden(_) => AppError::forbidden(message),
        // Not a caller's mistake: answered as a 500, its text kept for the log only.
        TenantError::Io(err) => AppError::from(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn if_match_takes_a_bare_or_quoted_revision() {
        let mut headers = HeaderMap::new();
        assert_eq!(if_match(&headers).unwrap(), None);
        headers.insert(axum::http::header::IF_MATCH, "3".parse().unwrap());
        assert_eq!(if_match(&headers).unwrap(), Some(3));
        headers.insert(axum::http::header::IF_MATCH, "\"7\"".parse().unwrap());
        assert_eq!(if_match(&headers).unwrap(), Some(7));
        headers.insert(axum::http::header::IF_MATCH, "*".parse().unwrap());
        assert!(if_match(&headers).is_err());
    }

    /// Each refusal reaches the caller as its own status, and a 404 says what was missing:
    /// a client matching `index_not_found` must never see it for a tenant.
    #[test]
    fn tenant_errors_map_to_their_statuses_and_codes() {
        let cases = [
            (TenantError::NotConfigured("key"), StatusCode::CONFLICT),
            (
                TenantError::InvalidName("..".into()),
                StatusCode::BAD_REQUEST,
            ),
            (
                TenantError::Refused("overlaps".into()),
                StatusCode::BAD_REQUEST,
            ),
            (TenantError::NotFound("acme".into()), StatusCode::NOT_FOUND),
            (
                TenantError::RevisionMismatch {
                    place: "tenant 'acme'".into(),
                    current: 2,
                    expected: 1,
                },
                StatusCode::PRECONDITION_FAILED,
            ),
            (
                TenantError::Forbidden("admin".into()),
                StatusCode::FORBIDDEN,
            ),
        ];
        for (err, status) in cases {
            assert_eq!(to_app_error(err).status, Some(status));
        }
        assert_eq!(
            to_app_error(TenantError::NotFound("acme".into())).code,
            Some("tenant_not_found")
        );
        assert_eq!(
            to_app_error(TenantError::KeyNotFound {
                place: "in tenant 'acme'".into(),
                key_id: "k".into()
            })
            .code,
            Some("key_not_found")
        );
    }

    #[test]
    fn a_caller_is_held_to_its_allowed_tenants() {
        let ring = crate::auth::SecurityConfig {
            enabled: true,
            api_keys: vec![crate::auth::ApiKeyConfig {
                key_hash: Some(
                    crate::auth::ApiKey::generate()
                        .unwrap()
                        .digest()
                        .to_config_value(),
                ),
                role: Some(crate::auth::Role::Provisioner),
                allowed_tenants: Some(vec!["partner-x-*".to_string()]),
                ..Default::default()
            }],
            ..Default::default()
        }
        .load_keyring()
        .unwrap();
        let authz = Authz::Key(std::sync::Arc::clone(&ring.entries()[0]));
        assert!(check_tenant(Some(&authz), "partner-x-acme").is_ok());
        assert_eq!(
            check_tenant(Some(&authz), "acme").unwrap_err().status,
            Some(StatusCode::FORBIDDEN)
        );
        assert!(may_manage(None, "acme"));

        // Bounded to some tenants, it manages no key outside them: /_keys is refused.
        assert_eq!(
            check_unbounded(Some(&authz)).unwrap_err().status,
            Some(StatusCode::FORBIDDEN)
        );
        assert!(check_unbounded(None).is_ok());
    }

    /// R11: a key suspends and expires other keys, never itself — that would lock its holder
    /// out with no key left to undo it — and does not lift an expiry it was given, which would
    /// then bound nothing. It may still change its own indexes.
    #[test]
    fn a_key_never_suspends_or_expires_itself() {
        let ring = crate::auth::SecurityConfig {
            enabled: true,
            api_keys: vec![crate::auth::ApiKeyConfig {
                key_hash: Some(
                    crate::auth::ApiKey::generate()
                        .unwrap()
                        .digest()
                        .to_config_value(),
                ),
                role: Some(crate::auth::Role::Provisioner),
                tenant: Some("acme".to_string()),
                ..Default::default()
            }],
            ..Default::default()
        }
        .load_keyring()
        .unwrap();
        let entry = std::sync::Arc::clone(&ring.entries()[0]);
        let own = entry.key_id();
        let authz = Authz::Key(entry);
        let groups = IndexGroups::default();
        let patch = |json: &str| serde_json::from_str::<KeyPatch>(json).unwrap();
        for ending in [
            r#"{"disabled": true}"#,
            r#"{"expires_at": "2999-01-01T00:00:00Z"}"#,
            r#"{"expires_at": null}"#,
        ] {
            let err = check_patch(Some(&authz), &own, &patch(ending), &groups, None).unwrap_err();
            assert_eq!(err.status, Some(StatusCode::FORBIDDEN), "{ending}");
            assert!(
                check_patch(Some(&authz), "0badf00d", &patch(ending), &groups, None).is_ok(),
                "{ending}"
            );
        }
        for harmless in [
            r#"{"disabled": false}"#,
            r#"{"allowed_indexes": ["acme-docs"]}"#,
        ] {
            assert!(
                check_patch(Some(&authz), &own, &patch(harmless), &groups, None).is_ok(),
                "{harmless}"
            );
        }
        assert!(check_patch(None, &own, &patch(r#"{"disabled": true}"#), &groups, None).is_ok());
    }

    /// A provisioner scoped `docs-*` sees and changes a group only when all it reaches is
    /// inside `docs-*`, and grants a group only on the same terms. Bounded by tenants, it
    /// touches no group.
    #[test]
    fn a_scoped_caller_reaches_only_groups_inside_its_scope() {
        let provisioner = |indexes: Option<&[&str]>, tenants: Option<&[&str]>| {
            let list = |items: &[&str]| items.iter().map(|i| i.to_string()).collect();
            let ring = crate::auth::SecurityConfig {
                enabled: true,
                api_keys: vec![crate::auth::ApiKeyConfig {
                    key_hash: Some(
                        crate::auth::ApiKey::generate()
                            .unwrap()
                            .digest()
                            .to_config_value(),
                    ),
                    role: Some(crate::auth::Role::Provisioner),
                    allowed_indexes: indexes.map(list),
                    allowed_tenants: tenants.map(list),
                    ..Default::default()
                }],
                groups: [
                    ("inside", &["docs-a", "docs-b-*"][..]),
                    ("outside", &["docs-a", "wiki"]),
                ]
                .into_iter()
                .map(|(name, indexes)| {
                    let indexes = list(indexes);
                    (name.to_string(), crate::auth::GroupConfig { indexes })
                })
                .collect(),
                ..Default::default()
            }
            .load_keyring()
            .unwrap();
            let groups = ring.groups().clone();
            (
                Authz::Key(std::sync::Arc::clone(&ring.entries()[0])),
                groups,
            )
        };

        let (portal, groups) = provisioner(Some(&["docs-*"]), None);
        assert!(check_group_reach(Some(&portal), "inside", &groups).is_ok());
        let err = check_group_reach(Some(&portal), "outside", &groups).unwrap_err();
        assert_eq!(err.status, Some(StatusCode::FORBIDDEN));
        assert!(
            format!("{:#}", err.error).contains("'wiki' (in @outside)"),
            "{:#}",
            err.error
        );
        let named = |group: &str| vec![format!("@{group}")];
        assert!(check_grant(Some(&portal), Some(&named("inside")), &groups, None).is_ok());
        assert!(check_grant(Some(&portal), Some(&named("outside")), &groups, None).is_err());

        let (unscoped, groups) = provisioner(None, None);
        assert!(check_group_reach(Some(&unscoped), "outside", &groups).is_ok());
        assert!(check_unbounded_groups(Some(&unscoped)).is_ok());

        let (partner, _) = provisioner(None, Some(&["partner-*"]));
        let err = check_unbounded_groups(Some(&partner)).unwrap_err();
        assert_eq!(err.status, Some(StatusCode::FORBIDDEN));
        assert!(
            format!("{:#}", err.error).contains("groups"),
            "{:#}",
            err.error
        );
    }

    #[test]
    fn a_caller_grants_only_within_its_own_indexes() {
        let none = IndexGroups::default();
        let key = |indexes: Option<Vec<String>>| {
            let ring = crate::auth::SecurityConfig {
                enabled: true,
                api_keys: vec![crate::auth::ApiKeyConfig {
                    key_hash: Some(
                        crate::auth::ApiKey::generate()
                            .unwrap()
                            .digest()
                            .to_config_value(),
                    ),
                    role: Some(crate::auth::Role::Provisioner),
                    allowed_indexes: indexes,
                    ..Default::default()
                }],
                ..Default::default()
            }
            .load_keyring()
            .unwrap();
            Authz::Key(std::sync::Arc::clone(&ring.entries()[0]))
        };
        let list = |items: &[&str]| items.iter().map(|i| i.to_string()).collect::<Vec<_>>();
        let portal = key(Some(list(&["docs-*", "wiki"])));
        for inside in [&["docs-*"][..], &["docs-2026", "wiki"], &["docs-a-*"]] {
            assert!(
                check_grant(Some(&portal), Some(&list(inside)), &none, None).is_ok(),
                "{inside:?}"
            );
        }
        for outside in [&["wiki", "audit"][..], &["d*"], &["wiki-*"]] {
            assert_eq!(
                check_grant(Some(&portal), Some(&list(outside)), &none, None)
                    .unwrap_err()
                    .status,
                Some(StatusCode::FORBIDDEN),
                "{outside:?}"
            );
        }
        // No list is every index, which a scoped caller does not have to give.
        assert!(check_grant(Some(&portal), None, &none, None).is_err());

        // Read shares are given within the tenant they were given to, where a key reaches them
        // to read and no more. Any other key would reach them with its whole role: an admin key
        // that carries the tenant could mint a writer over an index it only reads.
        let ring = crate::auth::SecurityConfig {
            enabled: true,
            api_keys: vec![crate::auth::ApiKeyConfig {
                key_hash: Some(
                    crate::auth::ApiKey::generate()
                        .unwrap()
                        .digest()
                        .to_config_value(),
                ),
                role: Some(crate::auth::Role::Admin),
                tenant: Some("acme".to_string()),
                ..Default::default()
            }],
            tenants: [(
                "acme".to_string(),
                crate::auth::TenantQuota {
                    read_shares: Some(list(&["catalog"])),
                    ..Default::default()
                },
            )]
            .into(),
            ..Default::default()
        }
        .load_keyring()
        .unwrap();
        let member = Authz::Key(std::sync::Arc::clone(&ring.entries()[0]));
        for (grant, tenant, allowed) in [
            ("acme-docs", None, true),
            ("acme-docs", Some("acme"), true),
            ("catalog", Some("acme"), true),
            ("catalog", Some("beta"), false),
            ("catalog", None, false),
        ] {
            assert_eq!(
                check_grant(Some(&member), Some(&list(&[grant])), &none, tenant).is_ok(),
                allowed,
                "{grant} to {tenant:?}"
            );
        }

        // Unscoped, or with authentication off, anything goes.
        let unscoped = key(None);
        assert!(check_grant(Some(&unscoped), None, &none, None).is_ok());
        assert!(check_grant(Some(&unscoped), Some(&list(&["audit"])), &none, None).is_ok());
        assert!(check_grant(None, None, &none, None).is_ok());
    }
}
