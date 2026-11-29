//! Regular expressions over a field's terms (ROADMAP Y5).
//!
//! `field:/pattern/` runs a regex as an automaton over the term dictionary, which tantivy's
//! parser has behind `allow_regexes()`. What a match means depends on the field's analyzer: a
//! `string` field, or `raw`, holds whole values and a term is a value; `code_ident` holds
//! identifiers; any other text field holds analysed terms, lowercased. A term regex is anchored at
//! both ends, as in Lucene — `/load/` matches the term `load`, not `reloader`.
//!
//! Two things are decided here, ahead of the parser:
//!
//! - **Where a regex ends.** A regex literal ends where its clause ends: its closing slash is
//!   followed by whitespace, a `)` or the end of the query. In `f:/electronics/phones` the closing
//!   slash is followed by more value, so the clause is not a regex but a path-shaped value, and it
//!   is dropped with a note asking for quotes, as it always was. The grammar's lenient parse reads
//!   it as a regex *and* a stray term, so the value is taken out of the text before it parses.
//! - **What a pattern may cost.** A pattern longer than [`MAX_PATTERN_CHARS`], or one whose
//!   automaton passes the size tantivy's regex builder bounds, is refused as a whole query.

use std::collections::HashSet;

use tantivy::query_grammar::{UserInputAst, UserInputLeaf, parse_query_lenient};

use crate::StoreError;
use crate::query::rewrite_clauses;
use crate::schema::{IndexSchema, TantivyFieldType};

/// Longest pattern, in characters, a term regex may be.
pub(crate) const MAX_PATTERN_CHARS: usize = 1024;

/// What the pass made of a query.
#[derive(Debug, Default)]
pub(crate) struct PathValues {
    /// The query, each path-shaped value read as a regex replaced by a placeholder word.
    pub(crate) text: String,
    /// One note per value replaced.
    pub(crate) notes: Vec<String>,
    /// `(field, placeholder)` of each value replaced: the screen drops the clause.
    pub(crate) dropped: HashSet<(String, String)>,
    /// `(placeholder, written)`, to put the value back when the query is shown.
    pub(crate) written: Vec<(String, String)>,
}

/// Where the regex `rest` opens with ends, as the grammar reads one: `Some(bytes)` through its
/// closing slash, `None` when `rest` is not a regex literal. A `\/` is a slash inside the pattern,
/// and the pattern holds at least one character.
fn regex_len(rest: &str) -> Option<usize> {
    let body = rest.strip_prefix('/')?;
    let mut chars = body.char_indices().peekable();
    let mut elements = 0usize;
    while let Some((at, ch)) = chars.next() {
        match ch {
            '\\' if matches!(chars.peek(), Some((_, '/'))) => {
                chars.next();
                elements += 1;
            }
            '/' if elements > 0 => return Some(1 + at + 1),
            '/' => return None,
            _ => elements += 1,
        }
    }
    None
}

/// Find each value that opens with `/` and is not a regex literal: its closing slash is followed
/// by more value, or it has none.
pub(crate) fn separate_path_values(query: &str, schema: &IndexSchema) -> PathValues {
    let mut out = PathValues::default();
    if !query.contains('/') {
        out.text = query.to_string();
        return out;
    }
    let mut next = 0usize;
    let text = rewrite_clauses(query, |field, rest| {
        if !rest.starts_with('/') {
            return None;
        }
        // A facet is a path, `cat:/electronics/phones`, and has its own rewrite.
        if schema
            .fields
            .get(field)
            .is_some_and(|def| def.field_type == TantivyFieldType::Facet)
        {
            return None;
        }
        let end = match regex_len(rest) {
            Some(end) => {
                let after = &rest[end..];
                if after.is_empty() || after.starts_with(|c: char| c.is_whitespace() || c == ')') {
                    return None;
                }
                end + after
                    .find(|c: char| c.is_whitespace() || c == ')')
                    .unwrap_or(after.len())
            }
            None => rest
                .find(|c: char| c.is_whitespace() || c == ')')
                .unwrap_or(rest.len()),
        };
        let value = &rest[..end];
        next += 1;
        let placeholder = format!("pathvalue{next}");
        out.notes.push(format!(
            "`{field}:{value}` opens with `/` but is not a regex — a regex ends where its clause \
             does, `{field}:/pattern/`, so the clause was dropped; quote a path stored as text, \
             `{field}:\"{value}\"`"
        ));
        out.dropped.insert((field.to_string(), placeholder.clone()));
        out.written.push((placeholder.clone(), value.to_string()));
        Some((None, placeholder, end))
    });
    out.text = text;
    out
}

/// Refuse a query holding a pattern past the cap: too long, or compiled into more than tantivy's
/// regex builder allows. A pattern that is merely invalid is left to the parser, which drops its
/// clause and reports why, as for any clause it cannot run.
pub(crate) fn check_patterns(text: &str) -> Result<(), StoreError> {
    if !text.contains('/') {
        return Ok(());
    }
    let (ast, _) = parse_query_lenient(text);
    let mut refusal = None;
    visit(&ast, &mut |pattern| {
        if refusal.is_some() {
            return;
        }
        let length = pattern.chars().count();
        if length > MAX_PATTERN_CHARS {
            refusal = Some(format!(
                "a regex of {length} characters is past the limit of {MAX_PATTERN_CHARS}"
            ));
        } else if let Err(error) = tantivy_fst::Regex::new(pattern)
            // The error type is not public; its variants for a pattern that compiles too big
            // are the two this names, the rest being syntax the parser reports.
            && {
                let kind = format!("{error:?}");
                kind.starts_with("CompiledTooBig") || kind.starts_with("TooManyStates")
            }
        {
            refusal = Some(
                "a regex is too large: its automaton passes the size a search may build; write \
                 a shorter pattern or fewer alternatives and repetitions"
                    .to_string(),
            );
        }
    });
    match refusal {
        Some(message) => Err(StoreError::QueryParser(
            tantivy::query::QueryParserError::SyntaxError(message),
        )),
        None => Ok(()),
    }
}

fn visit(ast: &UserInputAst, found: &mut impl FnMut(&str)) {
    match ast {
        UserInputAst::Clause(clauses) => {
            clauses.iter().for_each(|(_, clause)| visit(clause, found))
        }
        UserInputAst::Boost(inner, _) => visit(inner, found),
        UserInputAst::Leaf(leaf) => {
            if let UserInputLeaf::Regex { pattern, .. } = leaf.as_ref() {
                found(pattern);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_regex_ends_at_its_clause() {
        assert_eq!(regex_len("/a+/"), Some(4));
        assert_eq!(regex_len("/a+/ x"), Some(4));
        assert_eq!(regex_len("/a\\/b/"), Some(6));
        assert_eq!(regex_len("/a+"), None);
        assert_eq!(regex_len("//"), None);
        assert_eq!(regex_len("x/"), None);
    }

    #[test]
    fn a_path_shaped_value_is_not_a_regex() {
        let pass =
            separate_path_values("f:/electronics/phones AND g:/a+/", &IndexSchema::default());
        assert_eq!(pass.text, "f:pathvalue1 AND g:/a+/");
        assert_eq!(
            pass.written,
            [("pathvalue1".into(), "/electronics/phones".into())]
        );
        assert_eq!(pass.notes.len(), 1);
        let pass = separate_path_values("(f:/usr/bin)", &IndexSchema::default());
        assert_eq!(pass.text, "(f:pathvalue1)");
        let pass = separate_path_values("f:/a+/ OR (f:/b/)", &IndexSchema::default());
        assert_eq!(pass.text, "f:/a+/ OR (f:/b/)");
    }
}
