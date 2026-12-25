//! The node's own store, `<primary data path>/_system/store.redb`: what was changed through the
//! API about the node itself rather than about an index, a table for each [`Kind`]: the MCP texts
//! (Z3), the answer shapes (Z4) and Studio's files (Z5). The defaults of every kind are compiled in.
//!
//! It holds changes only. What nobody edited has no record here and is as compiled in, so an
//! upgrade brings its new defaults; an edit records which default it was made from, so the
//! ones made on a default that has since changed can be named. The file is created by the first
//! edit, and a node that has none has nothing to read.
//!
//! Not an index: an index is spread over shards, so a node that is down would take some of the
//! edits with it, and every node needs all of them. Every node keeps every edit instead. One is
//! applied where it is made and sent to every peer, as a schema is; a peer that was away takes
//! what it missed when it connects ([`SystemStore::compare`], [`SystemStore::merge`]). Two
//! edits of one name made on two nodes at once settle on the higher revision, then the higher
//! node id, the same on every node.
//!
//! Reads never touch the file: it is read whole at start, and what stands now is swapped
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

use crate::answer_shapes::{self, AnswerShape, AnswerShapes};
use crate::cluster_state::Opening;
use crate::studio_files;
use storage::quiet_catch_unwind;

/// What the store keeps edits of, each in a table of its own: name -> [`Edit`] as JSON.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// What an agent reads, by the names of [`cameodb_mcp::texts`].
    McpTexts,
    /// What an index answers a call that does not say, by index name, or `*` for all of them:
    /// [`crate::answer_shapes`]. An edit's `text` is the shape as JSON.
    AnswerShapes,
    /// Studio's changed files, the one record [`studio_files::RECORD`]: an edit's `text` is all
    /// of them as JSON.
    Studio,
}

impl Kind {
    pub const ALL: [Self; 3] = [Self::McpTexts, Self::AnswerShapes, Self::Studio];

    fn table(self) -> TableDefinition<'static, &'static str, &'static [u8]> {
        TableDefinition::new(match self {
            Self::McpTexts => "mcp_texts",
            Self::AnswerShapes => "answer_shapes",
            Self::Studio => "studio",
        })
    }

    /// One of them, for a log line.
    pub fn what(self) -> &'static str {
        match self {
            Self::McpTexts => "MCP text",
            Self::AnswerShapes => "answer shape",
            Self::Studio => "set of Studio files",
        }
    }

    /// What `name` is while nobody has edited it; `None` for a name this build does not have.
    /// Any index may have a shape, and has none until it is given one.
    fn default_of(self, name: &str) -> Option<&'static str> {
        match self {
            Self::McpTexts => default_texts()
                .get(name)
                .map(|default| default.text.as_str()),
            Self::AnswerShapes => Some(""),
            Self::Studio => (name == studio_files::RECORD).then_some(""),
        }
    }

    /// What tells the default an edit is made over from another version's.
    fn digest_of_default(self, default: &str) -> String {
        match self {
            Self::McpTexts | Self::AnswerShapes => digest_of(default),
            Self::Studio => studio_files::fingerprint().to_string(),
        }
    }

    /// Whether `text` may stand for `name`: why not, or what its writer should look at again.
    fn check(self, name: &str, text: &str) -> Result<Vec<String>, String> {
        match self {
            Self::McpTexts => check_text(name, text),
            Self::AnswerShapes => answer_shapes::check_record(name, text),
            Self::Studio => studio_files::check_record(text),
        }
    }
}

/// Earlier revisions kept with an edit, so one can be put back.
const HISTORY: usize = 10;

/// redb's page cache while the file is open for one read or write.
const CACHE_BYTES: usize = 1024 * 1024;

/// One name's record: what it is now, and what it was.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Edit {
    pub name: String,
    /// One past the revision it replaced, from 1.
    pub revision: u64,
    /// `None` once reset: the default stands. Kept as a record so a node that was away learns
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
    pub history: Vec<Past>,
}

/// What it was at an earlier revision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Past {
    pub revision: u64,
    pub text: Option<String>,
    pub edited_at: String,
    pub edited_by: Option<String>,
}

/// Which edit of a name a node holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stamp {
    pub name: String,
    pub revision: u64,
    pub node: Uuid,
}

impl Edit {
    fn supersedes(&self, revision: u64, node: Uuid) -> bool {
        (self.revision, self.node) > (revision, node)
    }

    fn stamp(&self) -> Stamp {
        Stamp {
            name: self.name.clone(),
            revision: self.revision,
            node: self.node,
        }
    }
}

/// A node's answer to a peer that says which edits it holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Compared {
    /// The ones the peer lacks, or has an older one of.
    pub newer: Vec<Edit>,
    /// Which ones the answering node holds, for the peer to see what to send back.
    pub stamps: Vec<Stamp>,
}

/// What to do with one of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    Set(String),
    /// Put back what it was at this revision.
    Restore(u64),
    /// Keep what stands, over the default there is now and as made by who asks.
    Accept,
    /// Let the default stand again.
    Reset,
}

/// Why a change was refused. Each maps to one HTTP status in the routes.
#[derive(Debug, thiserror::Error)]
pub enum ChangeError {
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
    /// The most an edit of this text may take.
    pub max_bytes: usize,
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
    /// The edit there is a `problem` with: not sent, and here to be corrected.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unsent: Option<String>,
    pub history: Vec<Past>,
}

/// One answer shape's record, for the listing.
#[derive(Debug, Clone, Serialize)]
pub struct ShapeView {
    /// The index it is for, or `*`.
    pub index: String,
    /// 0 for one never set.
    pub revision: u64,
    /// What this record sets; empty when it sets nothing.
    pub shape: AnswerShape,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edited_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edited_by: Option<String>,
    /// Why the record is not used, though there is one: this build cannot read it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

/// One answer shape in full.
#[derive(Debug, Clone, Serialize)]
pub struct ShapeDetail {
    #[serde(flatten)]
    pub view: ShapeView,
    /// The settings a call on the index gets, those from `*` included. A setting absent here is
    /// the node's default.
    pub in_effect: AnswerShape,
    pub history: Vec<PastShape>,
}

/// What a shape was at an earlier revision.
#[derive(Debug, Clone, Serialize)]
pub struct PastShape {
    pub revision: u64,
    /// As it was kept, whichever version kept it.
    pub shape: serde_json::Value,
    pub edited_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edited_by: Option<String>,
}

type Edits = BTreeMap<String, Edit>;

/// See the module documentation.
#[derive(Debug)]
pub struct SystemStore {
    file: PathBuf,
    node: Uuid,
    /// Held across a change: read the current edit, write the next, swap it in.
    changing: Mutex<()>,
    texts: ArcSwap<Edits>,
    shapes: ArcSwap<Edits>,
    studio: ArcSwap<Edits>,
    /// `texts` as the MCP crate takes them: those that pass this build's check.
    served_texts: ArcSwap<McpTexts>,
    /// `shapes` as the tools look them up, likewise.
    served_shapes: ArcSwap<AnswerShapes>,
    /// `studio` as files; `None` while nothing is changed.
    changed_studio: ArcSwap<Option<studio_files::Changed>>,
}

/// Where the store is, under the node's primary data path.
pub fn store_file(primary: &Path) -> PathBuf {
    primary.join("_system").join("store.redb")
}

impl SystemStore {
    /// Read the store under `primary`, if there is one.
    ///
    /// A damaged file is set aside and the node starts with the defaults: what it holds is
    /// guidance, not documents, and in a cluster the peers give them back. An error that is not damage — no
    /// permission, a file another process holds — is returned, and the file left alone.
    pub fn open(primary: &Path, node: Uuid) -> Result<Self> {
        let file = store_file(primary);
        let [texts, shapes, studio] = match read_edits(&file) {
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
                    "the node's settings store is damaged: set aside, and the MCP texts, the \
                     answer shapes and Studio are the defaults until they are edited again or a \
                     peer sends them. It holds no documents."
                );
                Default::default()
            }
        };
        let store = Self {
            file,
            node,
            changing: Mutex::new(()),
            texts: ArcSwap::default(),
            shapes: ArcSwap::default(),
            studio: ArcSwap::default(),
            served_texts: ArcSwap::default(),
            served_shapes: ArcSwap::default(),
            changed_studio: ArcSwap::default(),
        };
        if !texts.is_empty() {
            let old: Vec<&str> = texts
                .values()
                .filter(|edit| default_changed(edit))
                .map(|edit| edit.name.as_str())
                .collect();
            info!(edits = texts.len(), written_on_an_older_default = ?old, "MCP texts read");
        }
        if !shapes.is_empty() {
            info!(edits = shapes.len(), "answer shapes read");
        }
        store.swap(Kind::McpTexts, texts);
        store.swap(Kind::AnswerShapes, shapes);
        store.swap(Kind::Studio, studio);
        Ok(store)
    }

    /// What the MCP server sends in place of its defaults.
    pub fn texts(&self) -> Arc<McpTexts> {
        self.served_texts.load_full()
    }

    /// What an index answers a call that does not say.
    pub fn shapes(&self) -> Arc<AnswerShapes> {
        self.served_shapes.load_full()
    }

    /// The files changed in Studio, served or not; `None` when it is as compiled in.
    pub fn changed_studio(&self) -> Arc<Option<studio_files::Changed>> {
        self.changed_studio.load_full()
    }

    /// The record behind [`Self::changed_studio`], its history included; `None` for one never
    /// changed.
    pub fn studio_edit(&self) -> Option<Edit> {
        self.studio.load().get(studio_files::RECORD).cloned()
    }

    fn edits(&self, kind: Kind) -> &ArcSwap<Edits> {
        match kind {
            Kind::McpTexts => &self.texts,
            Kind::AnswerShapes => &self.shapes,
            Kind::Studio => &self.studio,
        }
    }

    /// Every text an agent can be sent, edited or not.
    pub fn list_texts(&self) -> Vec<TextView> {
        let edits = self.texts.load();
        default_texts()
            .keys()
            .map(|name| view(name, edits.get(name)))
            .collect()
    }

    pub fn text(&self, name: &str) -> Result<TextDetail, ChangeError> {
        let default = &default_texts()
            .get(name)
            .ok_or_else(|| ChangeError::NotFound(name.to_string()))?
            .text;
        let edits = self.texts.load();
        let edit = edits.get(name);
        let view = view(name, edit);
        let text = edit
            .filter(|_| view.edited)
            .and_then(|edit| edit.text.clone());
        let unsent = edit
            .filter(|_| view.problem.is_some())
            .and_then(|edit| edit.text.clone());
        Ok(TextDetail {
            view,
            unsent,
            default: text.is_some().then(|| default.clone()),
            text: text.unwrap_or_else(|| default.clone()),
            history: edit.map(|edit| edit.history.clone()).unwrap_or_default(),
        })
    }

    /// The answer shapes set now, `*` first.
    pub fn list_shapes(&self) -> Vec<ShapeView> {
        self.shapes
            .load()
            .iter()
            .filter(|(_, edit)| edit.text.is_some())
            .map(|(name, edit)| shape_view(name, Some(edit)))
            .collect()
    }

    /// The answer shape of an index, or of `*`, set or not.
    pub fn shape(&self, name: &str) -> ShapeDetail {
        let shapes = self.shapes.load();
        let edit = shapes.get(name);
        let history = edit.map(|edit| edit.history.as_slice()).unwrap_or_default();
        ShapeDetail {
            view: shape_view(name, edit),
            in_effect: self.shapes().of(name),
            history: history
                .iter()
                .map(|past| PastShape {
                    revision: past.revision,
                    shape: past
                        .text
                        .as_deref()
                        .and_then(|text| serde_json::from_str(text).ok())
                        .unwrap_or_else(|| serde_json::json!({})),
                    edited_at: past.edited_at.clone(),
                    edited_by: past.edited_by.clone(),
                })
                .collect(),
        }
    }

    /// Make `change` to `name`, and answer the record it left — `None` when there was nothing to
    /// change — with what its writer should look at again.
    ///
    /// Blocks on the disk.
    pub fn change(
        &self,
        kind: Kind,
        name: &str,
        change: Change,
        if_match: Option<u64>,
        by: Option<String>,
    ) -> Result<(Option<Edit>, Vec<String>), ChangeError> {
        let default = kind
            .default_of(name)
            .ok_or_else(|| ChangeError::NotFound(name.to_string()))?;
        let _one_at_a_time = self.changing.lock().unwrap_or_else(PoisonError::into_inner);
        let edits = self.edits(kind).load_full();
        let held = edits.get(name);
        let current = held.map_or(0, |edit| edit.revision);
        if let Some(expected) = if_match
            && expected != current
        {
            return Err(ChangeError::RevisionMismatch {
                name: name.to_string(),
                current,
                expected,
            });
        }

        let text = match change {
            Change::Set(text) => Some(as_saved(&text)),
            Change::Reset => None,
            Change::Accept => match held.and_then(|edit| edit.text.clone()) {
                Some(text) => Some(text),
                None => {
                    return Err(ChangeError::Refused(
                        "nothing is changed, so there is nothing to accept".to_string(),
                    ));
                }
            },
            Change::Restore(revision) if revision == current => {
                held.and_then(|edit| edit.text.clone())
            }
            Change::Restore(revision) => {
                let past = held.and_then(|edit| {
                    edit.history
                        .iter()
                        .find(|past| past.revision == revision)
                        .cloned()
                });
                match past {
                    Some(past) => past.text,
                    // What each was before its first edit.
                    None if revision == 0 => None,
                    None => {
                        return Err(ChangeError::Refused(format!(
                            "'{name}' has no revision {revision} to restore; its history holds \
                             the last {HISTORY}"
                        )));
                    }
                }
            }
        };
        let warnings = match &text {
            Some(text) => kind.check(name, text).map_err(ChangeError::Refused)?,
            None => Vec::new(),
        };
        // The default written out is the default: recorded as an edit, it would stay what it is
        // now when an upgrade changes it.
        let text = text.filter(|text| text != default);

        let digest = kind.digest_of_default(default);
        let unchanged = match held {
            Some(held) => {
                // Studio's files made without a key are off where keys are asked for: the same
                // ones from a caller with a key are another change.
                let vouched = kind != Kind::Studio || held.edited_by.is_some() || by.is_none();
                held.text == text && (text.is_none() || (held.default_digest == digest && vouched))
            }
            None => text.is_none(),
        };
        if unchanged {
            return Ok((held.cloned(), warnings));
        }

        let mut history = held.map(|edit| edit.history.clone()).unwrap_or_default();
        if let Some(held) = held {
            history.insert(
                0,
                Past {
                    revision: held.revision,
                    text: held.text.clone(),
                    edited_at: held.edited_at.clone(),
                    edited_by: held.edited_by.clone(),
                },
            );
            history.truncate(HISTORY);
        }
        let edit = Edit {
            name: name.to_string(),
            revision: current + 1,
            text,
            default_digest: digest,
            edited_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            edited_by: by,
            node: self.node,
            history,
        };
        self.write(kind, &edits, vec![edit.clone()])
            .map_err(ChangeError::Io)?;
        Ok((Some(edit), warnings))
    }

    /// Which edits this node holds, for a peer to answer with what it is missing.
    pub fn stamps(&self, kind: Kind) -> Vec<Stamp> {
        self.edits(kind).load().values().map(Edit::stamp).collect()
    }

    /// What a peer holding `held` is answered: see [`Compared`].
    pub fn compare(&self, kind: Kind, held: &[Stamp]) -> Compared {
        Compared {
            newer: self.newer_than(kind, held),
            stamps: self.stamps(kind),
        }
    }

    /// The edits held here that `held`, another node's stamps, lacks or has an older one of.
    pub fn newer_than(&self, kind: Kind, held: &[Stamp]) -> Vec<Edit> {
        self.edits(kind)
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
    /// many did. One this build does not have is kept: its node runs another version.
    ///
    /// Blocks on the disk.
    pub fn merge(&self, kind: Kind, received: Vec<Edit>) -> Result<usize> {
        let _one_at_a_time = self.changing.lock().unwrap_or_else(PoisonError::into_inner);
        let edits = self.edits(kind).load_full();
        let newer: Vec<Edit> = received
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
                    kind = kind.what(),
                    name = %edit.name,
                    revision = edit.revision,
                    made_on = %edit.node,
                    "two nodes made an edit at once; the other node's edit stands and this \
                     node's is replaced"
                );
            }
        }
        let taken = newer.len();
        self.write(kind, &edits, newer)?;
        Ok(taken)
    }

    /// Put `changed` on disk over `edits`, then in memory. `changing` is held.
    fn write(&self, kind: Kind, edits: &Edits, changed: Vec<Edit>) -> Result<()> {
        let folder = self.file.parent().unwrap_or(Path::new("."));
        let failed = || format!("Failed to write {}", self.file.display());
        std::fs::create_dir_all(folder).with_context(failed)?;
        let db = redb::Builder::new()
            .set_cache_size(CACHE_BYTES)
            .create(&self.file)
            .with_context(failed)?;
        let txn = db.begin_write().with_context(failed)?;
        {
            let mut table = txn.open_table(kind.table()).with_context(failed)?;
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
        self.swap(kind, next);
        Ok(())
    }

    fn swap(&self, kind: Kind, edits: Edits) {
        let mut standing = Vec::new();
        for edit in edits.values() {
            let Some(text) = &edit.text else { continue };
            match problem(kind, edit) {
                None => standing.push((edit.name.clone(), text.clone())),
                Some(problem) if kind.default_of(&edit.name).is_some() => {
                    warn!(
                        kind = kind.what(),
                        name = %edit.name,
                        problem,
                        "an edit is not used; the default is"
                    );
                }
                Some(_) => {}
            }
        }
        match kind {
            Kind::McpTexts => self.served_texts.store(Arc::new(McpTexts::new(standing))),
            Kind::AnswerShapes => {
                let shapes = standing.into_iter().filter_map(|(name, record)| {
                    Some((name, AnswerShape::from_record(&record).ok()?))
                });
                self.served_shapes
                    .store(Arc::new(AnswerShapes::new(shapes)));
            }
            Kind::Studio => {
                let changed = edits.get(studio_files::RECORD);
                self.changed_studio
                    .store(Arc::new(changed.and_then(studio_files::Changed::of)));
            }
        }
        self.edits(kind).store(Arc::new(edits));
    }
}

/// Every edit in `file`, by [`Kind::ALL`]; none when there is no file. A record that cannot be
/// read is left out: its default stands.
fn read_edits(file: &Path) -> Result<[Edits; 3], Opening> {
    if !file.exists() {
        return Ok(Default::default());
    }
    let read = quiet_catch_unwind(|| -> Result<[Edits; 3], Opening> {
        let mut db: Database = redb::Builder::new()
            .set_cache_size(CACHE_BYTES)
            .create(file)
            .map_err(|e| Opening::from_db(file, e))?;
        db.check_integrity()
            .map_err(|e| Opening::from_db(file, e))?;
        let [texts, shapes, studio] =
            Kind::ALL.map(|kind| load(&db, kind).map_err(Opening::from_load));
        Ok([texts?, shapes?, studio?])
    });
    read.unwrap_or_else(|panic| {
        Err(Opening::Damaged(format!(
            "redb panicked reading it: {}",
            panic
        )))
    })
}

fn load(db: &Database, kind: Kind) -> Result<Edits> {
    let txn = db.begin_read()?;
    let table = match txn.open_table(kind.table()) {
        Ok(table) => table,
        Err(redb::TableError::TableDoesNotExist(_)) => return Ok(Edits::new()),
        Err(e) => return Err(e.into()),
    };
    let mut edits = Edits::new();
    for row in table.iter()? {
        let (name, bytes) = row?;
        match serde_json::from_slice::<Edit>(bytes.value()) {
            Ok(edit) => {
                edits.insert(name.value().to_string(), edit);
            }
            Err(err) => warn!(
                kind = kind.what(),
                name = name.value(),
                error = %err,
                "an edit cannot be read; the default is used"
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

fn default_changed(edit: &Edit) -> bool {
    edit.text.is_some()
        && default_texts()
            .get(&edit.name)
            .is_some_and(|default| digest_of(&default.text) != edit.default_digest)
}

/// Why this build does not use an edit: the check a save makes, asked again because the edit
/// may have been saved by another version.
fn problem(kind: Kind, edit: &Edit) -> Option<String> {
    kind.check(&edit.name, edit.text.as_deref()?).err()
}

fn view(name: &str, edit: Option<&Edit>) -> TextView {
    let default = &default_texts()[name];
    let problem = edit.and_then(|edit| problem(Kind::McpTexts, edit));
    let sent = edit
        .filter(|_| problem.is_none())
        .and_then(|edit| edit.text.as_ref());
    TextView {
        name: name.to_string(),
        kind: default.kind.as_str(),
        edited: sent.is_some(),
        revision: edit.map_or(0, |edit| edit.revision),
        bytes: sent.unwrap_or(&default.text).len(),
        max_bytes: default.kind.max_bytes(),
        default_changed: edit.is_some_and(default_changed),
        edited_at: edit.map(|edit| edit.edited_at.clone()),
        edited_by: edit.and_then(|edit| edit.edited_by.clone()),
        problem,
    }
}

fn shape_view(name: &str, edit: Option<&Edit>) -> ShapeView {
    let problem = edit.and_then(|edit| problem(Kind::AnswerShapes, edit));
    let shape = edit
        .filter(|_| problem.is_none())
        .and_then(|edit| AnswerShape::from_record(edit.text.as_deref()?).ok());
    ShapeView {
        index: name.to_string(),
        revision: edit.map_or(0, |edit| edit.revision),
        shape: shape.unwrap_or_default(),
        edited_at: edit.map(|edit| edit.edited_at.clone()),
        edited_by: edit.and_then(|edit| edit.edited_by.clone()),
        problem,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMIT: &str = "tool.search_index.limit";
    const TEXTS: Kind = Kind::McpTexts;
    const SHAPES: Kind = Kind::AnswerShapes;

    fn node(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    fn open(dir: &Path, n: u128) -> SystemStore {
        SystemStore::open(dir, node(n)).expect("the store opens")
    }

    fn set(store: &SystemStore, name: &str, text: &str) -> Edit {
        let change = Change::Set(text.to_string());
        store
            .change(TEXTS, name, change, None, None)
            .unwrap()
            .0
            .unwrap()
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
        let now = store.text(LIMIT).unwrap();
        assert_eq!(
            (now.text.as_str(), now.view.revision, now.view.edited),
            ("At most five.", 2, true)
        );
        assert_eq!(now.default.as_deref(), Some(&*default_texts()[LIMIT].text));
        assert_eq!(now.history[0].text.as_deref(), Some("At most a few."));

        let restored = store.change(TEXTS, LIMIT, Change::Restore(1), Some(2), None);
        let restored = restored.unwrap().0.unwrap();
        assert_eq!(
            (restored.revision, restored.text.as_deref()),
            (3, Some("At most a few."))
        );

        let reset = store
            .change(TEXTS, LIMIT, Change::Reset, None, None)
            .unwrap();
        assert_eq!(reset.0.unwrap().revision, 4);
        let now = store.text(LIMIT).unwrap();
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
        for change in [Change::Reset, Change::Set(default)] {
            assert_eq!(
                store.change(TEXTS, LIMIT, change, None, None).unwrap().0,
                None
            );
        }
        assert!(!store_file(dir.path()).exists());
    }

    #[test]
    fn a_change_that_cannot_stand_is_refused_and_leaves_the_text() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(dir.path(), 1);
        set(&store, LIMIT, "At most five.");
        let refused = |name: &str, change, if_match| {
            store
                .change(TEXTS, name, change, if_match, None)
                .unwrap_err()
        };
        let text = || Change::Set("Other.".to_string());
        assert!(matches!(
            refused("tool.nope", text(), None),
            ChangeError::NotFound(_)
        ));
        assert!(matches!(
            refused(LIMIT, text(), Some(4)),
            ChangeError::RevisionMismatch { current: 1, .. }
        ));
        assert!(matches!(
            refused(LIMIT, Change::Restore(9), None),
            ChangeError::Refused(_)
        ));
        let unknown = Change::Set("{{nope}}".to_string());
        assert!(matches!(
            refused(LIMIT, unknown, None),
            ChangeError::Refused(_)
        ));
        assert_eq!(store.text(LIMIT).unwrap().text, "At most five.");
    }

    #[test]
    fn history_keeps_the_last_ones() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(dir.path(), 1);
        for n in 1..=HISTORY + 3 {
            set(&store, LIMIT, &format!("At most {n}."));
        }
        let history = store.text(LIMIT).unwrap().history;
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
        second.merge(TEXTS, vec![tool]).unwrap();
        second
            .change(TEXTS, "tool.list_indexes", Change::Reset, None, None)
            .unwrap();

        let exchange = |to: &SystemStore, from: &SystemStore| {
            to.merge(TEXTS, from.newer_than(TEXTS, &to.stamps(TEXTS)))
                .unwrap()
        };
        assert_eq!(exchange(&second, &first), 1);
        assert_eq!(exchange(&first, &second), 2);
        assert_eq!(exchange(&second, &first), 0);
        assert_eq!(exchange(&first, &second), 0);
        assert_eq!(first.texts.load_full(), second.texts.load_full());
        assert_eq!(first.text(LIMIT).unwrap().text, "From the second.");
        assert_eq!(first.text("instructions").unwrap().text, "Twice.");
        assert!(!first.text("tool.list_indexes").unwrap().view.edited);
        // And after a restart.
        let again = open(a.path(), 1);
        assert_eq!(again.texts.load_full(), second.texts.load_full());
    }

    /// An edit another version made: one of a text this build lacks is kept and not served, and
    /// one this build could not send falls back to the default and says why.
    #[test]
    fn an_edit_from_another_version_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(dir.path(), 1);
        let edit = |name: &str, text: &str| Edit {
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
        assert_eq!(store.merge(TEXTS, received).unwrap(), 3);
        assert_eq!(store.stamps(TEXTS).len(), 3);
        let limit = store.text(LIMIT).unwrap();
        assert!(!limit.view.edited);
        assert!(limit.view.problem.unwrap().contains("next_version"));
        assert_eq!(limit.text, default_texts()[LIMIT].text);
        assert_eq!(limit.unsent.as_deref(), Some("{{next_version}}"));
        let instructions = store.text("instructions").unwrap();
        assert!(instructions.view.edited && instructions.view.default_changed);
        assert_eq!(instructions.unsent, None);

        // The same text saved again is kept, over the default there is now.
        assert_eq!(set(&store, "instructions", "Search.").revision, 6);
        let kept = store.text("instructions").unwrap();
        assert!(kept.view.edited && !kept.view.default_changed);
    }

    /// Studio's files are one record, off after an upgrade and off when no key made them, and on
    /// again once somebody accepts them.
    #[test]
    fn a_change_of_studio_is_accepted() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(dir.path(), 1);
        let change = |change, by: Option<&str>| {
            store.change(Kind::Studio, "files", change, None, by.map(str::to_string))
        };
        let off = |keys| store.changed_studio().as_ref().as_ref().unwrap().off(keys);
        assert!(store.changed_studio().is_none());
        assert!(matches!(
            change(Change::Accept, None),
            Err(ChangeError::Refused(_))
        ));

        let files = r#"{"studio.js":"x"}"#.to_string();
        change(Change::Set(files.clone()), None).unwrap();
        assert_eq!(off(false), None);
        assert!(off(true).is_some());
        // The same caller again changes nothing; one with a key does, and vouches for them.
        assert_eq!(change(Change::Accept, None).unwrap().0.unwrap().revision, 1);
        assert_eq!(
            change(Change::Accept, Some("k"))
                .unwrap()
                .0
                .unwrap()
                .revision,
            2
        );
        assert_eq!(off(true), None);

        // One another version's node made, over other files.
        let older = Edit {
            revision: 3,
            default_digest: "of other files".to_string(),
            node: node(2),
            ..store.studio_edit().unwrap()
        };
        assert_eq!(store.merge(Kind::Studio, vec![older]).unwrap(), 1);
        assert!(off(true).is_some() && off(false).is_some());
        assert_eq!(
            change(Change::Accept, Some("k"))
                .unwrap()
                .0
                .unwrap()
                .revision,
            4
        );
        assert_eq!(off(true), None);

        // And after a restart, and once reset and restored.
        let store = open(dir.path(), 1);
        assert_eq!(store.studio_edit().unwrap().text.as_deref(), Some(&*files));
        let change = |change| {
            store
                .change(Kind::Studio, "files", change, None, None)
                .unwrap()
        };
        change(Change::Reset);
        assert!(store.changed_studio().is_none());
        change(Change::Restore(4));
        assert!(store.changed_studio().is_some());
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
            assert!(!store.text(LIMIT).unwrap().view.edited, "{what}");
            let kept = std::fs::read_dir(dir.path().join("_system")).unwrap();
            assert!(
                kept.flatten()
                    .any(|entry| entry.file_name().to_string_lossy().contains("damaged-")),
                "{what}: the file was not kept"
            );
            set(&store, LIMIT, "At most six.");
            assert_eq!(
                open(dir.path(), 1).text(LIMIT).unwrap().text,
                "At most six."
            );
        }
    }

    /// A shape is kept, versioned and merged as a text is, in a table of its own, and one that
    /// sets nothing is a reset.
    #[test]
    fn an_answer_shape_is_an_edit_like_any_other() {
        let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (first, second) = (open(a.path(), 1), open(b.path(), 2));
        let put = |store: &SystemStore, name: &str, record: &str| {
            let change = Change::Set(record.to_string());
            store.change(SHAPES, name, change, None, None)
        };
        put(&first, "*", r#"{"limit":5}"#).unwrap();
        put(&first, "books", r#"{"fields":["title"]}"#).unwrap();
        put(&first, "books", r#"{"fields":["title","year"]}"#).unwrap();
        set(&first, LIMIT, "At most five.");

        assert_eq!(
            second
                .merge(SHAPES, first.newer_than(SHAPES, &second.stamps(SHAPES)))
                .unwrap(),
            2
        );
        assert!(second.stamps(TEXTS).is_empty(), "a kind travels apart");

        // On the other node, and after a restart.
        for store in [&second, &open(a.path(), 1)] {
            let books = store.shape("books");
            assert_eq!(books.view.revision, 2);
            assert_eq!(books.in_effect.limit, Some(5));
            assert_eq!(books.in_effect.fields.unwrap(), ["title", "year"]);
            assert_eq!(
                books.history[0].shape["fields"],
                serde_json::json!(["title"])
            );
            assert_eq!(store.shape("other").view.revision, 0);
            assert_eq!(store.list_shapes().len(), 2);
        }

        assert!(matches!(
            put(&first, "*", r#"{"fields":["title"]}"#),
            Err(ChangeError::Refused(_))
        ));
        put(&first, "books", "").unwrap();
        assert_eq!(first.shape("books").in_effect.fields, None);
        assert_eq!(first.list_shapes().len(), 1);
        first
            .change(SHAPES, "books", Change::Restore(1), Some(3), None)
            .unwrap();
        assert_eq!(first.shapes().of("books").fields.unwrap(), ["title"]);
    }

    /// A record of a version that knows more settings is kept, named and not used.
    #[test]
    fn a_shape_this_build_cannot_read_is_not_used() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(dir.path(), 1);
        let mut edit = store
            .change(
                SHAPES,
                "books",
                Change::Set(r#"{"limit":5}"#.to_string()),
                None,
                None,
            )
            .unwrap()
            .0
            .unwrap();
        edit.revision = 2;
        edit.text = Some(r#"{"limit":5,"colour":"red"}"#.to_string());
        assert_eq!(store.merge(SHAPES, vec![edit]).unwrap(), 1);
        let books = store.shape("books");
        assert!(books.view.problem.unwrap().contains("colour"));
        assert_eq!(books.in_effect, AnswerShape::default());
    }
}
