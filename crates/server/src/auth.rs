//! API key authentication: the credential model.
//!
//! One constraint shapes this whole file: **the configuration never holds a usable
//! credential.** Only a SHA-256 digest of a key is stored, and [`run_keygen`] is the only
//! code that ever sees a key. An operator who leaks a config file, a config dump, or a
//! backup of `/etc/cameodb` leaks nothing that can authenticate.
//!
//! An unsalted, unstretched SHA-256 is normally the wrong way to store a credential. It is
//! the right way here because a key is not a password: [`ApiKey::generate`] is the only
//! source of keys, every key is 256 bits of OS entropy, and [`KeyRing::authenticate`]
//! refuses anything that is not shaped like one *before* hashing it. What is hashed is the
//! 43-character body alone; the prefix is checked and stripped first. There is no guessable
//! input to protect, so a KDF would only add latency to every request. The format gate is
//! what makes that argument hold — without it, someone could paste `sha256(<passphrase>)`
//! into the config and reintroduce exactly the problem a KDF exists to solve.
//!
//! This module is the model. [`crate::authz`] is the enforcement: it holds the route table
//! and the middleware that consults a [`KeyRing`] in front of the router. Per-tool
//! authorization inside MCP and index filtering on the list endpoints are part of that
//! enforcement today — the MCP dispatcher checks each tool's capability and the index it
//! names, and the catalogue handlers filter what a scoped key may enumerate. A key's
//! `index_overrides` grant it a lesser role on a named index, never a greater one.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use base64::Engine;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tracing::{info, warn};
use zeroize::Zeroize;

/// One thing a caller is allowed to do.
///
/// Routes require capabilities, never roles. Keeping the route table role-agnostic is what
/// lets per-index overrides (`index_overrides`) subtract a capability from one key without every
/// route having to learn about roles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Capability {
    /// Search, streaming search, read index config, list indexes.
    Read,
    /// Document write, streaming ingest, bulk.
    Write,
    /// Create index, evolve schema, delete index.
    IndexAdmin,
    /// `/_admin/*` — memory, purge, workers, commit, evict-writer.
    NodeAdmin,
    /// `/_tenants/*` — create and remove tenants, mint and revoke their keys.
    KeyManage,
}

impl Capability {
    /// The name used in refusal messages and log lines.
    pub fn as_str(self) -> &'static str {
        match self {
            Capability::Read => "read",
            Capability::Write => "write",
            Capability::IndexAdmin => "index-admin",
            Capability::NodeAdmin => "node-admin",
            Capability::KeyManage => "key-manage",
        }
    }
}

/// A named bundle of capabilities.
///
/// Named roles rather than a free-form capability list per key: a key's authority has to be
/// legible at a glance in a config file and in an audit line. The roles that touch data are
/// ordered — admin, maintainer, writer, reader — each holding the next one's capabilities and
/// more. A per-index override (`index_overrides`) reaches *below* a key's role, to a lesser one
/// on the indexes it names, never between two roles or above one.
///
/// `maintainer` is the data's own administrator: it reads, writes and declares, changes and
/// drops indexes, but cannot run the node or manage keys. Every route needing `index-admin`
/// names an `{index}`, so a maintainer's scope bounds what it can drop as it bounds the rest.
///
/// `provisioner` is the one role that is not a point on that line. It holds `key-manage` and
/// nothing else — it reads and writes no data — because the service that signs tenants up and
/// mints their keys is a different authority from any key that uses them, and giving it
/// `admin` would hand it every index and `/_admin/*` besides.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// Everything, including node administration.
    Admin,
    /// Read and write documents, and declare, change and drop indexes; not node
    /// administration or key management.
    Maintainer,
    /// Read and write documents, but not index or node administration.
    Writer,
    /// Read only.
    Reader,
    /// Tenant and key management through `/_tenants/*`, and nothing else.
    Provisioner,
}

impl Role {
    /// Every role, most privileged first. Iterated wherever roles are reported, so the
    /// order a summary appears in does not depend on the order keys were configured.
    pub const ALL: [Role; 5] = [
        Role::Admin,
        Role::Maintainer,
        Role::Writer,
        Role::Reader,
        Role::Provisioner,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Role::Admin => "admin",
            Role::Maintainer => "maintainer",
            Role::Writer => "writer",
            Role::Reader => "reader",
            Role::Provisioner => "provisioner",
        }
    }

    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "admin" => Ok(Role::Admin),
            "maintainer" => Ok(Role::Maintainer),
            "writer" => Ok(Role::Writer),
            "reader" => Ok(Role::Reader),
            "provisioner" => Ok(Role::Provisioner),
            other => Err(format!(
                "unknown role '{}' (expected one of: admin, maintainer, writer, reader, provisioner)",
                other
            )),
        }
    }

    /// The capabilities this role bundles.
    pub fn capabilities(self) -> &'static [Capability] {
        match self {
            Role::Admin => &[
                Capability::Read,
                Capability::Write,
                Capability::IndexAdmin,
                Capability::NodeAdmin,
                Capability::KeyManage,
            ],
            Role::Maintainer => &[Capability::Read, Capability::Write, Capability::IndexAdmin],
            Role::Writer => &[Capability::Read, Capability::Write],
            Role::Reader => &[Capability::Read],
            Role::Provisioner => &[Capability::KeyManage],
        }
    }

    pub fn has(self, capability: Capability) -> bool {
        self.capabilities().contains(&capability)
    }
}

impl fmt::Display for Role {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Prefix every minted key carries.
///
/// It makes a leaked string recognisable as a CameoDB credential — secret scanners key off
/// prefixes like this — and it versions the format, so a future scheme can be told apart
/// from this one instead of being guessed at by length. It is not part of what is hashed:
/// [`KeyDigest`] covers the body alone, so the digest of a key does not depend on how its
/// prefix is spelled.
const KEY_PREFIX: &str = "cameo_v1_";

/// 32 bytes, base64url, unpadded.
const KEY_BODY_LEN: usize = 43;

/// Entropy per key. 256 bits is what makes the unsalted digest and the absence of any
/// lockout on failed authentication (a non-goal, deliberately) defensible.
const KEY_BYTES: usize = 32;

const BASE64: base64::engine::general_purpose::GeneralPurpose =
    base64::engine::general_purpose::URL_SAFE_NO_PAD;

/// A key in the clear.
///
/// Follows the [`crate::config::ClusterPsk`] precedent: redacted `Debug`, never serialized,
/// scrubbed on drop. Only [`run_keygen`] ever constructs one, and only long enough to print
/// it — the server never holds a key, only digests.
pub struct ApiKey(String);

impl ApiKey {
    /// Mint a key from OS entropy.
    ///
    /// `getrandom` rather than a seeded generator: this runs once per key on an operator's
    /// terminal, so there is nothing to amortise, and a key is the one place where "the
    /// entropy source is definitely the OS" is worth more than convenience.
    pub fn generate() -> Result<Self> {
        let mut bytes = [0u8; KEY_BYTES];
        getrandom::fill(&mut bytes)
            .context("failed to read entropy from the operating system for a new API key")?;
        let body = BASE64.encode(bytes);
        bytes.zeroize();
        debug_assert_eq!(body.len(), KEY_BODY_LEN);
        Ok(Self(format!("{KEY_PREFIX}{body}")))
    }

    /// The key itself. Named so that every call site reads as a deliberate decision.
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// A key a holder presents, rebuilt for a test that hands the store one already minted.
    #[cfg(test)]
    pub(crate) fn from_exposed(key: &str) -> Self {
        assert!(key_body(key).is_some(), "not a minted key's shape");
        Self(key.to_string())
    }

    pub fn digest(&self) -> KeyDigest {
        let body = key_body(&self.0).expect("a minted key has the shape it was minted with");
        KeyDigest::of_body(body)
    }
}

impl fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ApiKey(<redacted:{}>)", self.digest().key_id())
    }
}

impl Drop for ApiKey {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

/// The body of `token` when it has the exact shape [`ApiKey::generate`] produces, else `None`.
///
/// This is the gate the security argument rests on: a passphrase, a UUID, or an empty
/// string can never authenticate no matter whose digest sits in the config, so the only
/// credentials this server will ever accept are 256-bit random ones. Checked before
/// hashing, which also means a flood of junk tokens costs a length check rather than a
/// SHA-256 each. The prefix is required here even though it is not hashed: it is the format
/// and version marker, and a body under any other prefix is refused.
fn key_body(token: &str) -> Option<&str> {
    let body = token.strip_prefix(KEY_PREFIX)?;
    let shaped = body.len() == KEY_BODY_LEN
        && body
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    shaped.then_some(body)
}

const DIGEST_PREFIX: &str = "sha256:";

/// SHA-256 of a key's 43-character body, without its prefix — what the configuration stores.
///
/// Not a secret. Against 256 bits of entropy a digest is not something to work backwards
/// from, which is why it is safe to keep in a config file, print from `keygen`, and log the
/// first bytes of as a `key_id`. It is still compared in constant time: an authenticator
/// that returns early on the first differing byte is not a habit worth keeping, even where
/// the timing is unexploitable.
#[derive(Clone)]
pub struct KeyDigest([u8; 32]);

impl KeyDigest {
    fn of_body(body: &str) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(body.as_bytes());
        Self(hasher.finalize().into())
    }

    /// Parse the `sha256:<64 hex>` form used in the configuration.
    ///
    /// The algorithm prefix is required rather than inferred from the length: the day this
    /// grows a second digest, an old config must not be silently reinterpreted.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        let hex_part = trimmed.strip_prefix(DIGEST_PREFIX).ok_or_else(|| {
            format!(
                "key hash must start with '{DIGEST_PREFIX}' — mint one with `cameodb keygen`, \
                 which prints the stanza to paste"
            )
        })?;
        if hex_part.len() != 64 {
            return Err(format!(
                "key hash must be '{DIGEST_PREFIX}' followed by 64 hex characters; found {} \
                 character(s) after the prefix",
                hex_part.len()
            ));
        }
        let bytes = hex::decode(hex_part)
            .map_err(|_| format!("key hash after '{DIGEST_PREFIX}' is not hexadecimal"))?;
        let mut digest = [0u8; 32];
        digest.copy_from_slice(&bytes);
        Ok(Self(digest))
    }

    /// The `sha256:<hex>` form to paste into a config file.
    pub fn to_config_value(&self) -> String {
        format!("{DIGEST_PREFIX}{}", hex::encode(self.0))
    }

    /// Short, stable, non-secret identity for logs and audit records.
    ///
    /// Derived from the digest rather than assigned, so the same key has the same id on
    /// every node in a cluster without anything having to be distributed.
    pub fn key_id(&self) -> String {
        hex::encode(self.key_id_bytes())
    }

    /// The bytes a [`key_id`](Self::key_id) spells, to compare without formatting them.
    fn key_id_bytes(&self) -> [u8; 4] {
        [self.0[0], self.0[1], self.0[2], self.0[3]]
    }
}

impl PartialEq for KeyDigest {
    fn eq(&self, other: &Self) -> bool {
        self.0.ct_eq(&other.0).into()
    }
}

impl Eq for KeyDigest {}

impl fmt::Debug for KeyDigest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "KeyDigest({})", self.key_id())
    }
}

/// What one tenant's data may add up to on this node.
///
/// Both ceilings are `0` — unlimited — by default, for the reason every limit in this file is:
/// *a patch release must not stop a working deployment over a value nobody wrote.* An operator
/// opts into a ceiling; an upgrade changes nothing until they do.
///
/// The two bound different things and neither implies the other. `max_indexes` bounds the
/// *count*, which is what costs resident memory — an open index is a writer arena and three OS
/// threads whatever it holds. `max_bytes` bounds the *size*, which is what costs disk. A tenant
/// with one enormous index and a tenant with a thousand empty ones are both problems, and they
/// are different problems.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct TenantQuota {
    /// Most indexes this tenant may own. `0` (the default) is unlimited.
    #[serde(default)]
    pub max_indexes: usize,

    /// Most keys the tenant's own file may hold. `0` (the default) is unlimited. Every key
    /// minted through the node rewrites the tenant's file and reloads the ring, so a tenant
    /// administrator minting without end would slow both for every tenant (R9).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub max_keys: usize,

    /// Most bytes this tenant's indexes may occupy in total. `0` (the default) is unlimited.
    ///
    /// Measured from a cached reading rather than a fresh walk of every index directory, so a
    /// tenant can overshoot by up to one refresh interval's worth of ingest. That is the honest
    /// trade and it is stated in the docs: the alternative is a directory walk on the write
    /// path, which is the cost `commit_index` had removed from it earlier in this cycle.
    #[serde(default)]
    pub max_bytes: u64,

    /// The indexes every key of this tenant is bounded to: exact names, prefixes ending in `*`
    /// (`"acme-*"`), or `@group`s. A key's own `allowed_indexes` narrows within it. Omitted, the
    /// tenant is scoped to `<tenant>-*` ([`TenantQuota::scope_list`]), as one the API makes is.
    ///
    /// Not a quota, but it lives in the same `[security.tenants.<name>]` table: it is the
    /// other half of what a tenant is, and moves with a reload the same way.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_indexes: Option<Vec<String>>,

    /// Indexes outside the tenant's scope that its keys may read (R10): names, prefixes ending
    /// in `*` and `@group`s. A key reaches them with `read` at most, whatever its role, and its
    /// own `allowed_indexes` narrows them as it narrows the scope. Shares are left out of the
    /// overlap check — two tenants may read one index — and count against no quota: ownership
    /// stays where it was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_shares: Option<Vec<String>>,

    /// Suspended (R11): every key of the tenant is refused with `403` until this is cleared.
    /// Its keys, indexes and quota stay as they are, so resuming it restores what it had.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub disabled: bool,

    /// One allowance every key of the tenant shares (R12), taking the rates of
    /// `[security.limits]`: a key's own rate divides it, and a tenant cannot multiply it by
    /// minting keys. A meter it leaves out, or sets to `0`, has no shared bucket.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<crate::ratelimit::RateLimits>,
}

fn is_zero(value: &usize) -> bool {
    *value == 0
}

impl TenantQuota {
    /// The scope `tenant`'s keys are bounded to: its `allowed_indexes`, or `<tenant>-*`.
    pub fn scope_list(&self, tenant: &str) -> Vec<String> {
        self.allowed_indexes
            .clone()
            .unwrap_or_else(|| default_tenant_scope(tenant))
    }
}

/// The scope of a tenant that declares none: the indexes named after it.
pub fn default_tenant_scope(tenant: &str) -> Vec<String> {
    vec![format!("{tenant}-*")]
}

/// A tenant's scope, which its keys reach with their own role, and its read shares, which they
/// reach with `read` at most (R10).
#[derive(Debug, Clone)]
struct TenantReach {
    scope: IndexScope,
    shares: Option<IndexScope>,
    /// The tenant is suspended (R11): its keys are refused at authentication.
    disabled: bool,
    /// The tenant's shared allowance (R12).
    rates: crate::ratelimit::MeterRates,
}

/// Parse a key's `expires_at`: an RFC 3339 instant, with its offset.
pub fn parse_expiry(text: &str) -> Result<chrono::DateTime<chrono::Utc>, String> {
    chrono::DateTime::parse_from_rfc3339(text.trim())
        .map(|at| at.with_timezone(&chrono::Utc))
        .map_err(|err| {
            format!(
                "expires_at '{text}' is not an RFC 3339 time such as 2027-03-31T23:59:59Z ({err})"
            )
        })
}

/// An expiry as listings and refusals write it: UTC, to the second.
pub fn format_expiry(at: chrono::DateTime<chrono::Utc>) -> String {
    at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// Whether a key may be used now (R11). Asked once a key is recognised, by the request gate and
/// by every OAuth step that starts from a key, against the clock: nothing sweeps keys, so a key
/// expires at its instant on whichever node it reaches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyStanding {
    Live,
    /// Past its `expires_at`: answered `401`, as a credential that is no longer valid.
    Expired(chrono::DateTime<chrono::Utc>),
    /// The key's own `disabled`: answered `403`.
    Suspended,
    /// Its tenant's `disabled`: answered `403`.
    TenantSuspended(String),
}

impl KeyStanding {
    /// What a refused caller is told; `None` for a live key.
    pub fn refusal(&self) -> Option<String> {
        match self {
            Self::Live => None,
            Self::Expired(at) => Some(format!("this API key expired at {}", format_expiry(*at))),
            Self::Suspended => {
                Some("this API key is suspended; it is refused until it is resumed".to_string())
            }
            Self::TenantSuspended(tenant) => Some(format!(
                "tenant '{tenant}' is suspended; its keys are refused until it is resumed"
            )),
        }
    }
}

impl TenantReach {
    /// Everything the tenant's keys may name.
    fn reach(&self) -> IndexScope {
        match &self.shares {
            Some(shares) => self.scope.union(shares),
            None => self.scope.clone(),
        }
    }
}

/// An index scope: exact index names, prefixes written with a trailing `*`, and groups written
/// `@name`.
///
/// One type for a key's `allowed_indexes` and a tenant's, so both follow one matching rule. A
/// bare `*` is refused — omitting the field already means every index, and a second spelling of
/// "no restriction" would read as a restriction — unless a system index is named beside it: `*`
/// is every index but those, and that pair is the one way to reach both. A `*` anywhere but the end is refused too:
/// index names are routing keys, not file names, and a prefix is the one shape a tenant's
/// namespace needs.
///
/// A group is expanded when the scope is parsed, into the patterns it gathers, so the gate's
/// work per request is the same whether a scope names indexes or groups. The list as written is
/// kept for listings, which show `@bulletin` rather than its members.
#[derive(Debug, Clone, PartialEq)]
pub struct IndexScope {
    patterns: Vec<ScopePattern>,
    written: Vec<String>,
}

/// One pattern of a scope, and the group it was expanded from: what a refusal names.
#[derive(Debug, Clone, PartialEq)]
struct ScopePattern {
    pattern: IndexPattern,
    via: Option<String>,
}

impl fmt::Display for ScopePattern {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.via {
            Some(group) => write!(f, "'{}' (in @{group})", self.pattern),
            None => write!(f, "'{}'", self.pattern),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
enum IndexPattern {
    Exact(String),
    Prefix(String),
    /// `*`: every index but the system ones ([`storage::is_system_index`]).
    Every,
}

impl IndexPattern {
    /// `field` names the setting in a refusal: `allowed_indexes` or `allowed_tenants`.
    fn parse(raw: &str, field: &str) -> Result<Self, String> {
        match raw.strip_suffix('*') {
            Some("") => Err(every_alone(field)),
            Some(prefix) if prefix.contains('*') => Err(format!(
                "'{raw}': `*` is accepted only once, at the end, as a prefix"
            )),
            Some(prefix) => Ok(Self::Prefix(prefix.to_string())),
            None if raw.contains('*') => Err(format!(
                "'{raw}': `*` is accepted only at the end, as a prefix"
            )),
            None => Ok(Self::Exact(raw.to_string())),
        }
    }

    fn matches(&self, index: &str) -> bool {
        match self {
            Self::Exact(name) => name == index,
            Self::Prefix(prefix) => index.starts_with(prefix.as_str()),
            Self::Every => !storage::is_system_index(index),
        }
    }

    /// Whether every index `other` matches, this matches too.
    fn covers(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Exact(a), Self::Exact(b)) => a == b,
            (Self::Exact(_), Self::Prefix(_)) => false,
            (Self::Prefix(a), Self::Exact(b) | Self::Prefix(b)) => b.starts_with(a.as_str()),
            (Self::Every, other) => !other.is_system(),
            (_, Self::Every) => false,
        }
    }

    /// Whether some index name matches both.
    fn overlaps(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Exact(a), Self::Exact(b)) => a == b,
            (Self::Exact(name), prefix @ Self::Prefix(_))
            | (prefix @ Self::Prefix(_), Self::Exact(name)) => prefix.matches(name),
            (Self::Prefix(a), Self::Prefix(b)) => {
                a.starts_with(b.as_str()) || b.starts_with(a.as_str())
            }
            (Self::Every, other) | (other, Self::Every) => !other.is_system(),
        }
    }

    /// Why no index can have a name this matches, if none can.
    fn matches_nothing(&self) -> Option<&'static str> {
        match self {
            // `_*`, every system index, is a prefix no name could be.
            Self::Prefix(prefix) if prefix == "_" => None,
            Self::Exact(text) | Self::Prefix(text) => storage::index_name_problem(text),
            Self::Every => None,
        }
    }

    /// Whether this names system indexes, and so no other kind: no pattern reaches both.
    fn is_system(&self) -> bool {
        match self {
            Self::Exact(text) | Self::Prefix(text) => storage::is_system_index(text),
            Self::Every => false,
        }
    }
}

/// Why `*` is refused where nothing beside it says what it leaves out.
fn every_alone(field: &str) -> String {
    format!("'*' alone is not a scope; omit {field} to allow every one")
}

impl fmt::Display for IndexPattern {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Exact(name) => f.write_str(name),
            Self::Prefix(prefix) => write!(f, "{prefix}*"),
            Self::Every => f.write_str("*"),
        }
    }
}

impl IndexScope {
    /// Parse a configured `allowed_indexes`, expanding the groups it names. Entries are
    /// trimmed and blank ones dropped; a list left empty is refused, since it reads as "no
    /// restriction" and would mean "nothing permitted".
    pub fn parse(list: &[String], groups: &IndexGroups) -> Result<Self, String> {
        Self::parse_field(list, "allowed_indexes", Some(groups))
    }

    /// The same rules for another list of names: `allowed_tenants` takes exact tenant names
    /// and `prefix-*` exactly as `allowed_indexes` takes index names. `groups` is `None` for
    /// a list of anything but indexes, where `@name` is refused.
    fn parse_field(
        list: &[String],
        field: &str,
        groups: Option<&IndexGroups>,
    ) -> Result<Self, String> {
        let mut patterns = Vec::new();
        let mut written = Vec::new();
        for entry in list.iter().map(|entry| entry.trim()) {
            if entry.is_empty() {
                continue;
            }
            match (entry.strip_prefix('@'), groups) {
                (Some(_), None) => {
                    return Err(format!(
                        "{field} takes names and prefixes; '{entry}' is a group of indexes"
                    ));
                }
                (Some(group), Some(groups)) => {
                    let members = groups.get(group).ok_or_else(|| {
                        format!("{field} names group '{entry}', which no [security.groups] defines")
                    })?;
                    patterns.extend(members.iter().map(|pattern| ScopePattern {
                        pattern: pattern.clone(),
                        via: Some(group.to_string()),
                    }));
                }
                (None, Some(_)) if entry == "*" => patterns.push(ScopePattern {
                    pattern: IndexPattern::Every,
                    via: None,
                }),
                (None, _) => patterns.push(ScopePattern {
                    pattern: IndexPattern::parse(entry, field)?,
                    via: None,
                }),
            }
            written.push(entry.to_string());
        }
        let every = patterns.iter().any(|p| p.pattern == IndexPattern::Every);
        if every && !patterns.iter().any(|p| p.pattern.is_system()) {
            return Err(every_alone(field));
        }
        if patterns.is_empty() {
            return Err(format!(
                "{field} is empty, which would permit nothing at all. Remove the field to allow \
                 every one, or name them"
            ));
        }
        Ok(Self { patterns, written })
    }

    /// Check a list's shape where the groups it may name are not known, as `keygen` prints a
    /// stanza for a config it does not read: a pattern the loader would refuse is refused, and
    /// a group name is checked as a name. The loader resolves the groups.
    pub(crate) fn check_written(list: &[String]) -> Result<(), String> {
        let mut any = false;
        let entries = || list.iter().map(|entry| entry.trim());
        // A group may be what names a system index, which only the loader can tell.
        if entries().any(|entry| entry == "*")
            && !entries().any(|entry| entry.starts_with('@') || storage::is_system_index(entry))
        {
            return Err(every_alone("allowed_indexes"));
        }
        for entry in list.iter().map(|entry| entry.trim()) {
            if entry.is_empty() {
                continue;
            }
            match entry.strip_prefix('@') {
                Some(group) if !valid_group_name(group) => {
                    return Err(format!("'{entry}' is not a group name: {GROUP_NAME_RULE}"));
                }
                Some(_) => {}
                None if entry == "*" => {}
                None => {
                    IndexPattern::parse(entry, "allowed_indexes")?;
                }
            }
            any = true;
        }
        if !any {
            return Err(
                "allowed_indexes is empty, which would permit nothing at all. Remove \
                        the field to allow every one, or name them"
                    .to_string(),
            );
        }
        Ok(())
    }

    /// What no list reaches: every index but the system ones, which are reached by name alone.
    fn unlisted() -> Self {
        Self {
            patterns: vec![ScopePattern {
                pattern: IndexPattern::Every,
                via: None,
            }],
            written: vec!["*".to_string()],
        }
    }

    pub fn allows(&self, index: &str) -> bool {
        self.patterns
            .iter()
            .any(|scoped| scoped.pattern.matches(index))
    }

    /// Every index either scope allows: a tenant's scope and its read shares, as a key's own
    /// list is checked against them.
    fn union(&self, other: &Self) -> Self {
        Self {
            patterns: self
                .patterns
                .iter()
                .chain(&other.patterns)
                .cloned()
                .collect(),
            written: self.written.iter().chain(&other.written).cloned().collect(),
        }
    }

    /// The first of `inner`'s patterns this scope does not wholly contain, quoted, with the
    /// group it came through.
    fn first_outside(&self, inner: &Self) -> Option<String> {
        inner
            .patterns
            .iter()
            .find(|theirs| {
                !self
                    .patterns
                    .iter()
                    .any(|own| own.pattern.covers(&theirs.pattern))
            })
            .map(ToString::to_string)
    }

    /// A pair of patterns, one from each scope, that some index name would match both of,
    /// each quoted with the group it came through.
    fn overlap_with(&self, other: &Self) -> Option<(String, String)> {
        self.patterns.iter().find_map(|a| {
            other
                .patterns
                .iter()
                .find(|b| a.pattern.overlaps(&b.pattern))
                .map(|b| (a.to_string(), b.to_string()))
        })
    }

    /// Whether some index name matches both this scope and one of `patterns`.
    fn reaches_any(&self, patterns: &[IndexPattern]) -> bool {
        self.patterns
            .iter()
            .any(|own| patterns.iter().any(|other| own.pattern.overlaps(other)))
    }
}

impl fmt::Display for IndexScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.written.join(", "))
    }
}

/// What a group name may be: the rule for a tenant the node creates
/// ([`valid_tenant_name`]), since a group is created through the API the same way.
const GROUP_NAME_RULE: &str = "letters, digits, '.', '_' and '-', starting with a letter or \
                               digit, at most 64 characters";

pub fn valid_group_name(name: &str) -> bool {
    valid_tenant_name(name)
}

/// `[security.groups.<name>]`: indexes gathered under one name, which a scope names `@name`.
///
/// Defined beside keys and tenants, in the main file or an included one, so the gate decides
/// from the key ring alone: a group is not a label on an index's schema. Not an alias either: a
/// group is a name in a scope only, and a request names an index by its own name.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct GroupConfig {
    /// Exact index names, prefixes ending in `*`, and other groups written `@name`.
    pub indexes: Vec<String>,
}

/// Every group, each expanded to the index patterns it gathers, nested groups included.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct IndexGroups(std::collections::HashMap<String, Vec<IndexPattern>>);

impl IndexGroups {
    fn get(&self, group: &str) -> Option<&[IndexPattern]> {
        self.0.get(group).map(Vec::as_slice)
    }

    /// The patterns `group` expands to, rendered: what a listing shows as its members.
    pub fn members(&self, group: &str) -> Option<Vec<String>> {
        self.get(group)
            .map(|patterns| patterns.iter().map(ToString::to_string).collect())
    }

    /// Resolve `[security.groups]`: each group's name checked, its entries parsed, and the
    /// groups it names expanded in place. Refused: a name the API could not create, an entry no
    /// index can match, a group naming one that is not defined, a group that names itself
    /// through others, and a group with no entries.
    fn resolve(
        groups: &std::collections::HashMap<String, GroupConfig>,
        origin: &dyn Fn(&str) -> String,
    ) -> Result<Self> {
        let mut names: Vec<&String> = groups.keys().collect();
        names.sort();
        let mut done = std::collections::HashMap::new();
        for name in names {
            if !valid_group_name(name) {
                bail!(
                    "{}: '{name}' is not a group name: {GROUP_NAME_RULE}",
                    origin(name)
                );
            }
            expand_group(groups, name, &mut Vec::new(), &mut done, origin)?;
        }
        Ok(Self(done))
    }
}

/// `name`'s patterns, expanding the groups it names depth first. `stack` is the chain of groups
/// being expanded, which is how a cycle is found and named.
fn expand_group<'a>(
    groups: &'a std::collections::HashMap<String, GroupConfig>,
    name: &'a str,
    stack: &mut Vec<&'a str>,
    done: &mut std::collections::HashMap<String, Vec<IndexPattern>>,
    origin: &dyn Fn(&str) -> String,
) -> Result<Vec<IndexPattern>> {
    if let Some(patterns) = done.get(name) {
        return Ok(patterns.clone());
    }
    if let Some(at) = stack.iter().position(|open| *open == name) {
        let cycle: Vec<String> = stack[at..]
            .iter()
            .chain(std::iter::once(&name))
            .map(|group| format!("@{group}"))
            .collect();
        bail!(
            "{}: the group names itself through {}. A group gathers indexes; it cannot \
             contain itself",
            origin(stack[at]),
            cycle.join(" → ")
        );
    }
    let config = &groups[name];
    stack.push(name);
    let mut patterns: Vec<IndexPattern> = Vec::new();
    for entry in config.indexes.iter().map(|entry| entry.trim()) {
        if entry.is_empty() {
            continue;
        }
        let expanded = match entry.strip_prefix('@') {
            Some(inner) => {
                let Some((inner, _)) = groups.get_key_value(inner) else {
                    bail!(
                        "{}: names group '{entry}', which no [security.groups] defines",
                        origin(name)
                    );
                };
                expand_group(groups, inner, stack, done, origin)?
            }
            None => {
                vec![member_pattern(entry).map_err(|e| anyhow::anyhow!("{}: {e}", origin(name)))?]
            }
        };
        for pattern in expanded {
            if !patterns.contains(&pattern) {
                patterns.push(pattern);
            }
        }
    }
    stack.pop();
    if patterns.is_empty() {
        bail!(
            "{}: indexes is empty. A group gathers at least one index: name them, or remove the \
             group",
            origin(name)
        );
    }
    done.insert(name.to_string(), patterns.clone());
    Ok(patterns)
}

/// One entry of a group, or of `index_overrides`, that is not a group: an exact index name or
/// a prefix, refused when no index could match it.
fn member_pattern(entry: &str) -> Result<IndexPattern, String> {
    if entry == "*" {
        return Err(
            "'*' is every index, which a key with no allowed_indexes already reaches".to_string(),
        );
    }
    let pattern = IndexPattern::parse(entry, "indexes")?;
    if let Some(problem) = pattern.matches_nothing() {
        return Err(format!("'{entry}' can match no index ({problem})"));
    }
    Ok(pattern)
}

/// Why `name` cannot be an `index_overrides` entry with these groups, for the API to answer
/// before it writes anything; see [`override_patterns`].
pub(crate) fn check_override(name: &str, groups: &IndexGroups) -> Result<(), String> {
    override_patterns(name, groups).map(drop)
}

/// The index patterns one `index_overrides` name stands for: an exact index name, a prefix such
/// as `logs-*`, or a group such as `@audit`. A name no index can match is refused: the key
/// would keep its whole role while the file read as if it did not.
fn override_patterns(name: &str, groups: &IndexGroups) -> Result<Vec<IndexPattern>, String> {
    if let Some(group) = name.strip_prefix('@') {
        return groups.get(group).map(<[_]>::to_vec).ok_or_else(|| {
            format!("index_overrides names group '{name}', which no [security.groups] defines")
        });
    }
    member_pattern(name)
        .map(|pattern| vec![pattern])
        .map_err(|e| {
            format!(
                "index_overrides: {e}. An override takes an index name, a prefix such as 'logs-*', \
             or a group such as '@audit'"
            )
        })
}

/// The tenant quotas in force, shared between the key reloader, which swaps them, and the
/// node, which enforces them.
///
/// Only the limits live here. What each tenant has used is the node's
/// [`crate::node::TenantQuotas`] reading, and stays where it is when the limits are swapped, so a
/// reload that changes a ceiling is checked against the usage already measured rather than
/// against a node that forgot it.
#[derive(Debug, Clone, Default)]
pub struct TenantLimits(Arc<arc_swap::ArcSwap<std::collections::HashMap<String, TenantQuota>>>);

impl TenantLimits {
    pub fn new(limits: std::collections::HashMap<String, TenantQuota>) -> Self {
        Self(Arc::new(arc_swap::ArcSwap::from_pointee(limits)))
    }

    /// The limits as they stand: a consistent snapshot, cheap to take.
    pub fn load(&self) -> Arc<std::collections::HashMap<String, TenantQuota>> {
        self.0.load_full()
    }

    pub(crate) fn store(&self, limits: std::collections::HashMap<String, TenantQuota>) {
        self.0.store(Arc::new(limits));
    }
}

/// The `[provisioning]` table of a key file the node wrote for one tenant.
///
/// What tells a file the node manages from one an operator wrote: the node rewrites only a
/// file carrying it. `revision` rises by one with every change to the tenant, and with
/// `written_by` it is also what a cluster orders two versions of a tenant by.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProvisioningStamp {
    pub revision: u64,
    /// The id of the node that made the change.
    pub written_by: String,
    /// RFC 3339.
    pub written_at: String,
}

/// Where a `[security.tenants.<name>]` or `[security.groups.<name>]` table was defined.
#[derive(Debug, Clone, PartialEq)]
pub struct TenantSource {
    pub file: PathBuf,
    /// Set when the file is one the node wrote; `None` for one an operator wrote.
    pub provisioning: Option<ProvisioningStamp>,
}

/// `[security]` — authentication for the HTTP and MCP surface.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SecurityConfig {
    /// Require a key on every request that is not explicitly public (default: false).
    ///
    /// Off by default so an upgrade cannot lock an existing deployment out of its own data.
    /// Whether that default is *acceptable* is the posture system's decision, not this
    /// field's: `external` refuses it, `internal` warns, `local` accepts it.
    pub enabled: bool,

    /// Whether a write to an index that does not exist may create it (default: true).
    ///
    /// Implicit creation is what makes semi-structured input work: the first document an
    /// index sees becomes its schema. On by default so an upgrade does not start refusing
    /// writes it used to serve. Set `false` where minting indexes must be an explicit
    /// decision — a write to an index with no schema anywhere is then refused, and the index
    /// has to be created with `PUT /api/{index}/_config`, which needs the `IndexAdmin`
    /// capability. Applies to every write whoever sends it: a capability grants the write,
    /// and this decides what the write may cause.
    pub implicit_index_creation: bool,

    /// `[[security.api_keys]]` entries.
    pub api_keys: Vec<ApiKeyConfig>,

    /// `[security.tenants.<name>]` — what one tenant's indexes may add up to.
    ///
    /// Keyed by the name keys carry in [`ApiKeyConfig::tenant`]. A tenant with no entry here
    /// has no ceiling, and so does every tenant on a node whose operator has not written one:
    /// this bounds what a tenant accumulates only once someone decides what the bound is.
    #[serde(default)]
    pub tenants: std::collections::HashMap<String, TenantQuota>,

    /// Which file defined each tenant, filled by the loader: the main config file, or the
    /// included file that added it. Empty for a config with no file behind it.
    #[serde(skip)]
    pub tenant_sources: std::collections::HashMap<String, TenantSource>,

    /// `[security.groups.<name>]` — indexes gathered under one name, which a key's or a
    /// tenant's scope, and an override, names `@name`. See [`GroupConfig`].
    #[serde(default)]
    pub groups: std::collections::HashMap<String, GroupConfig>,

    /// Which file defined each group, filled by the loader as for tenants.
    #[serde(skip)]
    pub group_sources: std::collections::HashMap<String, TenantSource>,

    /// The folders `include` reads from, filled by the loader: what the key watcher watches,
    /// so a file added, changed or removed there reloads the ring.
    #[serde(skip)]
    pub include_folders: Vec<PathBuf>,

    /// The single key assembled from `--api-key-hash` and `--api-key-role`.
    ///
    /// Not part of the file format, which is why it is skipped rather than folded into
    /// `api_keys`: a container can be handed one key without mounting a config file, and an
    /// override stays distinguishable from a file entry when either is reported in an error.
    #[serde(skip)]
    pub override_key: Option<ApiKeyConfig>,

    /// `[security.limits]` — what a caller may spend on MCP tool calls.
    ///
    /// Under `[security]` rather than a section of its own because it is enforced against an
    /// authenticated identity: the thing being metered is a *key*, and a key is this
    /// section's subject. Inert by default.
    pub limits: crate::ratelimit::McpLimitsConfig,

    /// `[security.audit]` — what the node keeps about who called it.
    ///
    /// Here for the same reason as `limits`: the record it writes is *about a key*, so it
    /// belongs to the section that defines keys. Off by default.
    pub audit: crate::audit::AuditConfig,

    /// `[security.managed_files]` — where the node writes the keys it is asked to manage:
    /// keys with no tenant through `/_keys`, a tenant's file through `/_tenants`. Absent, the
    /// node writes no key file.
    #[serde(default)]
    pub managed_files: Option<ManagedFilesConfig>,

    /// `[security.oauth]` — the node as the OAuth authorization server for `/mcp`, so a client
    /// that cannot be handed a header signs in with a key instead. Off by default.
    pub oauth: crate::oauth::OAuthConfig,
}

/// `[security.managed_files]`: the folder and file names of the key files the node writes.
///
/// Configured rather than inferred from `include`, so the layout is the operator's to choose
/// and can be read in one place. The loader checks it against `include` at startup: a file
/// the node writes that no `include` reads back would hold keys that silently never load.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ManagedFilesConfig {
    /// The folder, relative to the config file's folder. Resolved to an absolute path by the
    /// loader.
    pub dir: PathBuf,
    /// The file of keys with no tenant, managed through `/_keys`: `"keys.toml"`. Absent, those
    /// routes manage nothing.
    #[serde(default)]
    pub keys: Option<String>,
    /// A tenant's file, holding `{tenant}` exactly once: `"{tenant}.toml"`,
    /// `"tenant-{tenant}.toml"`. Absent, the tenant routes manage nothing.
    #[serde(default)]
    pub tenant: Option<String>,
    /// The file of `[security.groups]` managed through `/_groups`: `"groups.toml"`. Absent,
    /// those routes change nothing.
    #[serde(default)]
    pub groups: Option<String>,
}

impl ManagedFilesConfig {
    /// The file of keys with no tenant, if one is configured.
    pub fn keys_path(&self) -> Option<PathBuf> {
        self.keys.as_ref().map(|name| self.dir.join(name))
    }

    /// The file of groups, if one is configured.
    pub fn groups_path(&self) -> Option<PathBuf> {
        self.groups.as_ref().map(|name| self.dir.join(name))
    }

    /// The file a tenant's keys are written to, if tenant files are configured. `tenant` must
    /// already have passed [`valid_tenant_name`], so it cannot carry a path.
    pub fn tenant_path(&self, tenant: &str) -> Option<PathBuf> {
        self.tenant
            .as_ref()
            .map(|name| self.dir.join(name.replace("{tenant}", tenant)))
    }
}

/// Whether `name` may be a tenant the node creates: letters, digits, `.`, `_` and `-`,
/// starting with a letter or digit, at most 64 characters.
///
/// A tenant name becomes a file name, so it may never carry a separator, a `..` or a leading
/// dot that hides the file from the loader. Tenants written by hand keep whatever names they
/// already have; this applies to the ones the node is asked to create.
pub fn valid_tenant_name(name: &str) -> bool {
    let mut chars = name.chars();
    name.len() <= 64
        && chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        && !name.contains("..")
}

impl Default for SecurityConfig {
    /// Written by hand because the derived one would set `implicit_index_creation: false`,
    /// and a default that refuses what an upgrade used to serve is the trap `enabled`'s
    /// own default exists to avoid.
    fn default() -> Self {
        Self {
            enabled: false,
            implicit_index_creation: true,
            api_keys: Vec::new(),
            tenants: std::collections::HashMap::new(),
            tenant_sources: std::collections::HashMap::new(),
            groups: std::collections::HashMap::new(),
            group_sources: std::collections::HashMap::new(),
            include_folders: Vec::new(),
            override_key: None,
            limits: crate::ratelimit::McpLimitsConfig::default(),
            audit: crate::audit::AuditConfig::default(),
            managed_files: None,
            oauth: crate::oauth::OAuthConfig::default(),
        }
    }
}

/// One `[[security.api_keys]]` entry, exactly as written.
///
/// Every field is optional so that a missing one produces this module's own error naming
/// the offending entry, rather than a serde message pointing at a line number in a file the
/// operator may not have written.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ApiKeyConfig {
    /// `sha256:<64 hex>`. Takes precedence over `key_hash_file`.
    pub key_hash: Option<String>,

    /// Path to a file holding nothing but the `sha256:<64 hex>` line.
    pub key_hash_file: Option<PathBuf>,

    /// `admin`, `writer`, or `reader`.
    pub role: Option<Role>,

    /// Audit identity — a team or service name. Not a secret and not a credential; it is
    /// what makes a `key_id` in a log line mean something to a human.
    pub label: Option<String>,

    /// Indexes this key may touch. Omitted means all of them.
    ///
    /// Honored for every role, not just readers: an ingest key for one tenant has no
    /// business writing to another tenant's index.
    pub allowed_indexes: Option<Vec<String>>,

    /// Per-index role **subtraction**: on a named index this key holds the listed role
    /// instead of its own.
    ///
    /// The case this exists for is a `writer` that must be read-only on one sensitive index
    /// while keeping write elsewhere. Written as a role rather than a capability list because
    /// a key's authority has to stay legible at a glance, and because an override that can
    /// only name an existing role cannot invent an authority the role vocabulary does not
    /// have.
    ///
    /// **Subtraction only.** An override that grants more than the key's own role is refused
    /// at load: this is a mechanism for reducing a key's reach on one index, never for
    /// widening it, and a config that reads as if it widens one is a mistake worth stopping
    /// at startup rather than honoring.
    ///
    /// ```toml
    /// role = "writer"
    /// index_overrides = { audit = "reader" }
    /// ```
    #[serde(default)]
    pub index_overrides: Option<std::collections::HashMap<String, Role>>,

    /// Which tenant's budget this key spends against.
    ///
    /// Quotas are per *tenant* rather than per key because a tenant is rarely one key: an
    /// importer, a read-only dashboard key and a rotation spare are three credentials and one
    /// customer. Metering them separately would let a tenant multiply their allowance by
    /// issuing keys, and would reset their usage every time one was rotated.
    ///
    /// Omitted means this key belongs to no tenant and spends against no budget — which is the
    /// default, and what every key on an upgraded node reads as.
    pub tenant: Option<String>,

    /// Tenants a `key-manage` key may manage: exact names, or prefixes ending in `*`
    /// (`"partner-x-*"`). Omitted means every tenant.
    ///
    /// What keeps two provisioning services — or a partner's — on one node from reaching each
    /// other's tenants. Refused on a key without `key-manage`, where it would read as a
    /// restriction and be none. Written by an operator only: the tenant API never mints a key
    /// that carries it.
    pub allowed_tenants: Option<Vec<String>>,

    /// Suspended (R11): the key is refused with `403` until this is cleared, and is otherwise
    /// unchanged — its holder keeps it, and resuming it needs no new key.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub disabled: bool,

    /// When the key stops working (R11): an RFC 3339 instant such as `2027-03-31T23:59:59Z`,
    /// checked against the clock of the node a request reaches. From that instant on the key
    /// is refused with `401`. Omitted, it works until it is revoked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,

    /// This key's own rates (R12), taking the rates of `[security.limits]`: a meter it sets
    /// replaces the node's default for this key, `0` lifting it. In a tenant that sets a rate,
    /// the key's must lie within it, and the tenant's bucket is charged too.
    ///
    /// ```toml
    /// limits = { write_documents_per_minute = 120000, write_burst = 20000 }
    /// ```
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<crate::ratelimit::RateLimits>,

    /// The included file this entry came from, set by the loader; `None` for the main file
    /// and the command-line key. Not part of the file format.
    #[serde(skip)]
    pub source: Option<PathBuf>,
}

impl SecurityConfig {
    /// The flag/environment key entry, created on first use.
    ///
    /// `--api-key-hash` and `--api-key-role` are separate overrides that have to land in one
    /// entry; this is where they meet.
    pub fn override_key_mut(&mut self) -> &mut ApiKeyConfig {
        self.override_key.get_or_insert_with(ApiKeyConfig::default)
    }

    /// What in the scopes written here can match no index: each a sentence for the log.
    ///
    /// A group's or an override's is refused, and these are only said: configurations that hold
    /// one start today, with a key that reaches nothing and nobody told.
    pub fn scopes_matching_nothing(&self) -> Vec<String> {
        let keys = self.api_keys.iter().chain(&self.override_key).map(|key| {
            let who = match key.label.as_deref().map(str::trim) {
                Some(label) if !label.is_empty() => format!("key '{label}'"),
                _ => "a key with no label".to_string(),
            };
            (who, "allowed_indexes", &key.allowed_indexes)
        });
        let tenants = self.tenants.iter().flat_map(|(tenant, quota)| {
            let who = format!("tenant '{tenant}'");
            [
                (who.clone(), "allowed_indexes", &quota.allowed_indexes),
                (who, "read_shares", &quota.read_shares),
            ]
        });
        let mut said = Vec::new();
        for (who, field, list) in keys.chain(tenants) {
            for entry in list.iter().flatten().map(|entry| entry.trim()) {
                if entry.is_empty() || entry.starts_with('@') {
                    continue;
                }
                // One that is no pattern at all is refused, with its own reason.
                if let Ok(pattern) = IndexPattern::parse(entry, field)
                    && let Some(problem) = pattern.matches_nothing()
                {
                    said.push(format!(
                        "{who}: {field} '{entry}' can match no index ({problem}), so it reaches \
                         nothing"
                    ));
                }
            }
        }
        said
    }

    /// Resolve and validate every entry into a usable key ring.
    ///
    /// The single place the `[security]` rules live — the same relationship
    /// [`crate::config::ClusterConfig::load_psk`] has to the cluster PSK, and for the same
    /// reason: a config that validates has to be one the server can actually authenticate
    /// against, which cannot be true if the format rules exist in two places.
    ///
    /// Entries are resolved even when `enabled = false`. A broken key file should be found
    /// by whoever writes it, not by whoever later flips the switch.
    pub fn load_keyring(&self) -> Result<KeyRing> {
        // Numbered within the file each entry came from, so "entry 2" is the second entry
        // in the file the message names.
        let mut per_file: std::collections::HashMap<Option<&Path>, usize> =
            std::collections::HashMap::new();
        let file_entries = self.api_keys.iter().map(move |entry| {
            let n = per_file.entry(entry.source.as_deref()).or_default();
            *n += 1;
            let origin = match &entry.source {
                Some(file) => format!("{}: [[security.api_keys]] entry {n}", file.display()),
                None => format!("[[security.api_keys]] entry {n}"),
            };
            (origin, entry)
        });
        let override_entry = self
            .override_key
            .iter()
            .map(|entry| ("--api-key-hash / CAMEODB_API_KEY_HASH".to_string(), entry));

        let groups = self.index_groups()?;
        let tenant_scopes = self.tenant_scopes(&groups)?;

        let mut resolved: Vec<Arc<KeyEntry>> = Vec::new();
        let mut origins: Vec<String> = Vec::new();
        // Each key's position in `resolved`, by its key_id.
        let mut by_key_id: std::collections::HashMap<[u8; 4], usize> =
            std::collections::HashMap::new();
        for (origin, entry) in file_entries.chain(override_entry) {
            // Name the entry the way the operator wrote it: an error that says "label
            // 'team-a'" is actionable, an error that says "index 2" sends them counting.
            let origin = match &entry.label {
                Some(label) if !label.trim().is_empty() => format!("{origin} (label '{label}')"),
                _ => origin,
            };

            let raw_hash = match (&entry.key_hash, &entry.key_hash_file) {
                (Some(hash), _) => hash.clone(),
                (None, Some(path)) => read_key_hash_file(path)
                    .with_context(|| format!("{origin}: key_hash_file is unusable"))?,
                (None, None) => bail!(
                    "{origin}: needs key_hash or key_hash_file. `cameodb keygen --role \
                     <role>` mints a key and prints both forms"
                ),
            };

            let digest =
                KeyDigest::parse(&raw_hash).map_err(|e| anyhow::anyhow!("{origin}: {e}"))?;

            let role = entry.role.ok_or_else(|| {
                anyhow::anyhow!("{origin}: needs a role (admin, writer, or reader)")
            })?;

            let allowed_indexes = entry
                .allowed_indexes
                .as_deref()
                .map(|list| IndexScope::parse(list, &groups))
                .transpose()
                .map_err(|e| anyhow::anyhow!("{origin}: {e}"))?;

            let allowed_tenants = entry
                .allowed_tenants
                .as_deref()
                .map(|list| IndexScope::parse_field(list, "allowed_tenants", None))
                .transpose()
                .map_err(|e| anyhow::anyhow!("{origin}: {e}"))?;
            if allowed_tenants.is_some() && !role.has(Capability::KeyManage) {
                bail!(
                    "{origin}: allowed_tenants bounds which tenants a key may manage, and role \
                     '{role}' manages none. Remove it, or give the key role 'provisioner'"
                );
            }

            // Per-index overrides, validated hard because a mistake here is a silent grant.
            // Each written name with the patterns it stands for: one for a name or a prefix,
            // a group's members for `@name`.
            let mut overrides: Vec<(&str, Vec<IndexPattern>, Role)> = Vec::new();
            for (index, override_role) in entry.index_overrides.iter().flatten() {
                let index = index.trim();
                if index.is_empty() {
                    bail!("{origin}: index_overrides has an entry with an empty index name");
                }
                if overrides.iter().any(|(written, ..)| *written == index) {
                    bail!("{origin}: index_overrides names '{index}' twice");
                }
                // Before the scope check below: a name no index can have would pass it as
                // text and then match nothing, leaving the key its whole role everywhere.
                let patterns = override_patterns(index, &groups)
                    .map_err(|e| anyhow::anyhow!("{origin}: {e}"))?;

                // Subtraction only. An override that holds a capability the key's own role
                // does not is an escalation, and the whole point of this mechanism is that it
                // cannot be one. Refused at startup rather than honored or silently clamped:
                // an operator who wrote it meant something, and neither of the other two
                // outcomes tells them it was impossible.
                let widened: Vec<&str> = override_role
                    .capabilities()
                    .iter()
                    .filter(|capability| !role.has(**capability))
                    .map(|capability| capability.as_str())
                    .collect();
                if !widened.is_empty() {
                    bail!(
                        "{origin}: index_overrides for '{index}' grants '{}', which holds {} \
                         that the key's own role '{}' does not. An override may only subtract \
                         from a key's authority, never add to it",
                        override_role.as_str(),
                        widened.join(" and "),
                        role.as_str()
                    );
                }

                // An override for an index the key cannot reach at all is dead config. It
                // reads as protection and provides none, which is worse than absent. One that
                // reaches some of the key's indexes protects those. The tenant's scope is
                // checked below, once the tenant is known.
                if allowed_indexes.is_none()
                    && entry.tenant.is_none()
                    && !IndexScope::unlisted().reaches_any(&patterns)
                {
                    bail!(
                        "{origin}: index_overrides names '{index}', a system index, which a key \
                         reaches only by naming it. The override protects nothing — set \
                         allowed_indexes = [\"*\", \"{index}\"] to reach it, or remove the \
                         override"
                    );
                }
                if let Some(allowed) = &allowed_indexes
                    && !allowed.reaches_any(&patterns)
                {
                    bail!(
                        "{origin}: index_overrides names '{index}', which is not in \
                         allowed_indexes. The key cannot reach that index at all, so the \
                         override protects nothing — add it to allowed_indexes, or remove it"
                    );
                }

                overrides.push((index, patterns, *override_role));
            }

            // Two entries with one digest is a config that cannot mean what it says: the
            // same key would map to two roles, decided by ordering. Two keys with one key_id
            // are two keys that revocation, `PATCH` and the audit trail, which all go by the
            // key_id, cannot tell apart.
            if let Some(&at) = by_key_id.get(&digest.key_id_bytes()) {
                let existing = &resolved[at];
                if existing.digest == digest {
                    bail!(
                        "{origin}: this key hash is already configured as '{}' (key_id {}) by \
                         {}. One key cannot hold two roles",
                        existing.label,
                        existing.key_id(),
                        origins[at]
                    );
                }
                bail!(
                    "{origin}: its key_id {} is already that of '{}', a different key, \
                     configured by {}. A key_id names one key, since revocation and the audit \
                     trail go by it: mint one of the two again",
                    existing.key_id(),
                    existing.label,
                    origins[at]
                );
            }

            let label = entry
                .label
                .as_deref()
                .map(str::trim)
                .filter(|label| !label.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| format!("key-{}", digest.key_id()));

            let tenant = match entry.tenant.as_deref().map(str::trim) {
                None => None,
                Some("") => bail!(
                    "{origin}: tenant is empty. Name the tenant, or remove the field so this \
                     key spends against no budget"
                ),
                Some(tenant) => Some(tenant.to_string()),
            };
            // A tenant administrator manages its own tenant and no other (R9): a list of
            // tenants on it would read as a reach it does not have.
            if let (Role::Provisioner, Some(tenant), Some(_)) = (role, &tenant, &allowed_tenants) {
                bail!(
                    "{origin}: a provisioner with tenant '{tenant}' administers that tenant \
                     alone, so allowed_tenants on it is refused. Remove allowed_tenants, or \
                     remove tenant to make it a provisioning service's key"
                );
            }

            // A key narrows within its tenant's scope and never reaches past it. Refused
            // rather than intersected silently: a key list naming an index the tenant cannot
            // reach is a mistake about what the key is for.
            // A tenant's read shares count as its reach here: a key may name a shared index
            // in its own list, and reads it.
            let reach = tenant
                .as_deref()
                .and_then(|tenant| tenant_scopes.get(tenant))
                .cloned();
            if let (Some(reach), Some(tenant)) = (&reach, tenant.as_deref()) {
                let scope = reach.reach();
                if let Some(outside) = allowed_indexes
                    .as_ref()
                    .and_then(|own| scope.first_outside(own))
                {
                    bail!(
                        "{origin}: allowed_indexes names {outside}, outside tenant '{tenant}''s \
                         scope and read shares ({scope}). A key narrows within its tenant's \
                         indexes, never past them"
                    );
                }
                if let Some((index, ..)) = overrides
                    .iter()
                    .find(|(_, patterns, _)| !scope.reaches_any(patterns))
                {
                    bail!(
                        "{origin}: index_overrides names '{index}', outside tenant '{tenant}''s \
                         scope and read shares ({scope}). The key cannot reach that index at \
                         all, so the override protects nothing"
                    );
                }
            }
            let rates = match &entry.limits {
                Some(limits) => limits
                    .rates()
                    .map_err(|e| anyhow::anyhow!("{origin}: {e}"))?,
                None => Default::default(),
            };
            // A key divides its tenant's allowance and never exceeds it: a rate past the
            // tenant's would read as an allowance the shared bucket does not give.
            if let (Some(reach), Some(tenant)) = (&reach, tenant.as_deref())
                && let Some(past) = rates.first_past(&reach.rates)
            {
                bail!(
                    "{origin}: limits {past}, tenant '{tenant}''s. A key's rate lies within its \
                     tenant's"
                );
            }
            let (tenant_scope, tenant_shares, tenant_disabled, tenant_rates) = match reach {
                Some(TenantReach {
                    scope,
                    shares,
                    disabled,
                    rates,
                }) => (Some(scope), shares, disabled, rates),
                None => (None, None, false, Default::default()),
            };
            let expires_at = entry
                .expires_at
                .as_deref()
                .map(parse_expiry)
                .transpose()
                .map_err(|e| anyhow::anyhow!("{origin}: {e}"))?;
            let index_overrides: Vec<(IndexPattern, Role)> = overrides
                .into_iter()
                .flat_map(|(_, patterns, role)| patterns.into_iter().map(move |p| (p, role)))
                .collect();

            by_key_id.insert(digest.key_id_bytes(), resolved.len());
            resolved.push(Arc::new(KeyEntry {
                digest,
                role,
                label,
                allowed_indexes,
                index_overrides,
                tenant,
                tenant_scope,
                tenant_shares,
                allowed_tenants,
                disabled: entry.disabled,
                expires_at,
                tenant_disabled,
                rates,
                tenant_rates,
            }));
            origins.push(origin);
        }

        let rated = resolved
            .iter()
            .filter_map(|entry| Some((entry.key_id(), entry.caller_rates()?)))
            .collect();
        Ok(KeyRing {
            enabled: self.enabled,
            entries: resolved,
            groups,
            rated,
        })
    }

    /// `[security.groups]` resolved, each named by the file that defined it in a refusal.
    fn index_groups(&self) -> Result<IndexGroups> {
        let origin = |group: &str| match self.group_sources.get(group) {
            Some(source) => format!("{}: [security.groups.{group}]", source.file.display()),
            None => format!("[security.groups.{group}]"),
        };
        IndexGroups::resolve(&self.groups, &origin)
    }

    /// Each tenant's index scope, refusing a malformed one and two that overlap.
    ///
    /// Every tenant has one: a `[security.tenants.<t>]` with no `allowed_indexes`, and a tenant
    /// a key names that has no table at all, is scoped to `<t>-*`, as a tenant made through the
    /// API is. A tenant bounding nothing would let its keys reach every other tenant's indexes.
    ///
    /// Overlap is refused because the scope is what keeps one tenant's keys off another's
    /// indexes: an index name both scopes match is an index both tenants' keys can reach. It is
    /// checked on what the groups expand to, so a group cannot carry one tenant's index into
    /// another's scope.
    fn tenant_scopes(
        &self,
        groups: &IndexGroups,
    ) -> Result<std::collections::HashMap<String, TenantReach>> {
        let origin =
            |tenant: &str| match (self.tenant_sources.get(tenant), self.tenants.get(tenant)) {
                (Some(source), _) => {
                    format!("{}: [security.tenants.{tenant}]", source.file.display())
                }
                (None, Some(_)) => format!("[security.tenants.{tenant}]"),
                (None, None) => format!("tenant '{tenant}', named by a key and given no table"),
            };

        let named_by_keys = self
            .api_keys
            .iter()
            .chain(&self.override_key)
            .filter_map(|key| key.tenant.as_deref().map(str::trim))
            .filter(|tenant| !tenant.is_empty());
        let names: std::collections::BTreeSet<&str> = self
            .tenants
            .keys()
            .map(String::as_str)
            .chain(named_by_keys)
            .collect();
        let mut scopes: Vec<(&str, IndexScope)> = Vec::new();
        for tenant in names {
            let declared = self
                .tenants
                .get(tenant)
                .and_then(|quota| quota.allowed_indexes.as_ref());
            let scope = match declared {
                Some(list) => IndexScope::parse(list, groups)
                    .map_err(|e| anyhow::anyhow!("{}: {e}", origin(tenant)))?,
                None => IndexScope::parse(&default_tenant_scope(tenant), groups).map_err(|e| {
                    anyhow::anyhow!(
                        "{}: with no allowed_indexes it is scoped to '{tenant}-*', and {e}. \
                         Give the tenant allowed_indexes",
                        origin(tenant)
                    )
                })?,
            };
            for (other, other_scope) in &scopes {
                if let Some((mine, theirs)) = scope.overlap_with(other_scope) {
                    bail!(
                        "{}: allowed_indexes {mine} overlaps tenant '{other}''s {theirs} \
                         ({}). Two tenants' keys would reach the same indexes; give each \
                         tenant a scope of its own (a tenant with no allowed_indexes is \
                         scoped to '<tenant>-*')",
                        origin(tenant),
                        origin(other)
                    );
                }
            }
            scopes.push((tenant, scope));
        }
        scopes
            .into_iter()
            .map(|(tenant, scope)| {
                let quota = self.tenants.get(tenant);
                let shares = quota
                    .and_then(|quota| quota.read_shares.as_ref())
                    .map(|list| IndexScope::parse_field(list, "read_shares", Some(groups)))
                    .transpose()
                    .map_err(|e| anyhow::anyhow!("{}: {e}", origin(tenant)))?;
                let rates = match quota.and_then(|quota| quota.limits.as_ref()) {
                    Some(limits) => limits
                        .rates()
                        .map_err(|e| anyhow::anyhow!("{}: {e}", origin(tenant)))?,
                    None => Default::default(),
                };
                let reach = TenantReach {
                    scope,
                    shares,
                    disabled: quota.is_some_and(|quota| quota.disabled),
                    rates,
                };
                Ok((tenant.to_string(), reach))
            })
            .collect()
    }
}

/// Write `contents` to a file that must not already exist, readable only by its owner.
///
/// `create_new` rather than a check-then-write: it is atomic, and it means the answer to
/// "what if the file is already there" is decided by the kernel rather than by a race. The
/// mode is set at creation, so there is no window in which the file exists with a wider one.
fn write_new_secret_file(path: &Path, contents: &str, mode: u32) -> Result<()> {
    use std::io::Write;

    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(mode);
    }
    #[cfg(not(unix))]
    let _ = mode;

    let mut file = options.open(path).map_err(|err| match err.kind() {
        std::io::ErrorKind::AlreadyExists => anyhow::anyhow!(
            "{} already exists. Refusing to overwrite it — remove it deliberately, or write \
             to a new path",
            path.display()
        ),
        _ => anyhow::anyhow!("cannot create {}: {err}", path.display()),
    })?;
    writeln!(file, "{contents}").with_context(|| format!("cannot write {}", path.display()))?;
    // The mode at creation is narrowed by the umask: a shell with `umask 077` would turn a
    // 0640 digest into 0600 and leave the service unable to read it. Set it outright.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(mode))
            .with_context(|| format!("cannot set the mode of {}", path.display()))?;
    }

    #[cfg(not(unix))]
    eprintln!(
        "⚠️  {} was created without restricting its permissions — this platform has no mode \
         to set. Restrict it yourself.",
        path.display()
    );

    Ok(())
}

/// Give a digest file the group of the directory it was written to, so the service reads it
/// without a `chgrp` by hand: `keygen` runs as root, and in `/etc/cameodb/keys` (`root:cameodb`
/// `0750`) that group is the service's. A digest is not a secret — only a writable one is a
/// risk, and the file stays writable by its owner alone. Returns what to tell the operator
/// when the group could not be given; an unprivileged caller may not belong to it.
#[cfg(unix)]
fn share_with_directory_group(path: &Path) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    let dir = path.parent().filter(|p| !p.as_os_str().is_empty())?;
    let dir_gid = std::fs::metadata(dir).ok()?.gid();
    if std::fs::metadata(path).ok()?.gid() == dir_gid {
        return None;
    }
    std::os::unix::fs::chown(path, None, Some(dir_gid))
        .err()
        .map(|err| {
            format!(
                "could not give {} the group of {} (gid {dir_gid}): {err}. chgrp it to the \
                 group the service runs as, or the node cannot read it",
                path.display(),
                dir.display()
            )
        })
}

/// Read a `key_hash_file`, warning if anyone but the owner can write it.
///
/// Deliberately *not* the same rule as [`crate::config::ClusterConfig::load_psk`] applies to
/// `psk_file`, which warns when the file is merely readable. A digest is not a secret, so a
/// readable hash file is not a leak — but a *writable* one is a way to install your own key
/// and grant yourself a role, which is worse than either. Warn rather than refuse, for the
/// same reason the PSK check does: refusing over a permission bit would strand deployments
/// whose secrets are managed by an orchestrator.
fn read_key_hash_file(path: &Path) -> Result<String> {
    if !path.exists() {
        bail!("file not found: {}", path.display());
    }
    warn_if_key_hash_file_is_writable_by_others(path);
    let contents = std::fs::read_to_string(path).map_err(|err| {
        if err.kind() == std::io::ErrorKind::PermissionDenied {
            anyhow::anyhow!(
                "failed to read {}: {err}. The user the node runs as has to be able to read it: \
                 `chgrp <service group> {0} && chmod 640 {0}`",
                path.display()
            )
        } else {
            anyhow::anyhow!("failed to read {}: {err}", path.display())
        }
    })?;
    let hash = contents.trim();
    if hash.is_empty() {
        bail!("file is empty: {}", path.display());
    }
    if hash.lines().count() > 1 {
        bail!(
            "file holds {} lines: {}. A key_hash_file contains one hash and nothing else — \
             one file per key",
            hash.lines().count(),
            path.display()
        );
    }
    Ok(hash.to_string())
}

#[cfg(unix)]
fn warn_if_key_hash_file_is_writable_by_others(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Ok(meta) = std::fs::metadata(path) {
        let mode = meta.permissions().mode();
        if mode & 0o022 != 0 {
            warn!(
                path = %path.display(),
                mode = format!("{:o}", mode & 0o777),
                "key_hash_file is writable by group or others; anyone who can write it can \
                 grant themselves this key's role. chmod 644 it or tighter"
            );
        }
    }
}

#[cfg(not(unix))]
fn warn_if_key_hash_file_is_writable_by_others(_path: &Path) {}

/// One resolved, usable key: what a request will be authenticated against.
#[derive(Debug)]
pub struct KeyEntry {
    digest: KeyDigest,
    role: Role,
    label: String,
    /// The key's own scope; see [`ApiKeyConfig::allowed_indexes`].
    allowed_indexes: Option<IndexScope>,
    /// Per-index role subtraction; see [`ApiKeyConfig::index_overrides`]: each name, prefix
    /// and group member with the role it subtracts to. Empty for the overwhelming majority of
    /// keys, so the scan below is skipped entirely for them, and a few entries for the rest.
    index_overrides: Vec<(IndexPattern, Role)>,
    /// The tenant whose quota this key spends; see [`ApiKeyConfig::tenant`].
    tenant: Option<String>,
    /// The scope of that tenant, which bounds this key whatever its own list says; see
    /// [`TenantQuota::allowed_indexes`].
    tenant_scope: Option<IndexScope>,
    /// That tenant's read shares: indexes past its scope this key reads and never changes;
    /// see [`TenantQuota::read_shares`].
    tenant_shares: Option<IndexScope>,
    /// Tenants this key may manage; see [`ApiKeyConfig::allowed_tenants`].
    allowed_tenants: Option<IndexScope>,
    /// The key is suspended; see [`ApiKeyConfig::disabled`].
    disabled: bool,
    /// When the key stops working; see [`ApiKeyConfig::expires_at`].
    expires_at: Option<chrono::DateTime<chrono::Utc>>,
    /// Its tenant is suspended; see [`TenantQuota::disabled`].
    tenant_disabled: bool,
    /// Its own rates; see [`ApiKeyConfig::limits`].
    rates: crate::ratelimit::MeterRates,
    /// Its tenant's shared allowance; see [`TenantQuota::limits`].
    tenant_rates: crate::ratelimit::MeterRates,
}

impl KeyEntry {
    pub fn key_id(&self) -> String {
        self.digest.key_id()
    }

    /// The whole digest: what an OAuth grant is bound to, where the 32-bit `key_id` would not
    /// be enough to tell two keys apart.
    pub fn digest(&self) -> &KeyDigest {
        &self.digest
    }

    pub fn label(&self) -> &str {
        &self.label
    }

    pub fn role(&self) -> Role {
        self.role
    }

    pub fn has(&self, capability: Capability) -> bool {
        self.role.has(capability)
    }

    /// Whether the key is suspended by its own `disabled`; its tenant's is
    /// [`KeyEntry::standing`]'s to say.
    pub fn disabled(&self) -> bool {
        self.disabled
    }

    pub fn expires_at(&self) -> Option<chrono::DateTime<chrono::Utc>> {
        self.expires_at
    }

    /// What the rate limiter charges this key's requests against (R12): its own rates, and
    /// its tenant's shared allowance. `None` when neither sets one, so the node's defaults
    /// apply with nothing to look up.
    pub fn caller_rates(&self) -> Option<crate::ratelimit::CallerRates> {
        let tenant = self
            .tenant
            .as_ref()
            .filter(|_| !self.tenant_rates.is_empty())
            .map(|tenant| (tenant.clone(), self.tenant_rates));
        (!self.rates.is_empty() || tenant.is_some()).then_some(crate::ratelimit::CallerRates {
            key: self.rates,
            tenant,
        })
    }

    /// The key's own rates, as set; empty when it uses the node's defaults.
    pub fn rates(&self) -> crate::ratelimit::MeterRates {
        self.rates
    }

    /// Whether the key may be used at `now` (R11). Expiry first: a key past it stays refused
    /// whatever is resumed, so that is the state worth naming.
    pub fn standing(&self, now: chrono::DateTime<chrono::Utc>) -> KeyStanding {
        if let Some(at) = self.expires_at
            && now >= at
        {
            return KeyStanding::Expired(at);
        }
        if self.disabled {
            return KeyStanding::Suspended;
        }
        if self.tenant_disabled
            && let Some(tenant) = &self.tenant
        {
            return KeyStanding::TenantSuspended(tenant.clone());
        }
        KeyStanding::Live
    }

    /// Whether this key holds `capability` **on `index`**.
    ///
    /// This is the question every index-naming route must ask, and [`KeyEntry::has`] is the
    /// question everything else asks. Asking `has` where an index is in play is the bug this
    /// method exists to prevent: it answers about the key's own role and cannot see a
    /// subtraction, so a `writer` restricted to read-only on one index would still write to it.
    ///
    /// Scope is a separate question — [`KeyEntry::allows_index`] — and is checked alongside
    /// this one rather than folded into it, so the two refusals stay distinguishable to the
    /// caller and in the log.
    ///
    /// Where several overrides match `index` — a name and a prefix, two groups — every one of
    /// them must hold `capability`. Overrides only subtract, so the most restrictive wins.
    pub fn has_on(&self, capability: Capability, index: &str) -> bool {
        // A tenant's read share gives `read` and nothing more, whatever the key's role.
        if capability != Capability::Read && self.shared_only(index) {
            return false;
        }
        let mut matched = self
            .index_overrides
            .iter()
            .filter(|(pattern, _)| pattern.matches(index))
            .peekable();
        if matched.peek().is_none() {
            return self.role.has(capability);
        }
        matched.all(|(_, role)| role.has(capability))
    }

    /// The tenant this key spends against, if it was given one.
    pub fn tenant(&self) -> Option<&str> {
        self.tenant.as_deref()
    }

    /// The role this key holds on `index`, which is its own unless an override subtracts: of
    /// several matching overrides, the one holding the fewest capabilities. For a refusal to
    /// name; [`Self::has_on`] decides.
    pub fn role_on(&self, index: &str) -> Role {
        let role = self
            .index_overrides
            .iter()
            .filter(|(pattern, _)| pattern.matches(index))
            .map(|(_, role)| *role)
            .min_by_key(|role| role.capabilities().len())
            .unwrap_or(self.role);
        if self.shared_only(index) && role.has(Capability::Read) {
            Role::Reader
        } else {
            role
        }
    }

    /// True when this key reaches `index` through its tenant's read shares alone, not its
    /// tenant's scope: it may read the index and change nothing (R10).
    pub fn shared_only(&self, index: &str) -> bool {
        match (&self.tenant_scope, &self.tenant_shares) {
            (Some(scope), Some(shares)) => !scope.allows(index) && shares.allows(index),
            _ => false,
        }
    }

    /// True when this key is restricted to a set of indexes, by its own list or its tenant's.
    pub fn is_index_scoped(&self) -> bool {
        self.allowed_indexes.is_some() || self.tenant_scope.is_some()
    }

    /// Whether this key may touch `index`.
    ///
    /// `index` is the raw path segment, not percent-decoded. A scoped key therefore has to
    /// name indexes that need no encoding — and an encoded request for one of them is
    /// refused rather than allowed, which is the direction to fail in. Decoding here instead
    /// would mean comparing against a different string than the router hands the handler.
    ///
    /// A system index is reached only where the key's list or its tenant's names it, so not by a
    /// key with neither.
    pub fn allows_index(&self, index: &str) -> bool {
        if !self.is_index_scoped() {
            return IndexScope::unlisted().allows(index);
        }
        self.allowed_indexes
            .as_ref()
            .is_none_or(|own| own.allows(index))
            && self.tenant_allows(index)
    }

    /// Whether this key's tenant reaches `index`, by its scope or its read shares. A key with
    /// no tenant is bounded by its own list alone.
    fn tenant_allows(&self, index: &str) -> bool {
        match &self.tenant_scope {
            None => true,
            Some(scope) => {
                scope.allows(index)
                    || self
                        .tenant_shares
                        .as_ref()
                        .is_some_and(|shares| shares.allows(index))
            }
        }
    }

    /// The tenant's scope and its read shares together, for checking what this key grants.
    fn tenant_reach(&self) -> Option<IndexScope> {
        match (&self.tenant_scope, &self.tenant_shares) {
            (Some(scope), Some(shares)) => Some(scope.union(shares)),
            (scope, _) => scope.clone(),
        }
    }

    /// Whether this key may manage `tenant`. Only meaningful with `key-manage`; the tenant
    /// routes check the capability first. A tenant administrator manages its own alone.
    pub fn allows_tenant(&self, tenant: &str) -> bool {
        if let Some(own) = self.administers() {
            return own == tenant;
        }
        self.allowed_tenants
            .as_ref()
            .is_none_or(|scope| scope.allows(tenant))
    }

    /// The tenant this key administers, when it is a tenant administrator: a `provisioner`
    /// that carries `tenant` (R9). It mints, re-scopes and revokes that tenant's keys, and
    /// changes nothing the provisioning service decides: the tenant's settings, which indexes
    /// it owns, groups, keys with no tenant.
    pub fn administers(&self) -> Option<&str> {
        match self.role {
            Role::Provisioner => self.tenant.as_deref(),
            _ => None,
        }
    }

    /// The instant this key expires, when it is a tenant administrator that does and a key
    /// expiring at `expires_at` (`None` is never) would outlast it. It makes no such
    /// administrator: with one to carry on as, its own expiry would bound nothing.
    pub fn outlasted_by(
        &self,
        expires_at: Option<chrono::DateTime<chrono::Utc>>,
    ) -> Option<chrono::DateTime<chrono::Utc>> {
        self.administers()?;
        self.expires_at
            .filter(|own| expires_at.is_none_or(|at| at > *own))
    }

    /// What of `grant` lies outside this key's own scope, when this key — a provisioner —
    /// would hand `grant` to another key, a tenant or a group. `None` is no list: every index.
    /// A key with no scope may grant anything but a system index, which it does not reach; a list that does not parse is the store's to
    /// refuse, with its own reason. The groups `grant` names are expanded with `groups`, so a
    /// group reaching past this key's scope is outside it.
    ///
    /// `tenant` is the one whose keys receive the grant, `None` when others may. This key's
    /// tenant reaches its read shares only to read them, and so do the tenant's keys, whatever
    /// their role; any other key would hold what it is given with its whole role. So the shares
    /// count as this key's to give within its own tenant alone.
    pub fn grant_outside(
        &self,
        grant: Option<&[String]>,
        groups: &IndexGroups,
        tenant: Option<&str>,
    ) -> Option<String> {
        let grant = match grant {
            None => IndexScope::unlisted(),
            Some(list) => IndexScope::parse(list, groups).ok()?,
        };
        if !self.is_index_scoped() {
            return IndexScope::unlisted().first_outside(&grant);
        }
        let of_tenant = if tenant.is_some() && tenant == self.tenant.as_deref() {
            self.tenant_reach()
        } else {
            self.tenant_scope.clone()
        };
        [self.allowed_indexes.clone(), of_tenant]
            .into_iter()
            .flatten()
            .find_map(|own| own.first_outside(&grant))
            .map(|outside| match outside.as_str() {
                "'*'" => "every index".to_string(),
                _ => outside,
            })
    }

    /// True when this key may manage only some tenants: by `allowed_tenants`, or as a tenant
    /// administrator.
    pub fn is_tenant_scoped(&self) -> bool {
        self.allowed_tenants.is_some() || self.administers().is_some()
    }

    /// This key's index scope, rendered for a log line.
    pub fn scope_summary(&self) -> String {
        match (&self.allowed_indexes, &self.tenant_scope) {
            (None, None) => "all indexes".to_string(),
            (Some(own), None) => own.to_string(),
            (None, Some(tenant)) => match &self.tenant_shares {
                Some(shares) => format!("{tenant} (tenant), read shares {shares}"),
                None => format!("{tenant} (tenant)"),
            },
            (Some(own), Some(tenant)) => format!("{own} (within tenant {tenant})"),
        }
    }
}

/// Every key this node will accept.
///
/// `Debug` is derived and safe to print: a [`KeyEntry`] holds only a digest, and
/// [`KeyDigest`]'s own `Debug` shows nothing but the `key_id`.
#[derive(Debug)]
pub struct KeyRing {
    enabled: bool,
    /// Behind `Arc` so an authenticated request can carry its identity as a cheap clone
    /// through the middleware, the handlers, and eventually an audit record, without the
    /// key ring having to be borrowed for the life of the request.
    entries: Vec<Arc<KeyEntry>>,
    /// The groups the entries' scopes were expanded with: what the API checks a list it is
    /// about to write against, as the next load will.
    groups: IndexGroups,
    /// By `key_id`, what the rate limiter charges each key that has rates of its own or a
    /// tenant's (R12). Empty on a node that sets none, so the limiter's lookup costs a miss.
    rated: std::collections::HashMap<String, crate::ratelimit::CallerRates>,
}

impl KeyRing {
    /// What the rate limiter charges `key_id`'s requests against beyond the node's defaults.
    pub fn rates_of(&self, key_id: &str) -> Option<crate::ratelimit::CallerRates> {
        self.rated.get(key_id).cloned()
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    pub fn groups(&self) -> &IndexGroups {
        &self.groups
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn entries(&self) -> &[Arc<KeyEntry>] {
        &self.entries
    }

    /// True when at least one key holds `capability`, i.e. someone can actually use it.
    pub fn holds(&self, capability: Capability) -> bool {
        self.entries.iter().any(|entry| entry.has(capability))
    }

    /// True when a key that holds `capability` would be accepted at `now`: neither expired nor
    /// suspended, itself or by its tenant.
    fn usable(&self, capability: Capability, now: chrono::DateTime<chrono::Utc>) -> bool {
        self.entries
            .iter()
            .any(|entry| entry.has(capability) && entry.standing(now) == KeyStanding::Live)
    }

    /// `3 keys (1 admin, 2 reader)` — for the posture matrix and the startup banner.
    pub fn summary(&self) -> String {
        let counts: Vec<String> = Role::ALL
            .iter()
            .filter_map(|role| {
                let n = self.entries.iter().filter(|e| e.role == *role).count();
                (n > 0).then(|| format!("{n} {role}"))
            })
            .collect();
        match self.entries.len() {
            0 => "no keys".to_string(),
            1 => format!("1 key ({})", counts.join(", ")),
            n => format!("{n} keys ({})", counts.join(", ")),
        }
    }

    /// Resolve a presented token to the key that minted it, or `None`.
    ///
    /// Two properties matter here. The shape check runs first, so nothing but a
    /// [`ApiKey::generate`]-shaped token is ever hashed. And the loop does not exit early,
    /// so how long a rejection takes does not depend on which key nearly matched.
    pub fn authenticate(&self, presented: &str) -> Option<Arc<KeyEntry>> {
        let body = key_body(presented.trim())?;
        let digest = KeyDigest::of_body(body);
        let mut matched: Option<&Arc<KeyEntry>> = None;
        for entry in &self.entries {
            if entry.digest == digest && matched.is_none() {
                matched = Some(entry);
            }
        }
        matched.cloned()
    }

    /// The key with this digest, if the ring still holds it — how an OAuth token finds the key
    /// it was minted from. Every entry is compared, as in [`Self::authenticate`].
    pub fn by_digest(&self, digest: &KeyDigest) -> Option<Arc<KeyEntry>> {
        let mut matched: Option<&Arc<KeyEntry>> = None;
        for entry in &self.entries {
            if entry.digest == *digest && matched.is_none() {
                matched = Some(entry);
            }
        }
        matched.cloned()
    }
}

/// A `[security]` read, checked and not in force yet: [`Self::adopt`] puts it in force.
///
/// Holds the reloader's turn, so nothing read earlier is put in force after it.
pub struct PreparedKeys<'a> {
    keys: &'a KeyReloader,
    security: SecurityConfig,
    ring: KeyRing,
    _turn: std::sync::MutexGuard<'a, ()>,
}

/// The live key ring, and what re-resolving it takes.
///
/// One type rather than a swap cell for the gate plus reload inputs somewhere else, because
/// neither half is useful alone: the cell is what a reload swaps, and the inputs are what it
/// swaps in. `POST /_admin/keys/reload` and SIGHUP both land on [`Self::reload`].
pub struct KeyReloader {
    /// Read per request by the gate; written only by [`Self::reload`]. `ArcSwap` rather than
    /// a `RwLock` because the read side is the hot one: a request takes a snapshot and never
    /// waits on a reload in progress, and a reload never waits on a request.
    ring: arc_swap::ArcSwap<KeyRing>,
    /// The overrides startup parsed, re-applied on every reload — which is how an
    /// `--api-key-hash`/`CAMEODB_API_KEY_HASH` key survives the file being re-read.
    cli: crate::config::CliOverrides,
    /// The file startup read, resolved once at boot and pinned. See
    /// [`crate::config::CameoDbConfig::resolve_config_path`] for why the implicit search
    /// list is never re-walked.
    source: Option<PathBuf>,
    /// The `[security]` section as it stood at startup, so a reload can report the fields it
    /// cannot move — `limits`, `audit` and `implicit_index_creation` are bound into the
    /// node, the rate limiter and the audit sink before any request is served.
    startup: SecurityConfig,
    /// The tenant quotas, swapped by every reload; the node holds the same handle.
    tenant_limits: TenantLimits,
    /// The include folders as of the last successful load, for the key watcher.
    include_folders: arc_swap::ArcSwap<Vec<PathBuf>>,
    /// `[security]` as of the last successful load: the tenant files layout and where each
    /// tenant was defined, which the tenant store decides by.
    loaded: arc_swap::ArcSwap<SecurityConfig>,
    /// Held by a reload from before it reads the files until it has swapped in what it read.
    /// The watcher, a signal, `/_admin/keys/reload` and every key written through the node
    /// reload on their own: overlapping, the one that read first could swap last, and leave a
    /// key just revoked in force until something else changed.
    reloading: std::sync::Mutex<()>,
}

impl KeyReloader {
    /// Build the handle startup authenticates against.
    ///
    /// `security` is the already-resolved `[security]` section; `load_keyring` cannot fail
    /// for a node that passed `validate()`, and a failure here propagates the same way
    /// startup's does.
    pub fn new(cli: crate::config::CliOverrides, security: SecurityConfig) -> Result<Self> {
        let source = crate::config::CameoDbConfig::resolve_config_path(cli.config_path.as_deref());
        let ring = security.load_keyring()?;
        Ok(Self {
            ring: arc_swap::ArcSwap::from_pointee(ring),
            cli,
            source,
            tenant_limits: TenantLimits::new(security.tenants.clone()),
            include_folders: arc_swap::ArcSwap::from_pointee(security.include_folders.clone()),
            loaded: arc_swap::ArcSwap::from_pointee(security.clone()),
            reloading: std::sync::Mutex::new(()),
            startup: security,
        })
    }

    /// `[security]` as of the last successful load.
    pub fn security(&self) -> Arc<SecurityConfig> {
        self.loaded.load_full()
    }

    /// The folders the config's `include` reads from, as of the last successful load.
    pub fn include_folders(&self) -> Arc<Vec<PathBuf>> {
        self.include_folders.load_full()
    }

    /// The tenant quotas this reloader swaps, for the node to enforce.
    pub fn tenant_limits(&self) -> TenantLimits {
        self.tenant_limits.clone()
    }

    /// The ring to decide a request against: a consistent snapshot, cheap to take.
    pub fn current(&self) -> Arc<KeyRing> {
        self.ring.load_full()
    }

    /// Re-resolve the configuration and swap the ring.
    ///
    /// Everything startup validates is re-validated — the same file, the same overrides, the
    /// same [`crate::config::CameoDbConfig::validate`] — so a config this node would refuse
    /// to boot with is refused here, with the previous ring still deciding requests. The one
    /// refusal startup cannot know about: a new ring that is `enabled` but grants
    /// `node-admin` to nobody. This endpoint and SIGHUP are the only ways back, and both
    /// need that capability — a reload that removed the last admin key could never be undone
    /// short of a restart. One that suspends or expires the last admin key still usable is the
    /// same removal, and refused too; an admin key that had already run out is not held
    /// against a reload that changes something else.
    ///
    /// One at a time: when this returns, what is in force is what the files held after it was
    /// called, or later.
    pub fn reload(&self) -> Result<KeyReloadReport> {
        Ok(self.prepare(None)?.adopt())
    }

    /// Read and check what [`Self::reload`] would put in force, without doing so.
    ///
    /// With `planned`, as it will be once that file is written or deleted. A change to a key file
    /// is checked so before the disk is touched, and then written and adopted: checked after, a
    /// node stopped in between was left with a file it does not start with.
    pub fn prepare(
        &self,
        planned: Option<crate::config::PlannedFile<'_>>,
    ) -> Result<PreparedKeys<'_>> {
        // Nothing is left half done by a panic here: each value is swapped in whole.
        let turn = self
            .reloading
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let security =
            crate::config::CameoDbConfig::reload(&self.cli, self.source.as_deref(), planned)
                .context("key reload refused — the previous key ring is still in effect")?
                .security;
        let ring = security
            .load_keyring()
            .context("key reload refused — the previous key ring is still in effect")?;

        if ring.enabled() && !ring.holds(Capability::NodeAdmin) {
            bail!(
                "key reload refused: the new configuration grants node-admin to no key, which \
                 would leave /_admin/* unreachable until a restart. Add an admin key and \
                 reload again; the previous key ring is still in effect"
            );
        }
        let now = chrono::Utc::now();
        let current = self.current();
        if ring.enabled()
            && !ring.usable(Capability::NodeAdmin, now)
            && (!current.enabled() || current.usable(Capability::NodeAdmin, now))
        {
            bail!(
                "key reload refused: every key that holds node-admin would be suspended or \
                 expired, which would leave /_admin/* unreachable until a restart. Keep one \
                 admin key usable and reload again; the previous key ring is still in effect"
            );
        }
        Ok(PreparedKeys {
            keys: self,
            security,
            ring,
            _turn: turn,
        })
    }

    /// Put what [`Self::prepare`] read in force.
    fn adopt(&self, security: SecurityConfig, ring: KeyRing) -> KeyReloadReport {
        // What the swap does not move. These are bound into the node, the rate limiter and
        // the audit sink at startup, so a changed value in the file changes nothing until a
        // restart — reported rather than left to surprise whoever changed it.
        let mut not_applied = Vec::new();
        if security.implicit_index_creation != self.startup.implicit_index_creation {
            not_applied.push("security.implicit_index_creation");
        }
        if security.limits != self.startup.limits {
            not_applied.push("security.limits");
        }
        if security.audit != self.startup.audit {
            not_applied.push("security.audit");
        }
        if security.oauth != self.startup.oauth {
            not_applied.push("security.oauth");
        }

        // The quotas before the ring, so a key of a new tenant is never accepted before the
        // tenant's ceiling is in force.
        self.loaded.store(Arc::new(security.clone()));
        let tenants_changed = *self.tenant_limits.load() != security.tenants;
        let tenant_count = security.tenants.len();
        self.tenant_limits.store(security.tenants);
        self.include_folders
            .store(Arc::new(security.include_folders));

        let was_enabled = self.ring.load().enabled();
        self.ring.store(Arc::new(ring));
        let ring = self.ring.load_full();

        // The same per-key line startup logs, so a reload is as auditable in the log as a
        // boot is.
        for entry in ring.entries() {
            info!(
                key_id = %entry.key_id(),
                label = %entry.label(),
                role = %entry.role(),
                indexes = %entry.scope_summary(),
                "🔑 API key loaded by reload"
            );
        }
        if tenants_changed {
            info!(tenants = tenant_count, "Tenant quotas loaded by reload");
        }
        if ring.enabled() != was_enabled {
            warn!(
                enabled = ring.enabled(),
                "key reload changed whether requests are authenticated"
            );
        }
        if !not_applied.is_empty() {
            warn!(
                fields = ?not_applied,
                "key reload: [security] settings bound at startup changed on disk; they still \
                 run with their old values until a restart"
            );
        }

        KeyReloadReport {
            enabled: ring.enabled(),
            source: self.source.clone(),
            keys: ring
                .entries()
                .iter()
                .map(|entry| ReloadedKey {
                    key_id: entry.key_id(),
                    label: entry.label().to_string(),
                    role: entry.role().as_str(),
                    indexes: entry.scope_summary(),
                })
                .collect(),
            summary: ring.summary(),
            not_applied,
        }
    }

    /// A handle over a ready-made ring, for tests that have no config file to reload from.
    /// Calling `reload` on it resolves environment and flags over defaults — what a node
    /// that booted without a file would adopt.
    #[cfg(test)]
    pub fn for_test(ring: KeyRing) -> Arc<Self> {
        Arc::new(Self {
            ring: arc_swap::ArcSwap::from_pointee(ring),
            cli: crate::config::CliOverrides::default(),
            source: None,
            startup: SecurityConfig::default(),
            tenant_limits: TenantLimits::default(),
            include_folders: arc_swap::ArcSwap::from_pointee(Vec::new()),
            loaded: arc_swap::ArcSwap::from_pointee(SecurityConfig::default()),
            reloading: std::sync::Mutex::new(()),
        })
    }

    /// Swap the ring without re-resolving anything — the test hook `for_test` answers to.
    #[cfg(test)]
    pub fn swap_for_test(&self, ring: KeyRing) {
        self.ring.store(Arc::new(ring));
    }
}

impl PreparedKeys<'_> {
    /// Decide requests by it from here on.
    pub fn adopt(self) -> KeyReloadReport {
        self.keys.adopt(self.security, self.ring)
    }
}

/// What a key reload did — the body `POST /_admin/keys/reload` answers with.
#[derive(Debug, Serialize)]
pub struct KeyReloadReport {
    /// `security.enabled` as now enforced.
    pub enabled: bool,
    /// The file the ring was re-resolved from; `null` on a node configured by environment
    /// and flags alone.
    pub source: Option<PathBuf>,
    /// Every key now accepted — the same facts the startup banner logs.
    pub keys: Vec<ReloadedKey>,
    /// `3 keys (1 admin, 2 reader)`.
    pub summary: String,
    /// `[security]` fields the file changed but the running node did not adopt: they are
    /// bound at startup and take effect on restart.
    pub not_applied: Vec<&'static str>,
}

/// One accepted key, as the reload report renders it.
#[derive(Debug, Serialize)]
pub struct ReloadedKey {
    pub key_id: String,
    pub label: String,
    pub role: &'static str,
    /// `all indexes` or the allow-list, exactly as the startup banner renders it.
    pub indexes: String,
}

/// `cameodb keygen` — mint a key, print it once, print the configuration that accepts it.
///
/// The key goes to stdout and everything else to stderr, so `cameodb keygen --role reader >
/// key.txt` captures exactly the key and nothing to strip.
pub fn run_keygen<I>(args: I) -> Result<()>
where
    I: IntoIterator<Item = String>,
{
    const USAGE: &str = "\
cameodb keygen — mint an API key

Usage:
  cameodb keygen --role <admin|maintainer|writer|reader|provisioner> [--label <NAME>]
                 [--allowed-indexes <A,B>]
                 [--key-out <PATH>] [--hash-out <PATH>]
  cameodb keygen --oauth-secret-out <PATH>

Options:
  --role <ROLE>             admin (everything), maintainer (read, write, and declare, change
                            and drop indexes), writer (read and write), reader (read only),
                            provisioner (tenants and their keys through /_tenants, no data)
  --label <NAME>            Audit identity for logs — a team or service name, not a secret
  --allowed-indexes <A,B>   Restrict this key to these indexes (default: every index)
  --key-out <PATH>          Write the key to PATH (mode 0600) instead of stdout.
                            For `client --api-key-file`.
  --hash-out <PATH>         Write the digest to PATH, for `key_hash_file`: mode 0640, in the
                            group of its directory, so a service in that group reads it.
  --oauth-secret-out <PATH> Write a new signing secret for [security.oauth] to PATH instead of
                            minting a key: mode 0640, in the group of its directory. Copy
                            the same file to every node.
  -h, --help                Show this message

Without --key-out the key is printed to stdout and everything else to stderr, so redirecting
stdout captures just the key. Either way it is stored nowhere else: only its SHA-256 digest
belongs in the config, and a lost key is replaced rather than recovered.

Neither --key-out nor --hash-out will overwrite an existing file — replacing a key in place
is how a working node stops working.";

    let mut role: Option<Role> = None;
    let mut label: Option<String> = None;
    let mut allowed_indexes: Option<Vec<String>> = None;
    let mut key_out: Option<PathBuf> = None;
    let mut hash_out: Option<PathBuf> = None;
    let mut oauth_secret_out: Option<PathBuf> = None;

    let mut args = args.into_iter().peekable();
    while let Some(arg) = args.next() {
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) => (name.to_string(), Some(value.to_string())),
            None => (arg.clone(), None),
        };
        let mut value = |flag: &str| -> Result<String> {
            match inline.clone() {
                Some(value) => Ok(value),
                None => args
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("{flag} requires a value")),
            }
        };

        match name.as_str() {
            "-h" | "--help" => {
                eprintln!("{USAGE}");
                return Ok(());
            }
            "--role" => {
                role = Some(Role::parse(&value("--role")?).map_err(|e| anyhow::anyhow!(e))?)
            }
            "--label" => label = Some(value("--label")?),
            "--allowed-indexes" | "--allowed-index" => {
                let raw = value("--allowed-indexes")?;
                let parsed: Vec<String> = raw
                    .split([',', ';'])
                    .map(str::trim)
                    .filter(|index| !index.is_empty())
                    .map(str::to_string)
                    .collect();
                if parsed.is_empty() {
                    bail!("--allowed-indexes named no index; omit it to allow every index");
                }
                allowed_indexes = Some(parsed);
            }
            "--key-out" => key_out = Some(PathBuf::from(value("--key-out")?)),
            "--hash-out" => hash_out = Some(PathBuf::from(value("--hash-out")?)),
            "--oauth-secret-out" => {
                oauth_secret_out = Some(PathBuf::from(value("--oauth-secret-out")?))
            }
            other => bail!("unknown option: {other}\n\n{USAGE}"),
        }
    }

    if let Some(path) = oauth_secret_out {
        if role.is_some() || label.is_some() || key_out.is_some() || hash_out.is_some() {
            bail!("--oauth-secret-out makes a signing secret, not a key; give it alone");
        }
        return write_oauth_secret(&path);
    }

    let role = role.ok_or_else(|| anyhow::anyhow!("keygen needs --role <ROLE>\n\n{USAGE}"))?;

    let key = ApiKey::generate()?;
    let digest = key.digest();

    // Prove the stanza about to be printed actually accepts the key about to be printed.
    // Cheap here, once per key, and the alternative is an operator discovering a format or
    // hashing bug by being locked out of their own node.
    let ring = KeyRing {
        enabled: true,
        entries: vec![Arc::new(KeyEntry {
            digest: digest.clone(),
            role,
            label: label.clone().unwrap_or_else(|| "keygen".to_string()),
            // Checked as the loader will check it, so a pattern the config would refuse is
            // refused here, before a key is printed for a stanza that cannot load. The groups it
            // names are the config's, which keygen does not read: the loader resolves them.
            allowed_indexes: {
                if let Some(list) = &allowed_indexes {
                    IndexScope::check_written(list)
                        .map_err(|e| anyhow::anyhow!("--allowed-indexes: {e}"))?;
                }
                None
            },
            // `keygen` mints a key, it does not configure one. Overrides and tenancy are
            // written by hand into the stanza afterwards, so the round-trip check below proves
            // the key, not a policy it does not yet carry.
            index_overrides: Vec::new(),
            tenant: None,
            tenant_scope: None,
            tenant_shares: None,
            allowed_tenants: None,
            disabled: false,
            expires_at: None,
            tenant_disabled: false,
            rates: Default::default(),
            tenant_rates: Default::default(),
        })],
        groups: IndexGroups::default(),
        rated: Default::default(),
    };
    if ring.authenticate(key.expose()).is_none() {
        bail!("internal error: a freshly minted key does not verify against its own digest");
    }

    // Files first. A key printed and then not written is a key the operator has to notice
    // was never saved; a key written and then printed is at worst printed twice.
    if let Some(path) = &hash_out {
        write_new_secret_file(path, &digest.to_config_value(), 0o640)
            .with_context(|| format!("--hash-out {}", path.display()))?;
        #[cfg(unix)]
        if let Some(advice) = share_with_directory_group(path) {
            eprintln!("⚠️  {advice}");
        }
    }
    match &key_out {
        Some(path) => write_new_secret_file(path, key.expose(), 0o600)
            .with_context(|| format!("--key-out {}", path.display()))?,
        None => println!("{}", key.expose()),
    }

    let stanza = key_stanza(
        &format!("key_hash = {}", toml_string(&digest.to_config_value())),
        role,
        label.as_deref(),
        allowed_indexes.as_deref(),
    );

    let whereabouts = match &key_out {
        Some(path) => format!("The key was written to {} (mode 0600).", path.display()),
        None => "The key above was printed to stdout and is not stored anywhere. Copy it now."
            .to_string(),
    };

    // What to put in the config: the file that was just written, if there is one, or the
    // literal hash and the command to put it in a file. Every form carries the label and the
    // index list, so what is pasted is the key as it was minted, not a broader one.
    let config_advice = match &hash_out {
        Some(path) => format!(
            "{}\n\
             The digest is mode 0640 in the group of its directory: in /etc/cameodb/keys, the \
             service's.\n",
            key_stanza(
                &format!(
                    "key_hash_file = {}",
                    toml_string(&path.display().to_string())
                ),
                role,
                label.as_deref(),
                allowed_indexes.as_deref(),
            ),
        ),
        None => {
            let file = format!(
                "/etc/cameodb/keys/{}",
                label.as_deref().unwrap_or("cameodb")
            );
            let mut command = format!("cameodb keygen --role {role}");
            if let Some(label) = &label {
                command.push_str(&format!(" --label {label}"));
            }
            if let Some(indexes) = &allowed_indexes {
                command.push_str(&format!(" --allowed-indexes {}", indexes.join(",")));
            }
            format!(
                "{stanza}\n\
                 Or keep the hash out of the config file:\n\n  \
                 {command} --hash-out {file}\n\n\
                 {file_stanza}",
                file_stanza = key_stanza(
                    &format!("key_hash_file = {}", toml_string(&file)),
                    role,
                    label.as_deref(),
                    allowed_indexes.as_deref(),
                ),
            )
        }
    };

    eprintln!(
        "\n{whereabouts}\n\n\
         Add to cameodb.toml:\n\n  \
         [security]\n  \
         enabled = true\n\n\
         {config_advice}\n\
         `cameodb check-config` reports what the node will enforce with this key in place.",
        whereabouts = whereabouts,
        config_advice = config_advice,
    );

    Ok(())
}

/// `keygen --oauth-secret-out`: a new signing secret, and the config that reads it.
///
/// Unlike a key's digest, this file *is* a credential — anyone holding it can mint tokens for
/// any key. It is 0640 rather than 0600 only because the service reads it as its group, the
/// same arrangement as the TLS key; nothing is printed to stdout.
fn write_oauth_secret(path: &Path) -> Result<()> {
    let secret = crate::oauth::generate_secret()?;
    write_new_secret_file(path, &secret, 0o640)
        .with_context(|| format!("--oauth-secret-out {}", path.display()))?;
    #[cfg(unix)]
    if let Some(advice) = share_with_directory_group(path) {
        eprintln!("⚠️  {advice}");
    }
    eprintln!(
        "\nThe OAuth signing secret was written to {path} (mode 0640). Every node of a cluster \
         needs the same file; replacing it signs every OAuth client out.\n\n\
         Add to cameodb.toml:\n\n  \
         [security.oauth]\n  \
         enabled = true\n  \
         issuer = \"https://<the node's external host>\"\n  \
         signing_key_file = {file}\n",
        path = path.display(),
        file = toml_string(&path.display().to_string()),
    );
    Ok(())
}

/// One `[[security.api_keys]]` stanza as `keygen` prints it, indented for the advice text.
/// `source` is the line naming the digest, `key_hash = …` or `key_hash_file = …`.
fn key_stanza(
    source: &str,
    role: Role,
    label: Option<&str>,
    allowed_indexes: Option<&[String]>,
) -> String {
    let mut stanza = format!("  [[security.api_keys]]\n  {source}\n  role = \"{role}\"\n");
    if let Some(label) = label {
        stanza.push_str(&format!("  label = {}\n", toml_string(label)));
    }
    if let Some(indexes) = allowed_indexes {
        let list: Vec<String> = indexes.iter().map(|i| toml_string(i)).collect();
        stanza.push_str(&format!("  allowed_indexes = [{}]\n", list.join(", ")));
    }
    stanza
}

/// A TOML string literal, quoted and escaped: a label with a quote in it, or a Windows path
/// with backslashes, would otherwise print a stanza the config parser rejects.
fn toml_string(value: &str) -> String {
    toml::Value::String(value.to_string()).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(hash: &str, role: Role) -> ApiKeyConfig {
        ApiKeyConfig {
            key_hash: Some(hash.to_string()),
            role: Some(role),
            ..Default::default()
        }
    }

    /// The digest is read by the service and the key by its holder, so they get different
    /// modes: a 0600 digest written by root was unreadable to the service until a `chgrp` and
    /// `chmod` by hand, which is the step an install skipped and the node then refused to start.
    #[cfg(unix)]
    #[test]
    fn keygen_writes_a_group_readable_digest_and_an_owner_only_key() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let dir = tempfile::tempdir().unwrap();
        let hash = dir.path().join("reader");
        let key = dir.path().join("reader.key");
        run_keygen(
            [
                "--role",
                "reader",
                "--hash-out",
                hash.to_str().unwrap(),
                "--key-out",
                key.to_str().unwrap(),
            ]
            .map(String::from),
        )
        .unwrap();

        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&hash), 0o640);
        assert_eq!(mode(&key), 0o600);
        assert_eq!(
            std::fs::metadata(&hash).unwrap().gid(),
            std::fs::metadata(dir.path()).unwrap().gid(),
            "the digest takes its directory's group"
        );
        // And the node accepts what keygen wrote.
        assert!(read_key_hash_file(&hash).unwrap().starts_with("sha256:"));
    }

    /// The stanza `keygen` prints is what gets pasted into the config, so it has to describe the
    /// key that was minted. The `--hash-out` form left out the label and the index list, which
    /// pasted an unrestricted key in place of a scoped one.
    #[test]
    fn a_printed_stanza_parses_to_the_key_as_minted() {
        #[derive(serde::Deserialize)]
        struct Pasted {
            security: SecurityConfig,
        }
        let indexes = vec!["legal_acts".to_string(), "news".to_string()];
        for source in [
            format!("key_hash_file = {}", toml_string(r"C:\keys\sync")),
            format!("key_hash = {}", toml_string("sha256:abc")),
        ] {
            let stanza = key_stanza(
                &source,
                Role::Writer,
                Some("a \"quoted\" label"),
                Some(&indexes),
            );
            let pasted: Pasted = toml::from_str(&format!("[security]\n{stanza}"))
                .unwrap_or_else(|e| panic!("{stanza} does not parse: {e}"));
            let key = &pasted.security.api_keys[0];
            assert_eq!(key.role, Some(Role::Writer), "{stanza}");
            assert_eq!(key.label.as_deref(), Some("a \"quoted\" label"), "{stanza}");
            assert_eq!(key.allowed_indexes.as_ref(), Some(&indexes), "{stanza}");
        }

        // Without the options the stanza names neither, rather than an empty list, which the
        // config refuses as "no index at all".
        let bare = key_stanza("key_hash_file = \"/k\"", Role::Reader, None, None);
        assert!(
            !bare.contains("label") && !bare.contains("allowed_indexes"),
            "{bare}"
        );
    }

    #[test]
    fn minted_keys_authenticate_and_nothing_else_does() {
        let key = ApiKey::generate().unwrap();
        let config = SecurityConfig {
            enabled: true,
            api_keys: vec![entry(&key.digest().to_config_value(), Role::Writer)],
            override_key: None,
            ..Default::default()
        };
        let ring = config.load_keyring().unwrap();

        let matched = ring.authenticate(key.expose()).expect("key authenticates");
        assert_eq!(matched.role(), Role::Writer);
        // Surrounding whitespace survives a copy-paste through too many terminals to be
        // treated as a different credential.
        assert!(
            ring.authenticate(&format!("  {}  ", key.expose()))
                .is_some()
        );

        assert!(ring.authenticate("").is_none());
        // The body is what is hashed, but it is not a key on its own or under any other
        // prefix: the prefix is the format marker and is checked before anything is hashed.
        let body = &key.expose()[KEY_PREFIX.len()..];
        for other in ["", "cameodb_v1_", "cdb_v1_", "cameo_v2_", "CAMEO_V1_"] {
            assert!(
                ring.authenticate(&format!("{other}{body}")).is_none(),
                "{other:?} prefix"
            );
        }
        assert!(ring.authenticate(&format!("{}x", key.expose())).is_none());
        let other = ApiKey::generate().unwrap();
        assert!(ring.authenticate(other.expose()).is_none());
    }

    #[test]
    fn a_hashed_passphrase_can_never_authenticate() {
        // The point of the shape gate: an operator who bypasses `keygen` and pastes the
        // digest of something guessable does not get a working credential out of it.
        let passphrase = "correct horse battery staple";
        let digest = KeyDigest::of_body(passphrase);
        let config = SecurityConfig {
            enabled: true,
            api_keys: vec![entry(&digest.to_config_value(), Role::Admin)],
            override_key: None,
            ..Default::default()
        };
        let ring = config.load_keyring().unwrap();
        assert!(ring.authenticate(passphrase).is_none());
        assert!(key_body(passphrase).is_none());
    }

    #[test]
    fn generated_keys_have_the_documented_shape() {
        let key = ApiKey::generate().unwrap();
        assert!(key.expose().starts_with(KEY_PREFIX));
        assert_eq!(key.expose().len(), KEY_PREFIX.len() + KEY_BODY_LEN);
        assert!(key_body(key.expose()).is_some());
        // Two keys in a row must not be related; a fixed key would pass every other test
        // in this file.
        assert_ne!(key.expose(), ApiKey::generate().unwrap().expose());
    }

    /// The digest is SHA-256 over the 43-character body and nothing else. Pinned against a value
    /// computed outside this codebase, because the digest is an on-disk contract that a
    /// round-trip test cannot see move — both sides would move together:
    ///
    /// ```text
    /// printf 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA' | shasum -a 256
    /// 0f007385b6f9d4b7eeb2748605afe1a984a0a3bfa3f014d09e2a784ce9e5cd1a
    /// ```
    ///
    /// The client pins the same value as its `key_id` (`key_id_digest_tests` in the sdk), so
    /// the two sides cannot drift apart on what is hashed.
    #[test]
    fn the_digest_covers_the_key_body_and_not_its_prefix() {
        const BODY_DIGEST: &str =
            "sha256:0f007385b6f9d4b7eeb2748605afe1a984a0a3bfa3f014d09e2a784ce9e5cd1a";
        let token = format!("{KEY_PREFIX}{}", "A".repeat(KEY_BODY_LEN));
        let ring = SecurityConfig {
            enabled: true,
            api_keys: vec![entry(BODY_DIGEST, Role::Reader)],
            override_key: None,
            ..Default::default()
        }
        .load_keyring()
        .unwrap();

        let matched = ring
            .authenticate(&token)
            .expect("body digest accepts the key");
        assert_eq!(matched.key_id(), "0f007385");
        // A digest over the whole token — what was configured before the digest moved to the
        // body — does not match.
        let whole = KeyDigest::of_body(&token).to_config_value();
        let ring = SecurityConfig {
            enabled: true,
            api_keys: vec![entry(&whole, Role::Reader)],
            override_key: None,
            ..Default::default()
        }
        .load_keyring()
        .unwrap();
        assert!(ring.authenticate(&token).is_none());
    }

    #[test]
    fn only_43_base64url_characters_after_the_prefix_are_a_key() {
        let a = "A".repeat(KEY_BODY_LEN);
        assert_eq!(key_body(&format!("{KEY_PREFIX}{a}")), Some(a.as_str()));
        for bad in [
            KEY_PREFIX.to_string(),
            format!("{KEY_PREFIX}{}", "A".repeat(KEY_BODY_LEN - 1)),
            format!("{KEY_PREFIX}{}", "A".repeat(KEY_BODY_LEN + 1)),
            // Padded: 44 characters ending '=' is standard base64 of 32 bytes.
            format!("{KEY_PREFIX}{}=", "A".repeat(KEY_BODY_LEN)),
            format!("{KEY_PREFIX}{}=", "A".repeat(KEY_BODY_LEN - 1)),
            // '+' and '/' are base64, not base64url.
            format!("{KEY_PREFIX}{}+/", "A".repeat(KEY_BODY_LEN - 2)),
            format!("{KEY_PREFIX}{}.", "A".repeat(KEY_BODY_LEN - 1)),
            format!("{KEY_PREFIX}{} ", "A".repeat(KEY_BODY_LEN - 1)),
            format!("{KEY_PREFIX}{}é", "A".repeat(KEY_BODY_LEN - 2)),
        ] {
            assert!(key_body(&bad).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn a_key_never_prints_itself() {
        let key = ApiKey::generate().unwrap();
        let debug = format!("{:?}", key);
        assert!(!debug.contains(key.expose()), "{debug}");
        assert!(debug.contains(&key.digest().key_id()), "{debug}");
    }

    #[test]
    fn digest_round_trips_through_the_config_form() {
        let key = ApiKey::generate().unwrap();
        let digest = key.digest();
        let parsed = KeyDigest::parse(&digest.to_config_value()).unwrap();
        assert_eq!(parsed, digest);
        assert_eq!(parsed.key_id().len(), 8);
    }

    #[test]
    fn digest_rejects_a_hash_without_its_algorithm() {
        let hex = hex::encode([0u8; 32]);
        assert!(KeyDigest::parse(&hex).unwrap_err().contains("sha256:"));
        assert!(
            KeyDigest::parse("sha256:abc")
                .unwrap_err()
                .contains("64 hex")
        );
        assert!(
            KeyDigest::parse(&format!("sha256:{}", "z".repeat(64)))
                .unwrap_err()
                .contains("hexadecimal")
        );
    }

    #[test]
    fn an_entry_without_a_role_or_a_hash_is_refused() {
        let no_role = SecurityConfig {
            enabled: true,
            api_keys: vec![ApiKeyConfig {
                key_hash: Some(KeyDigest::of_body("x").to_config_value()),
                ..Default::default()
            }],
            override_key: None,
            ..Default::default()
        };
        assert!(
            no_role
                .load_keyring()
                .unwrap_err()
                .to_string()
                .contains("needs a role")
        );

        let no_hash = SecurityConfig {
            enabled: true,
            api_keys: vec![ApiKeyConfig {
                role: Some(Role::Reader),
                label: Some("team-a".to_string()),
                ..Default::default()
            }],
            override_key: None,
            ..Default::default()
        };
        let err = no_hash.load_keyring().unwrap_err().to_string();
        assert!(err.contains("key_hash"), "{err}");
        // The error has to name the entry the operator wrote, not an internal index.
        assert!(err.contains("team-a"), "{err}");
    }

    #[test]
    fn one_key_cannot_hold_two_roles() {
        let hash = KeyDigest::of_body("shared").to_config_value();
        let config = SecurityConfig {
            enabled: true,
            api_keys: vec![entry(&hash, Role::Reader), entry(&hash, Role::Admin)],
            override_key: None,
            ..Default::default()
        };
        let err = config.load_keyring().unwrap_err().to_string();
        assert!(err.contains("already configured"), "{err}");
    }

    /// Revocation, `PATCH` and the audit trail go by `key_id`, so two keys under one are
    /// refused, naming both. The digests are written by hand: two keys whose digests share
    /// four bytes would take about 2³² hashes to find.
    #[test]
    fn two_keys_cannot_share_a_key_id() {
        let digest = |head: &str, fill: &str| format!("sha256:{head}{}", fill.repeat(56));
        let labelled = |hash: &str, role: Role, label: &str| ApiKeyConfig {
            label: Some(label.to_string()),
            ..entry(hash, role)
        };
        let config = SecurityConfig {
            enabled: true,
            api_keys: vec![
                labelled(&digest("0f007385", "a"), Role::Reader, "jane"),
                labelled(&digest("0f007385", "b"), Role::Writer, "bob"),
            ],
            ..Default::default()
        };
        let err = config.load_keyring().unwrap_err().to_string();
        assert!(err.contains("key_id 0f007385"), "{err}");
        assert!(err.contains("entry 1 (label 'jane')"), "{err}");
        assert!(err.contains("entry 2 (label 'bob')"), "{err}");

        // One byte apart in the first four, two ids: both load.
        let config = SecurityConfig {
            enabled: true,
            api_keys: vec![
                labelled(&digest("0f007385", "a"), Role::Reader, "jane"),
                labelled(&digest("0f007386", "a"), Role::Writer, "bob"),
            ],
            ..Default::default()
        };
        assert_eq!(config.load_keyring().unwrap().entries().len(), 2);
    }

    #[test]
    fn an_empty_index_scope_is_refused_rather_than_guessed_at() {
        let config = SecurityConfig {
            enabled: true,
            api_keys: vec![ApiKeyConfig {
                allowed_indexes: Some(vec![]),
                ..entry(&KeyDigest::of_body("x").to_config_value(), Role::Reader)
            }],
            override_key: None,
            ..Default::default()
        };
        let err = config.load_keyring().unwrap_err().to_string();
        assert!(err.contains("allowed_indexes"), "{err}");
    }

    #[test]
    fn keys_are_validated_even_when_auth_is_disabled() {
        // Otherwise a broken key file is found by whoever flips `enabled`, months later.
        let config = SecurityConfig {
            enabled: false,
            api_keys: vec![entry("not-a-hash", Role::Admin)],
            override_key: None,
            ..Default::default()
        };
        assert!(config.load_keyring().is_err());
    }

    #[test]
    fn roles_bundle_the_capabilities_the_route_table_expects() {
        assert!(Role::Admin.has(Capability::NodeAdmin));
        assert!(Role::Writer.has(Capability::Write));
        assert!(!Role::Writer.has(Capability::IndexAdmin));
        assert!(!Role::Writer.has(Capability::NodeAdmin));
        assert!(Role::Reader.has(Capability::Read));
        assert!(!Role::Reader.has(Capability::Write));
        // Every role that works with data can read; a data key that cannot read anything has
        // no use. The provisioner is the exception by design: it manages keys, not data.
        assert!(
            Role::ALL
                .iter()
                .filter(|r| **r != Role::Provisioner)
                .all(|r| r.has(Capability::Read))
        );
        assert!(!Role::Provisioner.has(Capability::Read));
    }

    #[test]
    fn summary_counts_roles_in_a_stable_order() {
        let keys: Vec<ApiKeyConfig> = [Role::Reader, Role::Admin, Role::Reader]
            .into_iter()
            .enumerate()
            .map(|(i, role)| entry(&KeyDigest::of_body(&i.to_string()).to_config_value(), role))
            .collect();
        let ring = SecurityConfig {
            enabled: true,
            api_keys: keys,
            override_key: None,
            ..Default::default()
        }
        .load_keyring()
        .unwrap();
        assert_eq!(ring.summary(), "3 keys (1 admin, 2 reader)");
        assert!(ring.holds(Capability::NodeAdmin));
        assert!(!ring.holds(Capability::Write) || ring.holds(Capability::NodeAdmin));
    }

    #[test]
    fn a_key_ring_without_write_capability_is_visible_as_such() {
        let ring = SecurityConfig {
            enabled: true,
            api_keys: vec![entry(
                &KeyDigest::of_body("r").to_config_value(),
                Role::Reader,
            )],
            override_key: None,
            ..Default::default()
        }
        .load_keyring()
        .unwrap();
        assert!(!ring.holds(Capability::Write));
        assert!(!ring.holds(Capability::IndexAdmin));
        assert_eq!(ring.summary(), "1 key (1 reader)");
    }

    #[test]
    fn an_unlabelled_key_gets_an_identity_derived_from_its_digest() {
        let digest = KeyDigest::of_body("anonymous");
        let ring = SecurityConfig {
            enabled: true,
            api_keys: vec![entry(&digest.to_config_value(), Role::Reader)],
            override_key: None,
            ..Default::default()
        }
        .load_keyring()
        .unwrap();
        assert_eq!(
            ring.entries()[0].label(),
            format!("key-{}", digest.key_id())
        );
        assert_eq!(ring.entries()[0].scope_summary(), "all indexes");
    }

    #[test]
    fn a_hash_file_is_read_and_a_bad_one_is_named() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ops");
        let digest = KeyDigest::of_body("filed");
        std::fs::write(&path, format!("{}\n", digest.to_config_value())).unwrap();

        let config = SecurityConfig {
            enabled: true,
            api_keys: vec![ApiKeyConfig {
                key_hash_file: Some(path.clone()),
                role: Some(Role::Admin),
                ..Default::default()
            }],
            override_key: None,
            ..Default::default()
        };
        let ring = config.load_keyring().unwrap();
        assert_eq!(ring.entries()[0].role(), Role::Admin);

        // A file holding a whole config, or a key, or two hashes, is a mistake worth
        // naming rather than parsing the first line of.
        std::fs::write(&path, "sha256:aa\nsha256:bb\n").unwrap();
        let err = format!("{:#}", config.load_keyring().unwrap_err());
        assert!(err.contains("one hash"), "{err}");

        std::fs::write(&path, "   \n").unwrap();
        let err = format!("{:#}", config.load_keyring().unwrap_err());
        assert!(err.contains("empty"), "{err}");
    }

    #[test]
    fn a_missing_hash_file_names_the_path() {
        let config = SecurityConfig {
            enabled: true,
            api_keys: vec![ApiKeyConfig {
                key_hash_file: Some(PathBuf::from("/nonexistent/cameodb/key")),
                role: Some(Role::Reader),
                ..Default::default()
            }],
            override_key: None,
            ..Default::default()
        };
        let err = format!("{:#}", config.load_keyring().unwrap_err());
        assert!(err.contains("/nonexistent/cameodb/key"), "{err}");
    }

    #[test]
    fn an_inline_hash_wins_over_a_file_the_way_the_psk_does() {
        let inline = KeyDigest::of_body("inline");
        let config = SecurityConfig {
            enabled: true,
            api_keys: vec![ApiKeyConfig {
                key_hash: Some(inline.to_config_value()),
                key_hash_file: Some(PathBuf::from("/nonexistent/never-read")),
                role: Some(Role::Reader),
                ..Default::default()
            }],
            override_key: None,
            ..Default::default()
        };
        let ring = config.load_keyring().unwrap();
        assert_eq!(ring.entries()[0].key_id(), inline.key_id());
    }

    #[test]
    fn the_flag_provided_key_joins_the_ring_and_is_named_in_errors() {
        let mut config = SecurityConfig {
            enabled: true,
            ..Default::default()
        };
        config.override_key_mut().key_hash = Some(KeyDigest::of_body("flag").to_config_value());
        // Half-configured: a hash with no role is the mistake this pair invites.
        let err = config.load_keyring().unwrap_err().to_string();
        assert!(err.contains("--api-key-hash"), "{err}");

        config.override_key_mut().role = Some(Role::Admin);
        let ring = config.load_keyring().unwrap();
        assert_eq!(ring.entries().len(), 1);
        assert_eq!(ring.entries()[0].role(), Role::Admin);
    }

    /// A key carries its tenant through to the entry that quotas are charged against.
    ///
    /// Keys are the only place a tenant is named, so a tenant that does not survive
    /// `load_keyring` is a quota charged to nobody — which reads as "unlimited" rather than as
    /// a misconfiguration, and is the failure mode worth a test of its own.
    #[test]
    fn a_key_carries_its_tenant_and_a_blank_one_is_refused() {
        let with_tenant = ApiKeyConfig {
            key_hash: Some(KeyDigest::of_body("t").to_config_value()),
            role: Some(Role::Writer),
            label: Some("acme-writer".to_string()),
            tenant: Some("  acme  ".to_string()),
            ..blank_key()
        };
        let ring = SecurityConfig {
            enabled: true,
            api_keys: vec![with_tenant],
            ..Default::default()
        }
        .load_keyring()
        .expect("a tenanted key loads");
        assert_eq!(
            ring.entries()[0].tenant(),
            Some("acme"),
            "the tenant is trimmed, so trailing whitespace in a config cannot split one \
             tenant's budget in two"
        );

        // A key with no tenant spends against no budget, which is every key on an upgraded node.
        let untenanted = ApiKeyConfig {
            key_hash: Some(KeyDigest::of_body("u").to_config_value()),
            role: Some(Role::Writer),
            ..blank_key()
        };
        let ring = SecurityConfig {
            enabled: true,
            api_keys: vec![untenanted],
            ..Default::default()
        }
        .load_keyring()
        .expect("an untenanted key loads");
        assert_eq!(ring.entries()[0].tenant(), None);

        // An empty one is neither, so it is refused rather than read as either.
        let blank = ApiKeyConfig {
            key_hash: Some(KeyDigest::of_body("b").to_config_value()),
            role: Some(Role::Writer),
            tenant: Some("   ".to_string()),
            ..blank_key()
        };
        let err = SecurityConfig {
            enabled: true,
            api_keys: vec![blank],
            ..Default::default()
        }
        .load_keyring()
        .expect_err("a blank tenant must not load")
        .to_string();
        assert!(err.contains("tenant"), "{err}");
    }

    // ---- Live reload -------------------------------------------------------

    /// A config file with `[security] enabled` set and one `[[security.api_keys]]` stanza
    /// per (key, role). `profile = "local"` declares what the loopback bind would have
    /// inferred anyway, so a posture rule can never make the test about something else.
    fn security_toml(enabled: bool, keys: &[(&ApiKey, &str)]) -> String {
        let mut toml = format!("[node]\nprofile = \"local\"\n\n[security]\nenabled = {enabled}\n");
        for (key, role) in keys {
            toml.push_str(&format!(
                "\n[[security.api_keys]]\nkey_hash = \"{}\"\nrole = \"{role}\"\n",
                key.digest().to_config_value()
            ));
        }
        toml
    }

    /// Write `toml` as `cameodb.toml` in a fresh tempdir and return it with the overrides
    /// `--config` would have parsed into. The dir must outlive the reloader — the file is
    /// re-read on every reload.
    fn config_file(toml: &str) -> (tempfile::TempDir, crate::config::CliOverrides) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cameodb.toml");
        std::fs::write(&path, toml).unwrap();
        (dir, cli_for(&path, &[]))
    }

    fn rewrite_config(dir: &tempfile::TempDir, toml: &str) {
        std::fs::write(dir.path().join("cameodb.toml"), toml).unwrap();
    }

    fn cli_for(path: &std::path::Path, extra: &[&str]) -> crate::config::CliOverrides {
        let mut args = vec!["--config".to_string(), path.to_string_lossy().to_string()];
        args.extend(extra.iter().map(|arg| arg.to_string()));
        crate::config::CliOverrides::parse(args).unwrap()
    }

    /// A scope entry no index can match loads, and is said: the key reads as reaching an index
    /// and reaches nothing.
    #[test]
    fn a_scope_entry_no_index_can_match_is_said() {
        let list = |entries: &[&str]| Some(entries.iter().map(ToString::to_string).collect());
        let config = SecurityConfig {
            api_keys: vec![ApiKeyConfig {
                label: Some("jane".to_string()),
                allowed_indexes: list(&["docs", "acme docs", "logs-*", "_*", "@laws", "*"]),
                ..Default::default()
            }],
            tenants: [(
                "acme".to_string(),
                TenantQuota {
                    read_shares: list(&["-laws*", "laws"]),
                    ..Default::default()
                },
            )]
            .into(),
            ..Default::default()
        };
        let said = config.scopes_matching_nothing();
        assert_eq!(said.len(), 2, "{said:?}");
        assert!(said[0].starts_with("key 'jane': allowed_indexes 'acme docs' can match no index"));
        assert!(said[1].starts_with("tenant 'acme': read_shares '-laws*' can match no index"));
    }

    /// Build the reloader the way `main` does: load through the overrides, then hand the
    /// resolved `[security]` section over.
    fn reloader_for(cli: &crate::config::CliOverrides) -> KeyReloader {
        let config = crate::config::CameoDbConfig::load_with_cli(cli).unwrap();
        KeyReloader::new(cli.clone(), config.security).unwrap()
    }

    /// The whole point of the endpoint: keys can be added and revoked while the node runs.
    #[test]
    fn a_reload_adopts_added_and_removed_keys() {
        let key_a = ApiKey::generate().unwrap();
        let key_b = ApiKey::generate().unwrap();
        let (dir, cli) = config_file(&security_toml(true, &[(&key_a, "admin")]));
        let keys = reloader_for(&cli);

        assert!(keys.current().authenticate(key_a.expose()).is_some());
        assert!(keys.current().authenticate(key_b.expose()).is_none());

        // A second key joins without a restart...
        rewrite_config(
            &dir,
            &security_toml(true, &[(&key_a, "admin"), (&key_b, "admin")]),
        );
        let report = keys.reload().unwrap();
        assert_eq!(report.keys.len(), 2);
        assert!(keys.current().authenticate(key_b.expose()).is_some());

        // ...and removing one revokes it: the next request it makes is refused.
        rewrite_config(&dir, &security_toml(true, &[(&key_b, "admin")]));
        let report = keys.reload().unwrap();
        assert_eq!(report.summary, "1 key (1 admin)");
        assert!(keys.current().authenticate(key_a.expose()).is_none());
        assert!(keys.current().authenticate(key_b.expose()).is_some());
    }

    /// A bad edit must not take the working ring down with it.
    #[test]
    fn a_reload_the_node_would_not_boot_is_refused_and_the_old_ring_stays() {
        let key_a = ApiKey::generate().unwrap();
        let (dir, cli) = config_file(&security_toml(true, &[(&key_a, "admin")]));
        let keys = reloader_for(&cli);

        // An entry without a role is a config `load_keyring` refuses — the same refusal a
        // boot would hit, surfaced at reload instead.
        rewrite_config(
            &dir,
            "[node]\nprofile = \"local\"\n\n[security]\nenabled = true\n\n\
             [[security.api_keys]]\nkey_hash = \"sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\"\n",
        );
        let err = keys.reload().unwrap_err().to_string();
        assert!(err.contains("key reload refused"), "{err}");
        assert!(keys.current().authenticate(key_a.expose()).is_some());

        // And the file being gone entirely is an error, not a slide onto defaults — that
        // would be a silent disabling of authentication.
        std::fs::remove_file(dir.path().join("cameodb.toml")).unwrap();
        let err = keys.reload().unwrap_err().to_string();
        assert!(err.contains("key reload refused"), "{err}");
        assert!(keys.current().authenticate(key_a.expose()).is_some());
    }

    /// The one refusal startup cannot make: `/_admin/keys/reload` needs a node-admin key to
    /// call, so a ring with none could never be fixed from the API — only a restart could.
    #[test]
    fn a_reload_that_drops_the_last_admin_key_is_refused() {
        let key_a = ApiKey::generate().unwrap();
        let key_b = ApiKey::generate().unwrap();
        let (dir, cli) = config_file(&security_toml(true, &[(&key_a, "admin")]));
        let keys = reloader_for(&cli);

        rewrite_config(&dir, &security_toml(true, &[(&key_b, "reader")]));
        let err = keys.reload().unwrap_err().to_string();
        assert!(err.contains("node-admin"), "{err}");
        assert!(keys.current().authenticate(key_a.expose()).is_some());
        assert!(keys.current().authenticate(key_b.expose()).is_none());
    }

    /// An admin key that is refused reaches `/_admin/*` no more than a missing one: a reload
    /// that suspends or expires the last usable one is refused the same.
    #[test]
    fn a_reload_that_ends_the_last_usable_admin_key_is_refused() {
        let admin = ApiKey::generate().unwrap();
        let spare = ApiKey::generate().unwrap();
        let (dir, cli) = config_file(&security_toml(true, &[(&admin, "admin")]));
        let keys = reloader_for(&cli);

        for line in [
            "disabled = true",
            "expires_at = \"2020-01-01T00:00:00Z\"",
            "tenant = \"acme\"\n[security.tenants.acme]\ndisabled = true",
        ] {
            let ended = format!("{}{line}\n", security_toml(true, &[(&admin, "admin")]));
            rewrite_config(&dir, &ended);
            let err = keys.reload().expect_err(line).to_string();
            assert!(err.contains("node-admin"), "{line}: {err}");
            assert_eq!(
                keys.current().entries()[0].standing(chrono::Utc::now()),
                KeyStanding::Live
            );
        }

        // With another admin key usable, one may be suspended.
        let pair = security_toml(true, &[(&spare, "admin"), (&admin, "admin")]);
        rewrite_config(&dir, &format!("{pair}disabled = true\n"));
        keys.reload().expect("the spare still reaches /_admin/*");
    }

    /// A reload reads the files only once no other is under way, so overlapping ones end with the
    /// newest configuration in force. One that had read them before a change used to be able to
    /// swap its older ring in after the reload that picked the change up, and a revoked key
    /// worked again.
    #[test]
    fn a_reload_waits_for_the_one_under_way_before_it_reads_the_files() {
        let admin = ApiKey::generate().unwrap();
        let [before, between, after] = [(); 3].map(|()| ApiKey::generate().unwrap());
        let config = |key: &ApiKey| security_toml(true, &[(&admin, "admin"), (key, "reader")]);
        let (dir, cli) = config_file(&config(&before));
        let keys = reloader_for(&cli);
        let knows = |key: &ApiKey| keys.current().authenticate(key.expose()).is_some();

        rewrite_config(&dir, &config(&between));
        std::thread::scope(|scope| {
            let under_way = keys.reloading.lock().unwrap();
            let waiting = scope.spawn(|| keys.reload().unwrap());
            std::thread::sleep(std::time::Duration::from_millis(200));
            assert!(!waiting.is_finished(), "it waits");
            assert!(knows(&before), "and has changed nothing");
            // Changed while it waits: what it reads is this, not what was there when it was asked.
            rewrite_config(&dir, &config(&after));
            drop(under_way);
            waiting.join().unwrap();
        });
        assert!(knows(&after) && !knows(&between) && !knows(&before));
    }

    /// The guard is on what a reload takes away. Where the only admin key ran out by itself, a
    /// reload that changes something else is not refused for it: a provisioning service would
    /// otherwise lose every key change the day an operator's key expired.
    #[test]
    fn a_reload_is_not_refused_for_an_admin_key_already_expired() {
        let admin = ApiKey::generate().unwrap();
        let reader = ApiKey::generate().unwrap();
        let base = format!(
            "{}expires_at = \"2020-01-01T00:00:00Z\"\n",
            security_toml(true, &[(&admin, "admin")])
        );
        let (dir, cli) = config_file(&base);
        let keys = reloader_for(&cli);
        rewrite_config(
            &dir,
            &format!(
                "{base}\n[[security.api_keys]]\nkey_hash = \"{}\"\nrole = \"reader\"\n",
                reader.digest().to_config_value()
            ),
        );
        keys.reload().expect("nothing was taken away");
        assert!(keys.current().authenticate(reader.expose()).is_some());
    }

    /// `--api-key-hash`/`CAMEODB_API_KEY_HASH` did not come from the file, so re-reading the
    /// file must not lose it.
    #[test]
    fn an_override_key_survives_a_reload() {
        let file_key = ApiKey::generate().unwrap();
        let override_key = ApiKey::generate().unwrap();
        let (dir, _cli) = config_file(&security_toml(true, &[(&file_key, "admin")]));
        let cli = cli_for(
            &dir.path().join("cameodb.toml"),
            &[
                "--api-key-hash",
                &override_key.digest().to_config_value(),
                "--api-key-role",
                "admin",
            ],
        );
        let keys = reloader_for(&cli);
        assert!(
            keys.current().authenticate(override_key.expose()).is_some(),
            "the override key authenticates at boot"
        );

        // Rewrite the file without it — nothing about the file can carry an override.
        rewrite_config(&dir, &security_toml(true, &[(&file_key, "admin")]));
        keys.reload().unwrap();
        assert!(
            keys.current().authenticate(override_key.expose()).is_some(),
            "the override key must survive a reload of the file"
        );
    }

    /// Sections the swap cannot move are named in the report rather than left to surprise
    /// the operator who changed them.
    #[test]
    fn startup_bound_security_fields_changed_on_disk_are_reported() {
        let key_a = ApiKey::generate().unwrap();
        let (dir, cli) = config_file(&security_toml(true, &[(&key_a, "admin")]));
        let keys = reloader_for(&cli);

        let mut toml = String::from(
            "[node]\nprofile = \"local\"\n\n[security]\nenabled = true\n\n\
             [security.limits]\nmax_search_limit = 500\n",
        );
        toml.push_str(&format!(
            "\n[[security.api_keys]]\nkey_hash = \"{}\"\nrole = \"admin\"\n",
            key_a.digest().to_config_value()
        ));
        rewrite_config(&dir, &toml);

        let report = keys.reload().unwrap();
        assert_eq!(report.not_applied, vec!["security.limits"]);
        // ...and the key material itself still moved.
        assert!(keys.current().authenticate(key_a.expose()).is_some());
    }

    /// Tenant quotas move with the keys, through the handle the node holds, and a tenant added
    /// in an included file arrives with its ceiling.
    #[test]
    fn a_reload_swaps_tenant_quotas_in_the_handle_the_node_holds() {
        let key_a = ApiKey::generate().unwrap();
        let mut toml = security_toml(true, &[(&key_a, "admin")]);
        toml.push_str("\n[security.tenants.acme]\nmax_indexes = 2\n");
        let (dir, cli) = config_file(&format!("include = [\"keys.d/*.toml\"]\n{toml}"));
        std::fs::create_dir(dir.path().join("keys.d")).unwrap();
        let keys = reloader_for(&cli);
        let limits = keys.tenant_limits();
        assert_eq!(limits.load()["acme"].max_indexes, 2);

        rewrite_config(
            &dir,
            &format!(
                "include = [\"keys.d/*.toml\"]\n{}",
                toml.replace("max_indexes = 2", "max_indexes = 7")
            ),
        );
        std::fs::write(
            dir.path().join("keys.d/beta.toml"),
            "[security.tenants.beta]\nmax_bytes = 1000\n",
        )
        .unwrap();

        let report = keys.reload().unwrap();
        assert!(report.not_applied.is_empty(), "{:?}", report.not_applied);
        assert_eq!(limits.load()["acme"].max_indexes, 7);
        assert_eq!(limits.load()["beta"].max_bytes, 1000);
    }

    /// A refused reload leaves the quotas as they were, as it leaves the ring.
    #[test]
    fn a_refused_reload_leaves_tenant_quotas_alone() {
        let key_a = ApiKey::generate().unwrap();
        let mut toml = security_toml(true, &[(&key_a, "admin")]);
        toml.push_str("\n[security.tenants.acme]\nmax_indexes = 2\n");
        let (dir, cli) = config_file(&toml);
        let keys = reloader_for(&cli);

        rewrite_config(
            &dir,
            &format!(
                "{}[[security.api_keys]]\nrole = \"reader\"\n",
                toml.replace("= 2", "= 9")
            ),
        );
        assert!(keys.reload().is_err());
        assert_eq!(keys.tenant_limits().load()["acme"].max_indexes, 2);
    }

    /// `enabled` lives inside the ring, so flipping it is part of what a reload can do —
    /// including turning authentication on for a node that booted without it.
    #[test]
    fn enabled_moves_with_the_ring() {
        let key_a = ApiKey::generate().unwrap();
        let (dir, cli) = config_file(&security_toml(false, &[]));
        let keys = reloader_for(&cli);
        assert!(!keys.current().enabled());

        rewrite_config(&dir, &security_toml(true, &[(&key_a, "admin")]));
        let report = keys.reload().unwrap();
        assert!(report.enabled);
        assert!(keys.current().enabled());
        assert!(keys.current().authenticate(key_a.expose()).is_some());
    }

    fn list(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| item.to_string()).collect()
    }

    /// A key of `role`, in `tenant` if given, with its own `allowed_indexes` if given.
    fn tenant_key(role: Role, tenant: Option<&str>, indexes: Option<&[&str]>) -> ApiKeyConfig {
        ApiKeyConfig {
            key_hash: Some(ApiKey::generate().unwrap().digest().to_config_value()),
            role: Some(role),
            tenant: tenant.map(str::to_string),
            allowed_indexes: indexes.map(list),
            ..blank_key()
        }
    }

    /// `[security]` with `tenants` as `(name, allowed_indexes)` and the given keys.
    fn scoped(tenants: &[(&str, Option<&[&str]>)], keys: Vec<ApiKeyConfig>) -> SecurityConfig {
        SecurityConfig {
            enabled: true,
            api_keys: keys,
            tenants: tenants
                .iter()
                .map(|(name, indexes)| {
                    (
                        name.to_string(),
                        TenantQuota {
                            allowed_indexes: indexes.map(list),
                            ..Default::default()
                        },
                    )
                })
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn an_index_scope_takes_exact_names_and_trailing_prefixes_only() {
        let scope =
            IndexScope::parse(&list(&["logs-*", "audit"]), &IndexGroups::default()).unwrap();
        assert!(scope.allows("logs-2026"));
        assert!(scope.allows("logs-"));
        assert!(scope.allows("audit"));
        assert!(!scope.allows("audit-2026"));
        assert!(!scope.allows("log"));
        assert_eq!(scope.to_string(), "logs-*, audit");

        for bad in [&["*"][..], &["lo*gs"], &["logs-**"], &["  ", ""]] {
            assert!(
                IndexScope::parse(&list(bad), &IndexGroups::default()).is_err(),
                "{bad:?}"
            );
        }
    }

    /// The case tenants exist for: a key minted with no list of its own reaches its tenant's
    /// indexes and nobody else's.
    #[test]
    fn a_tenant_scope_bounds_a_key_with_no_list_of_its_own() {
        let ring = scoped(
            &[("acme", Some(&["acme-*"]))],
            vec![tenant_key(Role::Writer, Some("acme"), None)],
        )
        .load_keyring()
        .unwrap();
        let key = &ring.entries()[0];
        assert!(key.allows_index("acme-docs"));
        assert!(!key.allows_index("beta-docs"));
        assert!(key.is_index_scoped());
        assert_eq!(key.scope_summary(), "acme-* (tenant)");
    }

    #[test]
    fn a_key_narrows_within_its_tenant_scope() {
        let ring = scoped(
            &[("acme", Some(&["acme-*"]))],
            vec![
                tenant_key(Role::Reader, Some("acme"), Some(&["acme-wiki"])),
                tenant_key(Role::Reader, Some("acme"), Some(&["acme-eu-*"])),
            ],
        )
        .load_keyring()
        .unwrap();
        assert!(ring.entries()[0].allows_index("acme-wiki"));
        assert!(!ring.entries()[0].allows_index("acme-docs"));
        assert!(ring.entries()[1].allows_index("acme-eu-docs"));
        assert!(!ring.entries()[1].allows_index("acme-us-docs"));
        assert_eq!(
            ring.entries()[0].scope_summary(),
            "acme-wiki (within tenant acme-*)"
        );
    }

    #[test]
    fn a_key_list_or_override_past_its_tenant_scope_is_refused() {
        for indexes in [&["beta-docs"][..], &["acme-docs", "beta-docs"], &["a*"]] {
            let err = scoped(
                &[("acme", Some(&["acme-*"]))],
                vec![tenant_key(Role::Reader, Some("acme"), Some(indexes))],
            )
            .load_keyring()
            .unwrap_err();
            let err = format!("{err:#}");
            assert!(err.contains("outside tenant 'acme'"), "{indexes:?}: {err}");
        }

        let mut key = tenant_key(Role::Writer, Some("acme"), None);
        key.index_overrides = Some([("beta-audit".to_string(), Role::Reader)].into());
        let err = scoped(&[("acme", Some(&["acme-*"]))], vec![key])
            .load_keyring()
            .unwrap_err();
        let err = format!("{err:#}");
        assert!(err.contains("index_overrides names 'beta-audit'"), "{err}");
    }

    #[test]
    fn overlapping_tenant_scopes_are_refused() {
        for (a, b) in [
            (&["acme-*"][..], &["acme-eu-*"][..]),
            (&["acme-*"], &["acme-x"]),
            (&["shared"], &["beta-*", "shared"]),
        ] {
            let err = scoped(&[("acme", Some(a)), ("beta", Some(b))], vec![])
                .load_keyring()
                .unwrap_err();
            let err = format!("{err:#}");
            assert!(err.contains("overlaps tenant"), "{a:?} {b:?}: {err}");
        }
        assert!(
            scoped(
                &[("acme", Some(&["acme-*"])), ("beta", Some(&["beta-*"]))],
                vec![]
            )
            .load_keyring()
            .is_ok()
        );
    }

    /// A key with no tenant is scoped by its own list alone. A tenant that declares no scope,
    /// and one a key names with no table at all, is scoped to `<tenant>-*`, as one the API
    /// makes is: a tenant bounding nothing would let its keys reach every index.
    #[test]
    fn a_tenant_with_no_scope_is_scoped_to_its_own_name() {
        let ring = scoped(
            &[("acme", None)],
            vec![
                tenant_key(Role::Reader, None, Some(&["logs-*"])),
                tenant_key(Role::Reader, Some("acme"), None),
                tenant_key(Role::Reader, Some("beta"), None),
            ],
        )
        .load_keyring()
        .unwrap();
        assert!(ring.entries()[0].allows_index("logs-2026"));
        assert!(!ring.entries()[0].allows_index("audit"));
        assert!(ring.entries()[1].allows_index("acme-docs"));
        assert!(!ring.entries()[1].allows_index("anything"));
        assert!(ring.entries()[1].is_index_scoped());
        assert!(ring.entries()[2].allows_index("beta-docs"));
        assert!(!ring.entries()[2].allows_index("acme-docs"));

        // A key list past the default scope is refused as past a declared one.
        let err = scoped(
            &[("acme", None)],
            vec![tenant_key(Role::Reader, Some("acme"), Some(&["beta-docs"]))],
        )
        .load_keyring()
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("outside tenant 'acme'"),
            "{err:#}"
        );

        // Two default scopes overlap when one tenant's name extends the other's.
        let err = scoped(
            &[("acme", None)],
            vec![tenant_key(Role::Reader, Some("acme-eu"), None)],
        )
        .load_keyring()
        .unwrap_err();
        let err = format!("{err:#}");
        assert!(err.contains("overlaps"), "{err}");
        assert!(err.contains("named by a key"), "{err}");
    }

    /// `provisioner` manages tenants and their keys and touches no data; `admin` can do both.
    #[test]
    fn a_provisioner_holds_key_manage_and_nothing_else() {
        assert_eq!(Role::Provisioner.capabilities(), &[Capability::KeyManage]);
        assert!(Role::Admin.has(Capability::KeyManage));
        assert!(!Role::Writer.has(Capability::KeyManage));
        assert_eq!(Role::parse("provisioner"), Ok(Role::Provisioner));
        assert_eq!(Capability::KeyManage.as_str(), "key-manage");
    }

    #[test]
    fn allowed_tenants_bounds_a_key_manage_key_by_name_or_prefix() {
        let mut key = tenant_key(Role::Provisioner, None, None);
        key.allowed_tenants = Some(list(&["partner-x-*", "acme"]));
        let ring = scoped(&[], vec![key, tenant_key(Role::Provisioner, None, None)])
            .load_keyring()
            .unwrap();
        let bounded = &ring.entries()[0];
        assert!(bounded.allows_tenant("partner-x-acme"));
        assert!(bounded.allows_tenant("acme"));
        assert!(!bounded.allows_tenant("beta"));
        assert!(ring.entries()[1].allows_tenant("beta"));
    }

    /// On a key that cannot manage tenants the field would read as a restriction and be none;
    /// empty, it would read as none and mean everything refused.
    /// A provisioner carrying `tenant` administers that tenant alone; `allowed_tenants` on it
    /// is refused, and an admin carrying a tenant is no administrator (R9).
    #[test]
    fn a_provisioner_with_a_tenant_administers_it_alone() {
        let ring = scoped(
            &[("acme", None)],
            vec![
                tenant_key(Role::Provisioner, Some("acme"), None),
                tenant_key(Role::Admin, Some("acme"), None),
            ],
        )
        .load_keyring()
        .unwrap();
        let administrator = &ring.entries()[0];
        assert_eq!(administrator.administers(), Some("acme"));
        assert!(administrator.allows_tenant("acme"));
        assert!(!administrator.allows_tenant("beta"));
        assert!(administrator.is_tenant_scoped());
        let admin = &ring.entries()[1];
        assert_eq!(admin.administers(), None);
        assert!(admin.allows_tenant("beta"));

        let mut key = tenant_key(Role::Provisioner, Some("acme"), None);
        key.allowed_tenants = Some(list(&["acme"]));
        let err = format!(
            "{:#}",
            scoped(&[("acme", None)], vec![key])
                .load_keyring()
                .unwrap_err()
        );
        assert!(err.contains("administers that tenant alone"), "{err}");
    }

    #[test]
    fn allowed_tenants_is_refused_empty_or_on_a_key_that_manages_none() {
        let mut writer = tenant_key(Role::Writer, None, None);
        writer.allowed_tenants = Some(list(&["acme"]));
        let err = format!(
            "{:#}",
            scoped(&[], vec![writer]).load_keyring().unwrap_err()
        );
        assert!(err.contains("allowed_tenants"), "{err}");
        assert!(err.contains("'writer' manages none"), "{err}");

        for bad in [&[][..], &["*"]] {
            let mut key = tenant_key(Role::Provisioner, None, None);
            key.allowed_tenants = Some(list(bad));
            let err = format!("{:#}", scoped(&[], vec![key]).load_keyring().unwrap_err());
            assert!(err.contains("allowed_tenants"), "{bad:?}: {err}");
        }
    }

    /// A writer scoped `acme-*`, with `overrides`, loaded beside `groups`.
    fn overridden(
        overrides: &[(&str, Role)],
        groups: &[(&str, &[&str])],
    ) -> anyhow::Result<KeyRing> {
        let mut key = tenant_key(Role::Writer, None, Some(&["acme-*"]));
        key.index_overrides = Some(
            overrides
                .iter()
                .map(|(index, role)| (index.to_string(), *role))
                .collect(),
        );
        grouped(groups, scoped(&[], vec![key])).load_keyring()
    }

    /// `[security.groups]` added to `config`.
    fn grouped(groups: &[(&str, &[&str])], mut config: SecurityConfig) -> SecurityConfig {
        config.groups = groups
            .iter()
            .map(|(name, indexes)| {
                (
                    name.to_string(),
                    GroupConfig {
                        indexes: list(indexes),
                    },
                )
            })
            .collect();
        config
    }

    /// An override takes an index name, a prefix or a group. A name no index can have passes
    /// the scope check as text and then matches nothing: the key would keep its whole role
    /// everywhere.
    #[test]
    fn an_override_no_index_can_match_is_refused() {
        for name in ["a b", "acme/../x", "*", "a b*", "-acme*"] {
            let err = format!(
                "{:#}",
                overridden(&[(name, Role::Reader)], &[]).unwrap_err()
            );
            assert!(
                err.contains("index_overrides:") && err.contains("can match no index")
                    || err.contains("every index"),
                "{name}: {err}"
            );
        }
        let err = format!(
            "{:#}",
            overridden(&[("@x", Role::Reader)], &[]).unwrap_err()
        );
        assert!(err.contains("names group '@x', which no"), "{err}");

        let ring = overridden(&[("acme-audit", Role::Reader)], &[]).unwrap();
        let entry = &ring.entries()[0];
        assert!(entry.has_on(Capability::Write, "acme-docs"));
        assert!(!entry.has_on(Capability::Write, "acme-audit"));
    }

    /// Overrides on a prefix and on a group's members. Where several match one index, every
    /// one must hold the capability: the most restrictive wins, whatever the order.
    #[test]
    fn overrides_on_prefixes_and_groups_take_the_least_role() {
        let groups: &[(&str, &[&str])] = &[("archive", &["acme-2024", "acme-old-*"])];
        let ring = overridden(
            &[
                ("acme-audit-*", Role::Reader),
                ("acme-*", Role::Writer),
                ("@archive", Role::Reader),
            ],
            groups,
        )
        .unwrap();
        let entry = &ring.entries()[0];
        for index in ["acme-docs", "acme-2025"] {
            assert!(entry.has_on(Capability::Write, index), "{index}");
            assert_eq!(entry.role_on(index), Role::Writer, "{index}");
        }
        for index in ["acme-audit-1", "acme-2024", "acme-old-scans"] {
            assert!(!entry.has_on(Capability::Write, index), "{index}");
            assert!(entry.has_on(Capability::Read, index), "{index}");
            assert_eq!(entry.role_on(index), Role::Reader, "{index}");
        }

        // An admin key, a writer group and a reader name inside it: the name is read-only.
        let mut admin = tenant_key(Role::Admin, None, None);
        admin.index_overrides = Some(
            [
                ("@bulletin".to_string(), Role::Writer),
                ("bulletin_hr".to_string(), Role::Reader),
            ]
            .into(),
        );
        let ring = grouped(
            &[("bulletin", &["bulletin_hr", "bulletin_it"])],
            scoped(&[], vec![admin]),
        )
        .load_keyring()
        .unwrap();
        let entry = &ring.entries()[0];
        assert!(!entry.has_on(Capability::Write, "bulletin_hr"));
        assert!(entry.has_on(Capability::Write, "bulletin_it"));
        assert!(!entry.has_on(Capability::IndexAdmin, "bulletin_it"));
        assert!(entry.has_on(Capability::IndexAdmin, "laws"));

        // A group none of whose members the key reaches protects nothing, and is refused.
        let err = format!(
            "{:#}",
            overridden(&[("@other", Role::Reader)], &[("other", &["beta-x"])]).unwrap_err()
        );
        assert!(err.contains("which is not in allowed_indexes"), "{err}");
    }

    /// A system index is reached by a key that names it, and by no other: not by one with no
    /// list, whatever its role, nor through a prefix or `*`.
    #[test]
    fn a_system_index_is_reached_only_by_name() {
        let load = |scope: Option<&[&str]>| {
            grouped(
                &[("desk", &["_notes", "wiki"])],
                scoped(&[], vec![tenant_key(Role::Admin, None, scope)]),
            )
            .load_keyring()
        };
        for (scope, reached, refused) in [
            (None, &["docs"][..], &["_notes"][..]),
            (Some(&["n*"][..]), &["notes"], &["_notes"]),
            (Some(&["_notes"]), &["_notes"], &["docs", "_notes2"]),
            (Some(&["*", "_notes"]), &["docs", "_notes"], &["_other"]),
            (Some(&["*", "_n*"]), &["docs", "_notes"], &["_other"]),
            (Some(&["*", "_*"]), &["docs", "_notes", "_other"], &[]),
            (Some(&["*", "@desk"]), &["docs", "_notes"], &["_other"]),
        ] {
            let ring = load(scope).unwrap();
            let entry = &ring.entries()[0];
            for index in reached {
                assert!(entry.allows_index(index), "{scope:?} {index}");
            }
            for index in refused {
                assert!(!entry.allows_index(index), "{scope:?} {index}");
            }
        }
        // `*` says nothing without a system index beside it.
        for scope in [&["*"][..], &["*", "docs"]] {
            let err = format!("{:#}", load(Some(scope)).unwrap_err());
            assert!(err.contains("'*' alone is not a scope"), "{err}");
            assert!(IndexScope::check_written(&list(scope)).is_err());
        }
        assert!(IndexScope::check_written(&list(&["*", "_notes"])).is_ok());

        // What a key does not reach is not its to grant.
        let outside = |own: Option<&[&str]>, grant: Option<&[&str]>| {
            let ring = load(own).unwrap();
            ring.entries()[0].grant_outside(grant.map(list).as_deref(), ring.groups(), None)
        };
        assert_eq!(outside(None, None), None);
        assert_eq!(outside(None, Some(&["docs"])), None);
        assert_eq!(outside(None, Some(&["_notes"])).unwrap(), "'_notes'");
        assert_eq!(outside(None, Some(&["*", "_n*"])).unwrap(), "'_n*'");
        assert_eq!(outside(Some(&["*", "_notes"]), None), None);
        assert_eq!(outside(Some(&["*", "_notes"]), Some(&["_notes"])), None);
        assert_eq!(outside(Some(&["_notes"]), None).unwrap(), "every index");

        // An override of one the key does not reach protects nothing.
        let mut admin = tenant_key(Role::Admin, None, None);
        admin.index_overrides = Some([("_notes".to_string(), Role::Reader)].into());
        let err = format!(
            "{:#}",
            scoped(&[], vec![admin.clone()]).load_keyring().unwrap_err()
        );
        assert!(err.contains("a system index"), "{err}");
        admin.allowed_indexes = Some(list(&["*", "_notes"]));
        let ring = scoped(&[], vec![admin]).load_keyring().unwrap();
        assert!(!ring.entries()[0].has_on(Capability::Write, "_notes"));
        assert!(ring.entries()[0].has_on(Capability::Write, "docs"));
    }

    /// A scope names groups as `@name`; the gate sees the members, a listing sees the name.
    #[test]
    fn groups_expand_names_prefixes_and_nested_groups() {
        let groups: &[(&str, &[&str])] = &[
            ("bulletin", &["bulletin_hr", " bulletin_it "]),
            ("catalog", &["@bulletin", "laws", "acts-*", "bulletin_hr"]),
        ];
        let ring = grouped(
            groups,
            scoped(
                &[],
                vec![tenant_key(Role::Reader, None, Some(&["@catalog"]))],
            ),
        )
        .load_keyring()
        .unwrap();
        let entry = &ring.entries()[0];
        for index in ["bulletin_hr", "bulletin_it", "laws", "acts-2026"] {
            assert!(entry.allows_index(index), "{index}");
        }
        for index in ["bulletin", "law", "acts", "docs"] {
            assert!(!entry.allows_index(index), "{index}");
        }
        assert_eq!(entry.scope_summary(), "@catalog");
        assert_eq!(
            ring.groups().members("catalog").unwrap(),
            ["bulletin_hr", "bulletin_it", "laws", "acts-*"]
        );
    }

    #[test]
    fn a_group_cycle_an_unknown_group_and_a_bad_group_are_refused() {
        let load = |groups: &[(&str, &[&str])], scope: &[&str]| {
            let key = tenant_key(Role::Reader, None, Some(scope));
            format!(
                "{:#}",
                grouped(groups, scoped(&[], vec![key]))
                    .load_keyring()
                    .unwrap_err()
            )
        };
        let err = load(
            &[("a", &["@b"]), ("b", &["x", "@c"]), ("c", &["@a"])],
            &["x"],
        );
        assert!(err.contains("@a → @b → @c → @a"), "{err}");
        let err = load(&[("self", &["@self"])], &["x"]);
        assert!(err.contains("@self → @self"), "{err}");

        let err = load(&[("a", &["@missing"])], &["x"]);
        assert!(
            err.contains("[security.groups.a]: names group '@missing'"),
            "{err}"
        );
        let err = load(&[], &["@missing"]);
        assert!(
            err.contains("allowed_indexes names group '@missing'"),
            "{err}"
        );

        for (name, members, says) in [
            ("a b", &["x"][..], "is not a group name"),
            ("a", &["a b"], "can match no index"),
            ("a", &["*"], "every index"),
            ("a", &["x*y"], "only at the end"),
            ("a", &[], "indexes is empty"),
            ("a", &["  "], "indexes is empty"),
        ] {
            let err = load(&[(name, members)], &["x"]);
            assert!(err.contains(says), "{name} {members:?}: {err}");
        }

        // allowed_tenants names tenants, and takes no group of indexes.
        let mut key = tenant_key(Role::Provisioner, None, None);
        key.allowed_tenants = Some(list(&["@acme"]));
        let err = format!(
            "{:#}",
            grouped(&[("acme", &["x"])], scoped(&[], vec![key]))
                .load_keyring()
                .unwrap_err()
        );
        assert!(err.contains("allowed_tenants takes names"), "{err}");
    }

    /// Tenant scopes may not overlap, and a group does not hide an overlap: the check runs on
    /// what the groups expand to, and names the group.
    #[test]
    fn a_tenant_overlap_through_a_group_is_refused() {
        let config = grouped(
            &[("bulletin", &["bulletin_hr", "acme-news"])],
            scoped(
                &[
                    ("acme", Some(&["acme-*"])),
                    ("publisher", Some(&["@bulletin"])),
                ],
                vec![],
            ),
        );
        let err = format!("{:#}", config.load_keyring().unwrap_err());
        assert!(err.contains("'acme-news' (in @bulletin)"), "{err}");

        // Within a tenant's scope by way of a group, a key narrows to it.
        let config = grouped(
            &[("bulletin", &["bulletin_hr", "bulletin_it"])],
            scoped(
                &[("publisher", Some(&["@bulletin"]))],
                vec![
                    tenant_key(Role::Writer, Some("publisher"), Some(&["bulletin_hr"])),
                    tenant_key(Role::Writer, Some("publisher"), None),
                ],
            ),
        );
        let ring = config.load_keyring().unwrap();
        assert!(!ring.entries()[0].allows_index("bulletin_it"));
        assert!(ring.entries()[1].allows_index("bulletin_it"));
        assert!(!ring.entries()[1].allows_index("laws"));
        assert_eq!(ring.entries()[1].scope_summary(), "@bulletin (tenant)");
    }

    /// `keygen` cannot see the config's groups: it checks a group's name, and the loader
    /// resolves it.
    #[test]
    fn keygen_checks_a_group_by_its_name() {
        assert!(IndexScope::check_written(&list(&["@catalog", "docs-*"])).is_ok());
        for bad in [&["@a b"][..], &["*"], &[" "], &[]] {
            assert!(IndexScope::check_written(&list(bad)).is_err(), "{bad:?}");
        }
    }

    /// An override cannot grant a writer `key-manage` on an index any more than `admin`.
    #[test]
    fn an_override_to_provisioner_is_a_widening_and_refused() {
        let mut key = tenant_key(Role::Reader, None, None);
        key.index_overrides = Some([("docs".to_string(), Role::Provisioner)].into());
        let err = format!("{:#}", scoped(&[], vec![key]).load_keyring().unwrap_err());
        assert!(err.contains("key-manage"), "{err}");
    }

    /// Read shares reach past a tenant's scope for `read` alone: two tenants may share one
    /// index, a key's own list narrows its shares and may name them, a list past both is still
    /// refused, and a share must parse (R10).
    #[test]
    fn read_shares_reach_past_the_scope_for_read_alone() {
        let shared = |tenant: &str, shares: &[&str]| {
            (
                tenant.to_string(),
                TenantQuota {
                    read_shares: Some(list(shares)),
                    ..Default::default()
                },
            )
        };
        let mut narrowed = tenant_key(Role::Writer, Some("acme"), Some(&["acme-docs", "catalog"]));
        narrowed.label = Some("narrowed".to_string());
        let config = SecurityConfig {
            enabled: true,
            api_keys: vec![
                tenant_key(Role::Writer, Some("acme"), None),
                tenant_key(Role::Reader, Some("beta"), None),
                narrowed,
            ],
            tenants: [
                shared("acme", &["catalog", "laws-*"]),
                shared("beta", &["catalog"]),
            ]
            .into(),
            ..Default::default()
        };
        let ring = config.load_keyring().unwrap();
        let acme = &ring.entries()[0];
        assert!(acme.allows_index("catalog"));
        assert!(acme.allows_index("laws-hr"));
        assert!(acme.shared_only("catalog"));
        assert!(!acme.shared_only("acme-docs"));
        assert!(acme.has_on(Capability::Read, "catalog"));
        assert!(!acme.has_on(Capability::Write, "catalog"));
        assert!(acme.has_on(Capability::Write, "acme-docs"));
        assert_eq!(acme.role_on("catalog"), Role::Reader);
        assert_eq!(acme.role_on("acme-docs"), Role::Writer);
        assert!(!acme.allows_index("beta-docs"));
        assert!(
            acme.scope_summary().contains("read shares catalog"),
            "{}",
            acme.scope_summary()
        );
        assert!(ring.entries()[1].allows_index("catalog"));
        let narrowed = &ring.entries()[2];
        assert!(narrowed.allows_index("catalog"));
        assert!(!narrowed.allows_index("laws-hr"));
        assert!(!narrowed.allows_index("acme-wiki"));

        let past = SecurityConfig {
            api_keys: vec![tenant_key(Role::Reader, Some("acme"), Some(&["beta-docs"]))],
            ..config.clone()
        };
        let err = format!("{:#}", past.load_keyring().unwrap_err());
        assert!(err.contains("scope and read shares"), "{err}");

        let bad = SecurityConfig {
            api_keys: vec![],
            tenants: [shared("acme", &["@nothing"])].into(),
            ..config
        };
        let err = format!("{:#}", bad.load_keyring().unwrap_err());
        assert!(err.contains("read_shares"), "{err}");
    }

    /// R11: a key's own `disabled`, its tenant's, and its `expires_at` decide whether it may be
    /// used, against the clock; a key past its expiry is expired whatever else is said of it.
    #[test]
    fn a_key_is_suspended_by_itself_or_its_tenant_and_expires_at_its_instant() {
        let at = parse_expiry("2027-03-31T23:59:59+02:00").unwrap();
        assert_eq!(format_expiry(at), "2027-03-31T21:59:59Z");
        let mut suspended = tenant_key(Role::Writer, Some("acme"), None);
        suspended.disabled = true;
        let mut expiring = tenant_key(Role::Reader, None, Some(&["docs"]));
        expiring.expires_at = Some("2027-03-31T23:59:59+02:00".to_string());
        let mut both = tenant_key(Role::Reader, None, Some(&["docs"]));
        both.disabled = true;
        both.expires_at = expiring.expires_at.clone();
        let config = SecurityConfig {
            enabled: true,
            api_keys: vec![
                suspended,
                tenant_key(Role::Writer, Some("acme"), None),
                tenant_key(Role::Writer, Some("beta"), None),
                expiring,
                both,
            ],
            tenants: [(
                "beta".to_string(),
                TenantQuota {
                    disabled: true,
                    ..Default::default()
                },
            )]
            .into(),
            ..Default::default()
        };
        let ring = config.load_keyring().unwrap();
        let now = at - chrono::Duration::seconds(1);
        let standing: Vec<KeyStanding> = ring.entries().iter().map(|e| e.standing(now)).collect();
        assert_eq!(
            standing,
            [
                KeyStanding::Suspended,
                KeyStanding::Live,
                KeyStanding::TenantSuspended("beta".to_string()),
                KeyStanding::Live,
                KeyStanding::Suspended,
            ]
        );
        for when in [at, at + chrono::Duration::days(1)] {
            assert_eq!(ring.entries()[3].standing(when), KeyStanding::Expired(at));
            assert_eq!(ring.entries()[4].standing(when), KeyStanding::Expired(at));
        }
        assert!(ring.entries()[0].disabled());
        assert_eq!(ring.entries()[3].expires_at(), Some(at));
        let reason = KeyStanding::TenantSuspended("beta".into())
            .refusal()
            .unwrap();
        assert!(reason.contains("tenant 'beta' is suspended"), "{reason}");
        assert!(KeyStanding::Live.refusal().is_none());

        let mut malformed = tenant_key(Role::Reader, None, Some(&["docs"]));
        malformed.expires_at = Some("31.3.2027".to_string());
        let bad = SecurityConfig {
            api_keys: vec![malformed],
            ..config
        };
        let err = format!("{:#}", bad.load_keyring().unwrap_err());
        assert!(
            err.contains("expires_at '31.3.2027' is not an RFC 3339"),
            "{err}"
        );
    }

    /// R12: a key's and a tenant's limits load into what the rate limiter charges; a key's rate
    /// lies within its tenant's, and a burst without its rate is refused.
    #[test]
    fn limits_load_per_key_and_per_tenant_and_a_key_stays_within_its_tenant() {
        use crate::ratelimit::{CallerRates, MeterRates, Rate, RateLimits};
        let writes = |per_minute: u32, burst: Option<u32>| RateLimits {
            write_documents_per_minute: Some(per_minute),
            write_burst: burst,
            ..Default::default()
        };
        let mut sync = tenant_key(Role::Writer, None, Some(&["docs"]));
        sync.limits = Some(writes(120_000, Some(20_000)));
        let mut ana = tenant_key(Role::Writer, Some("acme"), None);
        ana.limits = Some(writes(300, None));
        let plain = tenant_key(Role::Reader, None, Some(&["docs"]));
        let bo = tenant_key(Role::Reader, Some("acme"), None);
        let config = SecurityConfig {
            enabled: true,
            api_keys: vec![sync, ana, plain, bo],
            tenants: [(
                "acme".to_string(),
                TenantQuota {
                    limits: Some(writes(600, Some(1_000))),
                    ..Default::default()
                },
            )]
            .into(),
            ..Default::default()
        };
        let ring = config.load_keyring().unwrap();
        let id = |n: usize| ring.entries()[n].key_id();
        let acme = Some((
            "acme".to_string(),
            MeterRates {
                tools: None,
                writes: Some(Rate {
                    per_minute: 600,
                    burst: 1_000,
                }),
            },
        ));
        assert_eq!(
            ring.rates_of(&id(0)).unwrap().key.writes,
            Some(Rate {
                per_minute: 120_000,
                burst: 20_000
            })
        );
        assert_eq!(
            ring.rates_of(&id(1)),
            Some(CallerRates {
                key: MeterRates {
                    tools: None,
                    writes: Some(Rate {
                        per_minute: 300,
                        burst: 0
                    }),
                },
                tenant: acme.clone(),
            })
        );
        assert_eq!(
            ring.rates_of(&id(2)),
            None,
            "no rate of its own: the defaults"
        );
        assert_eq!(
            ring.rates_of(&id(3)),
            Some(CallerRates {
                key: MeterRates::default(),
                tenant: acme,
            })
        );

        for (limits, why) in [
            (
                writes(601, None),
                "writes 601/min is past 600/min, burst 1000",
            ),
            (writes(0, None), "writes unmetered is past"),
            (
                RateLimits {
                    write_burst: Some(5),
                    ..Default::default()
                },
                "write_burst without write_documents_per_minute",
            ),
        ] {
            let mut past = tenant_key(Role::Writer, Some("acme"), None);
            past.limits = Some(limits);
            let bad = SecurityConfig {
                api_keys: vec![past],
                ..config.clone()
            };
            let err = format!("{:#}", bad.load_keyring().unwrap_err());
            assert!(err.contains(why), "{err}");
        }
    }

    /// `maintainer` sits between `admin` and `writer`: it holds `index-admin` besides read and
    /// write, and neither node administration nor key management (R8).
    #[test]
    fn a_maintainer_holds_index_admin_and_neither_node_nor_key_management() {
        assert_eq!(
            Role::Maintainer.capabilities(),
            &[Capability::Read, Capability::Write, Capability::IndexAdmin]
        );
        assert!(!Role::Maintainer.has(Capability::NodeAdmin));
        assert!(!Role::Maintainer.has(Capability::KeyManage));
        assert_eq!(Role::parse("maintainer"), Ok(Role::Maintainer));
        assert_eq!(Role::Maintainer.as_str(), "maintainer");
        assert_eq!(Role::ALL[1], Role::Maintainer);

        // Each data role holds the next one's capabilities.
        for pair in Role::ALL[..4].windows(2) {
            let (above, below) = (pair[0], pair[1]);
            for capability in below.capabilities() {
                assert!(
                    above.has(*capability),
                    "{above} lacks {}",
                    capability.as_str()
                );
            }
        }
    }

    /// An override reaches below a maintainer and an admin down to `maintainer`; it never
    /// gives a writer `index-admin` (R8).
    #[test]
    fn a_maintainer_override_subtracts_and_never_widens() {
        let mut maintainer = tenant_key(Role::Maintainer, None, Some(&["docs-*"]));
        maintainer.index_overrides = Some(
            [
                ("docs-audit".to_string(), Role::Writer),
                ("docs-archive".to_string(), Role::Reader),
            ]
            .into(),
        );
        let mut admin = tenant_key(Role::Admin, None, None);
        admin.index_overrides = Some([("laws".to_string(), Role::Maintainer)].into());
        let ring = scoped(&[], vec![maintainer, admin]).load_keyring().unwrap();
        let entry = &ring.entries()[0];
        assert!(entry.has_on(Capability::IndexAdmin, "docs-hr"));
        assert!(!entry.has_on(Capability::IndexAdmin, "docs-audit"));
        assert!(entry.has_on(Capability::Write, "docs-audit"));
        assert!(!entry.has_on(Capability::Write, "docs-archive"));
        assert_eq!(entry.role_on("docs-audit"), Role::Writer);
        let admin = &ring.entries()[1];
        assert!(admin.has_on(Capability::IndexAdmin, "laws"));
        assert!(!admin.has_on(Capability::NodeAdmin, "laws"));
        assert!(admin.has(Capability::NodeAdmin));

        let mut writer = tenant_key(Role::Writer, None, Some(&["docs-*"]));
        writer.index_overrides = Some([("docs-hr".to_string(), Role::Maintainer)].into());
        let err = format!(
            "{:#}",
            scoped(&[], vec![writer]).load_keyring().unwrap_err()
        );
        assert!(err.contains("index-admin"), "{err}");
    }

    /// Every optional field unset, so a test names only what it is about.
    fn blank_key() -> ApiKeyConfig {
        ApiKeyConfig {
            key_hash: None,
            key_hash_file: None,
            role: None,
            label: None,
            allowed_indexes: None,
            index_overrides: None,
            tenant: None,
            allowed_tenants: None,
            disabled: false,
            expires_at: None,
            limits: None,
            source: None,
        }
    }
}
