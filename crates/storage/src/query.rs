//! Query machinery: normalization, field scanning, parser preparation and
//! discarded-clause reporting. Pure functions over `IndexSchema` — nothing here
//! touches the store.
use crate::*;
use std::borrow::Cow;
use std::collections::HashSet;

use chrono::{SecondsFormat, TimeZone, Utc};
use tantivy::Index;
use tantivy::query_grammar::{LenientError, UserInputAst};
use tantivy::schema::Field;

use crate::clause_limit::{check_clauses, check_rewritten_clauses};
use crate::lexer::{Leaf, Lexer, Piece};
use crate::nesting::{check_depth, check_rewritten_depth, is_foreign_space, parse_lenient};
use crate::query_build::{alternatives, complete_exclusions, excludes_only};

/// Write the space between a query's clauses, names and values as the grammar reads it. Text of the
/// caller's own, a phrase or a pattern, keeps what it holds.
///
/// - **A tab, a line break and any other whitespace become a space.** The grammar has the space alone
///   where a query is laid out over lines: it reads `rust⏎title:go` as one field name with a line
///   break in it, and `AND` or `NOT` before a line break as a word to search for. Between a set's
///   elements it knows whitespace from ASCII alone.
/// - **The space after a set's `[` goes.** Behind one the grammar reads the first element as a word,
///   so `IN [ "New York" ]` asked for `"New` and `York"`.
pub(crate) fn lay_out(query: &str) -> Cow<'_, str> {
    let in_place = |c: char| c == ' ' || !c.is_whitespace();
    if query.chars().all(in_place) && !query.contains("[ ") {
        return Cow::Borrowed(query);
    }
    // The lexer steps over ASCII space. As many of it as another character has bytes keep every
    // offset what it is in the query.
    let ascii: String = query
        .chars()
        .flat_map(|c| {
            let (c, times) = match is_foreign_space(c) {
                true => (' ', c.len_utf8()),
                false => (c, 1),
            };
            std::iter::repeat_n(c, times)
        })
        .collect();

    let mut out = String::with_capacity(query.len());
    let between = |out: &mut String, text: &str| {
        let opens_set = || {
            let before = text.trim_end().strip_suffix('[')?;
            before.trim_end().ends_with("IN").then_some(())
        };
        let text = opens_set().map_or(text, |()| text.trim_end());
        out.extend(
            text.chars()
                .map(|c| if c.is_whitespace() { ' ' } else { c }),
        );
    };
    let mut written = 0;
    for own in Lexer::verbatim(&ascii) {
        // Behind a `\`, one of those characters counts by its first byte, and is the caller's whole.
        let end = query.ceil_char_boundary(own.end);
        let start = query.ceil_char_boundary(own.start).max(written);
        if start < end {
            between(&mut out, &query[written..start]);
            out.push_str(&query[start..end]);
            written = end;
        }
    }
    between(&mut out, &query[written..]);
    Cow::Owned(out)
}

/// Convert a date literal into RFC3339 Z string using the same rules as indexing.
/// Returns None if the literal cannot be parsed as a date.
pub(crate) fn normalize_date_literal(lit: &str) -> Option<String> {
    if lit == "*" {
        return None;
    }

    // Strip surrounding quotes (e.g. ""2026.07.01"" -> "2026.07.01")
    let stripped = lit.trim_matches(['"', '\'']);
    let (_, _, clamped) = parse_date_str_to_tantivy(stripped)?;
    let dt = Utc.timestamp_opt(clamped, 0).single()?;
    Some(dt.to_rfc3339_opts(SecondsFormat::Secs, true))
}

/// Rewrite the value of every clause whose field `rewrite` claims.
///
/// Clauses are found by [`Lexer`], so a name is a clause's only where the grammar reads one: at the
/// start of a clause, never inside a phrase, a range or a set, and never as the tail of a longer
/// name — `update:2024` is not a clause of a field named `date`. A value in a `field:( ... )` is that
/// field's. `rewrite` is given the field's name and the clause's value, and answers what to write for
/// the value, or `None` to leave the clause as written. Everything else, a boost included, is copied
/// as it was.
fn rewrite_clause_values(
    query: &str,
    mut rewrite: impl FnMut(&str, &str) -> Option<String>,
) -> String {
    rewrite_clauses(query, |name, value| {
        rewrite(name, value).map(|value| (None, value))
    })
}

/// [`rewrite_clause_values`], where a rewrite may also put the clause on another field: it
/// answers the field name to write, already escaped, or `None` to keep the name as written.
pub(crate) fn rewrite_clauses(
    query: &str,
    mut rewrite: impl FnMut(&str, &str) -> Option<(Option<String>, String)>,
) -> String {
    let mut out = String::with_capacity(query.len());
    let mut cursor = 0;
    for piece in Lexer::new(query) {
        let Piece::Operand(operand) = piece else {
            continue;
        };
        let (Some(asked), true) = (operand.field, operand.leaf != Leaf::Group) else {
            continue;
        };
        let value = operand.value;
        if let Some((field, replacement)) =
            rewrite(&field_name(&query[asked]), &query[value.clone()])
        {
            match field {
                Some(field) => {
                    let start = operand.name.map_or(value.start, |name| name.start);
                    out.push_str(&query[cursor..start]);
                    out.push_str(&field);
                    out.push(':');
                }
                None => out.push_str(&query[cursor..value.start]),
            }
            out.push_str(&replacement);
            cursor = value.end;
        }
    }
    out.push_str(&query[cursor..]);
    out
}

/// The field a name as written stands for. Escapes are the query's, not the field's: `k8s\.node`
/// names the field `k8s.node`.
pub(crate) fn field_name(written: &str) -> Cow<'_, str> {
    if written.contains('\\') {
        Cow::Owned(written.replace('\\', ""))
    } else {
        Cow::Borrowed(written)
    }
}

/// A date range value — `[a TO b]`, `{a TO b}` or a mixed pair — with both bounds in RFC3339.
/// The delimiters are kept, since they carry the inclusive and exclusive meaning.
fn date_range_value(value: &str) -> Option<String> {
    let open = value.chars().next().filter(|ch| matches!(ch, '[' | '{'))?;
    let close = value.chars().last().filter(|ch| matches!(ch, ']' | '}'))?;
    let (lower, upper) = value[1..value.len() - 1].split_once(" TO ")?;
    let bound = |literal: &str| {
        let literal = literal.trim();
        normalize_date_literal(literal).unwrap_or_else(|| literal.to_string())
    };
    Some(format!("{open}{} TO {}{close}", bound(lower), bound(upper)))
}

/// A date set value — `IN [a b c]` — with every element in RFC3339.
fn date_set_value(value: &str) -> Option<String> {
    let set = value.strip_prefix("IN")?.trim_start();
    if !set.starts_with('[') || !set.ends_with(']') {
        return None;
    }
    // Quoted, as a bare literal is: RFC3339 carries colons the grammar would read as a field.
    let normalized: Vec<String> = Lexer::verbatim(value)
        .into_iter()
        .map(
            |element| match normalize_date_literal(&value[element.clone()]) {
                Some(norm) => format!("\"{norm}\""),
                None => value[element].to_string(),
            },
        )
        .collect();
    Some(format!("IN [{}]", normalized.join(" ")))
}

/// A date comparison value — `>v`, `<v`, `>=v`, `<=v` — as the range it is, with `v` in RFC3339.
/// `None` where `v` is no date.
///
/// A range because its bounds may hold the colons of RFC3339 anywhere a clause may stand: in a
/// `field:( … )` the grammar reads the `>2024-06-15T11` of `>2024-06-15T11:00:00Z` as a field name.
fn date_comparison_value(value: &str) -> Option<String> {
    let (operator, literal) = [">=", "<=", ">", "<"]
        .iter()
        .find_map(|op| value.strip_prefix(op).map(|rest| (*op, rest.trim_start())))?;
    let bound = normalize_date_literal(literal)?;
    Some(match operator {
        ">" => format!("{{{bound} TO *}}"),
        ">=" => format!("[{bound} TO *}}"),
        "<" => format!("{{* TO {bound}}}"),
        _ => format!("{{* TO {bound}]"),
    })
}

/// A single date literal, in RFC3339 and quoted — RFC3339 contains colons, and the grammar would
/// otherwise read `2024-06-15T00` as a field name. `None` for the shapes the range, set and
/// comparison readers own, and for a literal that is not a date.
fn date_literal_value(value: &str) -> Option<String> {
    if value.is_empty() || value.starts_with(['[', '{', '<', '>']) {
        return None;
    }
    normalize_date_literal(value).map(|norm| format!("\"{norm}\""))
}

/// Normalize a query the way a search does, and build the parser a search would use.
///
/// Shared by the search path, the count-only path and validation, so that what validation
/// reports is what a search would actually do. A validator that built its parser differently —
/// a different default field set, a different normalization — would be worse than none: it would
/// disagree with the search it exists to predict.
///
/// Refuses a query nested past [`MAX_QUERY_DEPTH`](crate::nesting::MAX_QUERY_DEPTH), or of more
/// clauses than the node runs ([`QueryPolicy::max_query_clauses`]), before any pass parses it.
pub(crate) fn prepare_query_parser(
    tantivy_index: &Index,
    fields: &SchemaFields,
    schema: &IndexSchema,
    query: &str,
    // `StorageConfig::query`; see `normalize_prefix_query`.
    policy: &QueryPolicy,
) -> Result<PreparedQuery, StoreError> {
    // First, so that no later pass, and above all the grammar, meets a space it cannot step over.
    let query = lay_out(query);
    let query = query.as_ref();

    check_depth(query)?;

    // Shadow names first, so every later rewriter — and the parser — sees only fields the
    // Tantivy schema actually carries.
    let query = rewrite_shadow_fields(query, schema);

    let tantivy_schema = tantivy_index.schema();
    check_clauses(&query, &tantivy_schema, policy.max_query_clauses)?;

    // A leading wildcard onto the ghost that answers it (ROADMAP Y4), before any pass reads the
    // clause as the source's. The text is what the query names from here on, which is what its
    // unresolvable fields are read from: a source that is not indexed is answered by its ghost.
    let wildcards =
        crate::leading_wildcard::answer_leading_wildcards(&query, schema, tantivy_index, policy);
    let query = wildcards.text;

    // A value opening with `/` that is not a regex literal (ROADMAP Y5), taken out before the
    // grammar reads it as a regex and a stray term; then the patterns that are regexes, capped.
    let paths = crate::term_regex::separate_path_values(&query, schema);
    let query = paths.text;
    crate::term_regex::check_patterns(&query)?;
    let mut wildcards_dropped = wildcards.dropped;
    wildcards_dropped.extend(paths.dropped);

    // Only text, string and JSON fields are default search fields, so an unqualified term is never
    // attempted against a numeric or date field — which the parser reports as a type error
    // rather than as a non-match. Computed first, because an unqualified prefix is expanded
    // across exactly these fields and must not disagree with where an unqualified term goes.
    let candidates = fields
        .indexed_fields
        .iter()
        .filter(|(name, field)| {
            matches!(
                tantivy_schema.get_field_entry(**field).field_type(),
                tantivy::schema::FieldType::Str(_) | tantivy::schema::FieldType::JsonObject(_)
            ) && !schema.kept_from_default_search(name)
        })
        .map(|(name, _)| name.clone());
    // Capped by the node and ordered by the index's declared list, if it has one — the one
    // definition the listing also reports, so what a caller is told a bare term searches is what
    // it does search.
    let candidates: Vec<String> = candidates.collect();
    let available = match schema.default_fields.as_deref() {
        Some(declared) => declared.iter().filter(|n| candidates.contains(n)).count(),
        None => candidates.len(),
    };
    let (selected, truncated) = select_default_fields(
        candidates,
        schema.default_fields.as_deref(),
        policy.max_default_fields,
    );
    // Reported only when it made a difference to *this* query. The grammar is consulted only
    // then, so an index under the cap pays nothing for the check.
    let narrowed = (truncated && has_unqualified_clause(&query)).then(|| NarrowedDefaultFields {
        searched: selected.clone(),
        available,
        declared: schema.default_fields.is_some(),
    });
    let default_query_fields: Vec<Field> = selected
        .iter()
        .filter_map(|name| fields.indexed_fields.get(name).copied())
        .collect();

    // Normalize date literals against the schema so naive inputs match indexed Date fields,
    // then facets, then rewrite single-term prefixes into ranges.
    let noted: HashSet<(Option<String>, String)> = wildcards_dropped
        .iter()
        .map(|(field, value)| (Some(field.clone()), value.clone()))
        .collect();
    let (normalized_query, prefix_notes) = normalize_prefix_query(
        &normalize_facet_query(&normalize_date_query(&query, schema), schema),
        tantivy_index,
        policy,
        &default_query_fields,
        noted,
    );
    let mut notes = wildcards.notes;
    notes.extend(paths.notes);
    notes.extend(prefix_notes);

    // Last, so every pass above has seen the ranges it rewrites — a date range's quoted bounds
    // are already bare by now — and only what the grammar cannot carry is held.
    let (text, held) = hold_quoted_ranges(&normalized_query);
    check_rewritten_depth(&text)?;
    check_rewritten_clauses(
        &text,
        &tantivy_schema,
        policy.max_query_clauses,
        default_query_fields.len(),
    )?;
    // The json fields, by what a clause can ask of them — see [`screen_clauses`]. Paths are the
    // schema's word, since a json column is built alike with them or without; whether a path can
    // take a range is the built column's, which has a fast column or does not.
    let mut json_fields: HashMap<String, JsonMode> = HashMap::new();
    for (name, field) in &fields.indexed_fields {
        let tantivy::schema::FieldType::JsonObject(options) =
            tantivy_schema.get_field_entry(*field).field_type()
        else {
            continue;
        };
        let paths = schema
            .fields
            .get(name)
            .is_some_and(crate::schema::FieldDef::indexes_paths);
        let mode = match (paths, options.is_fast()) {
            (false, _) => JsonMode::Text,
            (true, false) => JsonMode::Paths,
            (true, true) => JsonMode::PathsWithRanges,
        };
        json_fields.insert(name.clone(), mode);
    }
    // The ip fields, which a bare address also searches and which take CIDR — see
    // [`screen_clauses`]. Sorted, so every shard expands a bare address the same way.
    let mut ip_fields: Vec<String> = fields
        .indexed_fields
        .iter()
        .filter(|(_, field)| {
            matches!(
                tantivy_schema.get_field_entry(**field).field_type(),
                tantivy::schema::FieldType::IpAddr(_)
            )
        })
        .map(|(name, _)| name.clone())
        .collect();
    ip_fields.sort();
    // The trigram fields, whose clauses are substrings — see [`screen_trigram_leaf`].
    let trigram_fields: Vec<String> = fields
        .indexed_fields
        .iter()
        .filter(|(_, field)| holds_trigrams(tantivy_schema.get_field_entry(**field)))
        .map(|(name, _)| name.clone())
        .collect();
    let mut parser = tantivy::query::QueryParser::for_index(tantivy_index, default_query_fields);
    // `field:/pattern/` over a field's terms; what the grammar and the screen leave of it.
    parser.allow_regexes();
    Ok(PreparedQuery {
        named: query,
        text,
        notes,
        parser,
        tantivy_schema,
        narrowed,
        held,
        json_fields,
        ip_fields,
        trigram_fields,
        dropped_wildcards: wildcards_dropped,
        path_values: paths.written,
        default_fields: selected,
    })
}

/// A query ready to run: the normalized text, what normalizing it noted, and the parser.
pub(crate) struct PreparedQuery {
    /// The query naming the fields it runs on: shadow names resolved, and each leading wildcard
    /// on the ghost that answers it. What a field the query names is checked against — see
    /// [`describe_discarded_all`].
    pub(crate) named: String,
    /// The query as normalized, with each range clause holding a quoted bound replaced by a
    /// placeholder — see [`hold_quoted_ranges`]. [`PreparedQuery::shown`] is it as written.
    text: String,
    /// What the normalization passes noted, reported as discarded clauses.
    pub(crate) notes: Vec<String>,
    parser: tantivy::query::QueryParser,
    tantivy_schema: tantivy::schema::Schema,
    pub(crate) narrowed: Option<NarrowedDefaultFields>,
    held: Vec<HeldRange>,
    /// The json fields, by what a clause can ask of them — see [`screen_clauses`].
    json_fields: HashMap<String, JsonMode>,
    /// The ip fields, by name — see [`screen_clauses`].
    ip_fields: Vec<String>,
    /// The trigram fields, by name — see [`screen_clauses`].
    trigram_fields: Vec<String>,
    /// The leading wildcards no ghost answered, `(field, value)`, already noted — see
    /// [`crate::leading_wildcard`].
    dropped_wildcards: HashSet<(String, String)>,
    /// `(placeholder, written)` for each path-shaped value taken out of the text — see
    /// [`crate::term_regex`].
    path_values: Vec<(String, String)>,
    /// The fields a clause naming none searches, as the parser was given them.
    pub(crate) default_fields: Vec<String>,
}

impl PreparedQuery {
    /// Read the query leniently, so one bad clause does not fail the whole of it, and note what
    /// was lost. Each clause runs whole or not at all: see [`crate::query_build`].
    fn read(&self, schema: &IndexSchema) -> ReadQuery {
        let (ast, grammar_errors) = self.tree();
        let syntax_errors: Vec<String> = grammar_errors
            .iter()
            .filter(|error| !is_recovered_ambiguity(&error.message))
            .map(|error| format!("{} at position {}", error.message, error.pos))
            .collect();
        let exclusions = syntax_errors.is_empty() && excludes_only(&ast);
        let (mut notes, mut errors) = (Vec::new(), Vec::new());
        let ast = self.screen(ast, &mut notes);
        let built = crate::query_build::build(
            &self.parser,
            &self.tantivy_schema,
            ast,
            exclusions,
            &mut errors,
            &mut notes,
        );
        let mut discarded = describe_discarded_all(&errors, &self.named, schema);
        discarded.extend(self.notes.iter().cloned());
        discarded.extend(notes);
        let lost = !discarded.is_empty() || !syntax_errors.is_empty();
        ReadQuery {
            // Nothing to run is an answer only to a query that asks for nothing.
            emptied: built.is_none() && lost,
            query: built.unwrap_or_else(|| Box::new(tantivy::query::EmptyQuery)),
            syntax_errors,
            discarded,
        }
    }

    /// [`read`](Self::read) for a validation, which reports what was lost and runs nothing.
    pub(crate) fn read_to_report(&self, schema: &IndexSchema) -> ReadQuery {
        let mut read = self.read(schema);
        read.syntax_errors = listed(read.syntax_errors);
        read.discarded = listed(read.discarded);
        read
    }

    /// [`read`](Self::read) for a query about to run: a syntax error is one more clause lost, and
    /// what was lost goes to the log.
    pub(crate) fn read_to_run(&self, index: &str, schema: &IndexSchema) -> ReadQuery {
        let mut read = self.read(schema);
        let syntax = read
            .syntax_errors
            .drain(..)
            .map(|error| describe_discarded(&tantivy::query::QueryParserError::SyntaxError(error)));
        read.discarded.splice(0..0, syntax);
        read.discarded = listed(read.discarded);
        // A dropped clause does not move the result set one way: it widens a conjunction, narrows
        // a disjunction, and empties a query that had nothing else to run. Only the last is
        // knowable from here, and it is the one worth separating: the zero an emptied query
        // reports is not a negative answer, it is no answer at all.
        if !read.discarded.is_empty() {
            tracing::warn!(
                index = %index,
                query = %self.shown(),
                discarded = ?read.discarded,
                emptied = read.emptied,
                "The query lost clauses; what it answers is not the query as written"
            );
        }
        read
    }

    /// The query as the parser builds it: the grammar's tree, held ranges put back, exclusions
    /// complete and every leaf screened. What a delete by query is checked on, and what the fetch
    /// phase reads to find which elements of an array a hit matched — see [`crate::matched`].
    pub(crate) fn screened_ast(&self) -> UserInputAst {
        self.screen(self.tree().0, &mut Vec::new())
    }

    fn tree(&self) -> (UserInputAst, Vec<LenientError>) {
        let (ast, errors) = parse_lenient(&self.text);
        (complete_exclusions(restore_ranges(ast, &self.held)), errors)
    }

    fn screen(&self, ast: UserInputAst, notes: &mut Vec<String>) -> UserInputAst {
        let fields = ScreenFields {
            columns: &self.tantivy_schema,
            json: &self.json_fields,
            ip: &self.ip_fields,
            trigram: &self.trigram_fields,
            dropped_wildcards: &self.dropped_wildcards,
        };
        screen_clauses(ast, &fields, notes)
    }

    /// The normalized query as it reads, held ranges written back.
    pub(crate) fn shown(&self) -> String {
        let held = self
            .held
            .iter()
            .enumerate()
            .map(|(at, range)| (held_name(at), range.written.as_str()));
        let paths = self
            .path_values
            .iter()
            .map(|(name, written)| (name.clone(), written.as_str()));
        put_back(&put_back(&self.text, held), paths)
    }
}

/// A query read and ready to run, with what reading it found: where a page, a count, the metrics,
/// a delete and a validation all start, so none of them answers another query than the others.
pub(crate) struct ReadQuery {
    /// Finds nothing when the query is [`emptied`](Self::emptied).
    pub(crate) query: Box<dyn tantivy::query::Query>,
    /// What of the text the grammar could not read.
    pub(crate) syntax_errors: Vec<String>,
    /// Every clause dropped, and every note on what was made of the rest.
    pub(crate) discarded: Vec<String>,
    /// Nothing the query asked to match was left to run.
    pub(crate) emptied: bool,
}

/// `text` with each stand-in's own text in its place. They stand in `text` in the order given.
fn put_back<'a>(text: &str, stand_ins: impl Iterator<Item = (String, &'a str)>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    for (name, written) in stand_ins {
        if let Some((before, after)) = rest.split_once(&name) {
            out.push_str(before);
            out.push_str(written);
            rest = after;
        }
    }
    out + rest
}

/// The term standing in the place of the held range `at`, under the clause's own field.
fn held_name(at: usize) -> String {
    format!("{HELD_RANGE}{at}")
}

const HELD_RANGE: &str = "cameoheldrange";

/// A range clause taken out of the query text because a bound of it is quoted.
#[derive(Debug, Clone, PartialEq, Eq)]
struct HeldRange {
    /// The range as the query wrote it, after the field's colon.
    written: String,
    lower: tantivy::query_grammar::UserInputBound,
    upper: tantivy::query_grammar::UserInputBound,
}

/// Take each range clause with a quoted bound out of `query`, leaving a placeholder term under
/// its field.
///
/// The grammar reads a range bound as a bare word: a quote is part of it, and a space ends it.
/// So `label:["Film & Animation" TO G]` cannot be written in the text at all, and
/// `label:>"S"` compares against the three characters `"S"` — on an untokenized field that
/// silently matched every value or none. The bound is a plain string once parsed, though, so the
/// range is held here and put back into the parsed query ([`PreparedQuery::parse`]).
fn hold_quoted_ranges(query: &str) -> (String, Vec<HeldRange>) {
    if !query.contains('"') {
        return (query.to_string(), Vec::new());
    }
    let mut held = Vec::new();
    let mut out = String::with_capacity(query.len());
    let mut copied = 0usize;
    for piece in Lexer::new(query) {
        let Piece::Operand(operand) = piece else {
            continue;
        };
        let value = operand.value;
        if operand.field.is_none() {
            continue;
        }
        let Some((lower, upper, _)) = quoted_range_at(&query[value.clone()]) else {
            continue;
        };
        out.push_str(&query[copied..value.start]);
        out.push_str(&held_name(held.len()));
        copied = value.end;
        held.push(HeldRange {
            written: query[value].to_string(),
            lower,
            upper,
        });
    }
    out.push_str(&query[copied..]);
    (out, held)
}

/// The range opening `text` — `[a TO b]`, `{a TO b}` or the mixed pairs, or `>a`, `>=a`, `<a`,
/// `<=a` — with its byte length, when a bound of it is quoted. A bare `*` is unbounded.
pub(crate) fn quoted_range_at(
    text: &str,
) -> Option<(
    tantivy::query_grammar::UserInputBound,
    tantivy::query_grammar::UserInputBound,
    usize,
)> {
    use tantivy::query_grammar::UserInputBound as Bound;
    let mut quoted = false;
    let mut bound = |rest: &str| -> Option<(Option<String>, usize)> {
        let (value, len, was_quoted) = range_bound(rest)?;
        quoted |= was_quoted;
        Some(((was_quoted || value != "*").then_some(value), len))
    };
    let (lower, upper, len) = if let Some(open) = text.strip_prefix(['[', '{']) {
        let inclusive_lower = text.starts_with('[');
        let skip = open.len() - open.trim_start().len();
        let (lower, lower_len) = bound(&open[skip..])?;
        let mut at = 1 + skip + lower_len;
        let rest = &text[at..];
        let gap = rest.len() - rest.trim_start().len();
        let rest = rest.trim_start().strip_prefix("TO")?;
        if !rest.starts_with(char::is_whitespace) {
            return None;
        }
        at += gap + 2;
        let rest = &text[at..];
        let gap = rest.len() - rest.trim_start().len();
        at += gap;
        let (upper, upper_len) = bound(&text[at..])?;
        at += upper_len;
        let rest = &text[at..];
        let gap = rest.len() - rest.trim_start().len();
        at += gap;
        let close = text[at..]
            .chars()
            .next()
            .filter(|c| matches!(c, ']' | '}'))?;
        at += 1;
        let lower = match lower {
            None => Bound::Unbounded,
            Some(v) if inclusive_lower => Bound::Inclusive(v),
            Some(v) => Bound::Exclusive(v),
        };
        let upper = match upper {
            None => Bound::Unbounded,
            Some(v) if close == ']' => Bound::Inclusive(v),
            Some(v) => Bound::Exclusive(v),
        };
        (lower, upper, at)
    } else {
        let (op, rest) = [">=", "<=", ">", "<"]
            .iter()
            .find_map(|op| text.strip_prefix(op).map(|rest| (*op, rest)))?;
        let gap = rest.len() - rest.trim_start().len();
        let (value, value_len) = bound(&rest[gap..])?;
        let value = value?;
        let len = op.len() + gap + value_len;
        match op {
            ">=" => (Bound::Inclusive(value), Bound::Unbounded, len),
            ">" => (Bound::Exclusive(value), Bound::Unbounded, len),
            "<=" => (Bound::Unbounded, Bound::Inclusive(value), len),
            _ => (Bound::Unbounded, Bound::Exclusive(value), len),
        }
    };
    quoted.then_some((lower, upper, len))
}

/// One range bound at the start of `text`: its value, its byte length, and whether it was
/// quoted. A quoted bound ends at its unescaped closing quote, escapes removed; a bare one ends
/// where the grammar's would, at whitespace or a bracket.
fn range_bound(text: &str) -> Option<(String, usize, bool)> {
    if let Some(inner) = text.strip_prefix('"') {
        let mut value = String::new();
        let mut chars = inner.char_indices();
        while let Some((at, ch)) = chars.next() {
            match ch {
                '\\' => value.push(chars.next()?.1),
                '"' => return Some((value, 1 + at + 1, true)),
                _ => value.push(ch),
            }
        }
        return None;
    }
    let len = text
        .find(|c: char| c.is_whitespace() || matches!(c, '[' | ']' | '{' | '}' | '"' | '(' | ')'))
        .unwrap_or(text.len());
    (len > 0).then(|| (text[..len].to_string(), len, false))
}

/// Put each held range back where its placeholder parsed: a term under the clause's field.
fn restore_ranges(
    ast: tantivy::query_grammar::UserInputAst,
    held: &[HeldRange],
) -> tantivy::query_grammar::UserInputAst {
    use tantivy::query_grammar::{UserInputAst, UserInputLeaf};
    match ast {
        UserInputAst::Clause(clauses) => UserInputAst::Clause(
            clauses
                .into_iter()
                .map(|(occur, clause)| (occur, restore_ranges(clause, held)))
                .collect(),
        ),
        UserInputAst::Boost(inner, boost) => {
            UserInputAst::Boost(Box::new(restore_ranges(*inner, held)), boost)
        }
        UserInputAst::Leaf(leaf) => match *leaf {
            UserInputLeaf::Literal(literal) => {
                let at = literal.phrase.strip_prefix(HELD_RANGE);
                match at.and_then(|at| held.get(at.parse::<usize>().ok()?)) {
                    Some(range) => UserInputAst::Leaf(Box::new(UserInputLeaf::Range {
                        field: literal.field_name,
                        lower: range.lower.clone(),
                        upper: range.upper.clone(),
                    })),
                    None => UserInputAst::Leaf(Box::new(UserInputLeaf::Literal(literal))),
                }
            }
            other => UserInputAst::Leaf(Box::new(other)),
        },
    }
}

/// The clauses tantivy would drop without a word, match nothing with, or fail on once a shard
/// runs them, each dropped here with a note saying so.
///
/// * `field:[* TO *]` — both bounds open. The parser discards the leaf as useless and reports
///   nothing, so in a conjunction the query silently widened, and alone it matched nothing with
///   nothing to say why. It reads as a presence test, and is noted as one.
/// * A range or comparison on a json field that has no fast column to run it from: on the field
///   itself always, and on a path inside it unless the field is `fast`. The parser accepts it and
///   the shard refuses to build it, so the whole search failed.
/// * Any clause on a path inside a json field written as text alone (`paths` off, or a schema from
///   before paths were indexed): no path holds a term there, so the clause parsed, ran, and matched
///   nothing, the zero reading as an answer. See [`JsonMode`].
///
/// Either way the clause goes the way every dropped clause does: reported, and a query with
/// nothing else left is refused as emptied rather than answered with a zero.
///
/// Ip fields are rewritten here too, into what the caller meant — see [`screen_ip_leaf`].
fn screen_clauses(
    ast: tantivy::query_grammar::UserInputAst,
    fields: &ScreenFields<'_>,
    notes: &mut Vec<String>,
) -> tantivy::query_grammar::UserInputAst {
    screen_clause(ast, fields, notes)
        .unwrap_or_else(|| tantivy::query_grammar::UserInputAst::Clause(Vec::new()))
}

/// The fields [`screen_clauses`] treats apart from the rest.
struct ScreenFields<'a> {
    columns: &'a tantivy::schema::Schema,
    json: &'a HashMap<String, JsonMode>,
    ip: &'a [String],
    trigram: &'a [String],
    /// Leaves taken out without a word: their notes were written when they were left as written.
    dropped_wildcards: &'a HashSet<(String, String)>,
}

/// The tokenizer whose fields hold three-character windows rather than words — see
/// [`screen_trigram_leaf`].
pub(crate) const TRIGRAM: &str = "trigram";

/// Whether a column is of the [`TRIGRAM`] tokenizer.
pub(crate) fn holds_trigrams(column: &tantivy::schema::FieldEntry) -> bool {
    match column.field_type() {
        tantivy::schema::FieldType::Str(options) => options
            .get_indexing_options()
            .is_some_and(|indexing| indexing.tokenizer() == TRIGRAM),
        _ => false,
    }
}

/// Characters in a trigram: a value shorter has none, and finds nothing.
pub(crate) const TRIGRAM_WIDTH: usize = 3;

/// What a json field can be asked, which is decided by how it was built.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum JsonMode {
    /// The words of the value at the root and nothing else: no path holds a term.
    Text,
    /// Each leaf under its path as well, by type: a value at a path matches, a range does not —
    /// tantivy runs a range at a json path only from its fast column, and this field has none.
    Paths,
    /// Paths, and a fast column per path, so ranges and comparisons at a path run too.
    PathsWithRanges,
}

/// [`screen_clauses`] on one node of the query: `None` when nothing of it is left to run.
///
/// A dropped leaf is taken out rather than handed on for the parser to discard. Handed on, a
/// conjunction whose every clause went was left to the parser's own emptiness check, which reads
/// what remains as "only excluding terms" and reports that as one more dropped clause — its
/// bookkeeping, not anything the query asked. Taken out, an emptied group is an empty clause,
/// which the parser builds as the empty query without a word.
fn screen_clause(
    ast: tantivy::query_grammar::UserInputAst,
    fields: &ScreenFields<'_>,
    notes: &mut Vec<String>,
) -> Option<tantivy::query_grammar::UserInputAst> {
    use tantivy::query_grammar::{UserInputAst, UserInputLeaf};
    match ast {
        UserInputAst::Clause(clauses) => {
            let kept: Vec<_> = clauses
                .into_iter()
                .filter_map(|(occur, clause)| {
                    screen_clause(clause, fields, notes).map(|clause| (occur, clause))
                })
                .collect();
            (!kept.is_empty()).then_some(UserInputAst::Clause(kept))
        }
        UserInputAst::Boost(inner, boost) => screen_clause(*inner, fields, notes)
            .map(|inner| UserInputAst::Boost(Box::new(inner), boost)),
        UserInputAst::Leaf(leaf) => {
            if let UserInputLeaf::Literal(literal) = leaf.as_ref()
                && let Some(field) = literal.field_name.as_deref()
                && fields
                    .dropped_wildcards
                    .contains(&(field.replace('\\', ""), literal.phrase.clone()))
            {
                return None;
            }
            if let UserInputLeaf::Regex { field, pattern } = leaf.as_ref() {
                match field.as_deref() {
                    None => notes.push(format!(
                        "the regex `/{pattern}/` names no field, so the clause was dropped; \
                             a regex runs over one field's terms, `field:/{pattern}/`"
                    )),
                    Some(name) if fields.trigram.iter().any(|t| t == name) => notes.push(format!(
                        "a trigram field holds windows of three characters, so a regex on \
                             `{name}` could match one window only; the clause was dropped"
                    )),
                    // A wide Unicode class built as written costs hundreds of milliseconds.
                    Some(_) => {
                        let widened = crate::term_regex::widen_classes(pattern);
                        return Some(match widened {
                            std::borrow::Cow::Borrowed(_) => UserInputAst::Leaf(leaf),
                            std::borrow::Cow::Owned(pattern) => {
                                UserInputAst::Leaf(Box::new(UserInputLeaf::Regex {
                                    field: field.clone(),
                                    pattern,
                                }))
                            }
                        });
                    }
                }
                return None;
            }
            let note = match leaf.as_ref() {
                UserInputLeaf::Literal(literal) => literal
                    .field_name
                    .as_deref()
                    .and_then(|field| json_path_note(field, fields)),
                UserInputLeaf::Set {
                    field: Some(field), ..
                } => json_path_note(field, fields),
                UserInputLeaf::Range {
                    field: Some(field),
                    lower,
                    upper,
                } => json_path_note(field, fields)
                    .or_else(|| range_note(field, lower, upper, fields)),
                _ => None,
            };
            match note {
                Some(note) => {
                    notes.push(note);
                    None
                }
                None => match screen_trigram_leaf(*leaf, fields.trigram, notes) {
                    Ok(screened) => screened,
                    Err(leaf) => screen_ip_leaf(leaf, fields.ip, notes),
                },
            }
        }
    }
}

/// A trigram field's clauses, as a substring search means them; `Err` hands back a leaf on any
/// other field untouched, and `Ok(None)` is a leaf dropped and noted.
///
/// A trigram field holds every three-character window of its text, so a value of three
/// characters or more is found as the phrase of its windows (ROADMAP Y2). What else a clause
/// can say there:
///
/// * A value of one or two characters has no window, and would match nothing without a word: it
///   is dropped and noted.
/// * A `*`, or a range, compares windows rather than text, and means nothing a substring does not
///   already: dropped and noted. The prefix rewrites leave a trigram field alone for this.
/// * A set, `field:IN [a b]`, is each value as a substring, ORed. Tantivy's own set takes one
///   term per value, which a value of four characters or more is not.
fn screen_trigram_leaf(
    leaf: tantivy::query_grammar::UserInputLeaf,
    trigram_fields: &[String],
    notes: &mut Vec<String>,
) -> Result<Option<tantivy::query_grammar::UserInputAst>, tantivy::query_grammar::UserInputLeaf> {
    use tantivy::query_grammar::{UserInputAst, UserInputLeaf};
    let is_trigram = |field: &Option<String>| {
        field
            .as_deref()
            .is_some_and(|field| trigram_fields.iter().any(|name| name == field))
    };
    let short = |field: &str, value: &str| {
        format!(
            "`{field}:{value}` is shorter than three characters, and a trigram field holds only \
             windows of three, so the clause was dropped; search a longer piece of the text, or \
             a field holding whole words"
        )
    };
    match leaf {
        UserInputLeaf::Literal(literal) if is_trigram(&literal.field_name) => {
            let field = literal.field_name.as_deref().unwrap_or_default();
            if literal.prefix || literal.phrase.contains('*') {
                let text = literal.phrase.replace('*', "");
                notes.push(format!(
                    "a trigram field finds a value anywhere in its text, so the wildcard in \
                         `{field}:{}{}` was dropped with its clause; write `{field}:\"{text}\"`",
                    literal.phrase,
                    if literal.prefix { "*" } else { "" },
                ));
                return Ok(None);
            }
            if literal.phrase.chars().count() < TRIGRAM_WIDTH {
                notes.push(short(field, &literal.phrase));
                return Ok(None);
            }
            Ok(Some(UserInputAst::Leaf(Box::new(UserInputLeaf::Literal(
                literal,
            )))))
        }
        UserInputLeaf::Set { field, elements } if is_trigram(&field) => {
            let name = field.as_deref().unwrap_or_default();
            let (long, too_short): (Vec<String>, Vec<String>) = elements
                .into_iter()
                .partition(|value| value.chars().count() >= TRIGRAM_WIDTH);
            for value in &too_short {
                notes.push(short(name, value));
            }
            Ok((!long.is_empty()).then(|| UserInputAst::Clause(alternatives(field, long))))
        }
        UserInputLeaf::Range { field, .. } if is_trigram(&field) => {
            let field = field.unwrap_or_default();
            notes.push(format!(
                "a trigram field holds three-character windows of its text, not values to \
                     compare, so the range on `{field}` was dropped; match a piece of the text \
                     instead, `{field}:\"...\"`"
            ));
            Ok(None)
        }
        other => Err(other),
    }
}

/// The most notes listed about one query, the grammar's own among them. Every few characters of one
/// can cost it a clause, and the notes are merged across shards and nodes and all sent to the caller.
const MAX_NOTES: usize = 100;

/// `notes` as they are listed: each said once, in order, and those past [`MAX_NOTES`] counted.
fn listed(notes: Vec<String>) -> Vec<String> {
    let mut said = HashSet::new();
    let first = notes.iter().map(|note| said.insert(note.as_str()));
    let first: Vec<bool> = first.collect();
    let kept = notes.into_iter().zip(first);
    let mut kept: Vec<String> = kept
        .filter_map(|(note, first)| first.then_some(note))
        .collect();
    if kept.len() > MAX_NOTES {
        let more = kept.len() - MAX_NOTES;
        kept.truncate(MAX_NOTES);
        kept.push(format!("{more} more notes on this query are not listed"));
    }
    kept
}

/// An ip field's clauses, as the caller meant them. `None` when the leaf is dropped.
///
/// * A bare term that is an address or a CIDR block also searches every ip field. Ip fields are
///   never default fields — a bare term that is not an address would fail against each — so a
///   pasted `8.8.8.8` reached only the text fields, and missed the field that holds it.
/// * CIDR on an ip field, `src:10.0.0.0/8`, is its range, `src:[10.0.0.0 TO 10.255.255.255]`:
///   exact, for IPv4 and IPv6. The parser had refused it as a malformed address.
/// * A prefix on an ip field, `src:10.1.*`, has no address to match; it is dropped and noted with
///   the CIDR block it stands for where there is one.
/// * A range open at one end, with an IPv4 bound, stays among IPv4 addresses. An ip field holds
///   every address as IPv6, IPv4 inside `::ffff:0:0/96`, so `src:>10.1.2.3` matched every IPv6
///   address above that block, and `src:<10.0.0.0` every one below it, `::1` included.
fn screen_ip_leaf(
    leaf: tantivy::query_grammar::UserInputLeaf,
    ip_fields: &[String],
    notes: &mut Vec<String>,
) -> Option<tantivy::query_grammar::UserInputAst> {
    use tantivy::query_grammar::{Occur, UserInputAst, UserInputBound, UserInputLeaf};
    let is_ip = |field: &str| ip_fields.iter().any(|name| name == field);
    let leaf_ast = |leaf: UserInputLeaf| Some(UserInputAst::Leaf(Box::new(leaf)));
    match leaf {
        UserInputLeaf::Literal(literal) if literal.slop == 0 => {
            match literal.field_name.as_deref() {
                Some(field) if is_ip(field) => {
                    // The grammar leaves an unquoted wildcard in the phrase (`10.1.*`), and sets
                    // `prefix` only for a quoted one.
                    if literal.prefix || literal.phrase.ends_with('*') {
                        let prefix = literal.phrase.trim_end_matches('*');
                        notes.push(ip_prefix_note(field, prefix));
                        return None;
                    }
                    match cidr_range(&literal.phrase) {
                        Some((low, high)) => leaf_ast(UserInputLeaf::Range {
                            field: Some(field.to_string()),
                            lower: UserInputBound::Inclusive(low),
                            upper: UserInputBound::Inclusive(high),
                        }),
                        None => leaf_ast(UserInputLeaf::Literal(literal)),
                    }
                }
                None if !literal.prefix && !ip_fields.is_empty() => {
                    let phrase = literal.phrase.trim();
                    let block = cidr_range(phrase);
                    if block.is_none() && phrase.parse::<std::net::IpAddr>().is_err() {
                        return leaf_ast(UserInputLeaf::Literal(literal));
                    }
                    let mut either = vec![(
                        Some(Occur::Should),
                        UserInputAst::Leaf(Box::new(UserInputLeaf::Literal(literal.clone()))),
                    )];
                    for field in ip_fields {
                        let clause = match &block {
                            Some((low, high)) => UserInputLeaf::Range {
                                field: Some(field.clone()),
                                lower: UserInputBound::Inclusive(low.clone()),
                                upper: UserInputBound::Inclusive(high.clone()),
                            },
                            None => {
                                UserInputLeaf::Literal(tantivy::query_grammar::UserInputLiteral {
                                    field_name: Some(field.clone()),
                                    phrase: phrase.to_string(),
                                    ..literal.clone()
                                })
                            }
                        };
                        either.push((Some(Occur::Should), UserInputAst::Leaf(Box::new(clause))));
                    }
                    Some(UserInputAst::Clause(either))
                }
                _ => leaf_ast(UserInputLeaf::Literal(literal)),
            }
        }
        UserInputLeaf::Range {
            field: Some(field),
            lower,
            upper,
        } if is_ip(&field) => {
            let v4 = |bound: &UserInputBound| match bound {
                UserInputBound::Inclusive(value) | UserInputBound::Exclusive(value) => {
                    value.trim().parse::<std::net::Ipv4Addr>().is_ok()
                }
                UserInputBound::Unbounded => false,
            };
            let (lower, upper) = match (lower, upper) {
                (UserInputBound::Unbounded, upper) if v4(&upper) => {
                    (UserInputBound::Inclusive("0.0.0.0".to_string()), upper)
                }
                (lower, UserInputBound::Unbounded) if v4(&lower) => (
                    lower,
                    UserInputBound::Inclusive("255.255.255.255".to_string()),
                ),
                // Below the first address, and above the last, there is none. Tantivy steps over an
                // exclusive bound without a look at the end, and came out at the other.
                (_, UserInputBound::Exclusive(end)) if is_address(&end, "::") => (
                    UserInputBound::Inclusive("::1".to_string()),
                    UserInputBound::Inclusive("::".to_string()),
                ),
                (UserInputBound::Exclusive(end), _) if is_address(&end, LAST_ADDRESS) => (
                    UserInputBound::Inclusive("::1".to_string()),
                    UserInputBound::Inclusive("::".to_string()),
                ),
                bounds => bounds,
            };
            leaf_ast(UserInputLeaf::Range {
                field: Some(field),
                lower,
                upper,
            })
        }
        other => leaf_ast(other),
    }
}

const LAST_ADDRESS: &str = "ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff";

fn is_address(text: &str, address: &str) -> bool {
    let read = |text: &str| text.trim().parse::<std::net::Ipv6Addr>().ok();
    read(text).is_some_and(|written| Some(written) == read(address))
}

/// The first and last address of a CIDR block, `10.0.0.0/8` or `2001:db8::/32`, written as
/// addresses. `None` for anything else. Host bits set below the prefix are ignored, as routers do:
/// `10.1.2.3/8` is `10.0.0.0/8`.
pub(crate) fn cidr_range(text: &str) -> Option<(String, String)> {
    let (address, bits) = text.trim().split_once('/')?;
    let bits: u32 = bits.parse().ok()?;
    match address.parse::<std::net::IpAddr>().ok()? {
        std::net::IpAddr::V4(address) if bits <= 32 => {
            let mask = u32::MAX.checked_shl(32 - bits).unwrap_or(0);
            let low = u32::from(address) & mask;
            Some((
                std::net::Ipv4Addr::from(low).to_string(),
                std::net::Ipv4Addr::from(low | !mask).to_string(),
            ))
        }
        std::net::IpAddr::V6(address) if bits <= 128 => {
            let mask = u128::MAX.checked_shl(128 - bits).unwrap_or(0);
            let low = u128::from(address) & mask;
            Some((
                std::net::Ipv6Addr::from(low).to_string(),
                std::net::Ipv6Addr::from(low | !mask).to_string(),
            ))
        }
        _ => None,
    }
}

/// Note for a prefix on an ip field, naming the block it stands for when it reads as one.
fn ip_prefix_note(field: &str, prefix: &str) -> String {
    let octets: Vec<&str> = prefix.trim_end_matches('.').split('.').collect();
    let block =
        (1..=3).contains(&octets.len()) && octets.iter().all(|octet| octet.parse::<u8>().is_ok());
    let instead = if block {
        let mut address = octets.clone();
        address.resize(4, "0");
        format!("`{field}:{}/{}`", address.join("."), octets.len() * 8)
    } else {
        format!("a CIDR block, `{field}:10.1.0.0/16`, or a range")
    };
    format!(
        "an ip field matches whole addresses, so the prefix `{field}:{prefix}*` was dropped; use \
         {instead} instead"
    )
}

/// The json field `field` is a path inside, with its mode: `cells.unit` in `cells`, unless the
/// schema declares a `cells.unit` of its own.
fn json_root<'a>(field: &str, fields: &ScreenFields<'a>) -> Option<(&'a str, JsonMode)> {
    if fields.columns.get_field(field).is_ok() {
        return None;
    }
    fields.json.iter().find_map(|(name, mode)| {
        field
            .strip_prefix(name.as_str())
            .is_some_and(|path| path.starts_with('.'))
            .then_some((name.as_str(), *mode))
    })
}

/// When `field` is a path inside a json field that indexes no paths, why no clause on it can
/// match. A json field with paths takes a value at a path.
fn json_path_note(field: &str, fields: &ScreenFields<'_>) -> Option<String> {
    match json_root(field, fields)? {
        (name, JsonMode::Text) => Some(format!(
            "`{field}` is a path inside the json field `{name}`, which is indexed as the words \
             of its value, not by path; the clause was dropped. Match a value on the field \
             itself, `{name}:value`, or declare the field with `paths: true` and load it again"
        )),
        _ => None,
    }
}

/// Why a range clause on `field` cannot run, when it cannot — see [`screen_clauses`].
fn range_note(
    field: &str,
    lower: &tantivy::query_grammar::UserInputBound,
    upper: &tantivy::query_grammar::UserInputBound,
    fields: &ScreenFields<'_>,
) -> Option<String> {
    use tantivy::query_grammar::UserInputBound;
    let open = |bound: &UserInputBound| matches!(bound, UserInputBound::Unbounded);
    // Quoted, it was meant as the character. The parser takes it for an open end all the same.
    let star = |bound: &UserInputBound| !open(bound) && bound.term_str() == "*";
    if star(lower) || star(upper) {
        return Some(format!(
            "a bound of the range on `{field}` is `*`, which reads as an open end in quotes too; the \
             clause was dropped. Bound it by another value"
        ));
    }
    if open(lower) && open(upper) {
        return Some(format!(
            "`{field}:[* TO *]` is a field-presence test, which is not supported; the clause was \
             dropped. Bound the range on one side, from a value no document is below — \
             `year:[0 TO *]`, `tag:[\"\" TO *]` — or match an explicit value"
        ));
    }
    if let Some(mode) = fields.json.get(field) {
        // The root holds the words of the whole value: nothing to compare.
        return Some(match mode {
            JsonMode::Text => format!(
                "`{field}` is a json field, which takes no range or comparison; the clause was \
                 dropped. Match a value instead, `{field}:value`"
            ),
            _ => format!(
                "`{field}` is a json field, whose whole value has nothing to compare; the clause \
                 was dropped. Range on a path inside it, `{field}.key:[a TO b]`"
            ),
        });
    }
    match json_root(field, fields)? {
        (name, JsonMode::Paths) => Some(format!(
            "`{field}` is a path inside the json field `{name}`, which has no fast column, and a \
             range at a path runs only from one; the clause was dropped. Match a value at the \
             path, or declare `{name}` with `fast: true` and load it again"
        )),
        _ => None,
    }
}

/// Whether any clause of `query` names no field, and so goes to the default fields.
///
/// Read from tantivy's own parse, so a group's field, a quoted phrase and a range are seen as the
/// parser sees them: `title:(a b)` is qualified throughout, `"a b"` and `[a TO b]` with no field
/// are not.
fn has_unqualified_clause(query: &str) -> bool {
    use tantivy::query_grammar::{UserInputAst, UserInputLeaf};

    fn walk(ast: &UserInputAst) -> bool {
        match ast {
            UserInputAst::Clause(clauses) => clauses.iter().any(|(_, child)| walk(child)),
            UserInputAst::Boost(child, _) => walk(child),
            UserInputAst::Leaf(leaf) => match leaf.as_ref() {
                UserInputLeaf::Literal(literal) => literal.field_name.is_none(),
                UserInputLeaf::Range { field, .. } | UserInputLeaf::Set { field, .. } => {
                    field.is_none()
                }
                _ => false,
            },
        }
    }

    walk(&parse_lenient(query).0)
}

/// Whether the grammar resolved this ambiguity and read the clause anyway.
///
/// It reads `field:value` whose value contains a colon as a field name first, then re-reads it as
/// a term. It reports that as an error but the clause still runs, so nothing was lost.
fn is_recovered_ambiguity(message: &str) -> bool {
    message.contains("parsed possible invalid field as term")
}

/// Note for a field the schema does not have.
///
/// Shared with [`unresolvable_fields`] so that when both the parser and the schema check see the
/// same field, the two notes are one string and collapse in [`describe_discarded_all`].
pub(crate) fn unknown_field_note(field: &str) -> String {
    format!(
        "unknown field '{field}' — the clause naming it was dropped, so this result set does \
         not match what the query asked for"
    )
}

/// Note for a field present in the schema but not indexed, and so not queryable.
pub(crate) fn non_indexed_field_note(field: &str) -> String {
    format!(
        "field '{field}' exists but is not indexed, so the clause naming it was dropped and \
         this result set does not match what the query asked for"
    )
}

/// Note for an unindexed field whose text ghost fields search instead.
pub(crate) fn ghost_source_note(field: &str, ghosts: &[&String]) -> String {
    let named: Vec<String> = ghosts.iter().map(|name| format!("'{name}'")).collect();
    format!(
        "field '{field}' is not indexed, so the clause naming it was dropped and this result set \
         does not match what the query asked for; its text is searched through {}",
        named.join(", ")
    )
}

/// Describe a dropped clause: what was lost from the query, and what to use instead where
/// there is an alternative.
///
/// Replaces Tantivy's own wording, which names parser internals rather than the effect on the
/// query — an exists leaf reports "Range query need to target a specific field", and a
/// non-indexed field reports being "not declared as indexed".
pub(crate) fn describe_discarded(err: &tantivy::query::QueryParserError) -> String {
    use tantivy::query::QueryParserError as E;
    match err {
        E::FieldDoesNotExist(field) => unknown_field_note(field),
        E::FieldNotIndexed(field) => non_indexed_field_note(field),
        E::UnsupportedQuery(detail) => {
            // The parser refuses every exists leaf with this text, whatever the field type.
            if detail.contains("Range query need to target a specific field") {
                "field-presence tests (`field:*`) are not supported; the clause was dropped. \
                 Use a bounded range or an explicit value instead"
                    .to_string()
            } else {
                format!("unsupported clause was dropped: {detail}")
            }
        }
        E::FieldDoesNotHavePositionsIndexed(field) => format!(
            "field '{field}' has no positions indexed, so the phrase clause against it was \
             dropped; phrase queries need a text field"
        ),
        E::IpFormatError(_) => {
            "a value on an ip field is not an IPv4 or IPv6 address, so the clause \
             was dropped. An ip field takes an address (`10.1.2.3`, `2001:db8::1`), a CIDR block \
             (`10.0.0.0/8`) or a range (`[10.0.0.0 TO 10.0.255.255]`)"
                .to_string()
        }
        E::ExpectedInt(_) | E::ExpectedFloat(_) | E::ExpectedBool(_) | E::ExpectedBase64(_) => {
            format!("a value did not match its field's type, so the clause was dropped: {err}")
        }
        other => format!("clause was dropped: {other}"),
    }
}

/// Describe every clause the query lost, from both sources that can tell: the parser's error
/// list, and a schema check covering the field names the parser resolved to something
/// ineffective.
///
/// One note per distinct problem. An unfielded term is attempted against every default field,
/// so a single mistake arrives from the parser once per field. And where both sources name the
/// same field the schema's verdict wins, since it distinguishes a field that is absent from one
/// that is present but not indexed — the parser sees only that it is missing from the Tantivy
/// schema and reports both as unknown.
pub(crate) fn describe_discarded_all(
    errors: &[tantivy::query::QueryParserError],
    query: &str,
    schema: &IndexSchema,
) -> Vec<String> {
    let from_schema = unresolvable_fields(query, schema);
    let named: HashSet<&str> = from_schema.iter().map(|(name, _)| name.as_str()).collect();
    let claimed = |field: &str| named.contains(field.replace('\\', "").as_str());

    // `field IN [a b]` is refused in the words a presence test gets, which sends a caller
    // looking for a `field:*` it never wrote. Said as what it is, with the fix, instead.
    let colonless = sets_missing_their_colon(query);
    let mut out: Vec<String> = colonless
        .iter()
        .map(|field| {
            format!(
                "`{field} IN [...]` was dropped: a set names its field with a colon, \
                 `{field}: IN [...]`"
            )
        })
        .collect();

    for err in errors {
        use tantivy::query::QueryParserError as E;
        if !colonless.is_empty()
            && matches!(err, E::UnsupportedQuery(detail)
                if detail.contains("Range query need to target a specific field"))
        {
            continue;
        }
        if matches!(err, E::FieldDoesNotExist(field) | E::FieldNotIndexed(field) if claimed(field))
        {
            continue;
        }
        out.push(describe_discarded(err));
    }
    for (field, issue) in from_schema {
        out.push(match issue {
            FieldIssue::Unknown => unknown_field_note(&field),
            FieldIssue::NotIndexed => match schema.ghosts_of(&field).as_slice() {
                [] => non_indexed_field_note(&field),
                ghosts => ghost_source_note(&field, ghosts),
            },
        });
    }
    out
}

/// The fields of `field IN [a b]` clauses written without the colon a set takes: `trait IN
/// [Query Weight]` where `trait: IN [Query Weight]` was meant.
///
/// The grammar reads such a clause as the bare term `trait` and a set naming no field, which the
/// parser refuses with the text it gives a presence test. Only a word that could be a name and stands
/// right before the set counts, so `title:rust IN [...]`, a fielded value followed by a stray set,
/// is not taken for one.
fn sets_missing_their_colon(query: &str) -> Vec<String> {
    let mut fields: Vec<String> = Vec::new();
    let mut before = None;
    for piece in Lexer::new(query) {
        let Piece::Operand(operand) = piece else {
            before = None;
            continue;
        };
        let value = &query[operand.value.clone()];
        let named = operand.field.is_some();
        if operand.leaf == Leaf::Text
            && !named
            && operand.join.is_none()
            && value.starts_with("IN")
            && let Some(name) = before
            && !fields.iter().any(|field| field == name)
        {
            fields.push(String::from(name));
        }
        let is_name = value.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            && value
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.'));
        before = (operand.leaf == Leaf::Word && !named && is_name).then_some(value);
    }
    fields
}

/// Byte offset of the first `:` not preceded by a backslash.
pub(crate) fn first_unescaped_colon(token: &str) -> Option<usize> {
    let mut escaped = false;
    for (idx, ch) in token.char_indices() {
        match ch {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            ':' => return Some(idx),
            _ => {}
        }
    }
    None
}

/// One field name a query references, and where it and its value sit in the query string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldReference<'a> {
    /// Byte range of the name as written, escapes included.
    ///
    /// What a rewriter splices over. Kept separate from `name` because the two differ whenever
    /// the query escaped something: `k8s\.node` occupies ten bytes and names a nine-byte field.
    pub span: std::ops::Range<usize>,
    /// The name to look the schema up by, with the query's escapes resolved.
    pub name: Cow<'a, str>,
    /// Byte range of the value, from past the colon and any space, quotes and brackets included and
    /// a boost left out. Empty for a `field:( ... )` group.
    pub value: std::ops::Range<usize>,
}

/// Every field name a query references, in the order they appear.
///
/// Shared so the readers of this question cannot disagree about what a query says: the passes
/// that rewrite a clause splice over its spans, [`unresolvable_fields`] classifies the name against
/// the schema, and the MCP layer lists the names for an agent.
///
/// A reference is what [`Lexer`] reads as a name before a colon, so nothing inside a phrase, a
/// range or a set is one, and of `created:2024-06-15T00:00:00Z` only `created` is.
///
/// Two texts the grammar searches as plain words are read here as naming a field too, so that the
/// field is checked and the clause does not pass for one that ran: `AND(sha1:x)`, where the
/// parenthesis hides the name, and `!title:x`, whose `!` is no operator.
///
/// The result borrows from `query`, and `name` allocates only for a name that was escaped.
pub fn field_references(query: &str) -> Vec<FieldReference<'_>> {
    let mut found = Vec::new();
    for piece in Lexer::new(query) {
        let Piece::Operand(operand) = piece else {
            continue;
        };
        match operand.name {
            Some(span) => found.push(field_reference(query, span, operand.value)),
            None if operand.leaf == Leaf::Word => {
                found.extend(names_in_word(query, operand.value));
            }
            None => {}
        }
    }
    found
}

fn field_reference(
    query: &str,
    span: std::ops::Range<usize>,
    value: std::ops::Range<usize>,
) -> FieldReference<'_> {
    FieldReference {
        name: field_name(&query[span.clone()]),
        span,
        value,
    }
}

/// The references in a word the grammar reads no name in: at most one in each part between its
/// parentheses, before the part's first colon and after any leading sign, `!` or comparison.
fn names_in_word(
    query: &str,
    word: std::ops::Range<usize>,
) -> impl Iterator<Item = FieldReference<'_>> {
    const NOT_IN_NAME: &[char] = &['+', '-', '!', '<', '>', '=', ' '];
    let mut end = word.start;
    query[word].split('(').filter_map(move |part| {
        let start = end + part.len() - part.trim_start_matches(NOT_IN_NAME).len();
        let part_end = end + part.len();
        end = part_end + 1;
        let colon = start + first_unescaped_colon(&query[start..part_end])?;
        (colon > start).then(|| field_reference(query, start..colon, colon + 1..part_end))
    })
}

/// Why a field name a query references cannot answer it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FieldIssue {
    /// No such field in the schema.
    Unknown,
    /// Present in the schema but not indexed, so not queryable.
    NotIndexed,
}

/// Field names a query references that the schema cannot resolve, each with its reason.
///
/// Covers what the parser does not report. When an index has a JSON field, that field is a
/// default query field, so Tantivy resolves an unrecognised `name:` prefix as a path *inside*
/// it: the clause parses cleanly, matches nothing, and produces no error. A clause lost that
/// way is as ineffective as a dropped one, and in a negation it disables the exclusion.
///
/// Which names a query references is [`field_references`]'s question; this one only says what
/// the schema makes of each. Nothing is claimed when the schema is empty, or for a dotted name
/// whose root is a real field, since the parser judges the path itself.
pub(crate) fn unresolvable_fields(query: &str, schema: &IndexSchema) -> Vec<(String, FieldIssue)> {
    // An index with no stored schema yields an empty one; everything would look unresolvable.
    if schema.fields.is_empty() {
        return Vec::new();
    }

    let mut found: Vec<(String, FieldIssue)> = Vec::new();
    let mut seen = HashSet::new();

    for reference in field_references(query) {
        let name = reference.name;

        // `id` and `_seq` are added to every Tantivy schema, not to `IndexSchema::fields`.
        if name == "id" || name == "_seq" {
            continue;
        }

        let issue = match schema.fields.get(name.as_ref()) {
            // Shadow fields are rewritten to `id` before a query reaches the engine.
            Some(def) if def.indexed || def.is_shadow => continue,
            Some(_) => FieldIssue::NotIndexed,
            // A dotted name whose root is a real field is a path expression; whether the path
            // is valid for that field's type is the parser's judgement, not ours.
            None if name
                .split_once('.')
                .is_some_and(|(root, _)| schema.fields.contains_key(root)) =>
            {
                continue;
            }
            None => FieldIssue::Unknown,
        };

        if seen.insert(name.clone()) {
            found.push((name.into_owned(), issue));
        }
    }

    found
}

/// Characters that make a value the parser's business rather than the key-value store's.
///
/// Each one is syntax — a space, quote or parenthesis ends the value, `*` is the prefix operator
/// and `^` the boost — and the key-value store can only look a key up whole, so a value carrying
/// one falls through to the search index instead.
///
/// Matched *before* escapes are removed, so an escaped operator goes to the parser too. That is
/// what keeps an identifier genuinely containing one reachable: the parser resolves `id:d1\^2`
/// to the literal `d1^2`, bare and inside a larger query alike.
///
/// `~` is deliberately absent. Tantivy reads it as slop only after a quoted phrase; against a
/// bare term it is an ordinary character an identifier may contain.
pub(crate) const QUERY_SYNTAX_IN_VALUE: &[char] = &[' ', '"', '(', ')', '*', '^'];

/// The identifier a whole-query `id:VALUE` or `shadowfield:VALUE` lookup names, or `None` when
/// the query is not that shape.
///
/// This is the one path that answers without the search index, so it has to read the query the
/// way the parser would — otherwise a bare lookup and the same clause inside a larger query
/// disagree about which document was named. Two things keep them aligned:
///
/// - The field name ends at the first *unescaped* colon, the same position
///   [`rewrite_shadow_fields`] and [`unresolvable_fields`] read it at.
/// - Escapes in the value are removed, because the parser removes them: `id:urn\:x\:1` names
///   the key `urn:x:1`.
///
/// A value carrying anything in [`QUERY_SYNTAX_IN_VALUE`] is not a whole key and is left to the
/// parser.
pub(crate) fn parse_exact_id_query(query: &str, schema: &IndexSchema) -> Option<String> {
    let query = query.trim();

    let colon = first_unescaped_colon(query)?;
    let field_part = query[..colon].trim();
    let value_part = query[colon + 1..].trim();

    // A range is the parser's, `id:>9000` naming no key, and so are a set and a phrase in single
    // quotes.
    if value_part.contains(QUERY_SYNTAX_IN_VALUE)
        || value_part.contains(char::is_whitespace)
        || value_part.starts_with(['>', '<', '[', '{', '\''])
        || value_part.starts_with("IN[")
    {
        return None;
    }

    // The document key under its own name, or under a shadow name that stands for it.
    if field_part != "id" && !schema.is_shadow_field(field_part) {
        return None;
    }

    Some(unescape_query_value(value_part))
}

/// A query value with the parser's escapes removed: `\x` is the literal `x`.
///
/// Tantivy's grammar reads a backslash as "the next character is data, not syntax", and drops
/// the backslash when it builds the term. Anything comparing a value against stored data has to
/// do the same, or the two see different strings. A trailing lone backslash is kept, since there
/// is no character after it for it to have been escaping.
pub(crate) fn unescape_query_value(value: &str) -> String {
    if !value.contains('\\') {
        return value.to_string();
    }
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => match chars.next() {
                Some(escaped) => out.push(escaped),
                None => out.push('\\'),
            },
            _ => out.push(ch),
        }
    }
    out
}

/// Rewrite each shadow field reference in a query string to the canonical `id` field it stands
/// for.
///
/// A shadow field is the identifier under its source name: the value lives in `id`, which every
/// Tantivy schema carries indexed, so the name can appear anywhere a field name can — alone,
/// where [`parse_exact_id_query`] answers from the key-value store without parsing, or inside a
/// larger query, where it is rewritten here and runs against the search index like any other
/// clause.
///
/// Only the name in field-reference position is replaced, as [`field_references`] finds it, so
/// a shadow name inside a phrase or a range stays the value it is. The replacement is spliced
/// by byte range, leaving the rest of the query — whitespace, quoting, escapes — untouched.
pub(crate) fn rewrite_shadow_fields(query: &str, schema: &IndexSchema) -> String {
    if !schema.has_shadow_fields() {
        return query.to_string();
    }

    let spans: Vec<std::ops::Range<usize>> = field_references(query)
        .into_iter()
        .filter(|reference| schema.is_shadow_field(&reference.name))
        .map(|reference| reference.span)
        .collect();
    if spans.is_empty() {
        return query.to_string();
    }

    let mut rewritten = String::with_capacity(query.len());
    let mut cursor = 0;
    for span in spans {
        rewritten.push_str(&query[cursor..span.start]);
        rewritten.push_str("id");
        cursor = span.end;
    }
    rewritten.push_str(&query[cursor..]);
    rewritten
}

/// The single token an analyzer produces from `text`, or None if it produces any other number.
pub(crate) fn single_token(
    analyzer: &mut tantivy::tokenizer::TextAnalyzer,
    text: &str,
) -> Option<String> {
    use tantivy::tokenizer::TokenStream;

    let mut tokens: Vec<String> = Vec::new();
    let mut stream = analyzer.token_stream(text);
    stream.process(&mut |token| tokens.push(token.text.clone()));
    match tokens.len() {
        1 => tokens.pop(),
        _ => None,
    }
}

/// The exclusive upper bound of a lexicographic prefix range: `term` with its final scalar raised
/// to the next value the analyzer leaves unchanged.
///
/// Tantivy tokenizes a range bound and takes a single token only, so a candidate the analyzer
/// rewrites or discards cannot serve as one. Ascending order keeps the bound tight: a scalar the
/// analyzer discards cannot appear in an indexed term either, so stepping over it admits nothing.
///
/// None when no candidate qualifies, leaving the clause for the caller to report.
fn prefix_upper_bound(
    term: &str,
    analyzer: &mut tantivy::tokenizer::TextAnalyzer,
) -> Option<String> {
    /// Enough to cross the punctuation runs between the digits, the ASCII letters and the
    /// alphanumeric scalars above them.
    const MAX_CANDIDATES: u32 = 64;

    let mut scalars: Vec<char> = term.chars().collect();
    let last = scalars.pop()?;
    let head: String = scalars.into_iter().collect();

    let mut code = last as u32;
    for _ in 0..MAX_CANDIDATES {
        code += 1;
        // Surrogates are not scalar values, so the successor of U+D7FF is U+E000.
        if code == 0xD800 {
            code = 0xE000;
        }
        let candidate = format!("{head}{}", char::from_u32(code)?);
        if single_token(analyzer, &candidate).as_deref() == Some(candidate.as_str()) {
            return Some(candidate);
        }
    }
    None
}

/// The terms starting with `prefix` as the range clause that finds them. A bound the grammar would
/// not read as one word is quoted, for [`hold_quoted_ranges`] to take out: `app/[locale]/`.
pub(crate) fn prefix_range(
    prefix: &str,
    analyzer: &mut tantivy::tokenizer::TextAnalyzer,
) -> Option<String> {
    let bound = |text: &str| {
        let bare = !text.contains(|c: char| c.is_whitespace() || "\"'[]{}()\\".contains(c));
        match bare {
            true => text.to_string(),
            false => format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\"")),
        }
    };
    let upper = prefix_upper_bound(prefix, analyzer)?;
    Some(format!("[{} TO {}}}", bound(prefix), bound(&upper)))
}

/// The term of a value that is a single-term prefix, `pre*`.
///
/// None for the values this rewrite does not claim: a quoted value is a phrase prefix, a bare `*`
/// a presence test, and a range or group is not a term.
pub(crate) fn single_term_prefix(value: &str) -> Option<&str> {
    let term = value.strip_suffix('*')?;
    // An odd run of `\` before the `*` escapes it: a star the value holds.
    let escapes = term.len() - term.trim_end_matches('\\').len();
    if escapes % 2 == 1
        || term.contains('*')
        || matches!(term.chars().next()?, '"' | '\'' | '[' | '{' | '(')
    {
        return None;
    }
    Some(term)
}

/// Note for a prefix clause left as the bare term because no bound was available.
pub(crate) fn unrewritable_prefix_note(field: &str, value: &str) -> String {
    format!(
        "'{field}:{value}' could not be rewritten as a prefix range, so it matched the term \
         '{}' exactly; write the range you want instead",
        value.trim_end_matches('*')
    )
}

/// Note for a prefix clause left as the bare term because it is shorter than the node expands.
pub(crate) fn short_prefix_note(
    field: Option<&str>,
    value: &str,
    min_prefix_length: usize,
) -> String {
    let written = match field {
        Some(field) => format!("{field}:{value}"),
        None => value.to_string(),
    };
    let unit = if min_prefix_length == 1 {
        "character"
    } else {
        "characters"
    };
    format!(
        "'{written}' was not expanded as a prefix: this node expands prefixes of at least \
         {min_prefix_length} {unit}, so it matched the term '{}' exactly; lengthen the prefix",
        value.trim_end_matches('*')
    )
}

/// Note for a `*` the grammar dropped without a word: a prefix that names no field, a leading or
/// inner wildcard, or a prefix inside a field group. Tantivy matches what is left as written.
pub(crate) fn ignored_wildcard_note(
    field: Option<&str>,
    phrase: &str,
    unqualified_expansion: bool,
) -> String {
    let written = match field {
        Some(field) => format!("{field}:{phrase}"),
        None => phrase.to_string(),
    };
    let literal = phrase.replace('*', " ");
    let literal = literal.split_whitespace().collect::<Vec<_>>().join(" ");
    let remedy = match field {
        _ if phrase.trim_end_matches('*').contains('*') => {
            "only a trailing '*' is supported, as field:prefix*".to_string()
        }
        None if unqualified_expansion => format!(
            "it could not be expanded across the default fields; name the field, as \
             field:{phrase}"
        ),
        None => format!(
            "name the field to search a prefix, as field:{phrase}, or enable \
             expand_unqualified_prefix to search the default fields"
        ),
        Some(_) => "a prefix is read on a text or string field, not inside a json one".to_string(),
    };
    format!(
        "the '*' in '{written}' was ignored, so it matched '{literal}' exactly rather than as a \
         wildcard; {remedy}"
    )
}

/// Whether `analyzer` keeps a `*` in any token it makes from `phrase`.
fn analyzer_keeps_star(analyzer: &mut tantivy::tokenizer::TextAnalyzer, phrase: &str) -> bool {
    use tantivy::tokenizer::TokenStream;

    let mut kept = false;
    analyzer
        .token_stream(phrase)
        .process(&mut |token| kept |= token.text.contains('*'));
    kept
}

/// Every unquoted literal in `query` still carrying a `*` that tantivy will silently drop.
///
/// Read from the grammar's own parse rather than scanned from the text, so a group, a boost or a
/// quoted phrase is seen exactly as the parser will see it. A phrase in quotes is left alone —
/// `"big bad wo"*` is tantivy's phrase prefix and works — as is a literal on a field that is not
/// text, where the parser reports the value itself as an error and a note here would be a second
/// account of one clause. `already` holds the `(field, phrase)` pairs the rewrite has noted.
fn ignored_wildcards(
    query: &str,
    tantivy_index: &Index,
    already: &HashSet<(Option<String>, String)>,
    unqualified_expansion: bool,
) -> Vec<String> {
    use tantivy::query_grammar::{Delimiter, UserInputAst, UserInputLeaf};
    use tantivy::schema::FieldType;

    fn walk<'a>(ast: &'a UserInputAst, out: &mut Vec<(Option<&'a str>, &'a str)>) {
        match ast {
            UserInputAst::Clause(clauses) => clauses.iter().for_each(|(_, child)| walk(child, out)),
            UserInputAst::Boost(child, _) => walk(child, out),
            UserInputAst::Leaf(leaf) => {
                if let UserInputLeaf::Literal(literal) = leaf.as_ref()
                    && literal.delimiter == Delimiter::None
                    && literal.phrase.contains('*')
                {
                    out.push((literal.field_name.as_deref(), literal.phrase.as_str()));
                }
            }
        }
    }

    let (ast, _) = parse_lenient(query);
    let mut found = Vec::new();
    walk(&ast, &mut found);

    let tantivy_schema = tantivy_index.schema();
    let mut notes = Vec::new();
    for (field, phrase) in found {
        if already.contains(&(field.map(str::to_string), phrase.to_string())) {
            continue;
        }
        let dropped = match field {
            // Unqualified terms reach the text default fields, whose analyzers drop a `*`.
            None => true,
            Some(name) => tantivy_schema
                .find_field(name)
                .and_then(|(field, _)| {
                    let indexing = match tantivy_schema.get_field_entry(field).field_type() {
                        FieldType::Str(options) => options.get_indexing_options(),
                        FieldType::JsonObject(options) => options.get_text_indexing_options(),
                        _ => None,
                    }?;
                    tantivy_index.tokenizers().get(indexing.tokenizer())
                })
                // A `raw` field keeps the `*` inside its one term, so `id:a*b` matches the term
                // `a*b` exactly as written and there is nothing to report.
                .is_some_and(|mut analyzer| !analyzer_keeps_star(&mut analyzer, phrase)),
        };
        if dropped {
            notes.push(ignored_wildcard_note(field, phrase, unqualified_expansion));
        }
    }
    notes
}

/// Rewrite a single-term prefix — `field:pre*` — into the equivalent lexicographic range, on text
/// and string fields.
///
/// The grammar has no prefix operator: it drops the `*` and matches `pre` as a whole term without
/// raising an error. Tantivy tokenizes the bounds, so the prefix may be written in any case.
///
/// **A prefix shorter than `min_prefix_length` characters is not expanded** (`0` expands any).
/// The range this builds walks every term it covers and reads each one's postings, with no ceiling
/// — tantivy caps its own phrase prefix at 50 terms per segment and puts no cap on a range. Measured
/// on 10M single-term documents per shard (ROADMAP M8), one hex character covered 625k terms and
/// cost 165 ms; two cost 11 ms and three under 1 ms. So a short prefix is left as written and
/// matches the term exactly, with a note, rather than refused: the same treatment an unrewritable
/// prefix already gets, and a query with one short clause still runs the rest.
///
/// **Every other `*` the grammar would drop silently is noted too** — a prefix that names no
/// field, a leading or inner wildcard, a prefix at a json path. Tantivy matches the text with the
/// `*` removed and raises no error, so without a note the caller reads a near-empty result as the
/// answer to a wildcard search they never actually ran.
///
/// Returns the query with a note per prefix clause left unrewritten.
pub(crate) fn normalize_prefix_query(
    query: &str,
    tantivy_index: &Index,
    policy: &QueryPolicy,
    default_fields: &[Field],
    // What an earlier pass has already noted, so the wildcard pass does not note it twice.
    mut noted: HashSet<(Option<String>, String)>,
) -> (String, Vec<String>) {
    let min_prefix_length = policy.min_prefix_length;
    use tantivy::schema::FieldType;

    if !query.contains('*') {
        return (query.to_string(), Vec::new());
    }

    let tantivy_schema = tantivy_index.schema();
    let mut notes = Vec::new();

    let mut normalized = rewrite_clause_values(query, |name, value| {
        let field = tantivy_schema.get_field(name).ok()?;
        let FieldType::Str(ref options) = *tantivy_schema.get_field_entry(field).field_type()
        else {
            return None;
        };
        let indexing = options.get_indexing_options()?;
        // Left as written, for `screen_clauses` to report: see [`screen_trigram_leaf`].
        if indexing.tokenizer() == TRIGRAM {
            return None;
        }
        let mut analyzer = tantivy_index.tokenizers().get(indexing.tokenizer())?;

        let term = single_term_prefix(value)?;
        noted.insert((Some(name.to_string()), format!("{term}*")));
        match single_token(&mut analyzer, &unescape_query_value(term)) {
            // Counted after analysis, in characters: what the range walks is terms.
            Some(lower) if min_prefix_length > 0 && lower.chars().count() < min_prefix_length => {
                notes.push(short_prefix_note(
                    Some(name),
                    &format!("{term}*"),
                    policy.min_prefix_length,
                ));
                None
            }
            Some(lower) => {
                let range = prefix_range(&lower, &mut analyzer);
                if range.is_none() {
                    notes.push(unrewritable_prefix_note(name, value));
                }
                range
            }
            None => {
                notes.push(unrewritable_prefix_note(name, value));
                None
            }
        }
    });

    if policy.expand_unqualified_prefix {
        normalized = expand_unqualified_prefixes(
            &normalized,
            tantivy_index,
            default_fields,
            min_prefix_length,
            &mut notes,
            &mut noted,
        );
    }

    notes.extend(ignored_wildcards(
        &normalized,
        tantivy_index,
        &noted,
        policy.expand_unqualified_prefix,
    ));
    (normalized, notes)
}

/// A bare prefix found in the query text: `pre*`, with its byte span and any boost.
#[derive(Debug)]
struct BarePrefix<'a> {
    /// Covers the term, its `*` and its boost — everything the rewrite replaces. A leading `+`
    /// or `-` is outside it and stays where it is.
    start: usize,
    end: usize,
    term: &'a str,
    /// `^2`, or empty.
    boost: &'a str,
}

/// The unquoted, unqualified single-term prefixes in `query`, in order.
///
/// A prefix is *qualified* by a `field:` in front of it or by an enclosing `field:( … )` group,
/// and both are skipped: the first is the field-qualified rewrite's, the second belongs to the
/// group's field and must not be sent to the default fields. This is a scan of the text, which is
/// what the rewrite needs to know *where* to write; [`expand_unqualified_prefixes`] checks it
/// against the grammar's own parse before trusting it.
fn bare_prefixes(query: &str) -> Vec<BarePrefix<'_>> {
    let mut found = Vec::new();
    for piece in Lexer::new(query) {
        let Piece::Operand(operand) = piece else {
            continue;
        };
        if operand.field.is_some() || operand.leaf != Leaf::Word {
            continue;
        }
        let Some(term) = query[operand.value.clone()].strip_suffix('*') else {
            continue;
        };
        if term.is_empty()
            || term.contains(['*', ':', '\\'])
            || term.starts_with(['!', '~', '<', '>'])
        {
            continue;
        }
        found.push(BarePrefix {
            start: operand.value.start,
            end: operand.span.end,
            term,
            boost: &query[operand.value.end..operand.span.end],
        });
    }
    found
}

/// The unqualified prefixes tantivy's grammar sees in `query`, as the phrases it holds them by.
fn grammar_bare_prefixes(query: &str) -> Vec<String> {
    use tantivy::query_grammar::{Delimiter, UserInputAst, UserInputLeaf};

    fn walk(ast: &UserInputAst, out: &mut Vec<String>) {
        match ast {
            UserInputAst::Clause(clauses) => clauses.iter().for_each(|(_, child)| walk(child, out)),
            UserInputAst::Boost(child, _) => walk(child, out),
            UserInputAst::Leaf(leaf) => {
                if let UserInputLeaf::Literal(literal) = leaf.as_ref()
                    && literal.field_name.is_none()
                    && literal.delimiter == Delimiter::None
                    && literal.phrase.len() > 1
                    && literal.phrase.ends_with('*')
                    && literal.phrase.matches('*').count() == 1
                {
                    out.push(literal.phrase.clone());
                }
            }
        }
    }

    let (ast, _) = parse_lenient(query);
    let mut found = Vec::new();
    walk(&ast, &mut found);
    found
}

/// Rewrite each bare `pre*` into one prefix range per text default field, OR'd.
///
/// Tantivy's grammar has no unqualified prefix — it drops the `*` and matches `pre` as a term — so
/// this is the only way `pre*` can mean what it looks like. It sends the prefix exactly where an
/// unqualified term goes: the default fields, less those that cannot hold a range (a JSON field
/// supports one only as a fast column). `min_prefix_length` applies per field, after that field's
/// analyzer, as it does to a qualified prefix.
///
/// **Trusted only when the text scan agrees with the grammar.** [`bare_prefixes`] finds where to
/// write; the grammar decides what the query means. If they disagree on which bare prefixes exist
/// — an escape or nesting the scan reads differently — nothing is rewritten, and each prefix is
/// reported by the ignored-wildcard pass instead. A wrong rewrite would change what a query
/// matches silently; declining changes nothing and says so.
fn expand_unqualified_prefixes(
    query: &str,
    tantivy_index: &Index,
    default_fields: &[Field],
    min_prefix_length: usize,
    notes: &mut Vec<String>,
    noted: &mut HashSet<(Option<String>, String)>,
) -> String {
    use tantivy::schema::FieldType;

    let spans = bare_prefixes(query);
    if spans.is_empty() {
        return query.to_string();
    }
    let mut scanned: Vec<String> = spans.iter().map(|span| format!("{}*", span.term)).collect();
    let mut parsed = grammar_bare_prefixes(query);
    scanned.sort();
    parsed.sort();
    if scanned != parsed {
        tracing::debug!(
            query = %query,
            ?scanned,
            ?parsed,
            "Unqualified prefixes left unexpanded: the text scan and the grammar disagree"
        );
        return query.to_string();
    }

    // Sorted by name, so one query always expands to the same text.
    let tantivy_schema = tantivy_index.schema();
    let mut targets: Vec<(String, tantivy::tokenizer::TextAnalyzer)> = default_fields
        .iter()
        .filter_map(|&field| {
            let entry = tantivy_schema.get_field_entry(field);
            let FieldType::Str(options) = entry.field_type() else {
                return None;
            };
            let indexing = options.get_indexing_options()?;
            // A trigram field already finds a value anywhere in its text; a range over its
            // three-character windows would match nothing a prefix means.
            if indexing.tokenizer() == TRIGRAM {
                return None;
            }
            let analyzer = tantivy_index.tokenizers().get(indexing.tokenizer())?;
            Some((entry.name().to_string(), analyzer))
        })
        .collect();
    targets.sort_by(|a, b| a.0.cmp(&b.0));

    let mut out = String::with_capacity(query.len() * 2);
    let mut cursor = 0;
    for span in spans {
        out.push_str(&query[cursor..span.start]);
        cursor = span.end;

        let mut clauses = Vec::new();
        let mut too_short = false;
        for (name, analyzer) in targets.iter_mut() {
            let Some(lower) = single_token(analyzer, span.term) else {
                continue;
            };
            if min_prefix_length > 0 && lower.chars().count() < min_prefix_length {
                too_short = true;
                continue;
            }
            if let Some(range) = prefix_range(&lower, analyzer) {
                clauses.push(format!("{name}:{range}"));
            }
        }

        if clauses.is_empty() {
            // Left as written. A short prefix is reported here; anything else falls to the
            // ignored-wildcard pass, which says it could not be expanded.
            if too_short {
                let prefix = format!("{}*", span.term);
                notes.push(short_prefix_note(None, &prefix, min_prefix_length));
                noted.insert((None, prefix));
            }
            out.push_str(&query[span.start..span.end]);
        } else {
            out.push('(');
            out.push_str(&clauses.join(" OR "));
            out.push(')');
            out.push_str(span.boost);
        }
    }
    out.push_str(&query[cursor..]);
    out
}

/// Quote facet path values so the parser resolves them to facet terms.
///
/// The parser matches a facet term only against a quoted value, so `category:/electronics/phones`
/// alone matches nothing. Only unquoted values beginning with `/` are touched; a quoted value is
/// already in the form the parser wants. Matching is hierarchical, so a parent path matches its
/// descendants.
pub(crate) fn normalize_facet_query(query: &str, schema: &IndexSchema) -> String {
    let is_facet = |name: &str| {
        schema
            .fields
            .get(name)
            .is_some_and(|def| matches!(def.field_type, TantivyFieldType::Facet))
    };
    if !schema.fields.keys().any(|name| is_facet(name)) {
        return query.to_string();
    }
    rewrite_clause_values(query, |field, value| {
        (is_facet(field) && value.starts_with('/')).then(|| format!("\"{value}\""))
    })
}

/// Rewrite every date literal in a query to RFC3339, the only form Tantivy's date parser
/// accepts. Covers:
///
/// - `field:value`
/// - `field:>value`, `field:<value`, `field:>=value`, `field:<=value`
/// - `field:[lower TO upper]`, `field:{lower TO upper}`, and the mixed pairs
/// - `field: IN [a b c]`
///
/// A shape no pass recognises reaches the parser unrewritten, which drops the clause rather
/// than raising an error — so a gap here surfaces as a query that matches nothing.
pub(crate) fn normalize_date_query(query: &str, schema: &IndexSchema) -> String {
    let is_date = |name: &str| {
        schema
            .fields
            .get(name)
            .is_some_and(|def| matches!(def.field_type, TantivyFieldType::Date))
    };
    if !schema.fields.keys().any(|name| is_date(name)) {
        return query.to_string();
    }
    rewrite_clause_values(query, |field, value| {
        if !is_date(field) {
            return None;
        }
        // The single literal takes whatever the other shapes leave, so it is asked last.
        date_range_value(value)
            .or_else(|| date_set_value(value))
            .or_else(|| date_comparison_value(value))
            .or_else(|| date_literal_value(value))
    })
}

#[cfg(test)]
mod held_range_tests {
    use super::*;
    use tantivy::query_grammar::UserInputBound as Bound;

    /// Only a range with a quoted bound is held, under its own field; the text reads back as
    /// written.
    #[test]
    fn a_range_with_a_quoted_bound_is_held_and_reads_back_as_written() {
        let query =
            r#"name:rust AND label:["Film & Animation" TO M} -tag:(x OR >="a \"b\"") id:[1 TO 2]"#;
        let (text, held) = hold_quoted_ranges(query);
        assert_eq!(
            text,
            "name:rust AND label:cameoheldrange0 -tag:(x OR cameoheldrange1) id:[1 TO 2]"
        );
        assert_eq!(
            (held[0].lower.clone(), held[0].upper.clone()),
            (
                Bound::Inclusive("Film & Animation".to_string()),
                Bound::Exclusive("M".to_string())
            )
        );
        assert_eq!(
            (held[1].lower.clone(), held[1].upper.clone()),
            (Bound::Inclusive(r#"a "b""#.to_string()), Bound::Unbounded)
        );
        let held = held.iter().enumerate();
        let held = held.map(|(at, range)| (held_name(at), range.written.as_str()));
        assert_eq!(put_back(&text, held), query);
    }

    /// What is not a whole range is left to the parser as it was.
    #[test]
    fn what_is_not_a_quoted_range_is_left_alone() {
        for query in [
            r#"title:"a phrase""#,
            r#"label:["unterminated TO b]"#,
            r#"label:[a TO b] "free text""#,
            r#"label:>"unterminated"#,
        ] {
            let (text, held) = hold_quoted_ranges(query);
            assert_eq!((text.as_str(), held.len()), (query, 0), "{query}");
        }
    }

    /// A whole-query range on the id is the parser's, not a lookup of a key that begins `>`.
    #[test]
    fn a_range_on_the_id_is_not_a_key_lookup() {
        let schema = IndexSchema::default();
        for query in [
            "id:>9000",
            "id:<=9000",
            "id:[1 TO 2]",
            "id:{9000 TO *}",
            "id:IN[a b]",
            "id:IN[a]",
        ] {
            assert_eq!(parse_exact_id_query(query, &schema), None, "{query}");
        }
        assert!(parse_exact_id_query("id:9000", &schema).is_some());
    }
}

#[cfg(test)]
mod bare_prefix_tests {
    use super::*;

    fn terms(query: &str) -> Vec<&str> {
        bare_prefixes(query).iter().map(|span| span.term).collect()
    }

    /// Bare prefixes in every position a clause can take, with signs and boosts outside the term.
    #[test]
    fn the_scan_finds_bare_prefixes_wherever_a_clause_can_sit() {
        assert_eq!(terms("qui*"), ["qui"]);
        assert_eq!(terms("a qui* b"), ["qui"]);
        assert_eq!(terms("(qui* OR zeb*)"), ["qui", "zeb"]);
        assert_eq!(terms("+qui* -zeb*"), ["qui", "zeb"]);

        let spans = bare_prefixes("x -qui*^2 y");
        assert_eq!(spans.len(), 1);
        assert_eq!(&"x -qui*^2 y"[spans[0].start..spans[0].end], "qui*^2");
        assert_eq!(spans[0].boost, "^2");
    }

    /// Everything that is not an unqualified single-term prefix is left alone.
    #[test]
    fn the_scan_skips_qualified_quoted_bracketed_and_wildcard_forms() {
        for query in [
            "title:qui*",             // qualified
            "title:(qui* zeb*)",      // inside a field group
            "title:(a OR (qui*))",    // nested inside a field group
            "\"big bad wo\"*",        // phrase prefix
            "\"qui* inside quotes\"", // quoted
            "title:[a* TO b]",        // range bound
            "*",                      // match all
            "*uick",                  // leading wildcard
            "q*ck",                   // inner wildcard
            "qu\\*i*",                // escaped
            "title:*",                // presence
        ] {
            assert!(terms(query).is_empty(), "{query:?} -> {:?}", terms(query));
        }
        // A field group closes, and what follows it is bare again.
        assert_eq!(terms("title:(a b) qui*"), ["qui"]);
    }

    /// The scan and the grammar agree on the forms the rewrite is used for — which is what licenses
    /// the rewrite — and where they would not, the rewrite declines.
    #[test]
    fn the_scan_agrees_with_the_grammar() {
        for query in [
            "qui*",
            "(qui* OR zeb*) title:x",
            "+qui* -zeb*^2",
            "title:(a qui*) zeb*",
            "\"big bad wo\"* qui*",
        ] {
            let mut scanned: Vec<String> =
                terms(query).iter().map(|term| format!("{term}*")).collect();
            let mut parsed = grammar_bare_prefixes(query);
            scanned.sort();
            parsed.sort();
            assert_eq!(scanned, parsed, "{query:?}");
        }
    }
}

#[cfg(test)]
mod lay_out_tests {
    use super::*;

    /// Between clauses, names, operators, elements and bounds any whitespace is a space.
    #[test]
    fn space_between_values_is_a_space() {
        for (query, laid_out) in [
            (
                "rust\ntitle:go AND\r\nNOT\ttag:\nx",
                "rust title:go AND  NOT tag: x",
            ),
            ("title: IN [a\nb\u{a0}c]", "title: IN [a b c]"),
            ("title:[a\tTO\u{2003}b]", "title:[a TO b]"),
            (
                "a\u{3000}tag:\"b\u{3000}c\"\u{3000}d",
                "a tag:\"b\u{3000}c\" d",
            ),
            ("tag:x\u{85}y", "tag:x y"),
        ] {
            assert_eq!(lay_out(query), laid_out, "{query:?}");
        }
    }

    /// The first element of a set is one whether or not a space stands before it.
    #[test]
    fn a_set_begins_at_its_bracket() {
        for (query, laid_out) in [
            (
                "tag: IN [ \"New York\" \"Paris\" ]",
                "tag: IN [\"New York\" \"Paris\" ]",
            ),
            ("tag: IN\n[\u{a0}a]", "tag: IN [a]"),
            ("tag:[ a TO b]", "tag:[ a TO b]"),
            ("\"IN [ a\" x", "\"IN [ a\" x"),
        ] {
            assert_eq!(lay_out(query), laid_out, "{query:?}");
        }
    }

    /// In a phrase, a pattern, or behind a `\`, whitespace is the caller's.
    #[test]
    fn the_callers_own_whitespace_stays() {
        for query in [
            "title:\"a\tb\"",
            "title:'a\nb'",
            "title:/a\tb/",
            "title:a\\\tb",
            "tag:\"山田\u{3000}太郎\"",
            "tag:(\"a\u{a0}b\" OR 'c\u{2028}d')",
            "tag: IN [\"a\u{3000}b\" 'c\u{a0}d']",
            "tag:[\"a\u{3000}b\" TO \"c\u{a0}d\"]",
            "tag:a\\\u{3000}b",
        ] {
            assert_eq!(lay_out(query), query);
        }
    }
}

#[cfg(test)]
mod random_text_tests {
    use super::*;

    fn leaves(ast: &UserInputAst) -> usize {
        match ast {
            UserInputAst::Clause(members) => members.iter().map(|(_, member)| leaves(member)).sum(),
            UserInputAst::Boost(inner, _) => leaves(inner),
            UserInputAst::Leaf(_) => 1,
        }
    }

    /// Any text comes through every pass that reads one, and what they leave is read by the grammar.
    /// The clauses counted in it are never fewer than the grammar reads: a limit one under those
    /// refuses the text.
    #[test]
    fn no_text_breaks_the_passes() {
        const PIECES: &[&str] = &[
            "NOT ", "NOT ", "NOT\t", "NOT", "\\", "\\", "\"", "'", "(", "(", ")", "[", "]", "{",
            "}", " ", " ", "\n", "\u{a0}", "\u{3000}", "a", "é", "f:", "f:(", "+", "-", "*", "/",
            "^2", ">", "AND ", "OR ", "IN [", " TO ",
        ];
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut below = |n: usize| {
            state ^= state >> 12;
            state ^= state << 25;
            state ^= state >> 27;
            (state.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 33) as usize % n
        };
        let columns = tantivy::schema::Schema::builder().build();
        for _ in 0..20_000 {
            let query: String = (0..1 + below(12))
                .map(|_| PIECES[below(PIECES.len())])
                .collect();
            let laid_out = lay_out(&query);
            assert_eq!(lay_out(&laid_out), laid_out, "{query:?}");
            for text in [query.as_str(), &laid_out] {
                bare_prefixes(text);
                hold_quoted_ranges(text);
                for reference in field_references(text) {
                    assert!(reference.span.end < reference.value.start, "{text:?}");
                    assert!(text.get(reference.value).is_some(), "{text:?}");
                }
            }
            complete_exclusions(parse_lenient(&laid_out).0);

            for text in [laid_out.as_ref(), &hold_quoted_ranges(&laid_out).0] {
                let read = leaves(&parse_lenient(text).0);
                if read > 1 {
                    let counted = check_rewritten_clauses(text, &columns, read - 1, 1);
                    assert!(counted.is_err(), "{text:?}: {read} clauses read");
                }
            }
        }
    }
}

#[cfg(test)]
mod clause_boundary_tests {
    use super::*;

    /// A query naming 83,000 unknown fields took 24 s: each note was compared with all before it.
    #[test]
    fn notes_are_said_once_and_past_a_hundred_counted() {
        let notes = |count: usize| (0..count).flat_map(|n| [format!("n{n}"), "again".to_string()]);
        assert_eq!(listed(notes(2).collect()), ["n0", "again", "n1"]);
        assert_eq!(listed(notes(99).collect()).len(), 100);
        let many = listed(notes(100_000).collect());
        assert_eq!(many.len(), MAX_NOTES + 1);
        assert_eq!(
            many[MAX_NOTES],
            "99901 more notes on this query are not listed"
        );
    }

    fn schema(fields: &[(&str, TantivyFieldType)]) -> IndexSchema {
        let mut schema = IndexSchema::default();
        for (name, field_type) in fields {
            schema.fields.insert(
                name.to_string(),
                FieldDef::new(name.to_string(), *field_type),
            );
        }
        schema
    }

    /// A rewrite claims a clause by the field it names, as the grammar reads it: a name that only
    /// ends with a date field's name, or one inside a phrase, is not that field's clause.
    #[test]
    fn a_date_rewrite_touches_only_its_own_clauses() {
        let s = schema(&[
            ("date", TantivyFieldType::Date),
            ("update", TantivyFieldType::Text),
        ]);
        let rewritten = |query| normalize_date_query(query, &s);

        assert_eq!(
            rewritten("update:2024 AND date:2024-06-15"),
            r#"update:2024 AND date:"2024-06-15T00:00:00Z""#
        );
        assert_eq!(
            rewritten(r#"title:"date:2024-06-15""#),
            r#"title:"date:2024-06-15""#
        );
        // A group's closing parenthesis ends the value, as it does for every other clause.
        assert_eq!(
            rewritten("(date:2024-06-15)"),
            r#"(date:"2024-06-15T00:00:00Z")"#
        );
        assert_eq!(
            rewritten("date:[2024-01-01 TO 2024-12-31}"),
            "date:[2024-01-01T00:00:00Z TO 2024-12-31T00:00:00Z}"
        );
        assert_eq!(
            rewritten("date: IN [2024-01-01 2024-02-01]"),
            r#"date: IN ["2024-01-01T00:00:00Z" "2024-02-01T00:00:00Z"]"#
        );
        assert_eq!(
            rewritten("-date:>=2024-01-01 AND update:x"),
            "-date:[2024-01-01T00:00:00Z TO *} AND update:x"
        );
        assert_eq!(
            rewritten(r#"date:"2024-06-15 12:00:00""#),
            r#"date:"2024-06-15T12:00:00Z""#
        );
    }

    #[test]
    fn a_facet_rewrite_touches_only_its_own_clauses() {
        let s = schema(&[
            ("cat", TantivyFieldType::Facet),
            ("subcat", TantivyFieldType::Text),
        ]);
        assert_eq!(
            normalize_facet_query("subcat:/a/b AND cat:/a/b", &s),
            r#"subcat:/a/b AND cat:"/a/b""#
        );
        assert_eq!(normalize_facet_query("(cat:/a)", &s), r#"(cat:"/a")"#);
        assert_eq!(
            normalize_facet_query(r#"title:"cat:/a""#, &s),
            r#"title:"cat:/a""#
        );
    }
}
