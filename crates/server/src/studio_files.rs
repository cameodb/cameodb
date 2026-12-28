//! The files of the node's web pages: Studio's (Z5), compiled in from `crates/server/studio`, with
//! the ones an admin put in their place, and the Console's (Z8), from `crates/server/console`, which
//! are always the compiled-in ones. What both load is in `crates/server/ui`.
//!
//! The changed ones are one record of [`crate::system_store`], a set that is kept, sent to the
//! peers and restored whole: a page and its scripts belong together, and half of a change is a
//! broken page. A file that is not in the set is the compiled-in one.
//!
//! A set does not always stand. Made over files an upgrade has since replaced, an old script would
//! run beside a new page; and made without a key, on a node that has keys now, it is what anyone
//! could have left there to read the key of the next admin. Either way it is kept and [`Off`]
//! until an admin accepts it. [`CUSTOM_CSS`] is empty as compiled in and loaded last, so it
//! replaces nothing and stays through upgrades.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use axum::body::Bytes;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use sha2::{Digest, Sha256};

use crate::system_store::Edit;

/// The name of the one record, in the store's `studio` table.
pub const RECORD: &str = "files";

/// The page itself.
pub const INDEX: &str = "index.html";

/// Where a change of the look goes.
pub const CUSTOM_CSS: &str = "custom.css";

/// The most a set may hold, as it is kept: several times the compiled-in files, and little enough
/// that the record with its history is one message between nodes.
pub const MAX_BYTES: usize = 512 * 1024;

const MAX_FILES: usize = 64;

/// A compiled-in file: its name, and what it holds.
type Named = (&'static str, &'static [u8]);

/// What both pages load.
const SHARED: &[Named] = &[
    ("ui.js", include_bytes!("../ui/ui.js")),
    ("ui.css", include_bytes!("../ui/ui.css")),
    ("favicon.svg", include_bytes!("../ui/favicon.svg")),
    ("favicon.ico", include_bytes!("../ui/favicon.ico")),
];

const STUDIO: [&[Named]; 2] = [
    SHARED,
    &[
        (INDEX, include_bytes!("../studio/index.html")),
        ("studio.js", include_bytes!("../studio/studio.js")),
        ("studio.css", include_bytes!("../studio/studio.css")),
        (CUSTOM_CSS, include_bytes!("../studio/custom.css")),
    ],
];

const CONSOLE: [&[Named]; 2] = [
    SHARED,
    &[
        (INDEX, include_bytes!("../console/index.html")),
        ("console.js", include_bytes!("../console/console.js")),
        ("agents.js", include_bytes!("../console/agents.js")),
        ("files.js", include_bytes!("../console/files.js")),
        ("code.js", include_bytes!("../console/code.js")),
        ("console.css", include_bytes!("../console/console.css")),
    ],
];

/// The kinds of file there may be, and whether one is text.
const TYPES: &[(&str, &str, bool)] = &[
    ("html", "text/html; charset=utf-8", true),
    ("js", "text/javascript; charset=utf-8", true),
    ("css", "text/css; charset=utf-8", true),
    ("svg", "image/svg+xml", true),
    ("png", "image/png", false),
    ("ico", "image/x-icon", false),
    ("woff2", "font/woff2", false),
];

/// Whether `name` is kept and sent as text.
pub fn is_text(name: &str) -> bool {
    type_of(name).is_some_and(|(_, text)| text)
}

/// What `kept`, the file `name` of a set, holds.
pub fn body_of(name: &str, kept: &str) -> Option<Vec<u8>> {
    if is_text(name) {
        Some(kept.as_bytes().to_vec())
    } else {
        BASE64.decode(kept).ok()
    }
}

fn type_of(name: &str) -> Option<(&'static str, bool)> {
    let (_, extension) = name.rsplit_once('.')?;
    TYPES
        .iter()
        .find(|(known, _, _)| *known == extension)
        .map(|(_, content_type, text)| (*content_type, *text))
}

/// One file, as it is served.
#[derive(Debug, Clone)]
pub struct File {
    pub content_type: &'static str,
    pub body: Bytes,
}

/// Studio's compiled-in file `name`.
pub fn built_in(name: &str) -> Option<File> {
    file_of(STUDIO, name)
}

/// The Console's file `name`.
pub fn console(name: &str) -> Option<File> {
    file_of(CONSOLE, name)
}

fn file_of(page: [&'static [Named]; 2], name: &str) -> Option<File> {
    let (name, body) = page
        .into_iter()
        .flatten()
        .find(|(known, _)| *known == name)?;
    Some(File {
        content_type: type_of(name)?.0,
        body: Bytes::from_static(body),
    })
}

/// The names of Studio's compiled-in files.
pub fn built_in_names() -> impl Iterator<Item = &'static str> {
    STUDIO.into_iter().flatten().map(|(name, _)| *name)
}

/// SHA-256 over Studio's compiled-in files, which a set may have been made to go with: all but
/// [`CUSTOM_CSS`], which every set goes with.
pub fn fingerprint() -> &'static str {
    static FINGERPRINT: LazyLock<String> = LazyLock::new(|| {
        let mut files: Vec<_> = STUDIO
            .into_iter()
            .flatten()
            .filter(|(name, _)| *name != CUSTOM_CSS)
            .collect();
        files.sort_unstable();
        let mut hash = Sha256::new();
        for (name, body) in files {
            for part in [name.as_bytes(), body] {
                hash.update((part.len() as u64).to_le_bytes());
                hash.update(part);
            }
        }
        hash.finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    });
    &FINGERPRINT
}

/// A set as it is kept: each file by its name, text as it is and anything else in base64.
pub type Kept = BTreeMap<String, String>;

/// `files` as they are kept: those that differ from the compiled-in ones, with `\n` line ends.
pub fn kept(files: BTreeMap<String, Vec<u8>>) -> Result<Kept, String> {
    let mut kept = Kept::new();
    for (name, body) in files {
        let Some((_, text)) = type_of(&name) else {
            return Err(unknown_type(&name));
        };
        let body = if text {
            String::from_utf8(body)
                .map_err(|_| format!("'{name}' is not UTF-8 text"))?
                .replace("\r\n", "\n")
                .into_bytes()
        } else {
            body
        };
        if built_in(&name).is_some_and(|file| file.body == body) {
            continue;
        }
        let body = match String::from_utf8(body) {
            Ok(body) if text => body,
            Ok(body) => BASE64.encode(body),
            Err(body) => BASE64.encode(body.as_bytes()),
        };
        kept.insert(name, body);
    }
    Ok(kept)
}

fn unknown_type(name: &str) -> String {
    let known: Vec<&str> = TYPES.iter().map(|(extension, _, _)| *extension).collect();
    format!(
        "'{name}' is not a file Studio can have: the types are {}",
        known.join(", ")
    )
}

/// The files of `record`, or why this build cannot serve them. Asked on every read as well as on
/// a save, since another version may have saved it.
fn files_of(record: &str) -> Result<BTreeMap<String, File>, String> {
    let kept: Kept =
        serde_json::from_str(record).map_err(|err| format!("it is not a set of files: {err}"))?;
    if kept.len() > MAX_FILES {
        return Err(format!(
            "{} files, and Studio may have {MAX_FILES}",
            kept.len()
        ));
    }
    let bytes: usize = kept.values().map(String::len).sum();
    if bytes > MAX_BYTES {
        return Err(format!(
            "the changed files take {bytes} bytes, and may take {MAX_BYTES}"
        ));
    }
    let mut files = BTreeMap::new();
    for (name, body) in kept {
        let plain = !name.starts_with('.')
            && name.len() <= 64
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
        if !plain {
            return Err(format!(
                "'{name}' is not a file's name: letters, digits, '.', '_' and '-', at most 64, \
                 and no folders"
            ));
        }
        let (content_type, text) = type_of(&name).ok_or_else(|| unknown_type(&name))?;
        let body = if text {
            body.into_bytes()
        } else {
            BASE64
                .decode(body)
                .map_err(|err| format!("'{name}' is not base64: {err}"))?
        };
        if name == INDEX && body.trim_ascii().is_empty() {
            return Err(format!("'{INDEX}' is empty, and is the page"));
        }
        let body = Bytes::from(body);
        files.insert(name, File { content_type, body });
    }
    Ok(files)
}

/// What `sheet` loads that the browser would not: anything not on this node, and a file beside it
/// that is not there.
fn css_warnings(name: &str, sheet: &str, there: impl Fn(&str) -> bool) -> Vec<String> {
    let quoted = |rest: &str| {
        let rest = rest.trim_start();
        let end = rest.trim_start_matches(['"', '\'']);
        end.split(['"', '\'', ')', ';', '\n'])
            .next()
            .unwrap_or_default()
            .trim()
            .to_string()
    };
    let imports = sheet
        .split("@import")
        .skip(1)
        .map(str::trim_start)
        .filter(|rest| !rest.starts_with("url("));
    let named = sheet.split("url(").skip(1).chain(imports).map(quoted);
    named
        .filter_map(|target| {
            if target.contains(':') || target.starts_with("//") {
                let shown: String = target.chars().take(60).collect();
                Some(format!(
                    "'{name}' loads '{shown}', which the browser refuses: Studio's files come from \
                     the node alone"
                ))
            } else if target.is_empty() || target.contains(['/', '#', '?']) || there(&target) {
                None
            } else {
                Some(format!(
                    "'{name}' loads '{target}', and there is no such file"
                ))
            }
        })
        .collect()
}

/// Whether `record` may stand: why not, or what its writer should look at again.
pub fn check_record(record: &str) -> Result<Vec<String>, String> {
    let files = files_of(record)?;
    let mut warnings = Vec::new();
    let there = |named: &str| files.contains_key(named) || built_in(named).is_some();
    for (name, file) in &files {
        if name.ends_with(".css") {
            let sheet = String::from_utf8_lossy(&file.body);
            warnings.extend(css_warnings(name, &sheet, there));
        }
        if !name.ends_with(".html") {
            continue;
        }
        let page = String::from_utf8_lossy(&file.body);
        // The policy the files are served with refuses these without a word to the reader.
        for (inline, what) in [
            ("<script>", "an inline script"),
            ("<style", "an inline style sheet"),
            (" style=", "a style attribute"),
            (" onclick=", "an inline handler"),
            (" onload=", "an inline handler"),
        ] {
            if page.contains(inline) {
                warnings.push(format!(
                    "'{name}' has {what} (`{}`), which the browser does not run: Studio's scripts \
                     and styles are files",
                    inline.trim()
                ));
            }
        }
        for named in names_in(&page) {
            if !there(named) {
                warnings.push(format!(
                    "'{name}' loads '{named}', and there is no such file"
                ));
            }
        }
    }
    Ok(warnings)
}

/// The files beside it that `page` names in a `src` or an `href`.
fn names_in(page: &str) -> impl Iterator<Item = &str> {
    ["src=\"", "href=\""]
        .into_iter()
        .flat_map(|attribute| page.split(attribute).skip(1))
        .filter_map(|rest| rest.split('"').next())
        .filter(|target| !target.is_empty() && !target.contains(['#', '/', ':']))
}

/// Why a changed set is kept and not served.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Off {
    /// It was made over other compiled-in files than this build's.
    Upgraded,
    /// It was made on a node without keys, and this one has them.
    MadeWithoutKey,
    /// This build cannot serve it.
    Problem(String),
}

impl std::fmt::Display for Off {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Off::Upgraded => write!(
                f,
                "they were made for another version of Studio; accept them once they work with this one"
            ),
            Off::MadeWithoutKey => write!(
                f,
                "they were made without a key, and this node has keys now; accept them if they \
                 are yours"
            ),
            Off::Problem(problem) => write!(f, "{problem}"),
        }
    }
}

/// The changed set as this build reads it.
#[derive(Debug, Clone, Default)]
pub struct Changed {
    files: BTreeMap<String, File>,
    /// Why it is off whoever asks.
    off: Option<Off>,
    with_key: bool,
    made_over: Option<String>,
}

impl Changed {
    /// What `edit` comes to here; `None` where nothing is changed.
    pub fn of(edit: &Edit) -> Option<Self> {
        let record = edit.text.as_deref()?;
        let with_key = edit.edited_by.is_some();
        Some(match files_of(record) {
            Err(problem) => Self {
                files: BTreeMap::new(),
                off: Some(Off::Problem(problem)),
                with_key,
                made_over: None,
            },
            Ok(files) => {
                let replaces = files
                    .keys()
                    .any(|name| name != CUSTOM_CSS && built_in(name).is_some());
                let made_over = replaces.then(|| edit.default_digest.clone());
                let off = made_over
                    .as_ref()
                    .is_some_and(|made_over| made_over != fingerprint())
                    .then_some(Off::Upgraded);
                Self {
                    files,
                    off,
                    with_key,
                    made_over,
                }
            }
        })
    }

    /// Why the set is not served, on a node that asks for keys or on one that does not.
    pub fn off(&self, keys: bool) -> Option<Off> {
        self.off
            .clone()
            .or_else(|| (keys && !self.with_key).then_some(Off::MadeWithoutKey))
    }

    /// The [`fingerprint`] of the files the set was made over, where it replaces one of them.
    pub fn made_over(&self) -> Option<&str> {
        self.made_over.as_deref()
    }

    /// The set's own `name`, served or not.
    pub fn file(&self, name: &str) -> Option<&File> {
        self.files.get(name)
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.files.keys().map(String::as_str)
    }
}

/// The names in `record`, whichever version kept it.
pub fn names_of(record: &str) -> Vec<String> {
    serde_json::from_str::<BTreeMap<String, serde::de::IgnoredAny>>(record)
        .map(|files| files.into_keys().collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn text(name: &str) -> String {
        text_of(built_in(name).expect(name))
    }

    fn text_of(file: File) -> String {
        String::from_utf8(file.body.to_vec()).expect("utf-8")
    }

    fn scripts_of(page: [&'static [Named]; 2]) -> Vec<&'static str> {
        let names = page.into_iter().flatten().map(|(name, _)| *name);
        names.filter(|name| name.ends_with(".js")).collect()
    }

    /// Nodes built on Windows and on Linux serve the same bytes, or their fingerprints differ: see
    /// `.gitattributes`.
    #[test]
    fn the_compiled_in_files_have_no_windows_line_ends() {
        for (name, body) in STUDIO.into_iter().chain(CONSOLE).flatten() {
            assert!(!is_text(name) || !body.contains(&b'\r'), "{name}");
        }
    }

    fn set(files: &[(&str, &str)]) -> BTreeMap<String, Vec<u8>> {
        files
            .iter()
            .map(|(name, body)| (name.to_string(), body.as_bytes().to_vec()))
            .collect()
    }

    fn record(files: &[(&str, &str)]) -> String {
        serde_json::to_string(&kept(set(files)).expect("kept")).unwrap()
    }

    fn edit(files: &[(&str, &str)], made_over: &str, by: Option<&str>) -> Edit {
        Edit {
            name: RECORD.to_string(),
            revision: 1,
            text: Some(record(files)),
            default_digest: made_over.to_string(),
            edited_at: "2026-12-24T00:00:00Z".to_string(),
            edited_by: by.map(str::to_string),
            node: Uuid::from_u128(1),
            history: vec![],
        }
    }

    /// The policy refuses an inline script, handler or style without an error anyone would see: the
    /// page would only look or act wrong. So there is none in the page, nor in what the scripts
    /// write.
    #[test]
    fn nothing_in_the_pages_needs_what_the_policy_refuses() {
        for page in [STUDIO, CONSOLE] {
            let scripts = scripts_of(page);
            for name in scripts.iter().chain([&INDEX]) {
                let text = text_of(file_of(page, name).expect(name));
                for inline in [
                    " style=\"",
                    "<style",
                    "javascript:",
                    " onclick=",
                    " onload=",
                    "eval(",
                    "new Function",
                ] {
                    assert!(!text.contains(inline), "{name} holds {inline:?}");
                }
            }
            let index = text_of(file_of(page, INDEX).unwrap());
            assert_eq!(index.matches("<script").count(), scripts.len());
            assert_eq!(index.matches("<script src=\"").count(), scripts.len());
        }
    }

    /// The scripts of a page share one scope, and a name declared by two of them ends the second
    /// before its first line, which nobody sees but the reader of a page without its editors.
    #[test]
    fn no_two_scripts_of_a_page_declare_a_name() {
        for page in [STUDIO, CONSOLE] {
            let mut declared = BTreeMap::new();
            for script in scripts_of(page) {
                let text = text_of(file_of(page, script).unwrap());
                for line in text.lines() {
                    let line = line.strip_prefix("async ").unwrap_or(line);
                    let words = ["const ", "let ", "function ", "class "];
                    let Some(rest) = words.iter().find_map(|word| line.strip_prefix(word)) else {
                        continue;
                    };
                    let part = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '$';
                    let name = rest
                        .split(|c| !part(c))
                        .next()
                        .unwrap_or_default()
                        .to_string();
                    let other = declared.insert(name.clone(), script);
                    assert_eq!(other, None, "{script} declares {name} again");
                }
            }
            assert!(declared.contains_key("api") && declared.contains_key("page"));
        }
    }

    /// Everything a page loads is one of the files served beside it, and Studio's own sheet is
    /// last. The Console does not load it: a change of looks cannot take away the way to undo it.
    #[test]
    fn every_file_the_pages_name_is_served() {
        for page in [STUDIO, CONSOLE] {
            let index = text_of(file_of(page, INDEX).unwrap());
            let named: Vec<&str> = names_in(&index).collect();
            for name in &named {
                assert!(file_of(page, name).is_some(), "{name}");
            }
            let all: Vec<_> = page.into_iter().flatten().map(|(name, _)| *name).collect();
            for name in all.iter().filter(|name| **name != INDEX) {
                assert!(named.contains(name), "nothing loads {name}");
            }
        }
        let index = text(INDEX);
        assert_eq!(
            names_in(&index)
                .filter(|name| name.ends_with(".css"))
                .last(),
            Some(CUSTOM_CSS)
        );
        assert!(console(CUSTOM_CSS).is_none());
        // What is compiled in passes the check a change does.
        let all: BTreeMap<_, _> = built_in_names()
            .map(|name| (name, text_or_base64(name)))
            .collect();
        let all = serde_json::to_string(&all).unwrap();
        assert_eq!(check_record(&all), Ok(vec![]));
    }

    fn text_or_base64(name: &str) -> String {
        if is_text(name) {
            text(name)
        } else {
            BASE64.encode(built_in(name).unwrap().body)
        }
    }

    #[test]
    fn a_set_keeps_what_differs_and_nothing_else() {
        let css = text("studio.css");
        let mut files = set(&[
            ("studio.css", &css.replace('\n', "\r\n")),
            ("custom.css", "body { margin: 0; }\r\n"),
        ]);
        files.insert(
            "favicon.ico".to_string(),
            built_in("favicon.ico").unwrap().body.to_vec(),
        );
        files.insert("logo.png".to_string(), vec![0x89, b'P', 0xff]);
        let kept = kept(files).unwrap();
        assert_eq!(kept.keys().collect::<Vec<_>>(), ["custom.css", "logo.png"]);
        assert_eq!(kept["custom.css"], "body { margin: 0; }\n");
        assert_eq!(
            body_of("logo.png", &kept["logo.png"]).unwrap(),
            [0x89, b'P', 0xff]
        );
    }

    #[test]
    fn a_set_that_cannot_be_served_is_refused_with_the_reason() {
        for (files, reason) in [
            (r#"{"notes.txt": ""}"#, "the types are"),
            (r#"{"../x.js": ""}"#, "no folders"),
            (r#"{".x.js": ""}"#, "not a file's name"),
            (r#"{"logo.png": "é"}"#, "not base64"),
            (r#"{"index.html": " \n"}"#, "is the page"),
            (r#"{"x.js": 3}"#, "not a set of files"),
        ] {
            let refused = check_record(files).expect_err(files);
            assert!(refused.contains(reason), "{files}: {refused}");
        }
        let long = serde_json::json!({ "x.js": "x".repeat(MAX_BYTES + 1) }).to_string();
        assert!(check_record(&long).unwrap_err().contains("may take 524288"));
        let many: BTreeMap<String, &str> = (0..65).map(|n| (format!("{n}.js"), "")).collect();
        assert!(check_record(&serde_json::to_string(&many).unwrap()).is_err());
        assert!(kept(BTreeMap::from([("x.js".to_string(), vec![0xff])])).is_err());
    }

    #[test]
    fn what_the_browser_would_refuse_in_silence_is_said() {
        let page = r##"<link href="custom.css"><script src="mine.js"></script>
            <a href="#/node" onclick="x()">x</a><p style="a:b">y</p><script>z()</script>"##;
        let warnings = check_record(&record(&[(INDEX, page)])).unwrap();
        assert_eq!(warnings.len(), 4, "{warnings:?}");
        assert!(warnings.iter().any(|w| w.contains("'mine.js'")));
        let whole = [(INDEX, page), ("mine.js", "z()")];
        assert_eq!(check_record(&record(&whole)).unwrap().len(), 3);

        let sheet = r#"@import "https://fonts.example/x.css"; @import url('//cdn.example/y.css');
            @font-face { src: url(ours.woff2) format("woff2"), url("mine.woff2"); }
            .a { background: url( data:image/png;base64,AAAA ); mask: url(#m) }
            .b { background: url(favicon.svg) }"#;
        let files = [("ours.woff2", "AAAA"), (CUSTOM_CSS, sheet)];
        let files: BTreeMap<_, _> = files.into_iter().collect();
        let warnings = check_record(&serde_json::to_string(&files).unwrap()).unwrap();
        assert_eq!(warnings.len(), 4, "{warnings:?}");
        for named in ["fonts.example", "cdn.example", "'mine.woff2'", "data:image"] {
            assert!(warnings.iter().any(|w| w.contains(named)), "{named}");
        }
    }

    /// When a set is served: on the files it was made over, or on any when it replaces none; and
    /// where keys are asked for, only one made with a key.
    #[test]
    fn a_set_is_served_where_it_was_made_for() {
        let here = fingerprint();
        let off = |files: &[(&str, &str)], over: &str, by, keys| {
            Changed::of(&edit(files, over, by)).unwrap().off(keys)
        };
        let script = [("studio.js", "x")];
        let look = [(CUSTOM_CSS, "b {}"), ("logo.svg", "<svg/>")];
        assert_eq!(off(&script, here, Some("k"), true), None);
        assert_eq!(off(&script, "older", Some("k"), true), Some(Off::Upgraded));
        assert_eq!(off(&script, "older", None, false), Some(Off::Upgraded));
        assert_eq!(off(&look, "older", Some("k"), true), None);
        for files in [&script[..], &look[..]] {
            assert_eq!(off(files, here, None, false), None);
            assert_eq!(off(files, here, None, true), Some(Off::MadeWithoutKey));
        }
        let mut broken = edit(&script, here, Some("k"));
        broken.text = Some(r#"{"next.wasm": ""}"#.to_string());
        let broken = Changed::of(&broken).unwrap();
        assert!(matches!(broken.off(false), Some(Off::Problem(_))));
        assert!(broken.file("next.wasm").is_none());
        assert_eq!(broken.names().count(), 0);
        let reset = Edit {
            text: None,
            ..edit(&script, here, None)
        };
        assert!(Changed::of(&reset).is_none());
    }
}
