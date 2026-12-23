//! Answer shapes (Z4): what an index returns over MCP to a call that does not say, set by the
//! operator instead of compiled in.
//!
//! A record holds only the settings that differ from what is compiled in. The one named
//! [`EVERY_INDEX`] is for all indexes; an index's own is for that index, and each setting is
//! looked up apart: the index's record, then the one for all, then the default. The records are
//! kept, versioned and sent to the peers by [`crate::system_store`]; the MCP tools apply them.
//!
//! A shape fills in what a call leaves out. It is not access control: a call that names its own
//! fields or bounds is answered as it asks, and the node's bounds hold whatever a record says.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// The record that holds for every index.
pub const EVERY_INDEX: &str = "*";

/// Fields a record may name: past this it is a schema, not a selection.
const MAX_FIELDS: usize = 100;

/// Bytes a note may take. It comes back with every answer.
const MAX_NOTE_BYTES: usize = 2000;

/// The settings of one record, or, from [`AnswerShapes::of`], those in effect on one index.
/// `None` is "not set here".
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnswerShape {
    /// What a hit carries. On a named index only, since field names differ between them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fields: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    /// Characters kept of each string in a hit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chars: Option<usize>,
    /// A line returned with the index's answers. Empty is no note, for an index where the record
    /// for all has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Whether `describe_index` returns its operator and tokenizer hints.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hints: Option<bool>,
}

impl AnswerShape {
    /// As the store keeps it: JSON, and nothing at all for a shape that sets nothing.
    pub fn to_record(&self) -> String {
        if *self == Self::default() {
            return String::new();
        }
        serde_json::to_string(self).unwrap_or_default()
    }

    /// What [`Self::to_record`] wrote, by this build or another.
    pub fn from_record(record: &str) -> Result<Self, String> {
        if record.is_empty() {
            return Ok(Self::default());
        }
        serde_json::from_str(record).map_err(|err| err.to_string())
    }

    /// `self`, with what it leaves out taken from `other`.
    fn or(self, other: &Self) -> Self {
        Self {
            fields: self.fields.or_else(|| other.fields.clone()),
            limit: self.limit.or(other.limit),
            chars: self.chars.or(other.chars),
            note: self.note.or_else(|| other.note.clone()),
            hints: self.hints.or(other.hints),
        }
    }

    /// The note to send, if there is one.
    pub fn note(&self) -> Option<&str> {
        self.note.as_deref().filter(|note| !note.is_empty())
    }
}

/// Whether `record` may stand for `name`: why not, or what its writer should look at again.
/// What only a node can tell — whether the index has the fields named, whether `limit` is within
/// its bound — is asked where the record is set.
pub fn check_record(name: &str, record: &str) -> Result<Vec<String>, String> {
    let every = name == EVERY_INDEX;
    if !every && let Some(problem) = storage::index_name_problem(name) {
        return Err(problem.to_string());
    }
    let shape = AnswerShape::from_record(record)?;
    if let Some(fields) = &shape.fields {
        if every {
            return Err(
                "`fields` is set on a named index: the indexes do not share field names"
                    .to_string(),
            );
        }
        if fields.is_empty() {
            return Err(
                "`fields` names no field; leave it out to return whole documents".to_string(),
            );
        }
        if fields.len() > MAX_FIELDS {
            return Err(format!(
                "`fields` names {} fields; it may name {MAX_FIELDS}",
                fields.len()
            ));
        }
        if let Some(blank) = fields
            .iter()
            .find(|field| field.trim() != field.as_str() || field.is_empty())
        {
            return Err(format!(
                "`fields` names '{blank}', which no field is called"
            ));
        }
        if let Some((_, twice)) = fields
            .iter()
            .enumerate()
            .find(|(at, field)| fields[..*at].contains(field))
        {
            return Err(format!("`fields` names '{twice}' twice"));
        }
    }
    if shape.limit == Some(0) {
        return Err(
            "a `limit` of 0 would answer every search with a count and no hits".to_string(),
        );
    }
    if shape.chars == Some(0) {
        return Err("a `chars` of 0 would empty every string in a hit".to_string());
    }
    if let Some(note) = &shape.note
        && note.len() > MAX_NOTE_BYTES
    {
        return Err(format!(
            "`note` would take {} bytes; it may take {MAX_NOTE_BYTES}",
            note.len()
        ));
    }
    Ok(Vec::new())
}

/// Every record in effect, by name.
#[derive(Debug, Default)]
pub struct AnswerShapes(BTreeMap<String, AnswerShape>);

impl AnswerShapes {
    pub fn new(shapes: impl IntoIterator<Item = (String, AnswerShape)>) -> Self {
        Self(shapes.into_iter().collect())
    }

    /// What is in effect on `index`, each setting looked up apart. [`EVERY_INDEX`] answers what
    /// holds for all.
    pub fn of(&self, index: &str) -> AnswerShape {
        let own = self.0.get(index).cloned().unwrap_or_default();
        match self.0.get(EVERY_INDEX) {
            Some(every) if index != EVERY_INDEX => own.or(every),
            _ => own,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shape(json: serde_json::Value) -> AnswerShape {
        serde_json::from_value(json).expect("a shape")
    }

    #[test]
    fn each_setting_is_looked_up_apart() {
        let shapes = AnswerShapes::new([
            (
                "*".to_string(),
                shape(
                    serde_json::json!({"limit": 5, "chars": 300, "hints": false, "note": "All."}),
                ),
            ),
            (
                "books".to_string(),
                shape(serde_json::json!({"fields": ["title"], "chars": 900, "note": ""})),
            ),
        ]);
        let books = shapes.of("books");
        assert_eq!(books.fields, Some(vec!["title".to_string()]));
        assert_eq!((books.limit, books.chars), (Some(5), Some(900)));
        assert_eq!((books.hints, books.note()), (Some(false), None));
        assert_eq!(shapes.of("other"), shapes.of(EVERY_INDEX));
        assert_eq!(shapes.of("other").note(), Some("All."));
        assert_eq!(AnswerShapes::default().of("books"), AnswerShape::default());
    }

    #[test]
    fn a_record_that_cannot_be_meant_is_refused() {
        for (name, record, said) in [
            ("*", r#"{"fields":["title"]}"#, "named index"),
            ("books", r#"{"fields":[]}"#, "names no field"),
            ("books", r#"{"fields":["a","a"]}"#, "'a' twice"),
            ("books", r#"{"fields":[" a"]}"#, "no field is called"),
            ("books", r#"{"limit":0}"#, "no hits"),
            ("books", r#"{"chars":0}"#, "empty every string"),
            ("books", r#"{"colour":1}"#, "colour"),
            ("no/such", r#"{"limit":1}"#, ""),
        ] {
            let refused = check_record(name, record).unwrap_err();
            assert!(refused.contains(said), "{name} {record}: {refused}");
        }
        let long = AnswerShape {
            note: Some("x".repeat(MAX_NOTE_BYTES + 1)),
            ..AnswerShape::default()
        };
        assert!(check_record("*", &long.to_record()).is_err());
        assert_eq!(check_record("*", r#"{"limit":5,"note":"n"}"#), Ok(vec![]));
    }

    #[test]
    fn a_shape_is_kept_as_it_was_and_one_that_sets_nothing_is_no_record() {
        assert_eq!(AnswerShape::default().to_record(), "");
        assert_eq!(AnswerShape::from_record(""), Ok(AnswerShape::default()));
        let books = shape(serde_json::json!({"fields": ["title"], "hints": true}));
        assert_eq!(books.to_record(), r#"{"fields":["title"],"hints":true}"#);
        assert_eq!(AnswerShape::from_record(&books.to_record()), Ok(books));
    }
}
