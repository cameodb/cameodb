//! `include` — key and tenant files beside the main config.
//!
//! The main file is the operator's. Keys and tenants change far more often than anything else
//! in it, and are written by whoever provisions them — an operator splitting one file per
//! tenant, or the node itself on behalf of a provisioning service — so they can live in files of
//! their own, named from the main file:
//!
//! ```toml
//! include = ["keys.d/*.toml"]
//! ```
//!
//! An included file **adds**: `[[security.api_keys]]` entries, `[security.tenants.<name>]` and
//! `[security.groups.<name>]` tables, and the `[provisioning]` stamp of a file the node wrote.
//! Nothing else is accepted, so an included file cannot move a port, a profile or `[security]
//! enabled`, and nothing in it overrides what another file says — a tenant, a group or a digest
//! defined twice is refused, naming both files. Merging by addition only is what keeps "why does this setting have this value" a
//! question with one file for an answer.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use super::CameoDbConfig;
use crate::auth::{ApiKeyConfig, GroupConfig, ProvisioningStamp, TenantQuota, TenantSource};

/// Tenant names a `[security.managed_files] tenant` name is tried with: an `include` pattern has to read
/// back the file of every one of them, so a pattern that happens to match one name and not
/// another is caught at startup rather than on the tenant it misses.
const SAMPLE_TENANTS: &[&str] = &["t", "0", "acme", "a.b_c-d"];

/// A file the node is about to write, or delete, among those `include` names.
#[derive(Clone, Copy)]
pub struct PlannedFile<'a> {
    pub path: &'a Path,
    /// `None` when it is to be deleted.
    pub content: Option<&'a str>,
}

impl PlannedFile<'_> {
    /// Whether `path` is this file. The folders are compared as the disk has them: an `include`
    /// through a symlinked folder spells the path another way than `[security.managed_files]`.
    fn is(&self, path: &Path) -> bool {
        let folder = |path: &Path| path.parent().and_then(|dir| dir.canonicalize().ok());
        path.file_name() == self.path.file_name() && folder(path) == folder(self.path)
    }
}

/// What one included file holds, read and checked as the loader reads it: what the loader adds to
/// `[security]`, and what the node goes by when it changes a file of its own.
#[derive(Debug, Default)]
pub struct KeyFile {
    pub provisioning: Option<ProvisioningStamp>,
    pub api_keys: Vec<ApiKeyConfig>,
    pub tenants: HashMap<String, TenantQuota>,
    pub groups: HashMap<String, GroupConfig>,
}

/// One included file, exactly as written.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct IncludedFile {
    provisioning: Option<ProvisioningStamp>,
    security: IncludedSecurity,
}

/// The part of `[security]` an included file may carry.
///
/// Key entries are taken as raw tables and checked field by field before they are parsed:
/// [`ApiKeyConfig`] does not deny unknown fields — in the main file a typo is reported as a
/// warning by `unrecognized_keys` — and in a file a program writes, a field nobody reads is a
/// bug worth stopping at.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct IncludedSecurity {
    api_keys: Vec<toml::Table>,
    tenants: HashMap<String, TenantQuota>,
    groups: HashMap<String, GroupConfig>,
}

impl CameoDbConfig {
    /// Read every file `include` names, relative to `config_path`'s folder, and add what each
    /// holds to `[security]`.
    ///
    /// Tenants the main file defines are recorded as its own first, so a later duplicate names
    /// both files whichever of them it was.
    ///
    /// The file `planned` names is read as it would be once written, or passed over as deleted.
    pub(super) fn apply_includes(
        &mut self,
        config_path: &Path,
        planned: Option<PlannedFile<'_>>,
    ) -> Result<()> {
        let main = TenantSource {
            file: config_path.to_path_buf(),
            provisioning: None,
        };
        for tenant in self.security.tenants.keys() {
            self.security
                .tenant_sources
                .insert(tenant.clone(), main.clone());
        }
        for group in self.security.groups.keys() {
            self.security
                .group_sources
                .insert(group.clone(), main.clone());
        }
        let base = config_path
            .parent()
            .filter(|dir| !dir.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        self.resolve_managed_files(base)
            .with_context(|| format!("{}: [security.managed_files]", config_path.display()))?;
        if self.include.is_empty() {
            return Ok(());
        }

        let mut files = Vec::new();
        for pattern in &self.include {
            files.extend(
                resolve_pattern(base, pattern, planned)
                    .with_context(|| format!("{}: include '{pattern}'", config_path.display()))?,
            );
            // The folder, not the file: an editor saves by renaming over the old file, and a
            // mounted secret is swapped through a symlink, and both are events on the folder.
            let folder = base
                .join(pattern)
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| base.to_path_buf());
            if !self.security.include_folders.contains(&folder) {
                self.security.include_folders.push(folder);
            }
        }

        let mut seen = std::collections::HashSet::new();
        for file in files {
            // Two patterns naming one file would add its keys twice, refused as duplicates
            // with a message pointing at the same file twice. Read it once instead.
            if seen.insert(file.clone()) {
                let content = match planned.filter(|planned| planned.is(&file)) {
                    Some(PlannedFile {
                        content: Some(content),
                        ..
                    }) => content.to_string(),
                    _ => std::fs::read_to_string(&file)
                        .with_context(|| format!("cannot read included file {}", file.display()))?,
                };
                tracing::info!("📄 Including keys and tenants from: {}", file.display());
                self.merge_included(&file, KeyFile::parse(&file, &content)?)?;
            }
        }
        Ok(())
    }

    /// Check `[security.managed_files]` and resolve its folder to an absolute path.
    ///
    /// Refused: none of `keys`, `tenant` and `groups` given, a `tenant` name without `{tenant}`
    /// exactly once, a name that could be a path or a hidden file, `keys` and `groups` naming one
    /// file, a folder that does not exist, and a file no `include` pattern reads back.
    fn resolve_managed_files(&mut self, base: &Path) -> Result<()> {
        let Some(files) = &mut self.security.managed_files else {
            return Ok(());
        };
        if files.keys.is_none() && files.tenant.is_none() && files.groups.is_none() {
            bail!(
                "names none of `keys` (keys with no tenant, through /_keys), `tenant` (one file \
                 per tenant, through /_tenants) and `groups` (groups of indexes, through \
                 /_groups); give at least one, or remove the section"
            );
        }
        let plain = |name: &str, what: &str| -> Result<()> {
            if name.is_empty() || name.starts_with('.') || name.contains(['/', '\\', '{', '}', '*'])
            {
                bail!(
                    "{what} '{name}' must be a plain file name: no path separator, braces or \
                     wildcard, and no leading dot, which would hide the file from include"
                );
            }
            Ok(())
        };
        if let Some(keys) = &files.keys {
            plain(keys, "keys")?;
        }
        if let Some(groups) = &files.groups {
            plain(groups, "groups")?;
            if files.keys.as_ref() == Some(groups) {
                bail!("keys and groups both name '{groups}'; each needs a file of its own");
            }
        }
        if let Some(tenant) = &files.tenant {
            if tenant.matches("{tenant}").count() != 1 {
                bail!("tenant '{tenant}' must hold {{tenant}} exactly once");
            }
            plain(&tenant.replacen("{tenant}", "t", 1), "tenant")
                .with_context(|| format!("tenant '{tenant}'"))?;
        }

        let dir = base.join(&files.dir);
        let dir = dir
            .canonicalize()
            .with_context(|| format!("dir {} does not exist", dir.display()))?;
        if !dir.is_dir() {
            bail!("dir {} is not a folder", dir.display());
        }

        let mut written: Vec<String> = files.keys.iter().chain(&files.groups).cloned().collect();
        if let Some(tenant) = &files.tenant {
            written.extend(SAMPLE_TENANTS.iter().map(|t| tenant.replace("{tenant}", t)));
        }
        for file_name in written {
            let read_back = self.include.iter().any(|pattern| {
                let path = base.join(pattern);
                let folder = path.parent().and_then(|folder| folder.canonicalize().ok());
                let file_pattern = path.file_name().and_then(|name| name.to_str());
                folder.as_deref() == Some(dir.as_path())
                    && file_pattern.is_some_and(|pattern| wildcard_matches(pattern, &file_name))
            });
            if !read_back {
                bail!(
                    "no include pattern reads back {}, so keys the node writes there would never \
                     load. Add an include such as \"{}/*.toml\"",
                    dir.join(&file_name).display(),
                    files.dir.display()
                );
            }
        }
        files.dir = dir;
        Ok(())
    }

    /// Add the keys, tenants and groups of the included file at `file`.
    fn merge_included(&mut self, file: &Path, included: KeyFile) -> Result<()> {
        for (tenant, quota) in included.tenants {
            if let Some(existing) = self.security.tenant_sources.get(&tenant) {
                bail!(
                    "{}: tenant '{tenant}' is already defined in {}. A tenant is defined once",
                    file.display(),
                    existing.file.display()
                );
            }
            self.security.tenant_sources.insert(
                tenant.clone(),
                TenantSource {
                    file: file.to_path_buf(),
                    provisioning: included.provisioning.clone(),
                },
            );
            self.security.tenants.insert(tenant, quota);
        }
        for (group, config) in included.groups {
            if let Some(existing) = self.security.group_sources.get(&group) {
                bail!(
                    "{}: group '{group}' is already defined in {}. A group is defined once",
                    file.display(),
                    existing.file.display()
                );
            }
            self.security.group_sources.insert(
                group.clone(),
                TenantSource {
                    file: file.to_path_buf(),
                    provisioning: included.provisioning.clone(),
                },
            );
            self.security.groups.insert(group, config);
        }
        for mut entry in included.api_keys {
            entry.source = Some(file.to_path_buf());
            self.security.api_keys.push(entry);
        }
        Ok(())
    }
}

impl KeyFile {
    /// Read the content of the included file at `file`, which the errors name.
    pub fn parse(file: &Path, content: &str) -> Result<Self> {
        let included: IncludedFile = toml::from_str(content)
            .with_context(|| format!("cannot parse included file {}", file.display()))?;
        let known_fields = api_key_fields();
        let mut keys = Vec::with_capacity(included.security.api_keys.len());
        for (i, table) in included.security.api_keys.into_iter().enumerate() {
            let origin = format!("{}: [[security.api_keys]] entry {}", file.display(), i + 1);
            if let Some(unknown) = table
                .keys()
                .find(|key| !known_fields.contains(key.as_str()))
            {
                bail!("{origin}: unknown field '{unknown}'");
            }
            let entry: ApiKeyConfig = toml::Value::Table(table)
                .try_into()
                .with_context(|| origin.clone())?;
            keys.push(entry);
        }

        // A file the node wrote holds one tenant and that tenant's keys, which is what lets
        // the stamp speak for the tenant. Checked here rather than when the node writes, so a
        // hand edit that breaks it is caught too.
        // Or no tenant and keys with none: the file of keys managed through /_keys. Or groups
        // alone: the file managed through /_groups, which no tenant's keys share.
        if included.provisioning.is_some() && !included.security.groups.is_empty() {
            if !keys.is_empty() || !included.security.tenants.is_empty() {
                bail!(
                    "{}: a file with [provisioning] holds groups alone, or keys and at most one \
                     tenant; this one holds groups and {}",
                    file.display(),
                    if keys.is_empty() { "tenants" } else { "keys" }
                );
            }
        } else if included.provisioning.is_some() {
            let mut tenants = included.security.tenants.keys();
            let tenant = match (tenants.next(), tenants.next()) {
                (tenant, None) => tenant,
                _ => bail!(
                    "{}: a file with [provisioning] holds one [security.tenants.<name>] table or \
                     none; this one holds {}",
                    file.display(),
                    included.security.tenants.len()
                ),
            };
            if let Some(stray) = keys
                .iter()
                .find(|key| key.tenant.as_deref() != tenant.map(String::as_str))
            {
                let owner = tenant.map_or("no tenant".to_string(), |t| format!("its tenant '{t}'"));
                bail!(
                    "{}: a file with [provisioning] holds only keys of {owner}; the key labelled \
                     '{}' names {}",
                    file.display(),
                    stray.label.as_deref().unwrap_or("(none)"),
                    stray
                        .tenant
                        .as_deref()
                        .map_or("no tenant".to_string(), |t| format!("'{t}'"))
                );
            }
        }

        Ok(Self {
            provisioning: included.provisioning,
            api_keys: keys,
            tenants: included.security.tenants,
            groups: included.security.groups,
        })
    }
}

/// The field names an `[[security.api_keys]]` entry has, from the struct itself: the serialized
/// default carries every field, `None` as `null`, so the list cannot drift from the type.
pub(super) fn api_key_fields() -> std::collections::HashSet<String> {
    let mut fields: std::collections::HashSet<String> =
        match serde_json::to_value(ApiKeyConfig::default()) {
            Ok(serde_json::Value::Object(fields)) => {
                fields.into_iter().map(|(name, _)| name).collect()
            }
            _ => Default::default(),
        };
    // Left out when unset, so a written file carries no `disabled = false` on every key, and so
    // missing from a default's serialisation.
    fields.extend(["disabled", "expires_at", "limits"].map(str::to_string));
    fields
}

/// The files one `include` entry names, in name order.
///
/// A literal path must exist. A wildcard — `*`, in the file name only — may match nothing,
/// which is an empty `keys.d` before the first tenant is written; its folder must exist. Files
/// whose name starts with a dot are never matched by a wildcard, so a file being written as
/// `.acme.toml.tmp` and renamed into place is never read half-done whatever the pattern.
///
/// A `planned` file is there if it is about to be written, and gone if it is about to be deleted.
fn resolve_pattern(
    base: &Path,
    pattern: &str,
    planned: Option<PlannedFile<'_>>,
) -> Result<Vec<PathBuf>> {
    let path = base.join(pattern);
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        bail!("names no file");
    };
    let dir = path.parent().unwrap_or(base);

    if dir.to_string_lossy().contains('*') {
        bail!("a wildcard is accepted in the file name only, not in a folder");
    }
    if name.contains(['?', '[', ']', '{', '}']) {
        bail!("only `*` is accepted as a wildcard");
    }
    if !name.contains('*') {
        let there = match planned.filter(|planned| planned.is(&path)) {
            Some(planned) => planned.content.is_some(),
            None => path.is_file(),
        };
        if !there {
            bail!("file not found: {}", path.display());
        }
        return Ok(vec![path]);
    }

    let entries = std::fs::read_dir(dir)
        .with_context(|| format!("cannot read the folder {}", dir.display()))?;
    let mut files = Vec::new();
    for entry in entries {
        let entry = entry.with_context(|| format!("cannot read the folder {}", dir.display()))?;
        let Ok(file_name) = entry.file_name().into_string() else {
            continue;
        };
        if file_name.starts_with('.') || !wildcard_matches(name, &file_name) {
            continue;
        }
        if entry
            .file_type()
            .map(|kind| kind.is_file())
            .unwrap_or(false)
            || entry.path().is_file()
        {
            files.push(entry.path());
        }
    }
    if let Some(planned) = planned
        && let Some(file_name) = planned.path.file_name().and_then(|name| name.to_str())
        && wildcard_matches(name, file_name)
        && planned.is(&dir.join(file_name))
    {
        files.retain(|file| !planned.is(file));
        if planned.content.is_some() {
            files.push(dir.join(file_name));
        }
    }
    files.sort();
    Ok(files)
}

/// Whether `name` matches `pattern`, where `*` stands for any run of characters.
fn wildcard_matches(pattern: &str, name: &str) -> bool {
    let mut parts = pattern.split('*');
    let first = parts.next().unwrap_or("");
    let Some(mut rest) = name.strip_prefix(first) else {
        return false;
    };
    let mut parts: Vec<&str> = parts.collect();
    let Some(last) = parts.pop() else {
        // No `*` at all: the prefix had to be the whole name.
        return rest.is_empty();
    };
    for part in parts {
        match rest.find(part) {
            Some(at) => rest = &rest[at + part.len()..],
            None => return false,
        }
    }
    rest.len() >= last.len() && rest.ends_with(last)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::ApiKey;

    fn digest() -> String {
        ApiKey::generate().unwrap().digest().to_config_value()
    }

    /// A config folder holding `cameodb.toml` and the given files, each `(relative path,
    /// contents)`; folders are created as needed.
    fn folder(main: &str, files: &[(&str, String)]) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        for (name, contents) in files {
            let path = dir.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, contents).unwrap();
        }
        let main_path = dir.path().join("cameodb.toml");
        std::fs::write(&main_path, main).unwrap();
        (dir, main_path)
    }

    fn load(path: &Path) -> Result<CameoDbConfig> {
        CameoDbConfig::load_config_file(path)
    }

    fn key(label: &str, tenant: &str) -> String {
        format!(
            "[[security.api_keys]]\nkey_hash = \"{}\"\nrole = \"writer\"\nlabel = \"{label}\"\n\
             tenant = \"{tenant}\"\n",
            digest()
        )
    }

    /// Every field a key entry can be written with is one the loader knows. The ones left out when
    /// unset are listed by hand, and one missing there would be refused in the node's own files.
    #[test]
    fn every_field_of_a_key_entry_is_known() {
        let written = ApiKeyConfig {
            key_hash: Some(digest()),
            key_hash_file: Some("key".into()),
            role: Some(crate::auth::Role::Writer),
            label: Some("jane".to_string()),
            allowed_indexes: Some(vec!["docs".to_string()]),
            index_overrides: Some(Default::default()),
            tenant: Some("acme".to_string()),
            allowed_tenants: Some(vec!["acme".to_string()]),
            disabled: true,
            expires_at: Some("2027-03-31T23:59:59Z".to_string()),
            limits: Some(Default::default()),
            source: Some("keys.d/acme.toml".into()),
        };
        let written = serde_json::to_value(written).unwrap();
        let known = api_key_fields();
        for field in written.as_object().unwrap().keys() {
            assert!(known.contains(field), "{field}");
        }
    }

    #[test]
    fn included_keys_and_tenants_are_added_to_the_main_files() {
        let main = format!(
            "include = [\"keys.d/*.toml\"]\n[security]\nenabled = true\n\
             [[security.api_keys]]\nkey_hash = \"{}\"\nrole = \"admin\"\nlabel = \"ops\"\n",
            digest()
        );
        let acme = format!(
            "[security.tenants.acme]\nmax_indexes = 5\n{}{}",
            key("jane@acme.com", "acme"),
            key("agent@acme.com", "acme")
        );
        let beta = format!("[security.tenants.beta]\n{}", key("bob@beta.com", "beta"));
        let (_dir, main_path) = folder(
            &main,
            &[("keys.d/acme.toml", acme), ("keys.d/beta.toml", beta)],
        );

        let config = load(&main_path).unwrap();
        let labels: Vec<_> = config
            .security
            .api_keys
            .iter()
            .map(|key| key.label.clone().unwrap())
            .collect();
        // Main file first, then the included files in name order.
        assert_eq!(
            labels,
            ["ops", "jane@acme.com", "agent@acme.com", "bob@beta.com"]
        );
        assert_eq!(config.security.tenants["acme"].max_indexes, 5);
        assert!(config.security.tenants.contains_key("beta"));
        assert_eq!(config.security.api_keys[0].source, None);
        assert!(
            config.security.api_keys[1]
                .source
                .as_ref()
                .unwrap()
                .ends_with("keys.d/acme.toml")
        );
        assert!(
            config.security.tenant_sources["beta"]
                .file
                .ends_with("keys.d/beta.toml")
        );
        assert_eq!(config.security.load_keyring().unwrap().entries().len(), 4);
    }

    #[test]
    fn a_relative_include_is_read_from_the_config_files_folder_not_the_working_directory() {
        let (_dir, main_path) = folder(
            "include = [\"tenants/acme.toml\"]\n",
            &[("tenants/acme.toml", "[security.tenants.acme]\n".to_string())],
        );
        // The test runs from the crate's folder, where no `tenants/` exists.
        let config = load(&main_path).unwrap();
        assert!(config.security.tenants.contains_key("acme"));
    }

    #[test]
    fn a_wildcard_skips_dotfiles_and_temp_files_and_may_match_nothing() {
        let (_dir, main_path) = folder(
            "include = [\"keys.d/*.toml\"]\n",
            &[
                (".placeholder", String::new()),
                ("keys.d/.acme.toml", "this is not toml".to_string()),
                ("keys.d/acme.toml.tmp", "nor is this".to_string()),
            ],
        );
        let config = load(&main_path).unwrap();
        assert!(config.security.api_keys.is_empty());
        assert!(config.security.tenants.is_empty());
    }

    #[test]
    fn a_tenant_defined_twice_is_refused_naming_both_files() {
        let (_dir, main_path) = folder(
            "include = [\"keys.d/*.toml\"]\n[security.tenants.acme]\nmax_indexes = 1\n",
            &[("keys.d/acme.toml", "[security.tenants.acme]\n".to_string())],
        );
        let err = format!("{:#}", load(&main_path).unwrap_err()).replace('\\', "/");
        assert!(err.contains("keys.d/acme.toml"), "{err}");
        assert!(err.contains("cameodb.toml"), "{err}");
        assert!(err.contains("'acme'"), "{err}");
    }

    /// Groups merge as tenants do: added by each file, defined once, each with the file that
    /// defined it.
    #[test]
    fn groups_merge_from_included_files_and_one_defined_twice_is_refused() {
        let (_dir, main_path) = folder(
            "include = [\"keys.d/*.toml\"]\n[security.groups.laws]\nindexes = [\"laws\"]\n",
            &[(
                "keys.d/groups.toml",
                "[security.groups.bulletin]\nindexes = [\"bulletin_hr\", \"@laws\"]\n".to_string(),
            )],
        );
        let config = load(&main_path).unwrap();
        let groups = &config.security.groups;
        assert_eq!(groups["bulletin"].indexes, ["bulletin_hr", "@laws"]);
        assert_eq!(groups["laws"].indexes, ["laws"]);
        let sources = &config.security.group_sources;
        assert!(sources["bulletin"].file.ends_with("keys.d/groups.toml"));
        assert!(sources["laws"].file.ends_with("cameodb.toml"));

        let (_dir, main_path) = folder(
            "include = [\"keys.d/*.toml\"]\n[security.groups.laws]\nindexes = [\"laws\"]\n",
            &[(
                "keys.d/groups.toml",
                "[security.groups.laws]\nindexes = [\"acts\"]\n".to_string(),
            )],
        );
        let err = format!("{:#}", load(&main_path).unwrap_err()).replace('\\', "/");
        assert!(err.contains("keys.d/groups.toml"), "{err}");
        assert!(err.contains("cameodb.toml"), "{err}");
        assert!(err.contains("group 'laws'"), "{err}");

        // A field a group does not have is a mistake in a file a program writes.
        let (_dir, main_path) = folder(
            "include = [\"keys.d/*.toml\"]\n",
            &[(
                "keys.d/groups.toml",
                "[security.groups.laws]\nindexes = [\"laws\"]\nowner = \"x\"\n".to_string(),
            )],
        );
        assert!(load(&main_path).is_err());
    }

    /// A file the node wrote holds groups alone, or keys: never both.
    #[test]
    fn a_stamped_file_holding_groups_and_keys_is_refused() {
        let stamp = "[provisioning]\nrevision = 1\nwritten_by = \"n\"\nwritten_at = \"t\"\n";
        let (_dir, main_path) = folder(
            "include = [\"keys.d/*.toml\"]\n",
            &[(
                "keys.d/groups.toml",
                format!(
                    "{stamp}[security.groups.laws]\nindexes = [\"laws\"]\n{}",
                    key("jane", "acme")
                ),
            )],
        );
        let err = format!("{:#}", load(&main_path).unwrap_err());
        assert!(err.contains("holds groups alone"), "{err}");
    }

    #[test]
    fn a_digest_in_two_files_is_refused_naming_both() {
        let hash = digest();
        let entry = |label: &str| {
            format!(
                "[[security.api_keys]]\nkey_hash = \"{hash}\"\nrole = \"reader\"\nlabel = \"{label}\"\n"
            )
        };
        let (_dir, main_path) = folder(
            "include = [\"keys.d/*.toml\"]\n",
            &[
                ("keys.d/a.toml", entry("first")),
                ("keys.d/b.toml", entry("second")),
            ],
        );
        let config = load(&main_path).unwrap();
        let err = format!("{:#}", config.security.load_keyring().unwrap_err()).replace('\\', "/");
        assert!(err.contains("keys.d/a.toml"), "{err}");
        assert!(err.contains("keys.d/b.toml"), "{err}");
    }

    #[test]
    fn an_included_file_may_not_carry_any_other_setting() {
        for stray in [
            "[security]\nenabled = false\n",
            "[network.http]\nport = 1\n",
            "include = [\"other.toml\"]\n",
        ] {
            let (_dir, main_path) = folder(
                "include = [\"keys.d/*.toml\"]\n",
                &[("keys.d/x.toml", stray.to_string())],
            );
            let err = format!("{:#}", load(&main_path).unwrap_err()).replace('\\', "/");
            assert!(err.contains("keys.d/x.toml"), "{stray}: {err}");
        }
    }

    #[test]
    fn an_unknown_field_on_an_included_key_is_refused() {
        let file = format!(
            "[[security.api_keys]]\nkey_hash = \"{}\"\nrole = \"reader\"\nallowed_index = [\"a\"]\n",
            digest()
        );
        let (_dir, main_path) = folder(
            "include = [\"keys.d/*.toml\"]\n",
            &[("keys.d/x.toml", file)],
        );
        let err = format!("{:#}", load(&main_path).unwrap_err()).replace('\\', "/");
        assert!(err.contains("allowed_index"), "{err}");
        assert!(err.contains("entry 1"), "{err}");
    }

    #[test]
    fn a_missing_literal_include_or_folder_is_refused_and_unsupported_patterns_too() {
        for pattern in [
            "absent.toml",
            "absent.d/*.toml",
            "*/acme.toml",
            "keys.d/acme?.toml",
        ] {
            let (_dir, main_path) = folder(&format!("include = [\"{pattern}\"]\n"), &[]);
            let err = format!("{:#}", load(&main_path).unwrap_err()).replace('\\', "/");
            assert!(err.contains(pattern), "{pattern}: {err}");
        }
    }

    #[test]
    fn a_provisioned_file_holds_one_tenant_and_only_its_keys() {
        let stamp = "[provisioning]\nrevision = 3\nwritten_by = \"node-1\"\nwritten_at = \"2026-11-01T10:00:00Z\"\n";
        let good = format!(
            "{stamp}[security.tenants.acme]\n{}",
            key("jane@acme.com", "acme")
        );
        let (_dir, main_path) = folder(
            "include = [\"keys.d/*.toml\"]\n",
            &[("keys.d/acme.toml", good)],
        );
        let config = load(&main_path).unwrap();
        let source = &config.security.tenant_sources["acme"];
        assert_eq!(source.provisioning.as_ref().unwrap().revision, 3);

        let foreign_key = format!(
            "{stamp}[security.tenants.acme]\n{}",
            key("bob@beta.com", "beta")
        );
        let two_tenants = format!("{stamp}[security.tenants.acme]\n[security.tenants.beta]\n");
        for bad in [foreign_key, two_tenants] {
            let (_dir, main_path) = folder(
                "include = [\"keys.d/*.toml\"]\n",
                &[("keys.d/acme.toml", bad)],
            );
            let err = format!("{:#}", load(&main_path).unwrap_err()).replace('\\', "/");
            assert!(err.contains("[provisioning]"), "{err}");
        }
    }

    #[test]
    fn managed_files_resolve_their_folder_and_must_be_read_back() {
        let section =
            |dir: &str, names: &str| format!("[security.managed_files]\ndir = \"{dir}\"\n{names}");
        let (dir, main_path) = folder(
            &format!(
                "include = [\"keys.d/*.toml\"]\n{}",
                section(
                    "keys.d",
                    "keys = \"keys.toml\"\ntenant = \"tenant-{tenant}.toml\"\n"
                )
            ),
            &[("keys.d/.keep", String::new())],
        );
        let files = load(&main_path).unwrap().security.managed_files.unwrap();
        assert_eq!(files.dir, dir.path().join("keys.d").canonicalize().unwrap());
        assert_eq!(files.keys_path(), Some(files.dir.join("keys.toml")));
        assert_eq!(
            files.tenant_path("acme"),
            Some(files.dir.join("tenant-acme.toml"))
        );

        // Keys alone, the first provisioning setup: no tenant files at all.
        let (_dir, main_path) = folder(
            &format!(
                "include = [\"keys.d/keys.toml\"]\n{}",
                section("keys.d", "keys = \"keys.toml\"\n")
            ),
            &[("keys.d/keys.toml", String::new())],
        );
        let files = load(&main_path).unwrap().security.managed_files.unwrap();
        assert_eq!(files.tenant_path("acme"), None);

        for (include, dir, names, says) in [
            ("keys.d/*.toml", "keys.d", "", "names none of"),
            (
                "keys.d/*.toml",
                "absent.d",
                "keys = \"keys.toml\"\n",
                "does not exist",
            ),
            (
                "keys.d/*.toml",
                "keys.d",
                "keys = \"../keys.toml\"\n",
                "plain file name",
            ),
            (
                "keys.d/*.toml",
                "keys.d",
                "keys = \".keys.toml\"\n",
                "plain file name",
            ),
            (
                "keys.d/*.toml",
                "keys.d",
                "tenant = \"tenant.toml\"\n",
                "exactly once",
            ),
            (
                "keys.d/*.toml",
                "keys.d",
                "tenant = \"{tenant}{tenant}.toml\"\n",
                "exactly once",
            ),
            (
                "keys.d/*.toml",
                "keys.d",
                "tenant = \"../{tenant}.toml\"\n",
                "plain file name",
            ),
            // Written as .json, read as .toml: never loaded.
            (
                "keys.d/*.toml",
                "keys.d",
                "keys = \"keys.json\"\n",
                "no include pattern",
            ),
            (
                "keys.d/*.toml",
                "keys.d",
                "tenant = \"{tenant}.json\"\n",
                "no include pattern",
            ),
            // Matches some tenants' files and not others'.
            (
                "keys.d/a*.toml",
                "keys.d",
                "tenant = \"{tenant}.toml\"\n",
                "no include pattern",
            ),
            (
                "other.d/*.toml",
                "keys.d",
                "keys = \"keys.toml\"\n",
                "no include pattern",
            ),
        ] {
            let (_dir, main_path) = folder(
                &format!("include = [\"{include}\"]\n{}", section(dir, names)),
                &[
                    ("keys.d/.keep", String::new()),
                    ("other.d/.keep", String::new()),
                ],
            );
            let err = format!("{:#}", load(&main_path).unwrap_err()).replace('\\', "/");
            assert!(err.contains("[security.managed_files]"), "{names}: {err}");
            assert!(err.contains(says), "{include} {dir} {names}: {err}");
        }
    }

    #[test]
    fn a_file_named_by_two_patterns_is_read_once() {
        let (_dir, main_path) = folder(
            "include = [\"keys.d/*.toml\", \"keys.d/acme.toml\"]\n",
            &[("keys.d/acme.toml", key("jane@acme.com", "acme"))],
        );
        assert_eq!(load(&main_path).unwrap().security.api_keys.len(), 1);
    }

    #[test]
    fn wildcards_match_as_a_shell_would() {
        assert!(wildcard_matches("*.toml", "acme.toml"));
        assert!(!wildcard_matches("*.toml", "acme.toml.tmp"));
        assert!(wildcard_matches("tenant-*.toml", "tenant-acme.toml"));
        assert!(!wildcard_matches("tenant-*.toml", "acme.toml"));
        assert!(wildcard_matches("a*b*c", "aXbYc"));
        assert!(!wildcard_matches("a*b*c", "aXcYb"));
        // The suffix may not reuse characters the prefix consumed.
        assert!(!wildcard_matches("ab*ba", "aba"));
        assert!(wildcard_matches("keys", "keys"));
        assert!(!wildcard_matches("keys", "keys2"));
    }
}
