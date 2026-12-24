//! An operator's answer shapes ([`crate::answer_shapes`]) applied to a call: what it left out is
//! filled in, and the answer says what was.

use serde_json::Value as JsonValue;

use crate::answer_shapes::AnswerShape;
use crate::mcp::diagnostics::similar_field_names;
use crate::mcp::schema::{FieldInfo, extract_field_info, index_schema};
use crate::node::{DISCARDED_CLAUSES_FIELD, projected_field};
use crate::state::AppState;

/// The key an answer names the settings under that its call left out and a shape filled in.
pub(super) const DEFAULTS_APPLIED: &str = "defaults_applied";

/// `fields: ["*"]`: whole documents, from an index whose shape selects fields.
const EVERY_FIELD: &str = "*";

/// What one index of a search returns of each hit, and which of it was not asked for.
#[derive(Debug, Clone, Default)]
pub(super) struct Filled {
    pub(super) fields: Option<Vec<String>>,
    pub(super) chars: Option<usize>,
    /// The settings a shape filled in, by the name of the argument that would override each.
    pub(super) applied: Vec<&'static str>,
}

/// A call's `fields` and `chars` with what it leaves out taken from `shape`. A count returns no
/// hits, so nothing is filled in for one.
pub(super) fn fill(
    shape: &AnswerShape,
    fields: Option<Vec<String>>,
    chars: Option<usize>,
    count_only: bool,
) -> Filled {
    let whole = fields
        .as_ref()
        .is_some_and(|fields| fields.iter().any(|field| field == EVERY_FIELD));
    let mut filled = Filled {
        fields: fields.filter(|_| !whole),
        chars,
        applied: Vec::new(),
    };
    if count_only {
        return filled;
    }
    if filled.fields.is_none() && !whole && shape.fields.is_some() {
        filled.fields = shape.fields.clone();
        filled.applied.push("fields");
    }
    if chars.is_none() && shape.chars.is_some() {
        filled.chars = shape.chars;
        filled.applied.push("chars");
    }
    filled
}

impl Filled {
    /// Whether the fields filled in are ones no hit of `answer` carries, as when they were
    /// renamed since the shape was set: rows of nothing, where the call asked for hits. The
    /// caller then searches again after [`Self::whole_documents`].
    pub(super) fn selects_nothing_of(&self, answer: &JsonValue) -> bool {
        let Some(fields) = self
            .fields
            .as_ref()
            .filter(|_| self.applied.contains(&"fields"))
        else {
            return false;
        };
        answer
            .get("hits")
            .and_then(JsonValue::as_array)
            .is_some_and(|hits| {
                !hits.is_empty()
                    && !hits
                        .iter()
                        .any(|hit| fields.iter().any(|field| hit.get(field).is_some()))
            })
    }

    pub(super) fn whole_documents(&mut self) {
        self.fields = None;
        self.applied.retain(|name| *name != "fields");
    }

    /// Take out of `answer` the notes about fields filled in here that the index does not have.
    /// The operator named them, not the call, and heard of it when the shape was set; left in,
    /// they refuse a query that has nothing wrong with it. A field the call named keeps its note.
    pub(super) fn overlook_missing_fields(&self, answer: &mut JsonValue) {
        if !self.applied.contains(&"fields") {
            return;
        }
        let Some(answer) = answer.as_object_mut() else {
            return;
        };
        let Some(notes) = answer
            .get_mut(DISCARDED_CLAUSES_FIELD)
            .and_then(JsonValue::as_array_mut)
        else {
            return;
        };
        notes.retain(|note| note.as_str().and_then(projected_field).is_none());
        if notes.is_empty() {
            answer.remove(DISCARDED_CLAUSES_FIELD);
        }
    }
}

/// What the writer of `shape` should look at again: an index this node does not have, and
/// fields the index has none of or never returns. Not refused, because a shape may be written
/// before its index is, and because a schema changes after one is.
pub(crate) async fn shape_warnings(
    state: &AppState,
    index: &str,
    shape: &AnswerShape,
) -> Vec<String> {
    if index == crate::answer_shapes::EVERY_INDEX || *shape == AnswerShape::default() {
        return Vec::new();
    }
    let schema = index_schema(state, index).await;
    if schema.is_null() {
        return vec![format!(
            "there is no index '{index}'; the shape holds from when there is"
        )];
    }
    field_warnings(index, shape.fields.as_deref().unwrap_or_default(), &schema)
}

fn field_warnings(index: &str, fields: &[String], schema: &JsonValue) -> Vec<String> {
    let infos = extract_field_info(schema);
    let all: Vec<&FieldInfo> = infos.iter().collect();
    let is_ghost = |name: &str| {
        schema
            .get("fields")
            .and_then(JsonValue::as_array)
            .is_some_and(|declared| {
                declared.iter().any(|field| {
                    field.get("name").and_then(JsonValue::as_str) == Some(name)
                        && field.get("ghost").is_some()
                })
            })
    };
    fields
        .iter()
        // `_score` and the rest a hit gains are not the schema's.
        .filter(|name| !name.starts_with('_'))
        .filter_map(|name| {
            if is_ghost(name) {
                return Some(format!(
                    "'{name}' is a ghost field, which no hit carries: name its source"
                ));
            }
            if infos.iter().any(|info| info.name == *name) {
                return None;
            }
            let near = similar_field_names(name, &all);
            let near = if near.is_empty() {
                String::new()
            } else {
                format!(" (similar: {})", near.join(", "))
            };
            Some(format!(
                "index '{index}' has no field '{name}'{near}; it adds nothing to an answer"
            ))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn books() -> AnswerShape {
        serde_json::from_value(json!({"fields": ["title", "year"], "chars": 300})).unwrap()
    }

    fn names(fields: &[&str]) -> Option<Vec<String>> {
        Some(fields.iter().map(|field| field.to_string()).collect())
    }

    /// A field the shape names and the index lacks adds nothing to the answer, as setting it
    /// said; one the call names, or a clause of its query, is still reported.
    #[test]
    fn a_missing_field_is_overlooked_only_where_the_shape_named_it() {
        let missing = "'return year' names a field this index does not have, so the clause ...";
        let clause = "a value did not match its field's type";
        let after = |filled: &Filled, notes: JsonValue| {
            let mut answer = json!({"hits": [], DISCARDED_CLAUSES_FIELD: notes});
            filled.overlook_missing_fields(&mut answer);
            answer.get(DISCARDED_CLAUSES_FIELD).cloned()
        };
        let by_the_shape = fill(&books(), None, None, false);
        assert_eq!(after(&by_the_shape, json!([missing])), None);
        assert_eq!(
            after(&by_the_shape, json!([clause, missing])),
            Some(json!([clause]))
        );
        let by_the_call = fill(&books(), names(&["year"]), None, false);
        assert_eq!(
            after(&by_the_call, json!([missing])),
            Some(json!([missing]))
        );
    }

    #[test]
    fn a_shape_fills_in_what_the_call_left_out_and_nothing_else() {
        let left_out = fill(&books(), None, None, false);
        assert_eq!(left_out.fields, names(&["title", "year"]));
        assert_eq!(left_out.chars, Some(300));
        assert_eq!(left_out.applied, ["fields", "chars"]);

        let said = fill(&books(), names(&["body"]), Some(9), false);
        assert_eq!((said.fields, said.chars), (names(&["body"]), Some(9)));
        assert!(said.applied.is_empty());

        // Every field: whole documents, their strings still cut.
        let whole = fill(&books(), names(&["*"]), None, false);
        assert_eq!((whole.fields, whole.applied), (None, vec!["chars"]));

        assert!(fill(&books(), None, None, true).applied.is_empty());
        let unset = fill(&AnswerShape::default(), None, None, false);
        assert_eq!((unset.fields, unset.chars), (None, None));
        assert!(unset.applied.is_empty());
    }

    #[test]
    fn fields_no_hit_carries_are_given_up() {
        let mut filled = fill(&books(), None, None, false);
        assert!(!filled.selects_nothing_of(&json!({"hits": []})));
        assert!(!filled.selects_nothing_of(&json!({"hits": [{"id": 1}, {"year": 1}]})));
        let bare = json!({"hits": [{"_score": 1.0}]});
        assert!(filled.selects_nothing_of(&bare));
        // Only what the shape chose: a call's own fields are answered as asked.
        assert!(!fill(&books(), names(&["gone"]), None, false).selects_nothing_of(&bare));
        filled.whole_documents();
        assert_eq!((filled.fields, filled.applied), (None, vec!["chars"]));
    }

    #[test]
    fn a_field_an_answer_cannot_carry_is_named_to_the_operator() {
        let schema = json!({"name": "books", "fields": [
            {"name": "title", "type": "text", "indexed": true},
            {"name": "title_en", "type": "text", "indexed": true, "ghost": {"source": "title"}},
        ]});
        let warned = |field: &str| field_warnings("books", &[field.to_string()], &schema);
        assert!(warned("title").is_empty() && warned("_score").is_empty());
        assert!(warned("titel")[0].contains("title"));
        assert!(warned("title_en")[0].contains("ghost"));
    }
}
