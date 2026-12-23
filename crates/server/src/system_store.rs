//! The node's own store, `<primary data path>/_system/store.redb`: what was changed through the
//! API about the node itself rather than about an index, a table for each kind. Today that is
//! the MCP texts (Z3); the defaults of every kind are compiled in.
//!
//! It holds changes only. A text nobody edited has no record here and is sent as compiled in, so
//! an upgrade brings its new defaults; an edit records which default it was made from, so the
//! ones made on a default that has since changed can be named. The file is created by the first
//! edit, and a node that has none has nothing to read.
//!
//! Not an index: an index is spread over shards, so a node that is down would take some of the
//! texts with it, and every node needs all of them. Every node keeps every edit instead. One is
//! applied where it is made and sent to every peer, as a schema is; a peer that was away takes
//! what it missed when it connects ([`SystemStore::newer_than`], [`SystemStore::merge`]). Two
//! edits of one text made on two nodes at once settle on the higher revision, then the higher
//! node id, the same on every node.
//!
//! Reads never touch the file: it is read whole at start, and what the texts are now is swapped
//! in memory after each change is on disk. It is opened for each write, which edits are rare
//! enough for, so no page cache stays allocated for it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use anyhow::{Context as _, Result};
use arc_swap::ArcSwap;
use cameodb_mcp::texts::{McpTexts, check_text, default_texts};
use redb::{Database, ReadableDatabase, ReadableTable, TableDefinition};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tracing::{error, info, warn};
use uuid::Uuid;

use crate::cluster_state::{Opening, panic_message, quiet_catch_unwind};

/// Edits of the MCP texts: name -> [`TextEdit`] as JSON.
const TABLE_MCP_TEXTS: TableDefinition<&str, &[u8]> = TableDefinition::new("mcp_texts");

/// Earlier texts kept with an edit, so one can be put back.
const HISTORY: usize = 10;

/// redb's page cache while the file is open for one read or write.
const CACHE_BYTES: usize = 1024 * 1024;

/// One text's record: what it is now, and what it was.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextEdit {
    pub name: String,
    /// One past the revision it replaced, from 1.
    pub revision: u64,
    /// `None` once reset: the default is sent. Kept as a record so a node that was away learns
    /// of the reset, and so the edit it undid can be put back.
    pub text: Option<String>,
    /// SHA-256 of the default this was written over.
    pub default_digest: String,
    /// RFC 3339, UTC.
    pub edited_at: String,
    /// The `key_id` it was made with; `None` on a node without keys.
    pub edited_by: Option<String>,
    /// The node it was made on, which orders two edits at one revision.
    pub node: Uuid,
    /// Newest first.
    pub history: Vec<PastText>,
}

/// What a text was at an earlier revision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PastText {
    pub revision: u64,
    pub text: Option<String>,
    pub edited_at: String,
    pub edited_by: Option<String>,
}

/// Which edit of a text a node holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextStamp {
    pub name: String,
    pub revision: u64,
    pub node: Uuid,
}

impl TextEdit {
    fn supersedes(&self, revision: u64, node: Uuid) -> bool {
        (self.revision, self.node) > (revision, node)
    }

    fn stamp(&self) -> TextStamp {
        TextStamp {
            name: self.name.clone(),
            revision: self.revision,
            node: self.node,
        }
    }
}

/// What to do with one text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextChange {
    Set(String),
    /// Put back what the text was at this revision.
    Restore(u64),
    /// Send the default again.
    Reset,
}

/// Why a change was refused. Each maps to one HTTP status in the routes.
#[derive(Debug, thiserror::Error)]
pub enum TextError {
    #[error("there is no MCP text named '{0}'; GET /_mcp/texts lists them")]
    NotFound(String),
    #[error("{0}")]
    Refused(String),
    #[error("'{name}' is at revision {current}, not {expected}")]
    RevisionMismatch {
        name: String,
        current: u64,
        expected: u64,
    },
    #[error(transparent)]
    Io(anyhow::Error),
}

/// One text as it is now, for the listing.
#[derive(Debug, Clone, Serialize)]
pub struct TextView {
    pub name: String,
    pub kind: &'static str,
    /// Whether an edit is sent in place of the default.
    pub edited: bool,
    /// 0 for a text never edited.
    pub revision: u64,
    /// The length of the template sent now.
    pub bytes: usize,
    /// The default has changed since this edit was written over it.
    pub default_changed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edited_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edited_by: Option<String>,
    /// Why the edit is not sent, though there is one: it does not pass this build's check.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

/// One text in full.
#[derive(Debug, Clone, Serialize)]
pub struct TextDetail {
    #[serde(flatten)]
    pub view: TextView,
    /// The template sent now.
    pub text: String,
    /// The template compiled in; present when `text` is another.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    pub history: Vec<PastText>,
}

type Edits = BTreeMap<String, TextEdit>;

/// See the module documentation.
#[derive(Debug)]
pub struct SystemStore {
    file: PathBuf,
    node: Uuid,
    /// Held across a change: read the current edit, write the next, swap it in.
    changing: Mutex<()>,
    edits: ArcSwap<Edits>,
    /// `edits` as the MCP crate takes them: those that pass this build's check.
    served: ArcSwap<McpTexts>,
}

/// Where the store is, under the node's primary data path.
pub fn store_file(primary: &Path) -> PathBuf {
    primary.join("_system").join("store.redb")
}

impl SystemStore {
    /// Read the store under `primary`, if there is one.
    ///
    /// A damaged file is set aside and the node starts with the defaults: the texts are guidance,
    /// not documents, and in a cluster the peers give them back. An error that is not damage — no
    /// permission, a file another process holds — is returned, and the file left alone.
    pub fn open(primary: &Path, node: Uuid) -> Result<Self> {
        let file = store_file(primary);
        let edits = match read_edits(&file) {
            Ok(edits) => edits,
            Err(Opening::Failed(err)) => return Err(err),
            Err(Opening::Damaged(damage)) => {
                let aside = file.with_file_name(format!(
                    "store.redb.damaged-{}",
                    chrono::Utc::now().format("%Y%m%dT%H%M%SZ")
                ));
                std::fs::rename(&file, &aside).with_context(|| {
                    format!(
                        "{} is damaged ({damage}) and could not be set aside as {}",
                        file.display(),
                        aside.display()
                    )
                })?;
                error!(
                    damaged = %file.display(),
                    set_aside = %aside.display(),
                    reason = %damage,
                    "the node's settings store is damaged: set aside, and the MCP texts are the \
                     defaults until they are edited again or a peer sends them. It holds no \
                     documents."
                );
                Edits::new()
            }
        };
        let store = Self {
            file,
            node,
            changing: Mutex::new(()),
            edits: ArcSwap::from_pointee(Edits::new()),
            served: ArcSwap::default(),
        };
        if !edits.is_empty() {
            let old: Vec<&str> = edits
                .values()
                .filter(|edit| default_changed(edit))
                .map(|edit| edit.name.as_str())
                .collect();
            info!(edits = edits.len(), written_on_an_older_default = ?old, "MCP texts read");
        }
        store.swap(edits);
        Ok(store)
    }

    /// What the MCP server sends in place of its defaults.
    pub fn texts(&self) -> Arc<McpTexts> {
        self.served.load_full()
    }

    /// Every text an agent can be sent, edited or not.
    pub fn list(&self) -> Vec<TextView> {
        let edits = self.edits.load();
        default_texts()
            .keys()
            .map(|name| view(name, edits.get(name)))
            .collect()
    }

    pub fn get(&self, name: &str) -> Result<TextDetail, TextError> {
        let default = &default_texts()
            .get(name)
            .ok_or_else(|| TextError::NotFound(name.to_string()))?
            .text;
        let edits = self.edits.load();
        let edit = edits.get(name);
        let view = view(name, edit);
        let text = edit
            .filter(|_| view.edited)
            .and_then(|edit| edit.text.clone());
        Ok(TextDetail {
            view,
            default: text.is_some().then(|| default.clone()),
            text: text.unwrap_or_else(|| default.clone()),
            history: edit.map(|edit| edit.history.clone()).unwrap_or_default(),
        })
    }

    /// Make `change` to `name`, and answer the record it left — `None` when there was nothing to
    /// change — with what its writer should look at again.
    ///
    /// Blocks on the disk.
    pub fn change(
        &self,
        name: &str,
        change: TextChange,
        if_match: Option<u64>,
        by: Option<String>,
    ) -> Result<(Option<TextEdit>, Vec<String>), TextError> {
        let default = &default_texts()
            .get(name)
            .ok_or_else(|| TextError::NotFound(name.to_string()))?
            .text;
        let _one_at_a_time = self.changing.lock().unwrap_or_else(PoisonError::into_inner);
        let edits = self.edits.load_full();
        let held = edits.get(name);
        let current = held.map_or(0, |edit| edit.revision);
        if let Some(expected) = if_match
            && expected != current
        {
            return Err(TextError::RevisionMismatch {
                name: name.to_string(),
                current,
                expected,
            });
        }

        let text = match change {
            TextChange::Set(text) => Some(as_saved(&text)),
            TextChange::Reset => None,
            TextChange::Restore(revision) if revision == current => {
                held.and_then(|edit| edit.text.clone())
            }
            TextChange::Restore(revision) => {
                let past = held.and_then(|edit| {
                    edit.history
                        .iter()
                        .find(|past| past.revision == revision)
                        .cloned()
                });
                match past {
                    Some(past) => past.text,
                    // What every text was before its first edit.
                    None if revision == 0 => None,
                    None => {
                        return Err(TextError::Refused(format!(
                            "'{name}' has no revision {revision} to restore; its history holds \
                             the last {HISTORY}"
                        )));
                    }
                }
            }
        };
        let warnings = match &text {
            Some(text) => check_text(name, text).map_err(TextError::Refused)?,
            None => Vec::new(),
        };
        // The default written out is the default: recorded as an edit, it would stay what it is
        // now when an upgrade changes it.
        let text = text.filter(|text| text != default);

        let digest = digest_of(default);
        let unchanged = match held {
            Some(held) => held.text == text && (text.is_none() || held.default_digest == digest),
            None => text.is_none(),
        };
        if unchanged {
            return Ok((held.cloned(), warnings));
        }

        let mut history = held.map(|edit| edit.history.clone()).unwrap_or_default();
        if let Some(held) = held {
            history.insert(
                0,
                PastText {
                    revision: held.revision,
                    text: held.text.clone(),
                    edited_at: held.edited_at.clone(),
                    edited_by: held.edited_by.clone(),
                },
            );
            history.truncate(HISTORY);
        }
        let edit = TextEdit {
            name: name.to_string(),
            revision: current + 1,
            text,
            default_digest: digest,
            edited_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            edited_by: by,
            node: self.node,
            history,
        };
        self.write(&edits, vec![edit.clone()])
            .map_err(TextError::Io)?;
        Ok((Some(edit), warnings))
    }

    /// Which edits this node holds, for a peer to answer with what it is missing.
    pub fn stamps(&self) -> Vec<TextStamp> {
        self.edits.load().values().map(TextEdit::stamp).collect()
    }

    /// The edits held here that `held`, another node's stamps, lacks or has an older one of.
    pub fn newer_than(&self, held: &[TextStamp]) -> Vec<TextEdit> {
        self.edits
            .load()
            .values()
            .filter(|edit| {
                held.iter()
                    .find(|stamp| stamp.name == edit.name)
                    .is_none_or(|stamp| edit.supersedes(stamp.revision, stamp.node))
            })
            .cloned()
            .collect()
    }

    /// Take another node's edits, each where it supersedes the one held here, and answer how
    /// many did. A text this build does not have is kept: its node runs another version.
    ///
    /// Blocks on the disk.
    pub fn merge(&self, received: Vec<TextEdit>) -> Result<usize> {
        let _one_at_a_time = self.changing.lock().unwrap_or_else(PoisonError::into_inner);
        let edits = self.edits.load_full();
        let newer: Vec<TextEdit> = received
            .into_iter()
            .filter(|edit| match edits.get(&edit.name) {
                None => true,
                Some(held) => edit.supersedes(held.revision, held.node),
            })
            .collect();
        if newer.is_empty() {
            return Ok(0);
        }
        for edit in &newer {
            if let Some(held) = edits.get(&edit.name)
                && held.revision == edit.revision
            {
                warn!(
                    text = %edit.name,
                    revision = edit.revision,
                    made_on = %edit.node,
                    "two nodes edited an MCP text at once; the other node's edit stands and this \
                     node's is replaced"
                );
            }
        }
        let taken = newer.len();
        self.write(&edits, newer)?;
        Ok(taken)
    }

    /// Put `changed` on disk over `edits`, then in memory. `changing` is held.
    fn write(&self, edits: &Edits, changed: Vec<TextEdit>) -> Result<()> {
        let folder = self.file.parent().unwrap_or(Path::new("."));
        let failed = || format!("Failed to write {}", self.file.display());
        std::fs::create_dir_all(folder).with_context(failed)?;
        let db = redb::Builder::new()
            .set_cache_size(CACHE_BYTES)
            .create(&self.file)
            .with_context(failed)?;
        let txn = db.begin_write().with_context(failed)?;
        {
            let mut table = txn.open_table(TABLE_MCP_TEXTS).with_context(failed)?;
            for edit in &changed {
                let bytes = serde_json::to_vec(edit).with_context(failed)?;
                table
                    .insert(edit.name.as_str(), bytes.as_slice())
                    .with_context(failed)?;
            }
        }
        txn.commit().with_context(failed)?;

        let mut next = edits.clone();
        next.extend(changed.into_iter().map(|edit| (edit.name.clone(), edit)));
        self.swap(next);
        Ok(())
    }

    fn swap(&self, edits: Edits) {
        let mut served = Vec::new();
        for edit in edits.values() {
            let Some(text) = &edit.text else { continue };
            match problem(edit) {
                None => served.push((edit.name.clone(), text.clone())),
                Some(problem) if default_texts().contains_key(&edit.name) => {
                    warn!(text = %edit.name, problem, "an edited MCP text is not sent; its default is");
                }
                Some(_) => {}
            }
        }
        self.served.store(Arc::new(McpTexts::new(served)));
        self.edits.store(Arc::new(edits));
    }
}

/// Every edit in `file`; none when there is no file. A record that cannot be read is left out:
/// its text is sent as the default.
fn read_edits(file: &Path) -> Result<Edits, Opening> {
    if !file.exists() {
        return Ok(Edits::new());
    }
    let read = quiet_catch_unwind(|| -> Result<Edits, Opening> {
        let mut db: Database = redb::Builder::new()
            .set_cache_size(CACHE_BYTES)
            .create(file)
            .map_err(|e| Opening::from_db(file, e))?;
        db.check_integrity()
            .map_err(|e| Opening::from_db(file, e))?;
        load(&db).map_err(Opening::from_load)
    });
    read.unwrap_or_else(|panic| {
        Err(Opening::Damaged(format!(
            "redb panicked reading it: {}",
            panic_message(&*panic)
        )))
    })
}

fn load(db: &Database) -> Result<Edits> {
    let txn = db.begin_read()?;
    let table = match txn.open_table(TABLE_MCP_TEXTS) {
        Ok(table) => table,
        Err(redb::TableError::TableDoesNotExist(_)) => return Ok(Edits::new()),
        Err(e) => return Err(e.into()),
    };
    let mut edits = Edits::new();
    for row in table.iter()? {
        let (name, bytes) = row?;
        match serde_json::from_slice::<TextEdit>(bytes.value()) {
            Ok(edit) => {
                edits.insert(name.value().to_string(), edit);
            }
            Err(err) => warn!(
                text = name.value(),
                error = %err,
                "an edited MCP text cannot be read; its default is sent"
            ),
        }
    }
    Ok(edits)
}

/// `text` as it is kept: with `\n` line ends and nothing after the last line, so a text saved
/// from a file is the text and not the way an editor ends one.
fn as_saved(text: &str) -> String {
    text.replace("\r\n", "\n").trim_end().to_string()
}

fn digest_of(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn default_changed(edit: &TextEdit) -> bool {
    edit.text.is_some()
        && default_texts()
            .get(&edit.name)
            .is_some_and(|default| digest_of(&default.text) != edit.default_digest)
}

/// Why this build does not send an edit: the check a save makes, asked again because the edit
/// may have been saved by another version.
fn problem(edit: &TextEdit) -> Option<String> {
    check_text(&edit.name, edit.text.as_deref()?).err()
}

fn view(name: &str, edit: Option<&TextEdit>) -> TextView {
    let default = &default_texts()[name];
    let problem = edit.and_then(problem);
    let sent = edit
        .filter(|_| problem.is_none())
        .and_then(|edit| edit.text.as_ref());
    TextView {
        name: name.to_string(),
        kind: default.kind.as_str(),
        edited: sent.is_some(),
        revision: edit.map_or(0, |edit| edit.revision),
        bytes: sent.unwrap_or(&default.text).len(),
        default_changed: edit.is_some_and(default_changed),
        edited_at: edit.map(|edit| edit.edited_at.clone()),
        edited_by: edit.and_then(|edit| edit.edited_by.clone()),
        problem,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMIT: &str = "tool.search_index.limit";

    fn node(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    fn open(dir: &Path, n: u128) -> SystemStore {
        SystemStore::open(dir, node(n)).expect("the store opens")
    }

    fn set(store: &SystemStore, name: &str, text: &str) -> TextEdit {
        let change = TextChange::Set(text.to_string());
        store.change(name, change, None, None).unwrap().0.unwrap()
    }

    #[test]
    fn an_edit_is_kept_restored_and_reset() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(dir.path(), 1);
        assert_eq!(*store.texts(), McpTexts::default());
        assert!(!store_file(dir.path()).exists(), "nothing edited, no file");

        assert_eq!(set(&store, LIMIT, "At most a few.\r\n").revision, 1);
        assert_eq!(set(&store, LIMIT, "At most five.").revision, 2);
        // The same text again is no change.
        assert_eq!(set(&store, LIMIT, "At most five.\n").revision, 2);

        // It is there after a restart.
        let store = open(dir.path(), 1);
        let now = store.get(LIMIT).unwrap();
        assert_eq!(
            (now.text.as_str(), now.view.revision, now.view.edited),
            ("At most five.", 2, true)
        );
        assert_eq!(now.default.as_deref(), Some(&*default_texts()[LIMIT].text));
        assert_eq!(now.history[0].text.as_deref(), Some("At most a few."));

        let restored = store.change(LIMIT, TextChange::Restore(1), Some(2), None);
        let restored = restored.unwrap().0.unwrap();
        assert_eq!(
            (restored.revision, restored.text.as_deref()),
            (3, Some("At most a few."))
        );

        let reset = store.change(LIMIT, TextChange::Reset, None, None).unwrap();
        assert_eq!(reset.0.unwrap().revision, 4);
        let now = store.get(LIMIT).unwrap();
        assert!(!now.view.edited && now.default.is_none());
        assert_eq!(now.text, default_texts()[LIMIT].text);
        assert_eq!(*store.texts(), McpTexts::default());
        assert_eq!(now.history.len(), 3);
    }

    #[test]
    fn what_changes_nothing_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(dir.path(), 1);
        let default = default_texts()[LIMIT].text.clone();
        for change in [TextChange::Reset, TextChange::Set(default)] {
            assert_eq!(store.change(LIMIT, change, None, None).unwrap().0, None);
        }
        assert!(!store_file(dir.path()).exists());
    }

    #[test]
    fn a_change_that_cannot_stand_is_refused_and_leaves_the_text() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(dir.path(), 1);
        set(&store, LIMIT, "At most five.");
        let refused =
            |name: &str, change, if_match| store.change(name, change, if_match, None).unwrap_err();
        let text = || TextChange::Set("Other.".to_string());
        assert!(matches!(
            refused("tool.nope", text(), None),
            TextError::NotFound(_)
        ));
        assert!(matches!(
            refused(LIMIT, text(), Some(4)),
            TextError::RevisionMismatch { current: 1, .. }
        ));
        assert!(matches!(
            refused(LIMIT, TextChange::Restore(9), None),
            TextError::Refused(_)
        ));
        let unknown = TextChange::Set("{{nope}}".to_string());
        assert!(matches!(
            refused(LIMIT, unknown, None),
            TextError::Refused(_)
        ));
        assert_eq!(store.get(LIMIT).unwrap().text, "At most five.");
    }

    #[test]
    fn history_keeps_the_last_ones() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(dir.path(), 1);
        for n in 1..=HISTORY + 3 {
            set(&store, LIMIT, &format!("At most {n}."));
        }
        let history = store.get(LIMIT).unwrap().history;
        assert_eq!(history.len(), HISTORY);
        assert_eq!(history[0].revision, HISTORY as u64 + 2);
    }

    /// Two nodes that edited apart hold the same texts once each has taken the other's newer
    /// ones, whichever went first, and there is nothing left to send.
    #[test]
    fn two_nodes_settle_on_the_same_texts() {
        let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (first, second) = (open(a.path(), 1), open(b.path(), 2));
        // One text edited on both at one revision, one edited further on the lower node, one
        // reset on one node after the other had it.
        set(&first, LIMIT, "From the first.");
        set(&second, LIMIT, "From the second.");
        set(&second, "instructions", "Once.");
        set(&first, "instructions", "Once, elsewhere.");
        set(&first, "instructions", "Twice.");
        let tool = set(&first, "tool.list_indexes", "List them.");
        second.merge(vec![tool]).unwrap();
        second
            .change("tool.list_indexes", TextChange::Reset, None, None)
            .unwrap();

        let exchange =
            |to: &SystemStore, from: &SystemStore| to.merge(from.newer_than(&to.stamps())).unwrap();
        assert_eq!(exchange(&second, &first), 1);
        assert_eq!(exchange(&first, &second), 2);
        assert_eq!(exchange(&second, &first), 0);
        assert_eq!(exchange(&first, &second), 0);
        assert_eq!(first.edits.load_full(), second.edits.load_full());
        assert_eq!(first.get(LIMIT).unwrap().text, "From the second.");
        assert_eq!(first.get("instructions").unwrap().text, "Twice.");
        assert!(!first.get("tool.list_indexes").unwrap().view.edited);
        // And after a restart.
        let again = open(a.path(), 1);
        assert_eq!(again.edits.load_full(), second.edits.load_full());
    }

    /// An edit another version made: one of a text this build lacks is kept and not served, and
    /// one this build could not send falls back to the default and says why.
    #[test]
    fn an_edit_from_another_version_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(dir.path(), 1);
        let edit = |name: &str, text: &str| TextEdit {
            name: name.to_string(),
            revision: 5,
            text: Some(text.to_string()),
            default_digest: "of another default".to_string(),
            edited_at: "2026-12-23T00:00:00Z".to_string(),
            edited_by: None,
            node: node(2),
            history: vec![],
        };
        let received = vec![
            edit("tool.next_version", "x"),
            edit(LIMIT, "{{next_version}}"),
            edit("instructions", "Search."),
        ];
        assert_eq!(store.merge(received).unwrap(), 3);
        assert_eq!(store.stamps().len(), 3);
        let limit = store.get(LIMIT).unwrap();
        assert!(!limit.view.edited);
        assert!(limit.view.problem.unwrap().contains("next_version"));
        assert_eq!(limit.text, default_texts()[LIMIT].text);
        let instructions = store.get("instructions").unwrap();
        assert!(instructions.view.edited && instructions.view.default_changed);
    }

    /// Overwritten, cut short or damaged inside, the file is set aside and the node starts on the
    /// defaults, ready to be edited again.
    #[test]
    fn a_damaged_store_is_set_aside() {
        let whole = {
            let dir = tempfile::tempdir().unwrap();
            set(&open(dir.path(), 1), LIMIT, "At most five.");
            std::fs::read(store_file(dir.path())).unwrap()
        };
        let mut inside = whole.clone();
        inside[4096..].fill(0xA5);
        for (what, bytes) in [
            ("overwritten", vec![7u8; whole.len()]),
            ("cut to a few bytes", whole[..100].to_vec()),
            ("cut in half", whole[..whole.len() / 2].to_vec()),
            ("damaged inside", inside),
        ] {
            let dir = tempfile::tempdir().unwrap();
            std::fs::create_dir_all(dir.path().join("_system")).unwrap();
            std::fs::write(store_file(dir.path()), bytes).unwrap();
            let store = SystemStore::open(dir.path(), node(1))
                .unwrap_or_else(|err| panic!("{what}: not taken for damage: {err:#}"));
            assert!(!store.get(LIMIT).unwrap().view.edited, "{what}");
            let kept = std::fs::read_dir(dir.path().join("_system")).unwrap();
            assert!(
                kept.flatten()
                    .any(|entry| entry.file_name().to_string_lossy().contains("damaged-")),
                "{what}: the file was not kept"
            );
            set(&store, LIMIT, "At most six.");
            assert_eq!(open(dir.path(), 1).get(LIMIT).unwrap().text, "At most six.");
        }
    }
}
