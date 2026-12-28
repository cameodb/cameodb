//! Keys, tenants and groups managed through the node: the files behind `/_keys`, `/_tenants`
//! and `/_groups`.
//!
//! The node manages three kinds of file, all where `[security.managed_files]` says. The `keys`
//! file holds keys with no tenant — users and agents scoped by their own `allowed_indexes`.
//! A tenant's file holds its `[security.tenants.<name>]` table and its keys. The `groups` file
//! holds `[security.groups.<name>]` tables, the indexes a scope names `@name`. Each carries a
//! `[provisioning]` stamp that says the node wrote it.
//!
//! The file is the record: every change reads it, changes it, writes it to a temp name in the
//! same folder and renames it into place, then swaps in the key ring read by the same loader
//! startup uses. The loader reads the change first, as if it were made: one it refuses — a pattern
//! it does not take, a scope overlapping another tenant's, a key reaching past its tenant — is
//! answered with the loader's reason and never written. So nothing the API writes can be a config
//! the node would refuse to boot with, wherever the node stops.
//!
//! Changes are serialised by one lock: a change is a read–change–write of a file, and two at
//! once would lose one. A file the node did not write, and a tenant defined anywhere else, are
//! the operator's and are never rewritten.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::config::{KeyFile, PlannedFile};
use crate::ratelimit::RateLimits;

use crate::auth::{
    ApiKey, ApiKeyConfig, GroupConfig, IndexGroups, IndexScope, KeyDigest, KeyEntry, KeyReloader,
    ProvisioningStamp, Role, SecurityConfig, TenantQuota, valid_group_name, valid_tenant_name,
};

/// Why a change was refused. Each maps to one HTTP status in the routes.
#[derive(Debug, thiserror::Error)]
pub enum TenantError {
    #[error(
        "{0} management is not configured on this node: name its file in \
         [security.managed_files], with an include that reads it"
    )]
    NotConfigured(&'static str),
    #[error(
        "'{0}' is not a tenant name the node can create: letters, digits, '.', '_' and '-', \
         starting with a letter or digit, at most 64 characters"
    )]
    InvalidName(String),
    #[error(
        "'{0}' is not a group name the node can create: letters, digits, '.', '_' and '-', \
         starting with a letter or digit, at most 64 characters"
    )]
    InvalidGroupName(String),
    #[error("no tenant '{0}'")]
    NotFound(String),
    #[error("no group '{0}'")]
    GroupNotFound(String),
    #[error("no key '{key_id}' {place}")]
    KeyNotFound { place: String, key_id: String },
    /// `what` is `tenant 'acme'` or `group 'bulletin'`.
    #[error("{what} is defined in {file}, which the node does not manage")]
    NotManaged { what: String, file: PathBuf },
    /// A group still named by a key, a tenant or another group.
    #[error("{0}")]
    InUse(String),
    #[error("{0} exists and was not written by the node for this; it is never overwritten")]
    ForeignFile(PathBuf),
    /// The node's own file, edited by hand into one it does not load. Written over, whatever the
    /// edit was for would be gone without a word.
    #[error("{file} does not load as it stands, so it is not rewritten: {reason}. Mend it first")]
    Unloadable { file: PathBuf, reason: String },
    #[error("{place} is at revision {current}, not {expected}")]
    RevisionMismatch {
        place: String,
        current: u64,
        expected: u64,
    },
    /// An index an adoption would give a tenant whose `allowed_indexes` do not reach it.
    #[error("{0}")]
    OutsideScope(String),
    #[error("{0}")]
    Forbidden(String),
    #[error("refused: {0}")]
    Refused(String),
    #[error("{0:#}")]
    Io(anyhow::Error),
}

/// A tenant's settings as a caller writes them. On create, an omitted `allowed_indexes` is
/// `["{tenant}-*"]`; on update, an omitted field keeps its value.
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TenantSpec {
    pub max_indexes: Option<usize>,
    pub max_bytes: Option<u64>,
    pub max_keys: Option<usize>,
    pub allowed_indexes: Option<Vec<String>>,
    /// Indexes past the tenant's scope its keys may read (R10). An empty list removes them.
    pub read_shares: Option<Vec<String>>,
    /// Suspend every key of the tenant (`true`) or resume them (`false`) (R11).
    pub disabled: Option<bool>,
    /// The allowance every key of the tenant shares (R12); `{}` removes it.
    pub limits: Option<RateLimits>,
}

/// A change to a key the node holds, rewritten in place so the holder keeps the key it has:
/// any of its index scope, whether it is suspended and when it expires (R11), at least one. A
/// field left out keeps its value.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyPatch {
    /// The key's new list. Never `null`: widening a key to every index is a new key.
    #[serde(default, deserialize_with = "never_null")]
    pub allowed_indexes: Option<Vec<String>>,
    /// Suspend the key (`true`) or resume it (`false`).
    pub disabled: Option<bool>,
    /// An RFC 3339 instant from which the key is refused, or `null` to remove its expiry. One
    /// already past ends the key now, and leaves it in the file until it is revoked.
    #[serde(default, deserialize_with = "present")]
    pub expires_at: Option<Option<String>>,
    /// The key's own rates (R12), replacing what it had, or `null` for the node's defaults.
    #[serde(default, deserialize_with = "present")]
    pub limits: Option<Option<RateLimits>>,
}

impl KeyPatch {
    pub fn is_empty(&self) -> bool {
        self.allowed_indexes.is_none()
            && self.disabled.is_none()
            && self.expires_at.is_none()
            && self.limits.is_none()
    }

    /// Whether the patch is one no key makes to itself: a suspension, or any change to when it
    /// expires. An expiry its holder could lift would bound nothing.
    pub fn bars_itself(&self) -> bool {
        self.disabled == Some(true) || self.expires_at.is_some()
    }
}

/// `allowed_indexes` as a patch takes it: absent is no change, and `null` is refused rather
/// than read as "every index".
fn never_null<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Vec<String>>, D::Error> {
    match Option::<Vec<String>>::deserialize(deserializer)? {
        Some(list) => Ok(Some(list)),
        None => Err(serde::de::Error::custom(
            "allowed_indexes is never null: widening a key to every index is a new key",
        )),
    }
}

/// A field whose `null` means something: absent is `None`, `null` is `Some(None)`.
fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<Option<T>>, D::Error> {
    Option::<T>::deserialize(deserializer).map(Some)
}

/// A group as a caller writes it: the whole list, replacing what it held.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GroupSpec {
    pub indexes: Vec<String>,
}

/// A group as a listing describes it.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct GroupView {
    pub group: String,
    /// Whether the node manages the file the group is in. An unmanaged group is listed, never
    /// changed.
    pub managed: bool,
    /// The groups file's revision; `None` for an unmanaged group.
    pub revision: Option<u64>,
    /// As written: index names, prefixes and `@group`s.
    pub indexes: Vec<String>,
    /// What the group reaches, the groups it names expanded.
    pub reaches: Vec<String>,
}

/// Every group on the node, and the revision of the groups file.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct GroupsView {
    /// `0` before the first group is written, or with no groups file configured.
    pub revision: u64,
    pub groups: Vec<GroupView>,
}

/// A key as a caller asks for one. The tenant, if any, is the route's; the key itself is the
/// node's to generate.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeySpec {
    pub role: Role,
    pub label: Option<String>,
    pub allowed_indexes: Option<Vec<String>>,
    pub index_overrides: Option<HashMap<String, Role>>,
    /// An RFC 3339 instant from which the key is refused (R11); one already past is refused.
    pub expires_at: Option<String>,
    /// The key's own rates (R12); omitted, the node's defaults.
    pub limits: Option<RateLimits>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct TenantView {
    pub tenant: String,
    /// Whether the node manages this tenant's file. An unmanaged tenant is listed, never
    /// changed.
    pub managed: bool,
    /// `None` for an unmanaged tenant.
    pub revision: Option<u64>,
    pub max_indexes: usize,
    pub max_bytes: u64,
    pub max_keys: usize,
    pub allowed_indexes: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_shares: Option<Vec<String>>,
    /// The tenant is suspended: every key of it is refused (R11).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub disabled: bool,
    /// The allowance its keys share (R12).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limits: Option<RateLimits>,
    pub keys: Vec<KeyView>,
}

impl TenantView {
    /// What a key of the tenant with no list of its own reaches: the tenant's scope and its read
    /// shares, or, with no scope, every index (`None`).
    pub fn reach(&self) -> Option<Vec<String>> {
        let mut reach = self.allowed_indexes.clone()?;
        reach.extend(self.read_shares.iter().flatten().cloned());
        Some(reach)
    }
}

/// The keys file: every key the node manages with no tenant.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct KeysView {
    /// `0` before the first key is written.
    pub revision: u64,
    pub keys: Vec<KeyView>,
}

/// Refuse `caller` granting `grant` when it reaches past its own `allowed_indexes`; both and
/// `tenant` are as in [`KeyEntry::grant_outside`].
pub fn check_grant(
    caller: &KeyEntry,
    grant: Option<&[String]>,
    groups: &IndexGroups,
    tenant: Option<&str>,
) -> Result<(), TenantError> {
    match caller.grant_outside(grant, groups, tenant) {
        Some(outside) => Err(TenantError::Forbidden(format!(
            "this key grants only indexes within its own allowed_indexes ({}); {outside} is \
             outside them",
            caller.scope_summary()
        ))),
        None => Ok(()),
    }
}

/// Refuse an expiring tenant administrator, `caller`, one that outlasts it: a mint, or a key
/// resumed or extended, that would expire at `expires_at`; see [`KeyEntry::outlasted_by`].
pub fn check_successor(
    caller: &KeyEntry,
    expires_at: Option<chrono::DateTime<chrono::Utc>>,
) -> Result<(), TenantError> {
    match caller.outlasted_by(expires_at) {
        Some(own) => Err(TenantError::Forbidden(format!(
            "this key expires at {}, and makes no administrator that outlasts it: give the other \
             an expires_at no later, or have the provisioning service do it",
            crate::auth::format_expiry(own)
        ))),
        None => Ok(()),
    }
}

/// What a listing says about a key: never its digest, never the key.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct KeyView {
    pub key_id: String,
    pub label: String,
    pub role: Role,
    pub indexes: String,
    /// The key is suspended (R11). Its tenant's suspension is the tenant's to show.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub disabled: bool,
    /// When the key stops working, in UTC (R11).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    /// The key's own rates (R12); absent, the node's defaults.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limits: Option<RateLimits>,
}

/// The one response that carries a key.
#[derive(Debug, Serialize)]
pub struct MintedKey {
    pub key: String,
    pub key_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tenant: Option<String>,
    pub revision: u64,
}

/// A managed file as the node writes it: the keys file has no tenant table, a tenant's file
/// exactly one, and the groups file groups alone.
#[derive(Debug, Serialize)]
struct ManagedFile {
    provisioning: ProvisioningStamp,
    security: FileSecurity,
}

#[derive(Debug, Default, Serialize)]
struct FileSecurity {
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    tenants: BTreeMap<String, TenantQuota>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    groups: BTreeMap<String, GroupConfig>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    api_keys: Vec<ApiKeyConfig>,
}

/// Whether `content` carries the stamp of a file the node wrote, whatever else is in it.
fn is_stamped(content: &str) -> bool {
    toml::from_str::<toml::Table>(content).is_ok_and(|file| file.contains_key("provisioning"))
}

/// Which managed file a change is to.
#[derive(Clone, Copy)]
enum Slot<'a> {
    Keys,
    Tenant(&'a str),
    Groups,
}

impl Slot<'_> {
    fn describe(self) -> String {
        match self {
            Slot::Keys => "the keys file".to_string(),
            Slot::Tenant(tenant) => format!("tenant '{tenant}'"),
            Slot::Groups => "the groups file".to_string(),
        }
    }

    /// The route a change to this file goes through, for the header the node writes.
    fn route(self) -> String {
        match self {
            Slot::Keys => "/_keys".to_string(),
            Slot::Tenant(tenant) => format!("/_tenants/{tenant}"),
            Slot::Groups => "/_groups".to_string(),
        }
    }
}

/// Draws at mint before a key whose `key_id` is already held is answered as an error. A draw
/// clashes with N keys at about N/2³², so a second draw is rare and a third rarer still: only a
/// generator that keeps returning held keys reaches this.
const MINT_DRAWS: usize = 8;

type KeyGenerator = Box<dyn Fn() -> anyhow::Result<ApiKey> + Send + Sync>;

pub struct TenantStore {
    keys: Arc<KeyReloader>,
    node_id: String,
    lock: tokio::sync::Mutex<()>,
    /// Where a minted key comes from: [`ApiKey::generate`], except in a test that hands the
    /// store a key whose `key_id` is already held.
    generate: KeyGenerator,
}

impl TenantStore {
    pub fn new(keys: Arc<KeyReloader>, node_id: String) -> Self {
        Self {
            keys,
            node_id,
            lock: tokio::sync::Mutex::new(()),
            generate: Box::new(ApiKey::generate),
        }
    }

    #[cfg(test)]
    fn with_generator(mut self, generate: KeyGenerator) -> Self {
        self.generate = generate;
        self
    }

    // ---- Keys with no tenant: /_keys

    /// The keys file's keys and revision.
    pub fn list_keys(&self) -> Result<KeysView, TenantError> {
        let (_, file) = self.open(Slot::Keys)?;
        Ok(self.keys_view(file.as_ref()))
    }

    /// Mint a key with no tenant, scoped by its own `allowed_indexes`. At most `writer`.
    pub async fn create_key(
        &self,
        spec: KeySpec,
        if_match: Option<u64>,
    ) -> Result<MintedKey, TenantError> {
        self.mint(Slot::Keys, spec, if_match).await
    }

    /// Rewrite the `allowed_indexes` of a key the keys file holds. The key, its id, role and
    /// label stay; the new scope holds from its next request on. `caller` is the key asking,
    /// which gives use back only to a key within its own scope; `None` is bounded by nothing.
    pub async fn update_key(
        &self,
        key_id: &str,
        patch: KeyPatch,
        if_match: Option<u64>,
        caller: Option<&KeyEntry>,
    ) -> Result<KeysView, TenantError> {
        let revision = self
            .patch_key(Slot::Keys, key_id, patch, if_match, caller)
            .await?;
        let (_, file) = self.open(Slot::Keys)?;
        let mut view = self.keys_view(file.as_ref());
        view.revision = revision;
        Ok(view)
    }

    /// Revoke a key the keys file holds.
    pub async fn revoke_key(
        &self,
        key_id: &str,
        if_match: Option<u64>,
    ) -> Result<KeysView, TenantError> {
        let _guard = self.lock.lock().await;
        let (path, file) = self.open(Slot::Keys)?;
        let mut file = file.ok_or_else(|| TenantError::KeyNotFound {
            place: "in the keys file".to_string(),
            key_id: key_id.to_string(),
        })?;
        check_revision(Slot::Keys, Some(&file), if_match)?;
        remove_key(&mut file, key_id, "in the keys file")?;
        let revision = self.commit(&path, Slot::Keys, file)?;
        let (_, file) = self.open(Slot::Keys)?;
        let mut view = self.keys_view(file.as_ref());
        view.revision = revision;
        Ok(view)
    }

    // ---- Tenants: /_tenants

    /// Every tenant on the node that `visible` admits, managed or not.
    pub fn list(&self, visible: impl Fn(&str) -> bool) -> Vec<TenantView> {
        let security = self.keys.security();
        let mut names: Vec<&String> = security.tenants.keys().filter(|t| visible(t)).collect();
        names.sort();
        names
            .into_iter()
            .map(|tenant| self.view(&security, tenant))
            .collect()
    }

    pub fn get(&self, tenant: &str) -> Result<TenantView, TenantError> {
        let security = self.keys.security();
        if !security.tenants.contains_key(tenant) {
            return Err(TenantError::NotFound(tenant.to_string()));
        }
        Ok(self.view(&security, tenant))
    }

    /// Whether `index` may be given to `tenant` (R7): the tenant exists, and its
    /// `allowed_indexes`, groups expanded, reach the index. An index its own keys could not
    /// reach would count against the tenant and serve none of them. A tenant with no list
    /// scopes nothing, and takes any index.
    pub fn check_adoptable(&self, tenant: &str, index: &str) -> Result<(), TenantError> {
        let security = self.keys.security();
        let Some(quota) = security.tenants.get(tenant) else {
            return Err(TenantError::NotFound(tenant.to_string()));
        };
        let scope = IndexScope::parse(&quota.scope_list(tenant), &self.groups())
            .map_err(TenantError::Refused)?;
        if scope.allows(index) {
            Ok(())
        } else {
            Err(TenantError::OutsideScope(format!(
                "index '{index}' is outside tenant '{tenant}''s allowed_indexes ({scope}); \
                 widen the tenant's scope first, so its keys reach what it owns"
            )))
        }
    }

    /// Create a tenant, or change its settings. A new one given no `allowed_indexes` gets the
    /// default scope, which `caller` has to be able to grant.
    pub async fn put_tenant(
        &self,
        tenant: &str,
        spec: TenantSpec,
        if_match: Option<u64>,
        caller: Option<&KeyEntry>,
    ) -> Result<TenantView, TenantError> {
        let _guard = self.lock.lock().await;
        let slot = Slot::Tenant(tenant);
        let (path, existing) = self.open(slot)?;
        check_revision(slot, existing.as_ref(), if_match)?;
        if existing.is_none()
            && spec.allowed_indexes.is_none()
            && let Some(caller) = caller
        {
            let scope = crate::auth::default_tenant_scope(tenant);
            check_grant(caller, Some(&scope), &self.groups(), None)?;
        }

        let mut file = existing.unwrap_or_else(|| ManagedFile {
            provisioning: self.stamp(0),
            security: FileSecurity {
                tenants: [(
                    tenant.to_string(),
                    TenantQuota {
                        allowed_indexes: Some(crate::auth::default_tenant_scope(tenant)),
                        ..Default::default()
                    },
                )]
                .into(),
                ..Default::default()
            },
        });
        let quota = file
            .security
            .tenants
            .get_mut(tenant)
            .expect("an opened tenant file holds its tenant");
        if let Some(max) = spec.max_indexes {
            quota.max_indexes = max;
        }
        if let Some(max) = spec.max_bytes {
            quota.max_bytes = max;
        }
        if let Some(max) = spec.max_keys {
            quota.max_keys = max;
        }
        if let Some(indexes) = spec.allowed_indexes {
            quota.allowed_indexes = Some(indexes);
        }
        if let Some(shares) = spec.read_shares {
            quota.read_shares =
                (!shares.iter().all(|share| share.trim().is_empty())).then_some(shares);
        }
        if quota.disabled
            && spec.disabled == Some(false)
            && let Some(caller) = caller
        {
            let mut reach = quota
                .allowed_indexes
                .clone()
                .unwrap_or_else(|| crate::auth::default_tenant_scope(tenant));
            reach.extend(quota.read_shares.iter().flatten().cloned());
            self.check_restores(caller, "a suspended tenant", Some(&reach), Some(tenant))?;
        }
        if let Some(disabled) = spec.disabled {
            quota.disabled = disabled;
        }
        if let Some(limits) = spec.limits {
            limits.rates().map_err(TenantError::Refused)?;
            quota.limits = (!limits.is_empty()).then_some(limits);
        }
        self.commit(&path, slot, file)?;
        self.get(tenant)
    }

    /// Remove a tenant and every key it has. Whether it still owns indexes is the caller's
    /// question to ask first: the store knows files, not indexes.
    ///
    /// Refused while a key outside its file names it. Only the file goes, so that key would be
    /// left in a tenant with no settings: unsuspended, with no ceilings, and the default scope.
    pub async fn delete_tenant(
        &self,
        tenant: &str,
        if_match: Option<u64>,
    ) -> Result<(), TenantError> {
        let _guard = self.lock.lock().await;
        let slot = Slot::Tenant(tenant);
        let (path, existing) = self.open(slot)?;
        if existing.is_none() {
            return Err(TenantError::NotFound(tenant.to_string()));
        }
        check_revision(slot, existing.as_ref(), if_match)?;
        let elsewhere = keys_outside(&self.keys.security(), tenant, existing.as_ref());
        if !elsewhere.is_empty() {
            return Err(TenantError::InUse(format!(
                "tenant '{tenant}' has keys outside the file this node manages: {}; remove them \
                 there first, or they would keep working with none of the tenant's settings",
                elsewhere.join(", ")
            )));
        }

        self.write(PlannedFile {
            path: &path,
            content: None,
        })
    }

    /// Mint a key for a tenant that exists. At most `writer`.
    pub async fn create_tenant_key(
        &self,
        tenant: &str,
        spec: KeySpec,
        if_match: Option<u64>,
    ) -> Result<MintedKey, TenantError> {
        self.mint(Slot::Tenant(tenant), spec, if_match).await
    }

    /// Revoke one of a tenant's keys. It fails from the next request on.
    pub async fn revoke_tenant_key(
        &self,
        tenant: &str,
        key_id: &str,
        if_match: Option<u64>,
    ) -> Result<TenantView, TenantError> {
        let _guard = self.lock.lock().await;
        let slot = Slot::Tenant(tenant);
        let (path, existing) = self.open(slot)?;
        let Some(mut file) = existing else {
            return Err(TenantError::NotFound(tenant.to_string()));
        };
        check_revision(slot, Some(&file), if_match)?;
        remove_key(&mut file, key_id, &format!("in tenant '{tenant}'"))?;
        self.commit(&path, slot, file)?;
        self.get(tenant)
    }

    /// Rewrite the `allowed_indexes` of one of a tenant's keys in place (R9). The loader holds
    /// the new list within the tenant's scope, as it holds every tenant key's. `caller` is as in
    /// [`Self::update_key`].
    pub async fn update_tenant_key(
        &self,
        tenant: &str,
        key_id: &str,
        patch: KeyPatch,
        if_match: Option<u64>,
        caller: Option<&KeyEntry>,
    ) -> Result<TenantView, TenantError> {
        self.patch_key(Slot::Tenant(tenant), key_id, patch, if_match, caller)
            .await?;
        self.get(tenant)
    }

    // ---- Groups: /_groups

    /// The groups as the loaded ring expanded them: what a list about to be written is checked
    /// against, as the reload that follows the write will check it.
    pub fn groups(&self) -> IndexGroups {
        self.keys.current().groups().clone()
    }

    /// Every group on the node, managed or not, and the groups file's revision.
    pub fn list_groups(&self) -> GroupsView {
        let security = self.keys.security();
        let revision = match self.open(Slot::Groups) {
            Ok((_, file)) => file.map_or(0, |file| file.provisioning.revision),
            Err(_) => 0,
        };
        let mut names: Vec<&String> = security.groups.keys().collect();
        names.sort();
        GroupsView {
            revision,
            groups: names
                .into_iter()
                .map(|group| self.group_view(&security, group))
                .collect(),
        }
    }

    pub fn get_group(&self, group: &str) -> Result<GroupView, TenantError> {
        let security = self.keys.security();
        if !security.groups.contains_key(group) {
            return Err(TenantError::GroupNotFound(group.to_string()));
        }
        Ok(self.group_view(&security, group))
    }

    /// Create a group, or replace its list. Every key, tenant and group that names it reaches
    /// the new list from the reload this write makes.
    pub async fn put_group(
        &self,
        group: &str,
        spec: GroupSpec,
        if_match: Option<u64>,
    ) -> Result<GroupView, TenantError> {
        if !valid_group_name(group) {
            return Err(TenantError::InvalidGroupName(group.to_string()));
        }
        let _guard = self.lock.lock().await;
        let (path, existing) = self.open(Slot::Groups)?;
        self.check_group_is_ours(group, existing.as_ref())?;
        check_revision(Slot::Groups, existing.as_ref(), if_match)?;
        let mut file = existing.unwrap_or_else(|| ManagedFile {
            provisioning: self.stamp(0),
            security: FileSecurity::default(),
        });
        file.security.groups.insert(
            group.to_string(),
            GroupConfig {
                indexes: spec.indexes,
            },
        );
        self.commit(&path, Slot::Groups, file)?;
        self.get_group(group)
    }

    /// Remove a group no key, tenant or group names. One still named is refused, naming who
    /// names it: removing it would leave their scopes naming nothing, which the loader refuses.
    pub async fn delete_group(
        &self,
        group: &str,
        if_match: Option<u64>,
    ) -> Result<GroupsView, TenantError> {
        let _guard = self.lock.lock().await;
        let (path, existing) = self.open(Slot::Groups)?;
        let security = self.keys.security();
        if !security.groups.contains_key(group) {
            return Err(TenantError::GroupNotFound(group.to_string()));
        }
        self.check_group_is_ours(group, existing.as_ref())?;
        let mut file = existing.ok_or_else(|| TenantError::GroupNotFound(group.to_string()))?;
        check_revision(Slot::Groups, Some(&file), if_match)?;
        let users = group_users(&security, group);
        if !users.is_empty() {
            return Err(TenantError::InUse(format!(
                "group '{group}' is still named by {}; take it out of them first",
                users.join(", ")
            )));
        }
        if file.security.groups.remove(group).is_none() {
            return Err(TenantError::GroupNotFound(group.to_string()));
        }
        self.commit(&path, Slot::Groups, file)?;
        Ok(self.list_groups())
    }

    /// A group defined anywhere but the groups file is the operator's, never rewritten. Told by
    /// what the groups file holds, not by its path: an included file keeps the path its pattern
    /// gave, which a symlinked folder spells differently from the canonical managed `dir`.
    fn check_group_is_ours(
        &self,
        group: &str,
        groups_file: Option<&ManagedFile>,
    ) -> Result<(), TenantError> {
        let in_file = groups_file.is_some_and(|file| file.security.groups.contains_key(group));
        match self.keys.security().group_sources.get(group) {
            Some(source) if !in_file => Err(TenantError::NotManaged {
                what: format!("group '{group}'"),
                file: source.file.clone(),
            }),
            _ => Ok(()),
        }
    }

    fn group_view(&self, security: &SecurityConfig, group: &str) -> GroupView {
        let source = security.group_sources.get(group);
        let revision = source
            .and_then(|source| source.provisioning.as_ref())
            .map(|stamp| stamp.revision);
        GroupView {
            group: group.to_string(),
            managed: revision.is_some(),
            revision,
            indexes: security
                .groups
                .get(group)
                .map(|config| config.indexes.clone())
                .unwrap_or_default(),
            reaches: self
                .keys
                .current()
                .groups()
                .members(group)
                .unwrap_or_default(),
        }
    }

    // ---- Shared

    /// Refuse `caller` giving use back to `what`, a key or a tenant's keys together, when it
    /// reaches past the caller's own scope: the caller could not mint such a key, and a suspended
    /// or expired one is a key its holder does not have. `reach` and `tenant` are as in
    /// [`KeyEntry::grant_outside`].
    fn check_restores(
        &self,
        caller: &KeyEntry,
        what: &str,
        reach: Option<&[String]>,
        tenant: Option<&str>,
    ) -> Result<(), TenantError> {
        match caller.grant_outside(reach, &self.groups(), tenant) {
            Some(outside) => Err(TenantError::Forbidden(format!(
                "this key resumes or extends {what} only within its own allowed_indexes ({}); \
                 this one reaches {outside}, outside them",
                caller.scope_summary()
            ))),
            None => Ok(()),
        }
    }

    /// Rewrite one key in `slot`'s file — its `allowed_indexes`, `disabled` and `expires_at`,
    /// whichever the patch names — returning the file's new revision. The key, its id, role and
    /// label stay; the change holds from its next request on.
    async fn patch_key(
        &self,
        slot: Slot<'_>,
        key_id: &str,
        patch: KeyPatch,
        if_match: Option<u64>,
        caller: Option<&KeyEntry>,
    ) -> Result<u64, TenantError> {
        if patch.is_empty() {
            return Err(TenantError::Refused(
                "a key patch names at least one of allowed_indexes, disabled, expires_at and \
                 limits"
                    .to_string(),
            ));
        }
        if let Some(Some(limits)) = &patch.limits {
            limits.rates().map_err(TenantError::Refused)?;
        }
        // As on mint: the pattern's own fault, before anything is written.
        if let Some(list) = &patch.allowed_indexes {
            crate::auth::IndexScope::parse(list, &self.groups()).map_err(TenantError::Refused)?;
            if list.iter().any(|entry| entry.trim() == "*") {
                return Err(TenantError::Refused(
                    "'*' widens a key to every index, and that is a new key".to_string(),
                ));
            }
        }
        // Written as UTC to the second, whatever offset it came in, so a listing reads alike.
        let expires_at = match &patch.expires_at {
            Some(Some(text)) => Some(Some(crate::auth::format_expiry(
                crate::auth::parse_expiry(text).map_err(TenantError::Refused)?,
            ))),
            Some(None) => Some(None),
            None => None,
        };
        let _guard = self.lock.lock().await;
        let (path, file) = self.open(slot)?;
        let place = match slot {
            Slot::Tenant(tenant) => format!("in tenant '{tenant}'"),
            _ => "in the keys file".to_string(),
        };
        let not_found = || TenantError::KeyNotFound {
            place: place.clone(),
            key_id: key_id.to_string(),
        };
        let mut file = match (file, slot) {
            (Some(file), _) => file,
            (None, Slot::Tenant(tenant)) => return Err(TenantError::NotFound(tenant.to_string())),
            (None, _) => return Err(not_found()),
        };
        check_revision(slot, Some(&file), if_match)?;
        let entry = file
            .security
            .api_keys
            .iter_mut()
            .find(|entry| has_key_id(entry, key_id))
            .ok_or_else(not_found)?;
        if let Some(list) = patch.allowed_indexes {
            entry.allowed_indexes = Some(list);
        }
        let resumes = entry.disabled && patch.disabled == Some(false);
        let extends = match (&entry.expires_at, &expires_at) {
            (Some(_), Some(None)) => true,
            // One in the file that does not parse is no bound to compare with.
            (Some(held), Some(Some(new))) => match (
                crate::auth::parse_expiry(held),
                crate::auth::parse_expiry(new),
            ) {
                (Ok(held), Ok(new)) => new > held,
                _ => true,
            },
            _ => false,
        };
        if (resumes || extends)
            && let Some(caller) = caller
        {
            let reach = match (&entry.allowed_indexes, slot) {
                (Some(list), _) => Some(list.clone()),
                (None, Slot::Tenant(tenant)) => self.get(tenant)?.reach(),
                (None, _) => None,
            };
            let tenant = match slot {
                Slot::Tenant(tenant) => Some(tenant),
                _ => None,
            };
            self.check_restores(caller, "a key", reach.as_deref(), tenant)?;
            if entry.role == Some(Role::Provisioner) {
                // One that does not parse is no end.
                let until = expires_at.as_ref().unwrap_or(&entry.expires_at).as_deref();
                check_successor(
                    caller,
                    until.and_then(|at| crate::auth::parse_expiry(at).ok()),
                )?;
            }
        }
        if let Some(disabled) = patch.disabled {
            entry.disabled = disabled;
        }
        if let Some(expires_at) = expires_at {
            entry.expires_at = expires_at;
        }
        if let Some(limits) = patch.limits {
            entry.limits = limits.filter(|limits| !limits.is_empty());
        }
        self.commit(&path, slot, file)
    }

    /// Mint a key into `slot`: the keys file, created on the first key, or a tenant's file,
    /// which must exist. At most `maintainer`: a key the API mints never runs the node. A
    /// maintainer only with a scope — its own list, or its tenant's — since one reaching every
    /// index could drop every index. A `provisioner` only into a tenant, where it administers
    /// that tenant alone (R9); one with no tenant would manage every tenant. A tenant's
    /// `max_keys` bounds what its file holds.
    async fn mint(
        &self,
        slot: Slot<'_>,
        spec: KeySpec,
        if_match: Option<u64>,
    ) -> Result<MintedKey, TenantError> {
        match (spec.role, slot) {
            (Role::Maintainer | Role::Writer | Role::Reader, _) => {}
            (Role::Provisioner, Slot::Tenant(_)) => {}
            (Role::Provisioner, _) => {
                return Err(TenantError::Forbidden(
                    "the API mints a provisioner only into a tenant, where it administers that \
                     tenant alone; a provisioner with no tenant is the operator's to write"
                        .to_string(),
                ));
            }
            (role, _) => {
                return Err(TenantError::Forbidden(format!(
                    "the API mints maintainer, writer and reader keys, and a tenant's \
                     provisioner, not '{role}'"
                )));
            }
        }
        // Checked before anything is written, so the caller hears the pattern's own fault
        // rather than the loader's account of a file it then had to undo.
        let groups = self.groups();
        if let Some(list) = &spec.allowed_indexes {
            crate::auth::IndexScope::parse(list, &groups).map_err(TenantError::Refused)?;
        }
        for index in spec.index_overrides.iter().flat_map(HashMap::keys) {
            crate::auth::check_override(index.trim(), &groups).map_err(TenantError::Refused)?;
        }
        if let Some(limits) = &spec.limits {
            limits.rates().map_err(TenantError::Refused)?;
        }
        // A key minted expired could never be used: a mistake, most likely in the year.
        let expires_at = match &spec.expires_at {
            Some(text) => {
                let at = crate::auth::parse_expiry(text).map_err(TenantError::Refused)?;
                if at <= chrono::Utc::now() {
                    return Err(TenantError::Refused(format!(
                        "expires_at '{text}' is already past: the key could never be used"
                    )));
                }
                Some(crate::auth::format_expiry(at))
            }
            None => None,
        };
        let _guard = self.lock.lock().await;
        let (path, existing) = self.open(slot)?;
        check_revision(slot, existing.as_ref(), if_match)?;
        let tenant = match slot {
            Slot::Keys => None,
            Slot::Tenant(tenant) => Some(tenant.to_string()),
            Slot::Groups => {
                return Err(TenantError::Io(anyhow::anyhow!(
                    "no key is minted into the groups file"
                )));
            }
        };
        let mut file = match (existing, &tenant) {
            (Some(file), _) => file,
            (None, None) => ManagedFile {
                provisioning: self.stamp(0),
                security: FileSecurity::default(),
            },
            (None, Some(tenant)) => return Err(TenantError::NotFound(tenant.clone())),
        };
        if let Some(tenant) = &tenant {
            let max = file
                .security
                .tenants
                .get(tenant)
                .map_or(0, |quota| quota.max_keys);
            let held = file.security.api_keys.len();
            if max > 0 && held >= max {
                return Err(TenantError::Forbidden(format!(
                    "tenant '{tenant}' holds {held} of {max} permitted keys (max_keys); revoke \
                     one, or have the provisioning service raise max_keys"
                )));
            }
        }
        // Every tenant has a scope (`<tenant>-*` when it declares none), so only a key in the
        // keys file can reach every index.
        let every = match &spec.allowed_indexes {
            None => true,
            Some(list) => list.iter().any(|entry| entry.trim() == "*"),
        };
        if spec.role == Role::Maintainer && tenant.is_none() && every {
            return Err(TenantError::Forbidden(
                "a maintainer key outside a tenant needs allowed_indexes: one reaching every \
                 index could drop every index"
                    .to_string(),
            ));
        }

        let key = self.draw_key(&file)?;
        let digest = key.digest();
        file.security.api_keys.push(ApiKeyConfig {
            key_hash: Some(digest.to_config_value()),
            role: Some(spec.role),
            label: spec.label,
            allowed_indexes: spec.allowed_indexes,
            index_overrides: spec.index_overrides,
            tenant: tenant.clone(),
            expires_at,
            limits: spec.limits.filter(|limits| !limits.is_empty()),
            ..Default::default()
        });
        let revision = self.commit(&path, slot, file)?;
        Ok(MintedKey {
            key: key.expose().to_string(),
            key_id: digest.key_id(),
            tenant,
            revision,
        })
    }

    /// A new key whose `key_id` no key holds, on the node or in `file`: revocation, `PATCH` and
    /// the audit trail name a key by its `key_id`, and the loader refuses two keys under one.
    /// `file` is checked as well as the ring for a hand edit the watcher has not loaded yet.
    fn draw_key(&self, file: &ManagedFile) -> Result<ApiKey, TenantError> {
        let ring = self.keys.current();
        for _ in 0..MINT_DRAWS {
            let key = (self.generate)().map_err(TenantError::Io)?;
            let key_id = key.digest().key_id();
            let held = ring.entries().iter().any(|entry| entry.key_id() == key_id)
                || file
                    .security
                    .api_keys
                    .iter()
                    .any(|entry| has_key_id(entry, &key_id));
            if !held {
                return Ok(key);
            }
            tracing::info!(%key_id, "a minted key's key_id is already held; drawing another");
        }
        Err(TenantError::Io(anyhow::anyhow!(
            "no key with an unused key_id in {MINT_DRAWS} draws"
        )))
    }

    /// The path of `slot`'s file, and the file if the node has written one. Refuses a slot
    /// that is not configured, a tenant name the node cannot create, a tenant the operator
    /// defined, and a file at the path that is not the node's for this slot.
    fn open(&self, slot: Slot<'_>) -> Result<(PathBuf, Option<ManagedFile>), TenantError> {
        let security = self.keys.security();
        let files = security.managed_files.as_ref();
        let path = match slot {
            Slot::Keys => files
                .and_then(|files| files.keys_path())
                .ok_or(TenantError::NotConfigured("key"))?,
            Slot::Tenant(tenant) => {
                let path = files
                    .and_then(|files| files.tenant_path(tenant))
                    .ok_or(TenantError::NotConfigured("tenant"))?;
                if !valid_tenant_name(tenant) {
                    return Err(TenantError::InvalidName(tenant.to_string()));
                }
                if let Some(source) = security.tenant_sources.get(tenant)
                    && source.provisioning.is_none()
                {
                    return Err(TenantError::NotManaged {
                        what: format!("tenant '{tenant}'"),
                        file: source.file.clone(),
                    });
                }
                // `{tenant}.toml` beside `keys.toml` would make the tenant `keys` the keys
                // file, and the tenant `groups` the groups file.
                let taken = files
                    .into_iter()
                    .flat_map(|f| [f.keys_path(), f.groups_path()]);
                if taken.flatten().any(|other| other == path) {
                    return Err(TenantError::ForeignFile(path));
                }
                path
            }
            Slot::Groups => files
                .and_then(|files| files.groups_path())
                .ok_or(TenantError::NotConfigured("group"))?,
        };

        let content = match std::fs::read_to_string(&path) {
            Ok(content) => content,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok((path, None)),
            Err(err) => return Err(TenantError::Io(err.into())),
        };
        let file = match KeyFile::parse(&path, &content) {
            Ok(file) => file,
            Err(err) if is_stamped(&content) => {
                return Err(TenantError::Unloadable {
                    reason: format!("{:#}", err.root_cause()),
                    file: path,
                });
            }
            Err(_) => return Err(TenantError::ForeignFile(path)),
        };
        let ours = match slot {
            Slot::Keys => {
                file.tenants.is_empty()
                    && file.groups.is_empty()
                    && file.api_keys.iter().all(|key| key.tenant.is_none())
            }
            Slot::Tenant(tenant) => {
                file.tenants.len() == 1
                    && file.tenants.contains_key(tenant)
                    && file.groups.is_empty()
            }
            Slot::Groups => file.tenants.is_empty() && file.api_keys.is_empty(),
        };
        let (Some(provisioning), true) = (file.provisioning, ours) else {
            return Err(TenantError::ForeignFile(path));
        };
        let security = FileSecurity {
            tenants: file.tenants.into_iter().collect(),
            groups: file.groups.into_iter().collect(),
            api_keys: file.api_keys,
        };
        let file = ManagedFile {
            provisioning,
            security,
        };
        Ok((path, Some(file)))
    }

    /// Write `file` as `slot`'s next revision and put it in force, unless the loader refuses it.
    /// Returns the revision written.
    fn commit(
        &self,
        path: &Path,
        slot: Slot<'_>,
        mut file: ManagedFile,
    ) -> Result<u64, TenantError> {
        file.provisioning = self.stamp(file.provisioning.revision + 1);
        let revision = file.provisioning.revision;
        let body = toml::to_string(&file).map_err(|e| TenantError::Io(e.into()))?;
        let content = format!(
            "# Written by CameoDB: {}. Change it through {}: the node rewrites\n\
             # this file on every change, and a hand edit lasts until the next one.\n\n{body}",
            slot.describe(),
            slot.route()
        );
        self.write(PlannedFile {
            path,
            content: Some(&content),
        })?;
        Ok(revision)
    }

    /// Make `change` on disk and in the ring, once the loader has read the configuration with it
    /// made. A refused change has touched neither.
    fn write(&self, change: PlannedFile<'_>) -> Result<(), TenantError> {
        let prepared = self
            .keys
            .prepare(Some(change))
            .map_err(|err| TenantError::Refused(format!("{err:#}")))?;
        match change.content {
            Some(content) => write_atomically(change.path, content),
            None => remove_durably(change.path),
        }
        .map_err(TenantError::Io)?;
        prepared.adopt();
        Ok(())
    }

    fn stamp(&self, revision: u64) -> ProvisioningStamp {
        ProvisioningStamp {
            revision,
            written_by: self.node_id.clone(),
            written_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        }
    }

    /// The keys of a file as the loaded ring holds them, in the file's order.
    fn key_views(&self, file: Option<&ManagedFile>) -> Vec<KeyView> {
        let ids: Vec<String> = file
            .iter()
            .flat_map(|file| &file.security.api_keys)
            .filter_map(|entry| entry.key_hash.as_deref())
            .filter_map(|hash| KeyDigest::parse(hash).ok())
            .map(|digest| digest.key_id())
            .collect();
        let wanted: HashSet<&String> = ids.iter().collect();
        let ring = self.keys.current();
        let mut views: Vec<KeyView> = ring
            .entries()
            .iter()
            .filter(|entry| wanted.contains(&entry.key_id()))
            .map(|entry| key_view(entry))
            .collect();
        views.sort_by_key(|view| ids.iter().position(|id| *id == view.key_id));
        views
    }

    fn keys_view(&self, file: Option<&ManagedFile>) -> KeysView {
        KeysView {
            revision: file.map_or(0, |file| file.provisioning.revision),
            keys: self.key_views(file),
        }
    }

    fn view(&self, security: &SecurityConfig, tenant: &str) -> TenantView {
        let quota = security.tenants.get(tenant).cloned().unwrap_or_default();
        let source = security.tenant_sources.get(tenant);
        let revision = source
            .and_then(|source| source.provisioning.as_ref())
            .map(|stamp| stamp.revision);
        let keys = self
            .keys
            .current()
            .entries()
            .iter()
            .filter(|entry| entry.tenant() == Some(tenant))
            .map(|entry| key_view(entry))
            .collect();
        TenantView {
            tenant: tenant.to_string(),
            managed: revision.is_some(),
            revision,
            max_indexes: quota.max_indexes,
            max_bytes: quota.max_bytes,
            max_keys: quota.max_keys,
            allowed_indexes: Some(quota.scope_list(tenant)),
            read_shares: quota.read_shares,
            disabled: quota.disabled,
            limits: quota.limits,
            keys,
        }
    }
}

fn key_view(entry: &crate::auth::KeyEntry) -> KeyView {
    KeyView {
        key_id: entry.key_id(),
        label: entry.label().to_string(),
        role: entry.role(),
        indexes: entry.scope_summary(),
        disabled: entry.disabled(),
        expires_at: entry.expires_at().map(crate::auth::format_expiry),
        limits: (!entry.rates().is_empty()).then(|| RateLimits::from(entry.rates())),
    }
}

/// Who names `@group`: each key by its label, each tenant and each other group by name, in
/// the order the loader reads them.
fn group_users(security: &SecurityConfig, group: &str) -> Vec<String> {
    let reference = format!("@{group}");
    let names = |list: &[String]| list.iter().any(|entry| entry.trim() == reference);
    let mut users = Vec::new();
    for key in security.api_keys.iter().chain(&security.override_key) {
        let in_scope = key.allowed_indexes.as_deref().is_some_and(names);
        let in_overrides = key
            .index_overrides
            .iter()
            .flatten()
            .any(|(index, _)| index.trim() == reference);
        if in_scope || in_overrides {
            users.push(key_name(key));
        }
    }
    let mut tenants: Vec<&String> = security
        .tenants
        .iter()
        .filter(|(_, quota)| {
            quota.allowed_indexes.as_deref().is_some_and(names)
                || quota.read_shares.as_deref().is_some_and(names)
        })
        .map(|(tenant, _)| tenant)
        .collect();
    tenants.sort();
    users.extend(
        tenants
            .into_iter()
            .map(|tenant| format!("tenant '{tenant}'")),
    );
    let mut groups: Vec<&String> = security
        .groups
        .iter()
        .filter(|(other, config)| *other != group && names(&config.indexes))
        .map(|(other, _)| other)
        .collect();
    groups.sort();
    users.extend(groups.into_iter().map(|other| format!("group '@{other}'")));
    users
}

/// A configured key as a refusal names it: its label, or else its id, or the file its hash is in.
fn key_name(key: &ApiKeyConfig) -> String {
    let label = key.label.as_deref().map(str::trim).unwrap_or_default();
    if !label.is_empty() {
        return format!("key '{label}'");
    }
    let digest = key
        .key_hash
        .as_deref()
        .and_then(|hash| KeyDigest::parse(hash).ok());
    match (digest, &key.key_hash_file) {
        (Some(digest), _) => format!("key {}", digest.key_id()),
        (None, Some(path)) => format!("the key of {}", path.display()),
        (None, None) => "a key with no label".to_string(),
    }
}

/// The keys that name `tenant` and are not in `file`, the tenant's own. Told by what the file
/// holds, not by its path, as [`TenantStore::check_group_is_ours`] tells a group's.
fn keys_outside(
    security: &SecurityConfig,
    tenant: &str,
    file: Option<&ManagedFile>,
) -> Vec<String> {
    let own: Vec<&str> = file
        .into_iter()
        .flat_map(|file| &file.security.api_keys)
        .filter_map(|key| key.key_hash.as_deref())
        .collect();
    security
        .api_keys
        .iter()
        .chain(&security.override_key)
        .filter(|key| key.tenant.as_deref().map(str::trim) == Some(tenant))
        .filter(|key| {
            !key.key_hash
                .as_deref()
                .is_some_and(|hash| own.contains(&hash))
        })
        .map(key_name)
        .collect()
}

/// Drop the key with `key_id` from `file`, or say it was not there.
fn remove_key(file: &mut ManagedFile, key_id: &str, place: &str) -> Result<(), TenantError> {
    let before = file.security.api_keys.len();
    file.security
        .api_keys
        .retain(|entry| !has_key_id(entry, key_id));
    if file.security.api_keys.len() == before {
        return Err(TenantError::KeyNotFound {
            place: place.to_string(),
            key_id: key_id.to_string(),
        });
    }
    Ok(())
}

fn has_key_id(entry: &ApiKeyConfig, key_id: &str) -> bool {
    entry
        .key_hash
        .as_deref()
        .and_then(|hash| KeyDigest::parse(hash).ok())
        .is_some_and(|digest| digest.key_id() == key_id)
}

fn check_revision(
    slot: Slot<'_>,
    file: Option<&ManagedFile>,
    if_match: Option<u64>,
) -> Result<(), TenantError> {
    let Some(expected) = if_match else {
        return Ok(());
    };
    let current = file.map_or(0, |file| file.provisioning.revision);
    if current != expected {
        return Err(TenantError::RevisionMismatch {
            place: slot.describe(),
            current,
            expected,
        });
    }
    Ok(())
}

/// Write `content` to a dot-named temp file beside `path`, flush it, and rename it over `path`,
/// so a reader — the loader, the key watcher — sees the old file or the new one, never half of
/// one. The folder is flushed too where the platform allows, so the rename survives a crash.
fn write_atomically(path: &Path, content: &str) -> anyhow::Result<()> {
    use anyhow::Context;
    use std::io::Write;

    let dir = path.parent().context("a key file has a folder")?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .context("a key file has a name")?;
    let temp = dir.join(format!(".{name}.tmp"));
    // Owner-only, like the key files `keygen` writes: the digests are not secrets, but nothing
    // outside the service has a reason to read them.
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options
        .open(&temp)
        .with_context(|| format!("cannot write {}", temp.display()))?;
    // `mode` above applies only to a file it creates; a temp left by a crashed write keeps its own.
    #[cfg(unix)]
    file.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
    file.write_all(content.as_bytes())?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&temp, path)
        .with_context(|| format!("cannot move {} into place", temp.display()))?;
    sync_folder(dir);
    Ok(())
}

/// Delete a key file so that it stays deleted: until its folder is synced, a power loss can
/// bring the file back, and every key in it with it.
fn remove_durably(path: &Path) -> anyhow::Result<()> {
    std::fs::remove_file(path)?;
    if let Some(dir) = path.parent() {
        sync_folder(dir);
    }
    Ok(())
}

/// Make the names in `dir` durable, where a folder can be synced. Best effort: the change is
/// made and in force either way.
fn sync_folder(dir: &Path) {
    #[cfg(unix)]
    if let Err(err) = std::fs::File::open(dir).and_then(|dir| dir.sync_all()) {
        tracing::warn!(
            folder = %dir.display(),
            error = %err,
            "a key file's folder could not be synced; a power loss could undo the last change"
        );
    }
    #[cfg(not(unix))]
    let _ = dir;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::KeyStanding;

    #[cfg(unix)]
    #[test]
    fn a_written_file_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("keys.toml");
        // A leftover temp file from a crashed write, with looser permissions.
        let leftover = dir.path().join(".keys.toml.tmp");
        std::fs::write(&leftover, "x").unwrap();
        std::fs::set_permissions(&leftover, std::fs::Permissions::from_mode(0o644)).unwrap();
        write_atomically(&path, "a = 1\n").unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    struct Node {
        _dir: tempfile::TempDir,
        root: PathBuf,
        keys: Arc<KeyReloader>,
        store: TenantStore,
        admin: ApiKey,
    }

    /// A node configured for tenant files in `keys.d`, named `name`, with one admin key in the
    /// main file and `extra` appended to it.
    fn node(name: &str, extra: &str) -> Node {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir(root.join("keys.d")).unwrap();
        let admin = ApiKey::generate().unwrap();
        let config = root.join("cameodb.toml");
        std::fs::write(
            &config,
            format!(
                "include = [\"keys.d/*.toml\"]\n[node]\nprofile = \"local\"\n\
                 [security]\nenabled = true\n\
                 [security.managed_files]\ndir = \"keys.d\"\nkeys = \"keys.toml\"\n\
                 tenant = \"{name}\"\n\
                 [[security.api_keys]]\nkey_hash = \"{}\"\nrole = \"admin\"\n{extra}",
                admin.digest().to_config_value()
            ),
        )
        .unwrap();
        let cli = crate::config::CliOverrides::parse([
            "--config".to_string(),
            config.to_string_lossy().to_string(),
        ])
        .unwrap();
        let security = crate::config::CameoDbConfig::load_with_cli(&cli)
            .unwrap()
            .security;
        let keys = Arc::new(KeyReloader::new(cli, security).unwrap());
        let store = TenantStore::new(Arc::clone(&keys), "node-1".to_string());
        Node {
            _dir: dir,
            root,
            keys,
            store,
            admin,
        }
    }

    /// The first provisioning setup: no tenants anywhere, only the keys file.
    fn keys_only_node() -> Node {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir(root.join("keys.d")).unwrap();
        let admin = ApiKey::generate().unwrap();
        std::fs::write(
            root.join("cameodb.toml"),
            format!(
                "include = [\"keys.d/*.toml\"]\n[node]\nprofile = \"local\"\n\
                 [security]\nenabled = true\n\
                 [security.managed_files]\ndir = \"keys.d\"\nkeys = \"keys.toml\"\n\
                 [[security.api_keys]]\nkey_hash = \"{}\"\nrole = \"admin\"\n",
                admin.digest().to_config_value()
            ),
        )
        .unwrap();
        let keys = Arc::new(reloader(&root));
        let store = TenantStore::new(Arc::clone(&keys), "node-1".to_string());
        Node {
            _dir: dir,
            root,
            keys,
            store,
            admin,
        }
    }

    /// A key reloader over `root/cameodb.toml`, as a node starting there builds it.
    fn reloader(root: &Path) -> KeyReloader {
        let cli = crate::config::CliOverrides::parse([
            "--config".to_string(),
            root.join("cameodb.toml").to_string_lossy().to_string(),
        ])
        .unwrap();
        let security = crate::config::CameoDbConfig::load_with_cli(&cli)
            .unwrap()
            .security;
        KeyReloader::new(cli, security).unwrap()
    }

    fn user(label: &str, role: Role, indexes: Option<&[&str]>) -> KeySpec {
        KeySpec {
            role,
            label: Some(label.to_string()),
            allowed_indexes: indexes.map(|list| list.iter().map(|i| i.to_string()).collect()),
            index_overrides: None,
            expires_at: None,
            limits: None,
        }
    }

    /// The portal's whole first job: users and agents, each a key scoped by its own list, with
    /// no tenant in the files or in the keys.
    #[tokio::test]
    async fn without_tenants_users_and_agents_get_keys_scoped_by_their_own_lists() {
        let node = keys_only_node();
        let jane = node
            .store
            .create_key(
                user("jane@company.com", Role::Writer, Some(&["docs-*"])),
                Some(0),
            )
            .await
            .unwrap();
        let agent = node
            .store
            .create_key(
                user("agent:search", Role::Reader, Some(&["docs-public", "wiki"])),
                Some(1),
            )
            .await
            .unwrap();
        assert_eq!((jane.revision, agent.revision), (1, 2));
        assert_eq!(jane.tenant, None);

        let ring = node.keys.current();
        let jane_entry = ring.authenticate(&jane.key).unwrap();
        assert_eq!(jane_entry.tenant(), None);
        assert_eq!(jane_entry.role(), Role::Writer);
        assert!(jane_entry.allows_index("docs-2026"));
        assert!(!jane_entry.allows_index("wiki"));
        let agent_entry = ring.authenticate(&agent.key).unwrap();
        assert!(agent_entry.allows_index("docs-public"));
        assert!(agent_entry.allows_index("wiki"));
        assert!(!agent_entry.allows_index("docs-private"));
        assert!(!agent_entry.has(crate::auth::Capability::Write));

        // No tenant anywhere: none in the config, none to meter.
        assert!(node.keys.security().tenants.is_empty());
        assert!(node.keys.tenant_limits().load().is_empty());
        assert!(node.store.list(|_| true).is_empty());

        let view = node.store.list_keys().unwrap();
        assert_eq!(view.revision, 2);
        let labels: Vec<&str> = view.keys.iter().map(|k| k.label.as_str()).collect();
        assert_eq!(labels, ["jane@company.com", "agent:search"]);
        assert_eq!(view.keys[0].indexes, "docs-*");

        // The file holds digests, labels and scopes: no tenant table, no key.
        let file = std::fs::read_to_string(node.root.join("keys.d/keys.toml")).unwrap();
        assert!(!file.contains("tenant"), "{file}");
        assert!(!file.contains(&jane.key) && !file.contains(&agent.key));
        assert!(file.contains("label = \"jane@company.com\""), "{file}");
    }

    /// A key with no list reaches every index, as an operator's key with no list always has.
    #[tokio::test]
    async fn without_tenants_a_key_with_no_list_reaches_every_index() {
        let node = keys_only_node();
        let minted = node
            .store
            .create_key(user("ops-bot", Role::Reader, None), None)
            .await
            .unwrap();
        let entry = node.keys.current().authenticate(&minted.key).unwrap();
        assert!(entry.allows_index("anything"));
        assert!(!entry.is_index_scoped());
    }

    /// The keys file is the record: a node started on it later accepts the same keys.
    #[tokio::test]
    async fn keys_minted_without_tenants_survive_a_restart() {
        let node = keys_only_node();
        let minted = node
            .store
            .create_key(
                user("jane@company.com", Role::Writer, Some(&["docs-*"])),
                None,
            )
            .await
            .unwrap();
        let restarted = reloader(&node.root);
        let entry = restarted.current().authenticate(&minted.key).unwrap();
        assert_eq!(entry.label(), "jane@company.com");
        assert!(entry.allows_index("docs-1"));
        assert!(
            restarted
                .current()
                .authenticate(node.admin.expose())
                .is_some()
        );
    }

    #[tokio::test]
    async fn without_tenants_a_revoked_key_fails_and_the_rest_stay() {
        let node = keys_only_node();
        let jane = node
            .store
            .create_key(user("jane@company.com", Role::Writer, None), None)
            .await
            .unwrap();
        let bob = node
            .store
            .create_key(user("bob@company.com", Role::Reader, None), None)
            .await
            .unwrap();
        let view = node.store.revoke_key(&jane.key_id, Some(2)).await.unwrap();
        assert_eq!(view.revision, 3);
        assert_eq!(view.keys.len(), 1);
        assert!(node.keys.current().authenticate(&jane.key).is_none());
        assert!(node.keys.current().authenticate(&bob.key).is_some());

        let err = node.store.revoke_key(&jane.key_id, None).await.unwrap_err();
        assert!(matches!(err, TenantError::KeyNotFound { .. }), "{err}");
    }

    /// An override that names no index is refused before anything is written, with the
    /// loader's reason: a pattern here would leave the key its whole role everywhere.
    #[tokio::test]
    async fn a_minted_override_that_cannot_match_is_refused_and_nothing_is_written() {
        let node = keys_only_node();
        node.store
            .create_key(user("jane@company.com", Role::Writer, None), None)
            .await
            .unwrap();
        let path = node.root.join("keys.d/keys.toml");
        let before = std::fs::read_to_string(&path).unwrap();
        for (name, says) in [
            ("a b", "can match no index"),
            ("acme/../x", "can match no index"),
            ("@x", "names group '@x'"),
        ] {
            let spec = KeySpec {
                index_overrides: Some([(name.to_string(), Role::Reader)].into()),
                expires_at: None,
                limits: None,
                ..user("bob@company.com", Role::Writer, Some(&["acme-*"]))
            };
            let err = node.store.create_key(spec, None).await.unwrap_err();
            assert!(
                matches!(&err, TenantError::Refused(reason) if reason.contains(says)),
                "{name}: {err}"
            );
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);

        let spec = KeySpec {
            index_overrides: Some([("acme-audit".to_string(), Role::Reader)].into()),
            expires_at: None,
            limits: None,
            ..user("bob@company.com", Role::Writer, Some(&["acme-*"]))
        };
        let bob = node.store.create_key(spec, Some(1)).await.unwrap();
        let entry = node.keys.current().authenticate(&bob.key).unwrap();
        assert!(!entry.has_on(crate::auth::Capability::Write, "acme-audit"));
    }

    /// A node managing keys, tenants (`{tenant}.toml`) and groups (`groups.toml`) in `keys.d`,
    /// with one admin key in the main file and `extra` appended to it.
    ///
    /// Its config is reached through a symlinked folder, as `/var` is on macOS: the
    /// managed `dir` resolves to the real folder, while an included file keeps the linked path.
    fn groups_node(extra: &str) -> Node {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().canonicalize().unwrap().join("real");
        std::fs::create_dir(&real).unwrap();
        #[cfg(unix)]
        let root = {
            let linked = dir.path().join("linked");
            std::os::unix::fs::symlink(&real, &linked).unwrap();
            linked
        };
        #[cfg(not(unix))]
        let root = real;
        std::fs::create_dir(root.join("keys.d")).unwrap();
        let admin = ApiKey::generate().unwrap();
        std::fs::write(
            root.join("cameodb.toml"),
            format!(
                "include = [\"keys.d/*.toml\"]\n[node]\nprofile = \"local\"\n\
                 [security]\nenabled = true\n\
                 [security.managed_files]\ndir = \"keys.d\"\nkeys = \"keys.toml\"\n\
                 tenant = \"{{tenant}}.toml\"\ngroups = \"groups.toml\"\n\
                 [[security.api_keys]]\nkey_hash = \"{}\"\nrole = \"admin\"\n{extra}",
                admin.digest().to_config_value()
            ),
        )
        .unwrap();
        let keys = Arc::new(reloader(&root));
        let store = TenantStore::new(Arc::clone(&keys), "node-1".to_string());
        Node {
            _dir: dir,
            root,
            keys,
            store,
            admin,
        }
    }

    fn members(list: &[&str]) -> GroupSpec {
        GroupSpec {
            indexes: list.iter().map(|index| index.to_string()).collect(),
        }
    }

    /// Flat indexes gathered without a rename: a key scoped `@bulletin` reaches what the group
    /// holds, and an index added to the group from the reload its change makes.
    #[tokio::test]
    async fn a_group_reaches_every_key_naming_it_from_the_reload_its_change_makes() {
        let node = groups_node("");
        let view = node
            .store
            .put_group("bulletin", members(&["bulletin_hr"]), Some(0))
            .await
            .unwrap();
        assert_eq!((view.revision, view.managed), (Some(1), true));
        assert_eq!(view.reaches, ["bulletin_hr"]);

        let reader = node
            .store
            .create_key(
                user("reader@publisher.com", Role::Reader, Some(&["@bulletin"])),
                None,
            )
            .await
            .unwrap();
        let entry = node.keys.current().authenticate(&reader.key).unwrap();
        assert!(entry.allows_index("bulletin_hr") && !entry.allows_index("bulletin_it"));
        assert_eq!(node.store.list_keys().unwrap().keys[0].indexes, "@bulletin");

        node.store
            .put_group(
                "bulletin",
                members(&["bulletin_hr", "bulletin_it"]),
                Some(1),
            )
            .await
            .unwrap();
        let entry = node.keys.current().authenticate(&reader.key).unwrap();
        assert!(entry.allows_index("bulletin_it"));

        // Nested, and named by an override on a writer scoped to the outer group.
        node.store
            .put_group("catalog", members(&["@bulletin", "laws"]), Some(2))
            .await
            .unwrap();
        assert_eq!(
            node.store.get_group("catalog").unwrap().reaches,
            ["bulletin_hr", "bulletin_it", "laws"]
        );
        let editor = node
            .store
            .create_key(
                KeySpec {
                    index_overrides: Some([("@bulletin".to_string(), Role::Reader)].into()),
                    expires_at: None,
                    limits: None,
                    ..user("editor@publisher.com", Role::Writer, Some(&["@catalog"]))
                },
                None,
            )
            .await
            .unwrap();
        let entry = node.keys.current().authenticate(&editor.key).unwrap();
        assert!(entry.has_on(crate::auth::Capability::Write, "laws"));
        assert!(!entry.has_on(crate::auth::Capability::Write, "bulletin_it"));

        // Refused, and the file is as it was: a stale revision, a cycle, a group that does not
        // exist, an empty list, a name the API does not create.
        let groups_file = node.root.join("keys.d/groups.toml");
        let before = std::fs::read_to_string(&groups_file).unwrap();
        let err = node
            .store
            .put_group("bulletin", members(&["x"]), Some(1))
            .await
            .unwrap_err();
        assert!(
            matches!(err, TenantError::RevisionMismatch { current: 3, .. }),
            "{err}"
        );
        for (list, says) in [
            (&["@catalog"][..], "names itself"),
            (&["@nope"], "'@nope'"),
            (&[], "indexes is empty"),
        ] {
            let err = node
                .store
                .put_group("bulletin", members(list), None)
                .await
                .unwrap_err();
            assert!(
                matches!(&err, TenantError::Refused(reason) if reason.contains(says)),
                "{list:?}: {err}"
            );
        }
        let err = node
            .store
            .put_group("a b", members(&["x"]), None)
            .await
            .unwrap_err();
        assert!(matches!(err, TenantError::InvalidGroupName(_)), "{err}");
        assert_eq!(std::fs::read_to_string(&groups_file).unwrap(), before);
        let entry = node.keys.current().authenticate(&reader.key).unwrap();
        assert!(entry.allows_index("bulletin_it"));

        // Still named: refused, naming who names it.
        let err = node.store.delete_group("bulletin", None).await.unwrap_err();
        let TenantError::InUse(reason) = &err else {
            panic!("{err}");
        };
        for user in [
            "key 'reader@publisher.com'",
            "key 'editor@publisher.com'",
            "group '@catalog'",
        ] {
            assert!(reason.contains(user), "{reason}");
        }

        // Named by nothing: removed.
        node.store.revoke_key(&editor.key_id, None).await.unwrap();
        node.store.delete_group("catalog", None).await.unwrap();
        node.store.revoke_key(&reader.key_id, None).await.unwrap();
        let view = node.store.delete_group("bulletin", Some(4)).await.unwrap();
        assert_eq!(view.revision, 5);
        assert!(view.groups.is_empty());
        let err = node.store.delete_group("bulletin", None).await.unwrap_err();
        assert!(matches!(err, TenantError::GroupNotFound(_)), "{err}");

        // The groups file holds groups alone, and survives a restart.
        node.store
            .put_group("laws", members(&["laws", "acts-*"]), None)
            .await
            .unwrap();
        let file = std::fs::read_to_string(&groups_file).unwrap();
        assert!(
            !file.contains("api_keys") && !file.contains("tenants"),
            "{file}"
        );
        let restarted = reloader(&node.root);
        assert_eq!(
            restarted.current().groups().members("laws").unwrap(),
            ["laws", "acts-*"]
        );
    }

    /// A group the operator wrote is listed and never rewritten, and a tenant named after the
    /// groups file does not get it.
    #[tokio::test]
    async fn a_group_written_by_hand_is_listed_and_never_changed() {
        let node = groups_node("[security.groups.laws]\nindexes = [\"laws\"]\n");
        let view = node.store.list_groups();
        assert_eq!(view.revision, 0);
        assert_eq!(view.groups.len(), 1);
        assert_eq!(
            (view.groups[0].managed, view.groups[0].revision),
            (false, None)
        );
        let err = node
            .store
            .put_group("laws", members(&["acts"]), None)
            .await
            .unwrap_err();
        assert!(matches!(err, TenantError::NotManaged { .. }), "{err}");
        let err = node.store.delete_group("laws", None).await.unwrap_err();
        assert!(matches!(err, TenantError::NotManaged { .. }), "{err}");

        let err = node
            .store
            .put_tenant("groups", TenantSpec::default(), None, None)
            .await
            .unwrap_err();
        assert!(matches!(err, TenantError::ForeignFile(_)), "{err}");
    }

    /// A drawn key whose `key_id` is held, by a key in another file or in the one being written,
    /// is drawn again: the minted key has an id of its own, and a revoke by it removes one key.
    #[tokio::test]
    async fn a_minted_key_whose_key_id_is_held_is_drawn_again() {
        use std::collections::VecDeque;
        use std::sync::Mutex;

        let queued: Arc<Mutex<VecDeque<String>>> = Arc::default();
        let next = Arc::clone(&queued);
        let mut node = keys_only_node();
        node.store = TenantStore::new(Arc::clone(&node.keys), "node-1".to_string()).with_generator(
            Box::new(move || match next.lock().unwrap().pop_front() {
                Some(key) => Ok(ApiKey::from_exposed(&key)),
                None => ApiKey::generate(),
            }),
        );

        let jane = node
            .store
            .create_key(user("jane@company.com", Role::Writer, None), None)
            .await
            .unwrap();
        // The admin key is in the main config, jane's in the keys file: both ids are held.
        queued
            .lock()
            .unwrap()
            .extend([node.admin.expose().to_string(), jane.key.clone()]);
        let bob = node
            .store
            .create_key(user("bob@company.com", Role::Reader, None), None)
            .await
            .unwrap();
        assert!(queued.lock().unwrap().is_empty(), "both held keys drawn");
        assert_ne!(bob.key_id, jane.key_id);
        assert_ne!(bob.key_id, node.admin.digest().key_id());
        assert_eq!(node.store.list_keys().unwrap().keys.len(), 2);

        let view = node.store.revoke_key(&bob.key_id, None).await.unwrap();
        let ids: Vec<&str> = view.keys.iter().map(|k| k.key_id.as_str()).collect();
        assert_eq!(ids, [jane.key_id.as_str()]);
        let ring = node.keys.current();
        assert!(ring.authenticate(&bob.key).is_none());
        assert!(ring.authenticate(&jane.key).is_some());
        assert!(ring.authenticate(node.admin.expose()).is_some());

        // A generator that only ever returns held keys is answered with an error, not a loop.
        node.store = TenantStore::new(Arc::clone(&node.keys), "node-1".to_string()).with_generator(
            Box::new({
                let jane = jane.key.clone();
                move || Ok(ApiKey::from_exposed(&jane))
            }),
        );
        let err = node
            .store
            .create_key(user("eve@company.com", Role::Reader, None), None)
            .await
            .unwrap_err();
        assert!(matches!(err, TenantError::Io(_)), "{err}");
    }

    /// A subscription change: the holder keeps the key it has, and the new scope holds from
    /// its next request on.
    #[tokio::test]
    async fn without_tenants_a_keys_indexes_change_in_place() {
        let node = keys_only_node();
        let jane = node
            .store
            .create_key(
                user("jane@company.com", Role::Writer, Some(&["docs-*"])),
                None,
            )
            .await
            .unwrap();
        let bob = node
            .store
            .create_key(user("bob@company.com", Role::Reader, Some(&["wiki"])), None)
            .await
            .unwrap();
        let patch = |list: &[&str]| KeyPatch {
            allowed_indexes: Some(list.iter().map(|i| i.to_string()).collect()),
            ..Default::default()
        };

        let view = node
            .store
            .update_key(&jane.key_id, patch(&["wiki", "reports-*"]), Some(2), None)
            .await
            .unwrap();
        assert_eq!(view.revision, 3);
        assert_eq!(view.keys[0].key_id, jane.key_id);
        assert_eq!(view.keys[0].indexes, "wiki, reports-*");
        let entry = node.keys.current().authenticate(&jane.key).unwrap();
        assert_eq!(
            (entry.role(), entry.label()),
            (Role::Writer, "jane@company.com")
        );
        assert!(entry.allows_index("reports-2026"));
        assert!(!entry.allows_index("docs-2026"));
        let bob_entry = node.keys.current().authenticate(&bob.key).unwrap();
        assert!(bob_entry.allows_index("wiki") && !bob_entry.allows_index("reports-1"));

        // Refused, the file is as it was: a list the loader would not take, an empty one, a
        // stale revision, a key the file does not hold.
        let before = std::fs::read_to_string(node.root.join("keys.d/keys.toml")).unwrap();
        for (list, if_match) in [
            (&["*"][..], None),
            (&[][..], None),
            (&["docs"][..], Some(2)),
        ] {
            let err = node
                .store
                .update_key(&jane.key_id, patch(list), if_match, None)
                .await
                .unwrap_err();
            assert!(
                matches!(
                    err,
                    TenantError::Refused(_) | TenantError::RevisionMismatch { current: 3, .. }
                ),
                "{err}"
            );
        }
        let err = node
            .store
            .update_key("nope", patch(&["docs"]), None, None)
            .await
            .unwrap_err();
        assert!(matches!(err, TenantError::KeyNotFound { .. }), "{err}");
        assert_eq!(
            std::fs::read_to_string(node.root.join("keys.d/keys.toml")).unwrap(),
            before
        );
        assert!(
            node.keys
                .current()
                .authenticate(&jane.key)
                .unwrap()
                .allows_index("wiki")
        );
    }

    #[tokio::test]
    async fn without_tenants_the_api_refuses_what_the_loader_would_and_undoes_it() {
        let node = keys_only_node();
        // The first key, with a pattern the loader refuses: no file is left behind.
        let err = node
            .store
            .create_key(user("x", Role::Reader, Some(&["*"])), None)
            .await
            .unwrap_err();
        assert!(
            matches!(err, TenantError::Refused(ref m) if m.starts_with("'*' alone")),
            "{err}"
        );
        assert!(!node.root.join("keys.d/keys.toml").exists());

        // A later one: the file is as it was.
        node.store
            .create_key(user("jane", Role::Reader, Some(&["docs"])), None)
            .await
            .unwrap();
        let before = std::fs::read_to_string(node.root.join("keys.d/keys.toml")).unwrap();
        let err = node
            .store
            .create_key(user("x", Role::Reader, Some(&["do*cs"])), None)
            .await
            .unwrap_err();
        assert!(matches!(err, TenantError::Refused(_)), "{err}");
        assert_eq!(
            std::fs::read_to_string(node.root.join("keys.d/keys.toml")).unwrap(),
            before
        );
        assert_eq!(node.store.list_keys().unwrap().keys.len(), 1);

        for role in [Role::Admin, Role::Provisioner] {
            let err = node
                .store
                .create_key(user("x", role, None), None)
                .await
                .unwrap_err();
            assert!(matches!(err, TenantError::Forbidden(_)), "{err}");
        }
        let err = node
            .store
            .create_key(user("x", Role::Reader, None), Some(5))
            .await
            .unwrap_err();
        assert!(
            matches!(err, TenantError::RevisionMismatch { current: 1, .. }),
            "{err}"
        );
    }

    /// A keys file an operator wrote is theirs, as a tenant they defined is.
    #[tokio::test]
    async fn a_hand_written_keys_file_is_never_rewritten() {
        let node = keys_only_node();
        let path = node.root.join("keys.d/keys.toml");
        let hand = format!(
            "[[security.api_keys]]\nkey_hash = \"{}\"\nrole = \"reader\"\n",
            ApiKey::generate().unwrap().digest().to_config_value()
        );
        std::fs::write(&path, &hand).unwrap();
        node.keys.reload().unwrap();
        let err = node
            .store
            .create_key(user("x", Role::Reader, None), None)
            .await
            .unwrap_err();
        assert!(matches!(err, TenantError::ForeignFile(_)), "{err}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), hand);
    }

    /// With `{tenant}.toml` beside `keys.toml`, a tenant called `keys` would be the keys file.
    #[tokio::test]
    async fn a_tenant_cannot_take_the_keys_files_name() {
        let node = node("{tenant}.toml", "");
        let err = node
            .store
            .put_tenant("keys", TenantSpec::default(), None, None)
            .await
            .unwrap_err();
        assert!(matches!(err, TenantError::ForeignFile(_)), "{err}");
    }

    fn scoped_tenant(indexes: &[&str]) -> TenantSpec {
        TenantSpec {
            allowed_indexes: Some(indexes.iter().map(|i| i.to_string()).collect()),
            ..Default::default()
        }
    }

    /// One node serving a company as a tenant and individuals with no tenant. The company's
    /// indexes are listed in its tenant; an individual reaches one of them only when the
    /// portal shares it by naming it in that individual's list.
    #[tokio::test]
    async fn a_company_tenant_and_individuals_share_a_node() {
        let node = node("{tenant}.toml", "");
        node.store
            .put_tenant(
                "acme",
                scoped_tenant(&["acme-docs", "acme-shared"]),
                None,
                None,
            )
            .await
            .unwrap();
        let acme_staff = node
            .store
            .create_tenant_key("acme", user("ana@acme.com", Role::Writer, None), None)
            .await
            .unwrap();
        let ivan = node
            .store
            .create_key(user("ivan@mail.com", Role::Writer, Some(&["ivan-*"])), None)
            .await
            .unwrap();
        let eve = node
            .store
            .create_key(
                user(
                    "eve@mail.com",
                    Role::Reader,
                    Some(&["eve-notes", "acme-shared"]),
                ),
                None,
            )
            .await
            .unwrap();

        let ring = node.keys.current();
        let ana = ring.authenticate(&acme_staff.key).unwrap();
        assert_eq!(ana.tenant(), Some("acme"));
        assert!(ana.allows_index("acme-docs") && ana.allows_index("acme-shared"));
        assert!(!ana.allows_index("ivan-notes") && !ana.allows_index("eve-notes"));

        let ivan = ring.authenticate(&ivan.key).unwrap();
        assert_eq!(ivan.tenant(), None);
        assert!(ivan.allows_index("ivan-notes"));
        assert!(!ivan.allows_index("acme-docs") && !ivan.allows_index("eve-notes"));

        // Shared: Eve reads the one acme index the portal gave her, and no other.
        let eve = ring.authenticate(&eve.key).unwrap();
        assert!(eve.allows_index("acme-shared") && eve.allows_index("eve-notes"));
        assert!(!eve.allows_index("acme-docs"));

        // Each listing holds its own: the tenant its staff, the keys file its individuals.
        let tenant = node.store.get("acme").unwrap();
        assert_eq!(tenant.keys.len(), 1);
        assert_eq!(tenant.keys[0].label, "ana@acme.com");
        let individuals = node.store.list_keys().unwrap();
        let labels: Vec<&str> = individuals.keys.iter().map(|k| k.label.as_str()).collect();
        assert_eq!(labels, ["ivan@mail.com", "eve@mail.com"]);

        // Two files, two revisions, two quotas' worth of state: only acme has a ceiling entry.
        assert_eq!((tenant.revision, individuals.revision), (Some(2), 2));
        assert_eq!(node.keys.tenant_limits().load().len(), 1);
    }

    /// Changing one side leaves the other alone, in the ring and on disk.
    #[tokio::test]
    async fn tenant_and_individual_changes_do_not_touch_each_other() {
        let node = node("{tenant}.toml", "");
        node.store
            .put_tenant("acme", scoped_tenant(&["acme-*"]), None, None)
            .await
            .unwrap();
        let ana = node
            .store
            .create_tenant_key("acme", user("ana@acme.com", Role::Writer, None), None)
            .await
            .unwrap();
        let ivan = node
            .store
            .create_key(user("ivan@mail.com", Role::Writer, Some(&["ivan-*"])), None)
            .await
            .unwrap();
        let tenant_file = node.root.join("keys.d/acme.toml");
        let acme_before = std::fs::read_to_string(&tenant_file).unwrap();

        node.store.revoke_key(&ivan.key_id, None).await.unwrap();
        assert_eq!(std::fs::read_to_string(&tenant_file).unwrap(), acme_before);
        assert!(node.keys.current().authenticate(&ana.key).is_some());

        let eve = node
            .store
            .create_key(user("eve@mail.com", Role::Reader, Some(&["eve-*"])), None)
            .await
            .unwrap();
        let keys_before = std::fs::read_to_string(node.root.join("keys.d/keys.toml")).unwrap();
        node.store
            .revoke_tenant_key("acme", &ana.key_id, None)
            .await
            .unwrap();
        node.store
            .put_tenant(
                "acme",
                TenantSpec {
                    max_indexes: Some(4),
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(node.root.join("keys.d/keys.toml")).unwrap(),
            keys_before
        );
        assert!(node.keys.current().authenticate(&eve.key).is_some());
        assert!(node.keys.current().authenticate(&ana.key).is_none());

        // And a node started on the same files later has exactly this.
        let restarted = reloader(&node.root);
        assert!(restarted.current().authenticate(&eve.key).is_some());
        assert!(restarted.current().authenticate(&ana.key).is_none());
        assert_eq!(restarted.tenant_limits().load()["acme"].max_indexes, 4);
    }

    /// What the node leaves to the portal, pinned so a change to it is a decision: a tenant's
    /// scope bounds the tenant's keys and reserves nothing from anyone else. An individual with
    /// no list reaches a tenant's indexes, one listing them is a share, and a tenant may be
    /// scoped over names an individual uses. Keeping them apart is the portal's to do.
    #[tokio::test]
    async fn tenant_scopes_bound_tenant_keys_and_reserve_nothing_from_individuals() {
        let node = node("{tenant}.toml", "");
        node.store
            .put_tenant("acme", scoped_tenant(&["acme-*"]), None, None)
            .await
            .unwrap();
        let unlisted = node
            .store
            .create_key(user("ops-bot", Role::Reader, None), None)
            .await
            .unwrap();
        let sharing = node
            .store
            .create_key(user("eve@mail.com", Role::Reader, Some(&["acme-*"])), None)
            .await
            .unwrap();
        let ring = node.keys.current();
        assert!(
            ring.authenticate(&unlisted.key)
                .unwrap()
                .allows_index("acme-docs")
        );
        assert!(
            ring.authenticate(&sharing.key)
                .unwrap()
                .allows_index("acme-docs")
        );

        node.store
            .put_tenant("beta", scoped_tenant(&["eve-*"]), None, None)
            .await
            .unwrap();
        let beta = node
            .store
            .create_tenant_key("beta", user("bo@beta.com", Role::Reader, None), None)
            .await
            .unwrap();
        assert!(
            node.keys
                .current()
                .authenticate(&beta.key)
                .unwrap()
                .allows_index("eve-notes")
        );
    }

    fn writer() -> KeySpec {
        KeySpec {
            role: Role::Writer,
            label: Some("jane@acme.com".to_string()),
            allowed_indexes: None,
            index_overrides: None,
            expires_at: None,
            limits: None,
        }
    }

    #[tokio::test]
    async fn a_tenant_and_its_key_are_written_loaded_and_revoked() {
        let node = node("{tenant}.toml", "");
        let view = node
            .store
            .put_tenant(
                "acme",
                TenantSpec {
                    max_indexes: Some(5),
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(view.revision, Some(1));
        assert!(view.managed);
        assert_eq!(view.allowed_indexes, Some(vec!["acme-*".to_string()]));
        assert_eq!(node.keys.tenant_limits().load()["acme"].max_indexes, 5);

        let minted = node
            .store
            .create_tenant_key("acme", writer(), Some(1))
            .await
            .unwrap();
        assert_eq!(minted.revision, 2);
        let entry = node.keys.current().authenticate(&minted.key).unwrap();
        assert_eq!(entry.tenant(), Some("acme"));
        assert!(entry.allows_index("acme-docs"));
        assert!(!entry.allows_index("beta-docs"));

        // The file holds the digest and the stamp, never the key.
        let file = std::fs::read_to_string(node.root.join("keys.d/acme.toml")).unwrap();
        assert!(!file.contains(&minted.key));
        assert!(file.contains("revision = 2"));
        assert!(file.contains("written_by = \"node-1\""));

        let view = node.store.get("acme").unwrap();
        assert_eq!(view.keys.len(), 1);
        assert_eq!(view.keys[0].key_id, minted.key_id);
        assert_eq!(view.keys[0].label, "jane@acme.com");

        node.store
            .revoke_tenant_key("acme", &minted.key_id, None)
            .await
            .unwrap();
        assert!(node.keys.current().authenticate(&minted.key).is_none());
        assert!(
            node.keys
                .current()
                .authenticate(node.admin.expose())
                .is_some()
        );

        node.store.delete_tenant("acme", Some(3)).await.unwrap();
        assert!(!node.root.join("keys.d/acme.toml").exists());
        assert!(node.store.get("acme").is_err());
    }

    /// Deleting a tenant removes its file. A key of it written elsewhere would live on, in a
    /// tenant with no settings: the default scope, no ceilings and, had the tenant been
    /// suspended, working again. The delete says which keys those are instead.
    #[tokio::test]
    async fn a_tenant_with_a_key_outside_its_file_is_not_deleted() {
        let outside = ApiKey::generate().unwrap();
        let extra = format!(
            "[[security.api_keys]]\nkey_hash = \"{}\"\nrole = \"writer\"\n\
             label = \"importer\"\ntenant = \"acme\"\n",
            outside.digest().to_config_value()
        );
        let node = node("{tenant}.toml", &extra);
        let suspended = TenantSpec {
            disabled: Some(true),
            ..Default::default()
        };
        node.store
            .put_tenant("acme", suspended, None, None)
            .await
            .unwrap();
        node.store
            .create_tenant_key("acme", writer(), None)
            .await
            .unwrap();
        let standing = || {
            let ring = node.keys.current();
            let entry = ring
                .authenticate(outside.expose())
                .expect("the outside key");
            entry.standing(chrono::Utc::now())
        };
        assert_eq!(standing(), KeyStanding::TenantSuspended("acme".into()));

        let err = node.store.delete_tenant("acme", None).await.unwrap_err();
        let TenantError::InUse(reason) = &err else {
            panic!("{err}");
        };
        assert!(reason.contains("importer"), "{reason}");
        assert_eq!(standing(), KeyStanding::TenantSuspended("acme".into()));

        // The keys in its own file go with it.
        node.store
            .put_tenant("beta", TenantSpec::default(), None, None)
            .await
            .unwrap();
        node.store
            .create_tenant_key("beta", writer(), None)
            .await
            .unwrap();
        node.store.delete_tenant("beta", None).await.unwrap();
    }

    #[tokio::test]
    async fn the_configured_name_is_the_file_written() {
        let node = node("tenant-{tenant}.toml", "");
        node.store
            .put_tenant("acme", TenantSpec::default(), None, None)
            .await
            .unwrap();
        assert!(node.root.join("keys.d/tenant-acme.toml").exists());
    }

    #[tokio::test]
    async fn a_stale_revision_is_refused_and_changes_nothing() {
        let node = node("{tenant}.toml", "");
        node.store
            .put_tenant("acme", TenantSpec::default(), None, None)
            .await
            .unwrap();
        let err = node
            .store
            .create_tenant_key("acme", writer(), Some(7))
            .await
            .unwrap_err();
        assert!(
            matches!(
                err,
                TenantError::RevisionMismatch {
                    current: 1,
                    expected: 7,
                    ..
                }
            ),
            "{err}"
        );
        assert!(node.store.get("acme").unwrap().keys.is_empty());
    }

    #[tokio::test]
    async fn the_api_mints_no_key_above_maintainer() {
        let node = node("{tenant}.toml", "");
        node.store
            .put_tenant("acme", TenantSpec::default(), None, None)
            .await
            .unwrap();
        let spec = KeySpec {
            role: Role::Admin,
            ..writer()
        };
        let err = node
            .store
            .create_tenant_key("acme", spec, None)
            .await
            .unwrap_err();
        assert!(matches!(err, TenantError::Forbidden(_)), "{err}");
    }

    /// A provisioner is minted into a tenant, where it administers that tenant alone, and never
    /// into the keys file, where it would manage every tenant (R9).
    #[tokio::test]
    async fn a_provisioner_is_minted_only_into_a_tenant_and_administers_it_alone() {
        let node = node("tenant-{tenant}.toml", "");
        let err = node
            .store
            .create_key(user("svc", Role::Provisioner, None), None)
            .await
            .unwrap_err();
        assert!(matches!(err, TenantError::Forbidden(_)), "{err}");

        node.store
            .put_tenant("acme", TenantSpec::default(), None, None)
            .await
            .unwrap();
        let minted = node
            .store
            .create_tenant_key("acme", user("it@acme.com", Role::Provisioner, None), None)
            .await
            .unwrap();
        let ring = node.keys.current();
        let entry = ring.authenticate(&minted.key).unwrap();
        assert_eq!(entry.administers(), Some("acme"));
        assert!(entry.allows_tenant("acme"));
        assert!(!entry.allows_tenant("beta"));
        assert!(entry.is_tenant_scoped());
        assert!(!entry.has(crate::auth::Capability::Read));
    }

    /// `max_keys` bounds what the tenant's file holds; a revoked key frees its place (R9).
    #[tokio::test]
    async fn max_keys_refuses_the_next_mint() {
        let node = node("tenant-{tenant}.toml", "");
        let spec = TenantSpec {
            max_keys: Some(2),
            ..Default::default()
        };
        node.store
            .put_tenant("acme", spec, None, None)
            .await
            .unwrap();
        assert_eq!(node.store.get("acme").unwrap().max_keys, 2);
        let first = node
            .store
            .create_tenant_key("acme", writer(), None)
            .await
            .unwrap();
        node.store
            .create_tenant_key("acme", writer(), None)
            .await
            .unwrap();
        let err = node
            .store
            .create_tenant_key("acme", writer(), None)
            .await
            .unwrap_err();
        assert!(
            matches!(&err, TenantError::Forbidden(reason) if reason.contains("2 of 2")),
            "{err}"
        );
        node.store
            .revoke_tenant_key("acme", &first.key_id, None)
            .await
            .unwrap();
        node.store
            .create_tenant_key("acme", writer(), None)
            .await
            .unwrap();
    }

    /// A tenant key's list is rewritten in place, within the tenant's scope; one past it is
    /// refused by the loader and the file is as it was (R9).
    #[tokio::test]
    async fn a_tenant_keys_indexes_are_changed_in_place() {
        let node = node("tenant-{tenant}.toml", "");
        node.store
            .put_tenant("acme", TenantSpec::default(), None, None)
            .await
            .unwrap();
        let minted = node
            .store
            .create_tenant_key("acme", writer(), None)
            .await
            .unwrap();
        let patch = |list: &[&str]| KeyPatch {
            allowed_indexes: Some(list.iter().map(|i| i.to_string()).collect()),
            ..Default::default()
        };
        let view = node
            .store
            .update_tenant_key("acme", &minted.key_id, patch(&["acme-wiki"]), Some(2), None)
            .await
            .unwrap();
        assert_eq!(view.revision, Some(3));
        let ring = node.keys.current();
        let entry = ring.authenticate(&minted.key).unwrap();
        assert!(entry.allows_index("acme-wiki"));
        assert!(!entry.allows_index("acme-docs"));

        let err = node
            .store
            .update_tenant_key("acme", &minted.key_id, patch(&["beta-docs"]), None, None)
            .await
            .unwrap_err();
        assert!(matches!(err, TenantError::Refused(_)), "{err}");
        assert!(
            node.keys
                .current()
                .authenticate(&minted.key)
                .unwrap()
                .allows_index("acme-wiki")
        );
        let err = node
            .store
            .update_tenant_key("acme", "00000000", patch(&["acme-wiki"]), None, None)
            .await
            .unwrap_err();
        assert!(matches!(err, TenantError::KeyNotFound { .. }), "{err}");
        let err = node
            .store
            .update_tenant_key("beta", &minted.key_id, patch(&["acme-wiki"]), None, None)
            .await
            .unwrap_err();
        assert!(matches!(err, TenantError::NotFound(_)), "{err}");
    }

    /// A maintainer is minted with a scope — its own list, or its tenant's — and never without:
    /// one reaching every index could drop every index (R8). A tenant always has one.
    #[tokio::test]
    async fn a_maintainer_is_minted_only_with_a_scope() {
        let node = node("tenant-{tenant}.toml", "");

        let err = node
            .store
            .create_key(user("ops", Role::Maintainer, None), None)
            .await
            .unwrap_err();
        assert!(matches!(err, TenantError::Forbidden(_)), "{err}");
        let err = node
            .store
            .create_key(user("ops", Role::Maintainer, Some(&["*", "_notes"])), None)
            .await
            .unwrap_err();
        assert!(matches!(err, TenantError::Forbidden(_)), "{err}");
        assert!(!node.root.join("keys.d/keys.toml").exists());

        let minted = node
            .store
            .create_key(user("ops", Role::Maintainer, Some(&["docs-*"])), None)
            .await
            .unwrap();
        let ring = node.keys.current();
        let entry = ring.authenticate(&minted.key).unwrap();
        assert_eq!(entry.role(), Role::Maintainer);
        assert!(entry.has_on(crate::auth::Capability::IndexAdmin, "docs-hr"));
        assert!(!entry.allows_index("wiki"));
        let err = node
            .store
            .update_key(
                &minted.key_id,
                KeyPatch {
                    allowed_indexes: Some(vec!["*".to_string(), "_notes".to_string()]),
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .unwrap_err();
        assert!(matches!(err, TenantError::Refused(_)), "{err}");

        // A tenant's scope bounds a key with no list of its own.
        node.store
            .put_tenant("acme", TenantSpec::default(), None, None)
            .await
            .unwrap();
        let minted = node
            .store
            .create_tenant_key("acme", user("ana@acme.com", Role::Maintainer, None), None)
            .await
            .unwrap();
        let ring = node.keys.current();
        let entry = ring.authenticate(&minted.key).unwrap();
        assert!(entry.allows_index("acme-docs"));
        assert!(!entry.allows_index("docs-hr"));

        // A tenant whose file was edited to declare no scope is scoped to `acme-*` all the same.
        let path = node.root.join("keys.d/tenant-acme.toml");
        let text = std::fs::read_to_string(&path).unwrap();
        let edited = text.replace("allowed_indexes = [\"acme-*\"]\n", "");
        assert_ne!(edited, text, "{text}");
        std::fs::write(&path, edited).unwrap();
        node.keys.reload().unwrap();
        let minted = node
            .store
            .create_tenant_key("acme", user("bo@acme.com", Role::Maintainer, None), None)
            .await
            .unwrap();
        let ring = node.keys.current();
        let entry = ring.authenticate(&minted.key).unwrap();
        assert!(entry.allows_index("acme-wiki"));
        assert!(!entry.allows_index("wiki"));
        assert_eq!(
            node.store.get("acme").unwrap().allowed_indexes,
            Some(vec!["acme-*".to_string()])
        );
    }

    /// Read shares are set, shown and removed with the tenant's settings; a group they name is
    /// in use; a share the loader refuses is undone (R10).
    #[tokio::test]
    async fn read_shares_are_set_shown_and_removed() {
        let node = groups_node("");
        node.store
            .put_group(
                "catalog",
                GroupSpec {
                    indexes: vec!["catalog-hr".to_string(), "catalog-it".to_string()],
                },
                None,
            )
            .await
            .unwrap();
        let spec = |shares: &[&str]| TenantSpec {
            read_shares: Some(shares.iter().map(|s| s.to_string()).collect()),
            ..Default::default()
        };
        let view = node
            .store
            .put_tenant("acme", spec(&["@catalog"]), None, None)
            .await
            .unwrap();
        assert_eq!(view.read_shares, Some(vec!["@catalog".to_string()]));
        let minted = node
            .store
            .create_tenant_key("acme", writer(), None)
            .await
            .unwrap();
        let ring = node.keys.current();
        let entry = ring.authenticate(&minted.key).unwrap();
        assert!(entry.shared_only("catalog-it"));

        let err = node.store.delete_group("catalog", None).await.unwrap_err();
        let TenantError::InUse(reason) = &err else {
            panic!("{err}");
        };
        assert!(reason.contains("acme"), "{reason}");

        let err = node
            .store
            .put_tenant("acme", spec(&["@missing"]), None, None)
            .await
            .unwrap_err();
        assert!(matches!(err, TenantError::Refused(_)), "{err}");
        assert_eq!(
            node.store.get("acme").unwrap().read_shares,
            Some(vec!["@catalog".to_string()])
        );

        let view = node
            .store
            .put_tenant("acme", spec(&[]), None, None)
            .await
            .unwrap();
        assert_eq!(view.read_shares, None);
        let ring = node.keys.current();
        assert!(
            !ring
                .authenticate(&minted.key)
                .unwrap()
                .allows_index("catalog-it")
        );
        node.store.delete_group("catalog", None).await.unwrap();
    }

    /// R11: a key is suspended, resumed and given an expiry in place — the holder's key
    /// unchanged, the list it had kept — and the change survives a restart. An expiry is written
    /// as UTC, `null` removes it, and a patch naming nothing is refused.
    #[tokio::test]
    async fn a_key_is_suspended_resumed_and_given_an_expiry_in_place() {
        let node = node("tenant-{tenant}.toml", "");
        node.store
            .put_tenant("acme", TenantSpec::default(), None, None)
            .await
            .unwrap();
        let spec = KeySpec {
            allowed_indexes: Some(vec!["acme-docs".to_string()]),
            ..writer()
        };
        let minted = node
            .store
            .create_tenant_key("acme", spec, None)
            .await
            .unwrap();
        let standing = || {
            node.keys
                .current()
                .authenticate(&minted.key)
                .expect("the key is still in the ring")
                .standing(chrono::Utc::now())
        };
        let suspend = |disabled: bool| KeyPatch {
            disabled: Some(disabled),
            ..Default::default()
        };

        let view = node
            .store
            .update_tenant_key("acme", &minted.key_id, suspend(true), None, None)
            .await
            .unwrap();
        assert!(view.keys[0].disabled);
        assert_eq!(standing(), KeyStanding::Suspended);
        let restarted = reloader(&node.root);
        assert_eq!(
            restarted
                .current()
                .authenticate(&minted.key)
                .unwrap()
                .standing(chrono::Utc::now()),
            KeyStanding::Suspended
        );

        let view = node
            .store
            .update_tenant_key("acme", &minted.key_id, suspend(false), None, None)
            .await
            .unwrap();
        assert!(!view.keys[0].disabled);
        assert_eq!(standing(), KeyStanding::Live);
        let entry = node.keys.current().authenticate(&minted.key).unwrap();
        assert!(entry.allows_index("acme-docs") && !entry.allows_index("acme-wiki"));

        let expiry = |at: Option<&str>| KeyPatch {
            expires_at: Some(at.map(str::to_string)),
            ..Default::default()
        };
        let view = node
            .store
            .update_tenant_key(
                "acme",
                &minted.key_id,
                expiry(Some("2999-01-01T02:00:00+02:00")),
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(
            view.keys[0].expires_at.as_deref(),
            Some("2999-01-01T00:00:00Z")
        );
        assert_eq!(standing(), KeyStanding::Live);
        // One already past ends the key now; it stays in the file until revoked.
        node.store
            .update_tenant_key(
                "acme",
                &minted.key_id,
                expiry(Some("2020-01-01T00:00:00Z")),
                None,
                None,
            )
            .await
            .unwrap();
        assert!(matches!(standing(), KeyStanding::Expired(_)));
        let view = node
            .store
            .update_tenant_key("acme", &minted.key_id, expiry(None), None, None)
            .await
            .unwrap();
        assert_eq!(view.keys[0].expires_at, None);
        assert_eq!(standing(), KeyStanding::Live);

        for (patch, why) in [
            (KeyPatch::default(), "at least one"),
            (expiry(Some("tomorrow")), "RFC 3339"),
        ] {
            let err = node
                .store
                .update_tenant_key("acme", &minted.key_id, patch, None, None)
                .await
                .unwrap_err();
            assert!(
                matches!(&err, TenantError::Refused(reason) if reason.contains(why)),
                "{err}"
            );
        }
        let null: Result<KeyPatch, _> = serde_json::from_str(r#"{"allowed_indexes": null}"#);
        assert!(null.unwrap_err().to_string().contains("never null"));
        let cleared: KeyPatch = serde_json::from_str(r#"{"expires_at": null}"#).unwrap();
        assert_eq!(cleared.expires_at, Some(None));
    }

    /// R11: a key minted with an expiry carries it, written as UTC; one already past is refused,
    /// as a key that could never be used.
    #[tokio::test]
    async fn a_key_is_minted_with_an_expiry_and_never_already_expired() {
        let node = node("tenant-{tenant}.toml", "");
        node.store
            .put_tenant("acme", TenantSpec::default(), None, None)
            .await
            .unwrap();
        let expiring = |at: &str| KeySpec {
            expires_at: Some(at.to_string()),
            ..writer()
        };
        let minted = node
            .store
            .create_tenant_key("acme", expiring("2999-06-30T12:00:00-04:00"), None)
            .await
            .unwrap();
        let view = node.store.get("acme").unwrap();
        assert_eq!(
            view.keys[0].expires_at.as_deref(),
            Some("2999-06-30T16:00:00Z")
        );
        assert!(
            node.keys
                .current()
                .authenticate(&minted.key)
                .unwrap()
                .standing(chrono::Utc::now())
                == KeyStanding::Live
        );
        let err = node
            .store
            .create_tenant_key("acme", expiring("2020-01-01T00:00:00Z"), None)
            .await
            .unwrap_err();
        assert!(
            matches!(&err, TenantError::Refused(reason) if reason.contains("already past")),
            "{err}"
        );
        assert_eq!(node.store.get("acme").unwrap().keys.len(), 1);
    }

    /// R11: a tenant is suspended and resumed with its settings: every key of it is refused
    /// meanwhile, and its keys, scope and quota stay as they were.
    #[tokio::test]
    async fn a_tenant_is_suspended_and_resumed_with_its_keys() {
        let node = node("tenant-{tenant}.toml", "");
        node.store
            .put_tenant(
                "acme",
                TenantSpec {
                    max_indexes: Some(3),
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .unwrap();
        node.store
            .put_tenant("beta", TenantSpec::default(), None, None)
            .await
            .unwrap();
        let acme = node
            .store
            .create_tenant_key("acme", writer(), None)
            .await
            .unwrap();
        let beta = node
            .store
            .create_tenant_key("beta", writer(), None)
            .await
            .unwrap();
        let standing = |key: &str| {
            node.keys
                .current()
                .authenticate(key)
                .unwrap()
                .standing(chrono::Utc::now())
        };
        let disabled = |disabled: bool| TenantSpec {
            disabled: Some(disabled),
            ..Default::default()
        };

        let view = node
            .store
            .put_tenant("acme", disabled(true), None, None)
            .await
            .unwrap();
        assert!(view.disabled);
        assert_eq!(view.max_indexes, 3);
        assert_eq!(view.keys.len(), 1);
        assert!(!view.keys[0].disabled, "the key itself is not suspended");
        assert_eq!(
            standing(&acme.key),
            KeyStanding::TenantSuspended("acme".to_string())
        );
        assert_eq!(standing(&beta.key), KeyStanding::Live);
        let shown = serde_json::to_value(&view).unwrap();
        assert_eq!(shown["disabled"], true);

        let view = node
            .store
            .put_tenant("acme", disabled(false), None, None)
            .await
            .unwrap();
        assert!(!view.disabled);
        assert!(
            serde_json::to_value(&view)
                .unwrap()
                .get("disabled")
                .is_none()
        );
        assert_eq!(standing(&acme.key), KeyStanding::Live);
    }

    /// R12: a tenant's shared allowance and a key's own rates are set, shown and removed with
    /// them; a key's rate past its tenant's is the loader's to refuse, and is undone.
    #[tokio::test]
    async fn limits_are_set_shown_and_removed_for_tenants_and_keys() {
        let node = node("tenant-{tenant}.toml", "");
        let writes = |per_minute: u32| RateLimits {
            write_documents_per_minute: Some(per_minute),
            ..Default::default()
        };
        let view = node
            .store
            .put_tenant(
                "acme",
                TenantSpec {
                    limits: Some(writes(600)),
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(view.limits, Some(writes(600)));
        let minted = node
            .store
            .create_tenant_key(
                "acme",
                KeySpec {
                    limits: Some(writes(100)),
                    ..writer()
                },
                None,
            )
            .await
            .unwrap();
        let rates = || {
            node.keys
                .current()
                .rates_of(&minted.key_id)
                .expect("the key has rates")
        };
        assert_eq!(rates().key.writes.unwrap().per_minute, 100);
        assert_eq!(rates().tenant.unwrap().1.writes.unwrap().per_minute, 600);
        let view = node.store.get("acme").unwrap();
        assert_eq!(view.keys[0].limits, Some(writes(100)));

        let patch = |limits: Option<RateLimits>| KeyPatch {
            limits: Some(limits),
            ..Default::default()
        };
        let err = node
            .store
            .update_tenant_key("acme", &minted.key_id, patch(Some(writes(900))), None, None)
            .await
            .unwrap_err();
        assert!(
            matches!(&err, TenantError::Refused(reason) if reason.contains("past 600/min")),
            "{err}"
        );
        assert_eq!(rates().key.writes.unwrap().per_minute, 100);
        let view = node
            .store
            .update_tenant_key("acme", &minted.key_id, patch(None), None, None)
            .await
            .unwrap();
        assert_eq!(view.keys[0].limits, None);
        assert!(rates().key.is_empty());

        let view = node
            .store
            .put_tenant(
                "acme",
                TenantSpec {
                    limits: Some(RateLimits::default()),
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(view.limits, None);
        assert_eq!(node.keys.current().rates_of(&minted.key_id), None);
    }

    /// The file a name in `keys.d` is: another one once it has been written, whatever is in it.
    #[cfg(unix)]
    fn file_of(node: &Node, name: &str) -> u64 {
        use std::os::unix::fs::MetadataExt;
        let path = node.root.join("keys.d").join(name);
        std::fs::metadata(path).unwrap().ino()
    }

    /// A refused change is never on the disk, not until it is undone either: a node stopped
    /// there would not start again.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_change_the_loader_refuses_is_never_written() {
        // Through a symlinked folder, where the file included and the file written are two paths.
        let node = groups_node("");
        node.store
            .put_tenant("acme", TenantSpec::default(), None, None)
            .await
            .unwrap();
        let written = file_of(&node, "acme.toml");
        let past = KeySpec {
            allowed_indexes: Some(vec!["beta-docs".to_string()]),
            ..writer()
        };
        let err = node
            .store
            .create_tenant_key("acme", past, None)
            .await
            .unwrap_err();
        assert!(matches!(err, TenantError::Refused(_)), "{err}");
        assert_eq!(file_of(&node, "acme.toml"), written);

        // A delete too: of a file the main configuration names, without which it does not load.
        let config = node.root.join("cameodb.toml");
        let named = std::fs::read_to_string(&config).unwrap().replacen(
            "\"keys.d/*.toml\"",
            "\"keys.d/*.toml\", \"keys.d/acme.toml\"",
            1,
        );
        std::fs::write(&config, named).unwrap();
        node.keys.reload().unwrap();
        let err = node.store.delete_tenant("acme", None).await.unwrap_err();
        assert!(
            matches!(&err, TenantError::Refused(why) if why.contains("file not found")),
            "{err}"
        );
        assert_eq!(file_of(&node, "acme.toml"), written);

        // One it takes is written, and what a start would read is what is in force.
        let minted = node
            .store
            .create_tenant_key("acme", writer(), None)
            .await
            .unwrap();
        assert_ne!(file_of(&node, "acme.toml"), written);
        for keys in [node.keys.current(), reloader(&node.root).current()] {
            assert!(keys.authenticate(&minted.key).is_some());
        }
    }

    /// The node's file edited by hand into one it does not load is left for its editor: written
    /// over, the field nobody reads was gone without a word.
    #[tokio::test]
    async fn a_managed_file_that_does_not_load_is_not_rewritten() {
        let node = node("{tenant}.toml", "");
        node.store
            .put_tenant("acme", TenantSpec::default(), None, None)
            .await
            .unwrap();
        node.store
            .create_tenant_key("acme", writer(), None)
            .await
            .unwrap();
        let path = node.root.join("keys.d/acme.toml");
        let whole = std::fs::read_to_string(&path).unwrap();
        for (written, says) in [
            (
                whole.replacen("max_bytes = 0", "max_bites = 5", 1),
                "max_bites",
            ),
            (
                whole.replacen("role = \"writer\"", "role = \"writer\"\nroll = 1", 1),
                "roll",
            ),
            (
                whole.replacen("tenant = \"acme\"", "tenant = \"beta\"", 1),
                "beta",
            ),
        ] {
            assert_ne!(written, whole, "{says}");
            std::fs::write(&path, &written).unwrap();
            let spec = TenantSpec {
                max_indexes: Some(3),
                ..Default::default()
            };
            let err = node
                .store
                .put_tenant("acme", spec, None, None)
                .await
                .unwrap_err();
            assert!(
                matches!(&err, TenantError::Unloadable { reason, .. } if reason.contains(says)),
                "{err}"
            );
            assert_eq!(std::fs::read_to_string(&path).unwrap(), written);
        }
    }

    /// The scope a new tenant gets without a list is granted by whoever creates it, and an
    /// existing tenant's is not granted again by a change that leaves it out.
    #[tokio::test]
    async fn a_new_tenants_default_scope_is_held_to_its_makers() {
        let portal = ApiKey::generate().unwrap();
        let node = node(
            "{tenant}.toml",
            &format!(
                "[[security.api_keys]]\nkey_hash = \"{}\"\nrole = \"provisioner\"\n\
                 allowed_indexes = [\"beta-*\"]\n",
                portal.digest().to_config_value()
            ),
        );
        let caller = node.keys.current().authenticate(portal.expose()).unwrap();
        let put = |tenant| {
            node.store
                .put_tenant(tenant, TenantSpec::default(), None, Some(&caller))
        };
        let err = put("acme").await.unwrap_err();
        assert!(matches!(err, TenantError::Forbidden(_)), "{err}");
        assert!(!node.root.join("keys.d/acme.toml").exists());
        put("beta").await.unwrap();

        node.store
            .put_tenant("acme", TenantSpec::default(), None, None)
            .await
            .unwrap();
        assert_eq!(put("acme").await.unwrap().revision, Some(2));
    }

    /// The loader decides, and a change it refuses is neither on disk nor in the ring.
    #[tokio::test]
    async fn a_change_the_loader_refuses_is_not_made() {
        let node = node("{tenant}.toml", "");
        node.store
            .put_tenant("acme", TenantSpec::default(), None, None)
            .await
            .unwrap();

        // A scope overlapping acme's: refused, and beta has no file.
        let overlapping = TenantSpec {
            allowed_indexes: Some(vec!["acme-eu-*".to_string()]),
            ..Default::default()
        };
        let err = node
            .store
            .put_tenant("beta", overlapping, None, None)
            .await
            .unwrap_err();
        assert!(
            matches!(err, TenantError::Refused(ref m) if m.contains("overlaps")),
            "{err}"
        );
        assert!(!node.root.join("keys.d/beta.toml").exists());

        // A key reaching past its tenant: refused, and acme is as it was.
        let spec = KeySpec {
            allowed_indexes: Some(vec!["beta-docs".to_string()]),
            ..writer()
        };
        let err = node
            .store
            .create_tenant_key("acme", spec, None)
            .await
            .unwrap_err();
        assert!(
            matches!(err, TenantError::Refused(ref m) if m.contains("outside tenant")),
            "{err}"
        );
        let view = node.store.get("acme").unwrap();
        assert_eq!(view.revision, Some(1));
        assert!(view.keys.is_empty());
    }

    #[tokio::test]
    async fn the_operators_tenants_and_files_are_never_rewritten() {
        let node = node("{tenant}.toml", "[security.tenants.ops]\nmax_indexes = 1\n");
        let err = node
            .store
            .put_tenant("ops", TenantSpec::default(), None, None)
            .await
            .unwrap_err();
        assert!(matches!(err, TenantError::NotManaged { .. }), "{err}");

        // A file at the path that the node did not write, for a tenant that does not exist yet.
        std::fs::write(
            node.root.join("keys.d/beta.toml"),
            "# the operator's notes\n",
        )
        .unwrap();
        let err = node
            .store
            .put_tenant("beta", TenantSpec::default(), None, None)
            .await
            .unwrap_err();
        assert!(matches!(err, TenantError::ForeignFile(_)), "{err}");
        assert_eq!(
            std::fs::read_to_string(node.root.join("keys.d/beta.toml")).unwrap(),
            "# the operator's notes\n"
        );
    }

    #[tokio::test]
    async fn a_name_that_could_be_a_path_is_refused() {
        let node = node("{tenant}.toml", "");
        for name in ["../etc", "a/b", ".hidden", "", "a..b", &"x".repeat(65)] {
            let err = node
                .store
                .put_tenant(name, TenantSpec::default(), None, None)
                .await
                .unwrap_err();
            assert!(matches!(err, TenantError::InvalidName(_)), "{name}: {err}");
        }
    }

    #[tokio::test]
    async fn without_managed_files_nothing_is_managed() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("cameodb.toml");
        std::fs::write(&config, "[node]\nprofile = \"local\"\n").unwrap();
        let cli = crate::config::CliOverrides::parse([
            "--config".to_string(),
            config.to_string_lossy().to_string(),
        ])
        .unwrap();
        let security = crate::config::CameoDbConfig::load_with_cli(&cli)
            .unwrap()
            .security;
        let store = TenantStore::new(
            Arc::new(KeyReloader::new(cli, security).unwrap()),
            "n".into(),
        );
        let err = store
            .put_tenant("acme", TenantSpec::default(), None, None)
            .await
            .unwrap_err();
        assert!(matches!(err, TenantError::NotConfigured("tenant")), "{err}");
        let err = store.create_key(writer(), None).await.unwrap_err();
        assert!(matches!(err, TenantError::NotConfigured("key")), "{err}");
    }
}
