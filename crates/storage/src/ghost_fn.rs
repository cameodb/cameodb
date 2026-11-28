//! Ghost functions (ROADMAP Y3): a ghost's value transformed before its tokenizer reads it.
//!
//! A ghost feeds its column from another field. Some columns need that value changed first —
//! reversed for suffix search, cut to a part of a path, reduced to the host of a URL — and no
//! analyzer is the right place for it: each change would multiply the analyzers (`raw_reverse`,
//! `raw_fold_reverse` …) where it is one change composed with any of them. So a ghost names its
//! functions, applied in order, and its tokenizer analyses the result:
//!
//! ```json
//! "path_ext": {"type": "text", "tokenizer": "raw", "ghost": {"source": "path", "fn": "extension"}}
//! ```
//!
//! Each function is one pass over the value, borrowing it where nothing changes. A function with
//! nothing to give — a path with no directory, a file with no extension — gives no value, and the
//! ghost holds nothing for that value. The functions run where a ghost is filled
//! (`IndexFields::document`, shared by the write and the WAL replay) and in the array-match probe
//! (`matched.rs`), so both read the column as it was written.

use std::borrow::Cow;

use serde::{Deserialize, Serialize};

/// One transformation of a ghost's value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GhostFn {
    /// The characters in reverse order, for a suffix as a prefix of the reversed value.
    Reverse,
    /// The last part of a `/` or `\` path: `crates/storage/src/lib.rs` → `lib.rs`.
    Basename,
    /// Everything before the last part of a path: `crates/storage/src/lib.rs` → `crates/storage/src`.
    Dirname,
    /// The part of the last part of a path after its last `.`: `archive.tar.gz` → `gz`.
    Extension,
    /// The host of a URL, or the domain of an email address, lowercased:
    /// `https://user@Example.com:8443/a` → `example.com`, `Ana <ana@mail.example.org>` →
    /// `mail.example.org`.
    Host,
}

impl GhostFn {
    /// Every function, in the order a refusal lists them.
    pub const ALL: [GhostFn; 5] = [
        GhostFn::Reverse,
        GhostFn::Basename,
        GhostFn::Dirname,
        GhostFn::Extension,
        GhostFn::Host,
    ];

    /// The name a schema writes.
    pub fn name(self) -> &'static str {
        match self {
            GhostFn::Reverse => "reverse",
            GhostFn::Basename => "basename",
            GhostFn::Dirname => "dirname",
            GhostFn::Extension => "extension",
            GhostFn::Host => "host",
        }
    }

    /// The function a schema names, if there is one by that name.
    pub fn named(name: &str) -> Option<GhostFn> {
        Self::ALL
            .into_iter()
            .find(|function| function.name() == name)
    }

    /// The value this function makes of `value`, or `None` when it has nothing to give.
    pub fn apply(self, value: &str) -> Option<Cow<'_, str>> {
        let out = match self {
            GhostFn::Reverse => Cow::Owned(value.chars().rev().collect()),
            GhostFn::Basename => Cow::Borrowed(basename(value)?),
            GhostFn::Dirname => Cow::Borrowed(dirname(value)?),
            GhostFn::Extension => Cow::Borrowed(extension(value)?),
            GhostFn::Host => host(value)?,
        };
        (!out.is_empty()).then_some(out)
    }
}

/// `functions` applied to `value` in order; `None` once one has nothing to give.
pub fn apply_all<'a>(functions: &[GhostFn], value: &'a str) -> Option<Cow<'a, str>> {
    let mut current: Cow<'a, str> = Cow::Borrowed(value);
    for function in functions {
        current = match current {
            Cow::Borrowed(text) => function.apply(text)?,
            Cow::Owned(text) => Cow::Owned(function.apply(&text)?.into_owned()),
        };
    }
    Some(current)
}

const SEPARATORS: [char; 2] = ['/', '\\'];

/// A path without the separators that end it, so `a/b/` reads as `a/b`.
fn trimmed_path(value: &str) -> &str {
    value.trim_end_matches(SEPARATORS)
}

fn basename(value: &str) -> Option<&str> {
    let path = trimmed_path(value);
    let start = path.rfind(SEPARATORS).map_or(0, |at| at + 1);
    Some(&path[start..]).filter(|name| !name.is_empty())
}

fn dirname(value: &str) -> Option<&str> {
    let path = trimmed_path(value);
    let at = path.rfind(SEPARATORS)?;
    let directory = path[..at].trim_end_matches(SEPARATORS);
    if directory.is_empty() {
        // A file at the root: its directory is the root itself.
        return Some(&path[..1]);
    }
    Some(directory)
}

fn extension(value: &str) -> Option<&str> {
    let name = basename(value)?;
    let dot = name.rfind('.')?;
    // A name that starts with its only dot (`.gitignore`) is hidden, not an extension.
    (dot > 0 && dot + 1 < name.len()).then(|| &name[dot + 1..])
}

fn host(value: &str) -> Option<Cow<'_, str>> {
    let value = value.trim();
    let authority = match value.find("://") {
        Some(at) => &value[at + 3..],
        None => match value.rfind('@') {
            // An email address, `mailto:` or a display name around it included.
            Some(at) if !value[..at].contains('/') => {
                let domain = value[at + 1..].trim_end_matches(['>', ' ', '\t']);
                return lowercase(domain.trim_end_matches('.'));
            }
            _ => value,
        },
    };
    let authority = authority.split(['/', '?', '#']).next().unwrap_or_default();
    // User information before the host.
    let authority = authority.rsplit('@').next().unwrap_or_default();
    let host = if let Some(bracketed) = authority.strip_prefix('[') {
        // An IPv6 address, without its brackets.
        bracketed.split(']').next().unwrap_or_default()
    } else {
        match authority.rsplit_once(':') {
            Some((host, port)) if port.bytes().all(|byte| byte.is_ascii_digit()) => host,
            _ => authority,
        }
    };
    lowercase(host.trim_end_matches('.'))
}

/// `text` lowercased, borrowed when it already is.
fn lowercase(text: &str) -> Option<Cow<'_, str>> {
    if text.is_empty() {
        return None;
    }
    Some(if text.chars().any(char::is_uppercase) {
        Cow::Owned(text.to_lowercase())
    } else {
        Cow::Borrowed(text)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(function: GhostFn, value: &str) -> Option<String> {
        function.apply(value).map(Cow::into_owned)
    }

    #[test]
    fn reverse_reverses_characters_not_bytes() {
        assert_eq!(of(GhostFn::Reverse, "KeyReloader").unwrap(), "redaoleRyeK");
        assert_eq!(of(GhostFn::Reverse, "Županija").unwrap(), "ajinapuŽ");
        assert_eq!(of(GhostFn::Reverse, ""), None);
    }

    #[test]
    fn path_parts() {
        let path = "crates/storage/src/lib.rs";
        assert_eq!(of(GhostFn::Basename, path).unwrap(), "lib.rs");
        assert_eq!(of(GhostFn::Dirname, path).unwrap(), "crates/storage/src");
        assert_eq!(of(GhostFn::Extension, path).unwrap(), "rs");
        // Windows separators, and a path ending in a separator.
        assert_eq!(
            of(GhostFn::Basename, r"C:\Users\ana\notes.txt").unwrap(),
            "notes.txt"
        );
        assert_eq!(
            of(GhostFn::Dirname, r"C:\Users\ana\notes.txt").unwrap(),
            r"C:\Users\ana"
        );
        assert_eq!(of(GhostFn::Basename, "docs/guides/").unwrap(), "guides");
        // No directory; a file at the root.
        assert_eq!(of(GhostFn::Dirname, "README.md"), None);
        assert_eq!(of(GhostFn::Dirname, "/etc").unwrap(), "/");
        assert_eq!(of(GhostFn::Basename, "README.md").unwrap(), "README.md");
        // Extensions: the last one, none for a hidden file, a trailing dot or no dot.
        assert_eq!(of(GhostFn::Extension, "archive.tar.gz").unwrap(), "gz");
        assert_eq!(of(GhostFn::Extension, "a/.gitignore"), None);
        assert_eq!(of(GhostFn::Extension, "Makefile"), None);
        assert_eq!(of(GhostFn::Extension, "name."), None);
        assert_eq!(
            of(GhostFn::Extension, "v1.2/README"),
            None,
            "a dot in a directory"
        );
    }

    #[test]
    fn host_of_a_url_or_an_address() {
        for (value, host) in [
            ("https://Example.com/a/b?q=1#x", "example.com"),
            ("https://user:pw@example.com:8443/a", "example.com"),
            ("http://[2001:db8::1]:8080/", "2001:db8::1"),
            ("ftp://files.example.org", "files.example.org"),
            ("example.com/path", "example.com"),
            ("www.example.com:80", "www.example.com"),
            ("ana@Mail.Example.org", "mail.example.org"),
            ("Ana Horvat <ana@example.hr>", "example.hr"),
            ("mailto:ana@example.hr", "example.hr"),
            ("https://example.com./", "example.com"),
        ] {
            assert_eq!(of(GhostFn::Host, value).as_deref(), Some(host), "{value}");
        }
        assert_eq!(of(GhostFn::Host, "https:///path"), None);
        assert_eq!(of(GhostFn::Host, "no-at-sign@"), None);
    }

    #[test]
    fn functions_compose_in_order_and_borrow_where_nothing_changes() {
        let path = "crates/storage/src/lib.rs";
        assert!(matches!(
            apply_all(&[GhostFn::Basename], path),
            Some(Cow::Borrowed("lib.rs"))
        ));
        assert_eq!(
            apply_all(&[GhostFn::Basename, GhostFn::Reverse], path).as_deref(),
            Some("sr.bil")
        );
        assert_eq!(
            apply_all(&[GhostFn::Dirname, GhostFn::Basename], path).as_deref(),
            Some("src")
        );
        assert_eq!(
            apply_all(&[GhostFn::Dirname, GhostFn::Extension], "src/c.rs"),
            None
        );
        assert_eq!(apply_all(&[], path).as_deref(), Some(path));
    }

    #[test]
    fn names_round_trip() {
        for function in GhostFn::ALL {
            assert_eq!(GhostFn::named(function.name()), Some(function));
            let json = serde_json::to_value(function).unwrap();
            assert_eq!(json, function.name());
        }
        assert_eq!(GhostFn::named("reversed"), None);
    }
}
