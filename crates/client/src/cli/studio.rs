//! `cameodb studio`: the node's Studio taken into a folder, changed there with any editor, and
//! sent back.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use clap::Subcommand;
use serde::{Deserialize, Serialize};

use crate::sdk::{CameoClient, StudioContent, StudioFiles};

/// What `pull` leaves in the folder and `push` reads: which files the node held then.
pub(crate) const MARKER: &str = ".cameodb-studio.json";

#[derive(Subcommand)]
pub enum StudioCommand {
    /// Which files are changed, whether they are served, and the earlier revisions
    Status,
    /// Write the node's Studio files into a folder, to change them there
    Pull {
        folder: PathBuf,
        /// The files this version came with, rather than the changed ones: to put your changes
        /// into them after an upgrade
        #[arg(long, default_value_t = false)]
        built_in: bool,
        /// Overwrite files in the folder that differ
        #[arg(long, default_value_t = false)]
        force: bool,
    },
    /// Serve the folder's files on every node, in place of all that was changed before
    ///
    /// Only what differs from the files the node came with is kept. A file in the folder is
    /// public to anyone who reaches the node, and a script in it runs with the key of everyone
    /// who opens Studio.
    Push {
        folder: PathBuf,
        /// Send them although the node's files changed since the pull, or are of another version
        #[arg(long, default_value_t = false)]
        force: bool,
    },
    /// Serve the changed files a node keeps and does not serve, as after an upgrade
    Accept {
        /// Refuse unless the files are at this revision
        #[arg(long)]
        if_match: Option<u64>,
    },
    /// Put back the files of an earlier revision
    Restore {
        #[arg(long)]
        revision: u64,
        #[arg(long)]
        if_match: Option<u64>,
    },
    /// Serve the files the node came with again; the changed ones stay in the history
    Reset {
        #[arg(long)]
        if_match: Option<u64>,
    },
}

/// Which of the node's files a folder was taken from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Marker {
    revision: u64,
    fingerprint: String,
}

impl Marker {
    /// Of a folder that holds the node's changed files, or its `built_in` ones alone.
    fn of(files: &StudioFiles, built_in: bool) -> Self {
        // Changed files made over another version's stay that version's: sent back as they are,
        // they would put its files over this one's.
        let made_over = files.made_over.as_ref().filter(|_| !built_in);
        Self {
            revision: files.revision,
            fingerprint: made_over.unwrap_or(&files.fingerprint).clone(),
        }
    }

    fn read(folder: &Path) -> Result<Option<Self>> {
        let path = folder.join(MARKER);
        match fs::read(&path) {
            Ok(text) => serde_json::from_slice(&text)
                .map(Some)
                .with_context(|| format!("{} is not what `pull` wrote", path.display())),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err).with_context(|| format!("Failed to read {}", path.display())),
        }
    }

    fn write(&self, folder: &Path) -> Result<()> {
        write(&folder.join(MARKER), &serde_json::to_vec_pretty(self)?)
    }
}

pub(crate) async fn run(client: &CameoClient, command: StudioCommand) -> Result<()> {
    let answer = match command {
        StudioCommand::Status => client.studio_files(None).await?,
        StudioCommand::Pull {
            folder,
            built_in,
            force,
        } => return pull(client, &folder, built_in, force).await,
        StudioCommand::Push { folder, force } => push(client, &folder, force).await?,
        StudioCommand::Accept { if_match } => client.accept_studio_files(if_match).await?,
        StudioCommand::Restore { revision, if_match } => {
            client.restore_studio_files(revision, if_match).await?
        }
        StudioCommand::Reset { if_match } => client.reset_studio_files(if_match).await?,
    };
    super::print_json(&answer)
}

async fn pull(client: &CameoClient, folder: &Path, built_in: bool, force: bool) -> Result<()> {
    let content = if built_in {
        StudioContent::BuiltIn
    } else {
        StudioContent::Changed
    };
    let files = client.studio_files(Some(content)).await?;
    let mut bodies = BTreeMap::new();
    for file in &files.files {
        if !is_file_name(&file.name) {
            bail!(
                "the node names a file '{}', which is no file's name",
                file.name
            );
        }
        bodies.insert(file.name.as_str(), file.body()?);
    }

    // All of them are looked at before the first is written.
    let differ: Vec<&str> = bodies
        .iter()
        .filter(|(name, body)| fs::read(folder.join(name)).is_ok_and(|held| held != **body))
        .map(|(name, _)| *name)
        .collect();
    if !differ.is_empty() && !force {
        bail!(
            "{} in {} would be overwritten and differs from the node's: pull into another folder, \
             or pass --force",
            differ.join(", "),
            folder.display()
        );
    }
    fs::create_dir_all(folder).with_context(|| format!("Failed to create {}", folder.display()))?;
    for (name, body) in &bodies {
        write(&folder.join(name), body)?;
    }
    Marker::of(&files, built_in).write(folder)?;

    println!("{} files written to {}", bodies.len(), folder.display());
    if let Some(problem) = files.problem.filter(|_| !built_in) {
        println!("The changed ones among them are not served: {problem}");
    }
    Ok(())
}

async fn push(client: &CameoClient, folder: &Path, force: bool) -> Result<StudioFiles> {
    let files = read_folder(folder)?;
    let marker = match Marker::read(folder)? {
        _ if force => None,
        Some(marker) => Some(marker),
        // A folder made by hand replaces nothing somebody else changed.
        None => {
            let now = client.studio_files(None).await?;
            let changed: Vec<&str> = now.changed().collect();
            if !changed.is_empty() {
                bail!(
                    "the node has changed files ({}) and {} was not pulled from it: pull them \
                     first, or pass --force to replace them",
                    changed.join(", "),
                    folder.display()
                );
            }
            Some(Marker::of(&now, false))
        }
    };
    let (revision, fingerprint) = match &marker {
        Some(marker) => (Some(marker.revision), Some(marker.fingerprint.as_str())),
        None => (None, None),
    };
    let answer = client
        .set_studio_files(&files, fingerprint, revision)
        .await?;
    Marker::of(&answer, false).write(folder)?;
    Ok(answer)
}

/// The files of `folder`, which has no folders in it, as Studio has none.
fn read_folder(folder: &Path) -> Result<BTreeMap<String, Vec<u8>>> {
    let mut files = BTreeMap::new();
    let cannot = || format!("Failed to read {}", folder.display());
    for entry in fs::read_dir(folder).with_context(cannot)? {
        let entry = entry.with_context(cannot)?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|name| anyhow!("{} is not UTF-8", name.display()))?;
        // The marker, and what editors and version control keep beside the files.
        if name.starts_with('.') {
            continue;
        }
        // Follows a link, as the read does.
        if fs::metadata(entry.path()).with_context(cannot)?.is_dir() {
            bail!("'{name}' is a folder, and Studio's files are all in one: move its files up");
        }
        let body = fs::read(entry.path()).with_context(|| format!("Failed to read {name}"))?;
        files.insert(name, body);
    }
    if files.is_empty() {
        bail!(
            "{} holds no files (`studio reset` serves the ones the node came with again)",
            folder.display()
        );
    }
    Ok(files)
}

/// Whether `name` stays in the folder it is joined to: the node is not trusted to say where a
/// file goes.
fn is_file_name(name: &str) -> bool {
    !name.starts_with('.')
        && !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

fn write(path: &Path, body: &[u8]) -> Result<()> {
    fs::write(path, body).with_context(|| format!("Failed to write {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_is_read_without_what_is_not_studios() {
        let dir = tempfile::tempdir().unwrap();
        assert!(
            read_folder(dir.path()).is_err(),
            "an empty folder is a mistake"
        );
        for name in [MARKER, ".DS_Store", "custom.css"] {
            fs::write(dir.path().join(name), "{}").unwrap();
        }
        let files = read_folder(dir.path()).unwrap();
        assert_eq!(files.keys().collect::<Vec<_>>(), ["custom.css"]);
        fs::create_dir(dir.path().join(".git")).unwrap();
        assert!(read_folder(dir.path()).is_ok());
        fs::create_dir(dir.path().join("js")).unwrap();
        assert!(
            read_folder(dir.path())
                .unwrap_err()
                .to_string()
                .contains("'js'")
        );
    }

    #[test]
    fn a_node_does_not_say_where_a_file_goes() {
        for name in [
            "", ".", "..", "../x.js", "/etc/x", "a/b.js", "a\\b.js", ".ssh", "C:x.js",
        ] {
            assert!(!is_file_name(name), "{name:?}");
        }
        assert!(is_file_name("studio-2_a.min.js"));
    }

    /// Files made over another version's, sent back untouched, are refused by the node.
    #[test]
    fn a_folder_remembers_which_version_its_files_are_of() {
        let files = |made_over: Option<&str>| StudioFiles {
            revision: 4,
            fingerprint: "new".to_string(),
            made_over: made_over.map(str::to_string),
            ..StudioFiles::default()
        };
        assert_eq!(Marker::of(&files(Some("old")), false).fingerprint, "old");
        assert_eq!(Marker::of(&files(Some("old")), true).fingerprint, "new");
        // Only `custom.css` was changed: nothing of the old version is in the folder.
        assert_eq!(Marker::of(&files(None), false).fingerprint, "new");

        let dir = tempfile::tempdir().unwrap();
        assert_eq!(Marker::read(dir.path()).unwrap(), None);
        let marker = Marker::of(&files(None), false);
        marker.write(dir.path()).unwrap();
        assert_eq!(Marker::read(dir.path()).unwrap(), Some(marker));
        fs::write(dir.path().join(MARKER), "x").unwrap();
        assert!(Marker::read(dir.path()).is_err());
    }
}
