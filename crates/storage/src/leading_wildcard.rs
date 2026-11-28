//! Leading wildcards answered from ghosts (ROADMAP Y4).
//!
//! `field:*suffix` and `field:*infix*` would walk a field's whole term dictionary, so tantivy's
//! grammar has no such query. What makes them cheap is a column built for them, and Y2 and Y3 let
//! an index declare one: a `reverse` ghost holds every value backwards, where a suffix is a
//! prefix, and a `trigram` ghost holds every three-character window, where a piece of a value is
//! a phrase. This pass finds such a ghost in the schema and writes the clause against it:
//!
//! - `name:*Reloader` → `name_rev:[redaoler TO redaoles}`, the reversed suffix analysed as the
//!   ghost's tokenizer reads its terms (`raw_fold` folds it), then a prefix range as `pre*` is;
//! - `name:*load*` → `name_sub:"load"`.
//!
//! Written on the ghost itself — `name_rev:*Reloader`, `name_sub:*load*` — a clause means the
//! same. A clause with no ghost to answer it is left as written, noted with the ghost to declare,
//! and dropped by the screen ([`crate::query`]), as every clause that cannot run as written is.
//!
//! It runs on the text before the prefix pass, so `validate_query` shows the rewrite in
//! `normalized_query`, and before a shard sees the query, so every shard runs the same clause.

use std::collections::HashSet;

use tantivy::Index;
use tantivy::schema::FieldType;

use crate::QueryPolicy;
use crate::ghost_fn::GhostFn;
use crate::query::{
    TRIGRAM, TRIGRAM_WIDTH, clause_value_len, prefix_upper_bound, rewrite_clauses, single_token,
};
use crate::schema::{FieldDef, IndexSchema, TantivyFieldType};

/// What the pass made of a query.
#[derive(Debug, Default)]
pub(crate) struct LeadingWildcards {
    /// The query, each clause a ghost answers written against it.
    pub(crate) text: String,
    /// One note per clause left as written.
    pub(crate) notes: Vec<String>,
    /// The clauses left as written, `(field, value)` as the grammar holds them: the screen drops
    /// each one, and the ignored-wildcard pass leaves them to the notes above.
    pub(crate) dropped: HashSet<(String, String)>,
}

/// The shape of a value opening with `*`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Wildcard<'a> {
    /// `*suffix`
    Suffix(&'a str),
    /// `*infix*`
    Infix(&'a str),
}

/// Read `value` as a leading wildcard: `*suffix` or `*infix*`, with an optional `^boost`.
///
/// `None` for anything else, left to the passes after this one: a value not opening with `*`, `*`
/// alone (a presence test), an inner `*` (`*a*b`), a quoted, grouped or bracketed value, an escape,
/// and a fuzzy `~`.
fn leading_wildcard(value: &str) -> Option<(Wildcard<'_>, &str)> {
    let (core, boost) = match value.find('^') {
        Some(at) => value.split_at(at),
        None => (value, ""),
    };
    let rest = core.strip_prefix('*')?;
    if rest.contains(['\\', '~', '"', '\'', '(', ')', '[', ']', '{', '}', ':']) {
        return None;
    }
    let shape = match rest.strip_suffix('*') {
        Some(infix) => Wildcard::Infix(infix),
        None => Wildcard::Suffix(rest),
    };
    let text = match shape {
        Wildcard::Suffix(text) | Wildcard::Infix(text) => text,
    };
    (!text.is_empty() && !text.contains('*')).then_some((shape, boost))
}

/// The tokenizer a built text or string column is analysed by.
fn built_tokenizer(index: &Index, name: &str) -> Option<String> {
    let schema = index.schema();
    let field = schema.get_field(name).ok()?;
    match schema.get_field_entry(field).field_type() {
        FieldType::Str(options) => Some(options.get_indexing_options()?.tokenizer().to_string()),
        _ => None,
    }
}

/// Whether `def` is a ghost that feeds every document with `source` and applies exactly
/// `functions` to its value.
fn ghost_of(def: &FieldDef, source: &str, functions: &[GhostFn]) -> bool {
    def.ghost.as_ref().is_some_and(|ghost| {
        ghost.source == source && ghost.when.is_none() && ghost.functions == functions
    })
}

/// Whether `def` is a column answering `shape` by itself: a reverse ghost for a suffix, a trigram
/// field for a piece of a value.
fn answers_itself(def: &FieldDef, shape: Wildcard<'_>) -> bool {
    match shape {
        Wildcard::Suffix(_) => def
            .ghost
            .as_ref()
            .is_some_and(|ghost| ghost.when.is_none() && ghost.functions == [GhostFn::Reverse]),
        Wildcard::Infix(_) => def.tokenizer.as_deref() == Some(TRIGRAM),
    }
}

/// The ghost of `field` that answers `shape`, built: a declared one the index has no column for
/// yet is named in `pending`.
///
/// Among several, one under the source's own tokenizer wins, then the first by name — so one query
/// always runs the same clause.
fn answering_ghost<'s>(
    schema: &'s IndexSchema,
    index: &Index,
    field: &str,
    shape: Wildcard<'_>,
    pending: &mut Option<&'s str>,
) -> Option<(&'s str, String)> {
    let source_tokenizer = schema.fields.get(field).map(|def| match def.field_type {
        TantivyFieldType::String => "raw",
        _ => def.tokenizer.as_deref().unwrap_or("default"),
    });
    let mut candidates: Vec<(&'s str, String)> = Vec::new();
    let mut names: Vec<&'s String> = schema.fields.keys().collect();
    names.sort_unstable();
    for name in names {
        let def = &schema.fields[name];
        let fits = match shape {
            Wildcard::Suffix(_) => ghost_of(def, field, &[GhostFn::Reverse]),
            Wildcard::Infix(_) => {
                ghost_of(def, field, &[]) && def.tokenizer.as_deref() == Some(TRIGRAM)
            }
        };
        if !fits || !def.indexed {
            continue;
        }
        match built_tokenizer(index, name) {
            Some(tokenizer) => candidates.push((name.as_str(), tokenizer)),
            None => {
                pending.get_or_insert(name.as_str());
            }
        }
    }
    let same = candidates
        .iter()
        .position(|(_, tokenizer)| Some(tokenizer.as_str()) == source_tokenizer);
    match same {
        Some(at) => Some(candidates.swap_remove(at)),
        None => candidates.into_iter().next(),
    }
}

/// `name` as a clause writes it: the characters the grammar reads in a field name escaped.
fn written_field(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for ch in name.chars() {
        if ch.is_whitespace() || "\\.:()[]{}\"'^~*".contains(ch) {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// The note for a clause no ghost answers: what it needs, and the declaration that gives it.
fn no_ghost_note(
    schema: &IndexSchema,
    field: &str,
    written: &str,
    shape: Wildcard<'_>,
    pending: Option<&str>,
) -> String {
    let what = match shape {
        Wildcard::Suffix(_) => "a leading wildcard is answered as a prefix of a reverse ghost",
        Wildcard::Infix(_) => "a value inside a field is answered as a phrase of a trigram ghost",
    };
    if let Some(ghost) = pending {
        return format!(
            "'{field}:{written}' was dropped: {what} of '{field}', and '{ghost}' has no column \
             until the index is rebuilt from its schema"
        );
    }
    // A ghost's source is a field of the document, so the declaration names the field a ghost
    // reads; the tokenizer keeps the source's unit, the whole value or each word.
    let def = schema.fields.get(field);
    let source = def
        .and_then(|def| def.ghost.as_ref())
        .map_or(field, |ghost| ghost.source.as_str());
    let whole_value = schema
        .fields
        .get(source)
        .is_some_and(|def| def.field_type == TantivyFieldType::String);
    let declaration = match shape {
        Wildcard::Suffix(_) => format!(
            "\"{source}_rev\": {{\"type\": \"text\", \"tokenizer\": \"{}\", \"ghost\": \
             {{\"source\": \"{source}\", \"fn\": \"reverse\"}}}}",
            if whole_value {
                "raw_fold"
            } else {
                "default_fold"
            }
        ),
        Wildcard::Infix(_) => format!(
            "\"{source}_sub\": {{\"type\": \"text\", \"tokenizer\": \"trigram\", \"ghost\": \
             {{\"source\": \"{source}\"}}}}"
        ),
    };
    format!(
        "'{field}:{written}' was dropped: {what} of '{field}', and the index declares none; \
         declare one, as {declaration}"
    )
}

/// What one clause comes to: the field and value it is written as, or a note for leaving it.
type Answer = Result<(String, String), String>;

/// Answer each `field:*suffix` and `field:*infix*` from a ghost of the field, or leave it written
/// with a note — see the module.
///
/// The node's `min_prefix_length` applies to a suffix as to a prefix, counted after the ghost's
/// analyzer, since the range walks its terms. A policy that expands no prefix at all — a delete
/// by query's — leaves every clause as written, for the delete to refuse: it matches whole values
/// only.
pub(crate) fn answer_leading_wildcards(
    query: &str,
    schema: &IndexSchema,
    index: &Index,
    policy: &QueryPolicy,
) -> LeadingWildcards {
    let mut notes: Vec<String> = Vec::new();
    let mut dropped: HashSet<(String, String)> = HashSet::new();
    if !query.contains('*') || policy.min_prefix_length == usize::MAX {
        return LeadingWildcards {
            text: query.to_string(),
            notes,
            dropped,
        };
    }
    let text = rewrite_clauses(query, |field, rest| {
        let end = clause_value_len(rest);
        let value = &rest[..end];
        let (shape, boost) = leading_wildcard(value)?;
        let def = schema.fields.get(field)?;
        if !matches!(
            def.field_type,
            TantivyFieldType::Text | TantivyFieldType::String
        ) {
            return None;
        }
        // A trigram field's other wildcards are its screen's to report.
        if def.tokenizer.as_deref() == Some(TRIGRAM) && matches!(shape, Wildcard::Suffix(_)) {
            return None;
        }
        let written = value.strip_suffix(boost).unwrap_or(value);
        match answer(schema, index, policy, field, def, written, shape) {
            Ok((target, clause)) => Some((Some(target), format!("{clause}{boost}"), end)),
            Err(note) => {
                if !notes.contains(&note) {
                    notes.push(note);
                }
                dropped.insert((field.to_string(), written.to_string()));
                None
            }
        }
    });
    LeadingWildcards {
        text,
        notes,
        dropped,
    }
}

/// One clause, `field:written`, answered from the column that holds what `shape` asks.
fn answer(
    schema: &IndexSchema,
    index: &Index,
    policy: &QueryPolicy,
    field: &str,
    def: &FieldDef,
    written: &str,
    shape: Wildcard<'_>,
) -> Answer {
    let mut pending = None;
    let target = match built_tokenizer(index, field) {
        Some(tokenizer) if answers_itself(def, shape) => Some((field, tokenizer)),
        _ => answering_ghost(schema, index, field, shape, &mut pending),
    };
    let Some((target, tokenizer)) = target else {
        return Err(no_ghost_note(schema, field, written, shape, pending));
    };
    let dropped = |why: String| Err(format!("'{field}:{written}' was dropped: {why}"));

    match shape {
        Wildcard::Infix(infix) => {
            if infix.chars().count() < TRIGRAM_WIDTH {
                return dropped(format!(
                    "a value inside a field is found through '{target}', which holds windows of \
                     three characters, and '{infix}' is shorter"
                ));
            }
            Ok((written_field(target), format!("\"{infix}\"")))
        }
        Wildcard::Suffix(suffix) => {
            let Some(mut analyzer) = index.tokenizers().get(&tokenizer) else {
                return dropped(format!(
                    "'{target}' has no tokenizer {tokenizer} on this node"
                ));
            };
            let reversed = GhostFn::Reverse
                .apply(suffix)
                .map(|reversed| reversed.into_owned())
                .unwrap_or_default();
            let Some(lower) = single_token(&mut analyzer, &reversed) else {
                return dropped(format!(
                    "'{target}' reads '{suffix}' as other than one term under its tokenizer \
                     {tokenizer}, and a suffix is answered as a prefix of one; write the last \
                     word alone"
                ));
            };
            let min = policy.min_prefix_length;
            if min > 0 && lower.chars().count() < min {
                let unit = if min == 1 { "character" } else { "characters" };
                return dropped(format!(
                    "this node expands a suffix of at least {min} {unit}; lengthen it"
                ));
            }
            let usable = |bound: &str| {
                !bound.contains(|ch: char| ch.is_whitespace() || "\"[]{}()\\".contains(ch))
            };
            match prefix_upper_bound(&lower, &mut analyzer) {
                Some(upper) if usable(&lower) && usable(&upper) => {
                    Ok((written_field(target), format!("[{lower} TO {upper}}}")))
                }
                _ => dropped(format!(
                    "'{suffix}' could not be written as a range on '{target}'"
                )),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_leading_wildcard_is_read_from_its_value() {
        assert_eq!(
            leading_wildcard("*Reloader"),
            Some((Wildcard::Suffix("Reloader"), ""))
        );
        assert_eq!(
            leading_wildcard("*load*^2"),
            Some((Wildcard::Infix("load"), "^2"))
        );
        assert_eq!(
            leading_wildcard("*.rs"),
            Some((Wildcard::Suffix(".rs"), ""))
        );
        for not_one in [
            "*", "**", "*a*b", "a*", "*a\\*", "\"*a\"", "*a~1", "*a:b", "",
        ] {
            assert_eq!(leading_wildcard(not_one), None, "{not_one}");
        }
    }

    #[test]
    fn a_field_name_is_written_with_its_escapes() {
        assert_eq!(written_field("name_rev"), "name_rev");
        assert_eq!(written_field("k8s.node rev"), "k8s\\.node\\ rev");
    }
}
