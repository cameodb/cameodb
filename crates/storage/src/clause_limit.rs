//! How many clauses a query holds, against the node's limit (`[search] max_query_clauses`).
//!
//! While a query runs, tantivy keeps some 2 KB for each value it looks for, in each field and segment
//! it looks in, whether or not the value is there. A request may be 128 MB, so without a limit one
//! query of a megabyte took gigabytes, and a key that may only read could use up a node's memory.
//!
//! A clause is one value as the caller wrote it: a word, a phrase, a range, a regex. A group is none,
//! since what it costs is what stands in it. A set, `field: IN [a b c]`, is one however long, because it
//! runs as one walk over the field's terms — but not at a path of a json field or on a trigram field,
//! where it is built as a clause for each element ([`crate::query_build`], [`crate::query`]'s screen).

use tantivy::schema::{FieldEntry, FieldType, Schema};

use crate::StoreError;
use crate::lexer::{Leaf, Lexer, Operand, Piece};
use crate::query::{field_name, holds_trigrams};

/// Refuse `query` when it holds more clauses than `limit`; `0` is no limit.
///
/// Read from the text as the caller wrote it, before a pass rewrites it or the grammar builds a tree of
/// it.
pub(crate) fn check_clauses(query: &str, columns: &Schema, limit: usize) -> Result<(), StoreError> {
    refuse_past(Lexer::new(query), query, columns, limit, 1)
}

/// [`check_clauses`] on the text the grammar is about to read, as it reads it.
///
/// Text that is no query can be cut one way by the passes and another by the grammar, `\` before a line
/// break in front of a field's name for one, and what counted as a phrase is then a clause for each of
/// its words. By now a bare `pre*` is a range on each of the `default_fields`, so this many times the
/// limit may stand here: what as many bare words cost.
pub(crate) fn check_rewritten_clauses(
    text: &str,
    columns: &Schema,
    limit: usize,
    default_fields: usize,
) -> Result<(), StoreError> {
    let lexer = Lexer::as_the_grammar(text);
    refuse_past(lexer, text, columns, limit, default_fields.max(1))
}

/// Refuse `query` when `lexer` reads more than `times` the `limit` in it.
fn refuse_past(
    lexer: Lexer<'_>,
    query: &str,
    columns: &Schema,
    limit: usize,
    times: usize,
) -> Result<(), StoreError> {
    let most = limit.saturating_mul(times);
    // A clause is a character at least, with a space or a quote between two, which spares an ordinary
    // query the count.
    if limit == 0 || query.len().div_ceil(2) <= most {
        return Ok(());
    }
    let clauses = clauses(lexer, query, columns);
    if clauses <= most {
        return Ok(());
    }
    Err(StoreError::QueryParser(
        tantivy::query::QueryParserError::SyntaxError(format!(
            "query holds {clauses} clauses, past this node's limit of {limit} ([search] \
             max_query_clauses); each word, phrase, range and regex is one, and so is a set of any \
             length, `field: IN [a b c]`, except at a path of a json field and on a trigram field, \
             where each of its values is one"
        )),
    ))
}

fn clauses(lexer: Lexer<'_>, query: &str, columns: &Schema) -> usize {
    lexer
        .filter_map(|piece| match piece {
            Piece::Operand(operand) if operand.leaf != Leaf::Group => Some(operand),
            _ => None,
        })
        .map(|operand| values(query, &operand, columns))
        .sum()
}

/// The values an operand is built as; none where the grammar reads nothing.
fn values(query: &str, operand: &Operand, columns: &Schema) -> usize {
    let value = &query[operand.value.clone()];
    if value.is_empty() {
        return 0;
    }
    // Of all that is not a word, only a set starts with a letter.
    let set = operand.leaf == Leaf::Text && value.starts_with("IN");
    let field = operand.field.clone().filter(|_| set);
    match field.map(|written| field_name(&query[written])) {
        Some(field) if splits_sets(&field, columns) => Lexer::verbatim(value).len().max(1),
        _ => 1,
    }
}

/// Whether a set on `field` is built as a clause for each element.
fn splits_sets(field: &str, columns: &Schema) -> bool {
    if let Ok(column) = columns.get_field(field) {
        return holds_trigrams(columns.get_field_entry(column));
    }
    let holds_path = |entry: &FieldEntry| {
        matches!(entry.field_type(), FieldType::JsonObject(_))
            && field
                .strip_prefix(entry.name())
                .is_some_and(|path| path.starts_with('.'))
    };
    columns.fields().any(|(_, entry)| holds_path(entry))
}

#[cfg(test)]
mod tests {
    use tantivy::schema::{STRING, TEXT, TextFieldIndexing, TextOptions};

    use super::*;
    use crate::query::TRIGRAM;

    fn columns() -> Schema {
        let mut schema = Schema::builder();
        schema.add_text_field("title", TEXT);
        schema.add_text_field("k8s.node", STRING);
        schema.add_json_field("cells", TEXT);
        schema.add_json_field("k8s", TEXT);
        let windows = TextFieldIndexing::default().set_tokenizer(TRIGRAM);
        let windows = TextOptions::default().set_indexing_options(windows);
        schema.add_text_field("code", windows);
        schema.build()
    }

    #[test]
    fn a_clause_is_a_value_as_the_caller_wrote_it() {
        for (query, expected) in [
            ("", 0),
            ("a", 1),
            ("+a -b AND NOT c^2", 3),
            (
                "title:\"a b c\"~2 title:[a TO b] title:>=c title:/a b/ pre*",
                5,
            ),
            // A group is what stands in it.
            ("(((a))) title:(b OR (c d)) () ()", 4),
            // A set is one, on a field of its own and on all of a json one.
            ("title: IN [a \"b c\" d]", 1),
            ("title:(IN [a b] OR c)", 2),
            ("cells: IN [a b]", 1),
            ("k8s\\.node: IN [a b]", 1),
            // And its elements where it is built from them.
            ("cells.unit: IN [a \"b c\" d]", 3),
            ("cells.unit:(IN [a b] OR c)", 3),
            ("k8s.pod: IN [a b]", 2),
            ("code: IN [abcd efgh]", 2),
            ("cells.unit: IN []", 1),
        ] {
            let counted = clauses(Lexer::new(query), query, &columns());
            assert_eq!(counted, expected, "{query}");
        }
    }

    #[test]
    fn a_query_at_the_limit_runs_and_one_past_it_is_refused() {
        let words = |count: usize| vec!["w"; count].join(" ");
        assert!(check_clauses(&words(5), &columns(), 5).is_ok());
        let refusal = check_clauses(&words(6), &columns(), 5)
            .unwrap_err()
            .to_string();
        assert!(refusal.contains("holds 6 clauses"), "{refusal}");
        assert!(refusal.contains("max_query_clauses"), "{refusal}");
        assert!(check_clauses(&words(100_000), &columns(), 0).is_ok());
    }

    /// A bare prefix written out for three default fields is still one clause of the caller's; text
    /// that only the grammar reads as many clauses is not.
    #[test]
    fn the_rewritten_text_is_held_to_the_limit_per_default_field() {
        let columns = columns();
        let prefix = "(a:[p TO q} OR b:[p TO q} OR c:[p TO q})";
        assert!(check_rewritten_clauses(&[prefix; 5].join(" "), &columns, 5, 3).is_ok());
        assert!(check_rewritten_clauses(&[prefix; 6].join(" "), &columns, 5, 3).is_err());

        let words = "\\\nf:\"a b c d e f g h\"";
        assert!(check_clauses(words, &columns, 5).is_ok());
        assert!(check_rewritten_clauses(words, &columns, 5, 1).is_err());
        assert!(check_rewritten_clauses(words, &columns, 0, 1).is_ok());
    }
}
