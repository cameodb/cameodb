//! Grep: a regular expression over stored text (ROADMAP Y6).
//!
//! `fn\s+\w+_reload\(` across a repository, with the lines that match. A term regex (Y5) cannot
//! answer it — the pattern spans words and punctuation — and running a regex over every stored
//! document is a scan. So, as every code search engine does it:
//!
//! 1. **Literals.** The pattern is parsed with `regex-syntax` and its required literals extracted:
//!    the fragments every match must contain, as an AND of ORs ([`required_literals`]).
//! 2. **Candidates.** Each literal of three characters or more is a phrase on the field's
//!    `trigram` column, the ORs and ANDs as extracted, ANDed with the rest of the query. A pattern
//!    with no such literal is refused unless the rest of the query alone is under the cap.
//! 3. **Verification.** Each candidate's stored text is read from the document store and the real
//!    pattern run on it — Rust's `regex`, linear in the text. What does not match is dropped before
//!    the search ranks, sorts or counts: the query that runs is the caller's, restricted to the
//!    verified documents ([`VerifiedDocs`]), so `total_hits` counts real matches.
//! 4. **Lines.** A hit carries its matching lines ([`grep_lines`]): number, text, and the byte
//!    ranges of each match on the line, capped per hit.
//!
//! The candidates verified per shard are capped by the node (`grep_max_candidates`); past it the
//! search answers from what it verified and says the result is partial.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use regex_syntax::hir::{Class, Hir, HirKind};
use serde::{Deserialize, Serialize};
use serde_json::{Value as JsonValue, json};
use tantivy::index::SegmentId;
use tantivy::query::{
    BooleanQuery, ConstScoreQuery, ConstScorer, EmptyScorer, EnableScoring, Explanation, Occur,
    PhraseQuery, Query, Scorer, TermQuery, Weight,
};
use tantivy::schema::{Field, IndexRecordOption};
use tantivy::{DocId, DocSet, Index, Score, SegmentReader, TERMINATED, Term};

use crate::StoreError;
use crate::query::{TRIGRAM, TRIGRAM_WIDTH};
use crate::schema::IndexSchema;

/// Most candidates a shard verifies for one search, when the node sets none.
pub const DEFAULT_GREP_MAX_CANDIDATES: usize = 50_000;

/// Most matching lines a hit carries; the count past it is reported.
pub const MAX_LINES_PER_HIT: usize = 20;

/// Longest line text a hit carries, in bytes; a longer one is cut at a character boundary.
const MAX_LINE_BYTES: usize = 1024;

/// Longest pattern, in characters.
const MAX_PATTERN_CHARS: usize = 1024;

/// Largest compiled program a pattern may build, in bytes.
const MAX_PROGRAM_BYTES: usize = 1 << 20;

/// Most strings an OR of literals holds before it is given up as too wide to help.
const MAX_ALTERNATIVES: usize = 16;

/// A grep on a search: which field's stored text, the pattern, and whether case counts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrepSpec {
    /// The field whose stored text is searched. It must have a `trigram` column: be one, or be
    /// the source of a `trigram` ghost.
    pub field: String,
    /// A regular expression in Rust's `regex` syntax.
    pub pattern: String,
    /// Off by default, as the trigrams are: `Reload` matches `reload`.
    #[serde(default)]
    pub case_sensitive: bool,
}

/// What a grep did on a search, for the answer.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrepReport {
    /// Documents the trigram column proposed.
    pub candidates: usize,
    /// Of those, the ones whose text was read and the pattern run on.
    pub verified: usize,
    /// More candidates than the node verifies: the hits and count are of the verified ones.
    pub partial: bool,
}

impl GrepReport {
    /// Two shards' reports as one.
    pub fn merge(&mut self, other: &GrepReport) {
        self.candidates += other.candidates;
        self.verified += other.verified;
        self.partial |= other.partial;
    }
}

/// Two answers' `grep` reports as one, as a merge across nodes reads them off the wire.
pub fn merge_report_json(into: &mut JsonValue, from: &JsonValue) {
    let (Ok(mut merged), Ok(theirs)) = (
        serde_json::from_value::<GrepReport>(into.clone()),
        serde_json::from_value::<GrepReport>(from.clone()),
    ) else {
        return;
    };
    merged.merge(&theirs);
    if let Ok(value) = serde_json::to_value(merged) {
        *into = value;
    }
}

fn refused(message: String) -> StoreError {
    StoreError::QueryParser(tantivy::query::QueryParserError::SyntaxError(message))
}

/// The pattern as it runs on the stored text.
pub fn compile(spec: &GrepSpec) -> Result<regex::Regex, StoreError> {
    let length = spec.pattern.chars().count();
    if length == 0 {
        return Err(refused("a grep needs a pattern".to_string()));
    }
    if length > MAX_PATTERN_CHARS {
        return Err(refused(format!(
            "a grep pattern of {length} characters is past the limit of {MAX_PATTERN_CHARS}"
        )));
    }
    regex::RegexBuilder::new(&spec.pattern)
        .case_insensitive(!spec.case_sensitive)
        .multi_line(true)
        .size_limit(MAX_PROGRAM_BYTES)
        .build()
        .map_err(|err| match err {
            regex::Error::CompiledTooBig(_) => refused(
                "the grep pattern is too large: write a shorter pattern or fewer alternatives \
                 and repetitions"
                    .to_string(),
            ),
            other => refused(format!("the grep pattern does not parse: {other}")),
        })
}

/// The trigram column that proposes candidates for `field`: the field itself when it is one,
/// else a `trigram` ghost of it with no function and no condition, the first by name.
pub fn trigram_column(schema: &IndexSchema, field: &str) -> Result<String, StoreError> {
    let Some(def) = schema.fields.get(field) else {
        return Err(refused(format!(
            "grep field '{field}' is not in the schema"
        )));
    };
    if def.tokenizer.as_deref() == Some(TRIGRAM) && def.ghost.is_none() {
        return Ok(field.to_string());
    }
    let mut ghosts: Vec<&String> = schema
        .fields
        .iter()
        .filter(|(_, ghost_def)| {
            ghost_def.tokenizer.as_deref() == Some(TRIGRAM)
                && ghost_def.ghost.as_ref().is_some_and(|ghost| {
                    ghost.source == field && ghost.when.is_none() && ghost.functions.is_empty()
                })
        })
        .map(|(name, _)| name)
        .collect();
    ghosts.sort();
    ghosts.first().map(|name| (*name).clone()).ok_or_else(|| {
        refused(format!(
            "grep needs a trigram column of '{field}' to find candidates, and the index has \
             none; declare one, `\"{field}_sub\": {{\"type\": \"text\", \"tokenizer\": \
             \"trigram\", \"ghost\": {{\"source\": \"{field}\"}}}}`, and rebuild"
        ))
    })
}

/// What a part of the pattern says about the text it matches.
#[derive(Debug, Clone)]
struct Info {
    /// Every string the part matches, when they are few: `None` when they are not.
    exact: Option<BTreeSet<String>>,
    /// Strings a match must contain, as an AND of ORs.
    required: Vec<BTreeSet<String>>,
}

impl Info {
    fn anything() -> Self {
        Info {
            exact: None,
            required: Vec::new(),
        }
    }

    fn exactly(strings: BTreeSet<String>) -> Self {
        Info {
            exact: Some(strings),
            required: Vec::new(),
        }
    }

    fn empty() -> Self {
        Self::exactly(BTreeSet::from([String::new()]))
    }
}

/// An OR of strings as a required clause, when every one of them is long enough to have a
/// trigram; a shorter one would let any text through, and the OR with it.
fn flush(set: BTreeSet<String>, required: &mut Vec<BTreeSet<String>>) {
    if !set.is_empty() && set.iter().all(|s| s.chars().count() >= TRIGRAM_WIDTH) {
        required.push(set);
    }
}

fn cross(left: &BTreeSet<String>, right: &BTreeSet<String>) -> Option<BTreeSet<String>> {
    if left.len() * right.len() > MAX_ALTERNATIVES {
        return None;
    }
    Some(
        left.iter()
            .flat_map(|l| right.iter().map(move |r| format!("{l}{r}")))
            .collect(),
    )
}

/// `ch` in lower case, so that `[Kk]` is one alternative and not two; as it is where its lower case
/// is more than one character. The windows of a text are cut before they are lowercased, and one cut
/// from the longer text would be none of them: `İst` is a window, `i̇s` is not.
fn lowered(ch: char) -> char {
    let mut lower = ch.to_lowercase();
    match (lower.next(), lower.next()) {
        (Some(one), None) => one,
        _ => ch,
    }
}

fn info(hir: &Hir) -> Info {
    match hir.kind() {
        HirKind::Empty | HirKind::Look(_) => Info::empty(),
        HirKind::Literal(literal) => match std::str::from_utf8(&literal.0) {
            Ok(text) => Info::exactly(BTreeSet::from([text.chars().map(lowered).collect()])),
            Err(_) => Info::anything(),
        },
        HirKind::Class(Class::Unicode(class)) => {
            let mut chars = BTreeSet::new();
            for range in class.ranges() {
                let (start, end) = (range.start() as u32, range.end() as u32);
                if end - start >= MAX_ALTERNATIVES as u32 * 4 {
                    return Info::anything();
                }
                for code in start..=end {
                    if let Some(ch) = char::from_u32(code) {
                        chars.insert(lowered(ch).to_string());
                    }
                }
                if chars.len() > MAX_ALTERNATIVES {
                    return Info::anything();
                }
            }
            Info::exactly(chars)
        }
        HirKind::Class(Class::Bytes(_)) => Info::anything(),
        HirKind::Capture(capture) => info(&capture.sub),
        HirKind::Repetition(repetition) => {
            let sub = info(&repetition.sub);
            if repetition.min == 0 {
                return Info::anything();
            }
            if repetition.min == 1 && repetition.max == Some(1) {
                return sub;
            }
            let mut required = sub.required;
            if let Some(exact) = sub.exact {
                flush(exact, &mut required);
            }
            Info {
                exact: None,
                required,
            }
        }
        HirKind::Concat(parts) => {
            let mut current = BTreeSet::from([String::new()]);
            let mut whole = true;
            let mut required = Vec::new();
            for part in parts {
                let part = info(part);
                required.extend(part.required);
                match part.exact {
                    Some(exact) => match cross(&current, &exact) {
                        Some(joined) => current = joined,
                        None => {
                            flush(std::mem::replace(&mut current, exact), &mut required);
                            whole = false;
                        }
                    },
                    None => {
                        flush(
                            std::mem::replace(&mut current, BTreeSet::from([String::new()])),
                            &mut required,
                        );
                        whole = false;
                    }
                }
            }
            if whole {
                Info {
                    exact: Some(current),
                    required,
                }
            } else {
                flush(current, &mut required);
                Info {
                    exact: None,
                    required,
                }
            }
        }
        HirKind::Alternation(branches) => {
            let infos: Vec<Info> = branches.iter().map(info).collect();
            if infos.iter().all(|i| i.exact.is_some()) {
                let union: BTreeSet<String> = infos
                    .iter()
                    .flat_map(|i| i.exact.clone().unwrap_or_default())
                    .collect();
                if union.len() <= MAX_ALTERNATIVES {
                    return Info::exactly(union);
                }
            }
            // Each branch's best clause, ORed: a match is in one branch, so holds that one's.
            let mut union = BTreeSet::new();
            for branch in infos {
                let mut clauses = branch.required;
                if let Some(exact) = branch.exact {
                    flush(exact, &mut clauses);
                }
                let best = clauses.into_iter().max_by_key(|clause| {
                    clause.iter().map(|s| s.chars().count()).min().unwrap_or(0)
                });
                match best {
                    Some(clause) => union.extend(clause),
                    None => return Info::anything(),
                }
            }
            if union.len() > MAX_ALTERNATIVES * 4 {
                return Info::anything();
            }
            Info {
                exact: None,
                required: vec![union],
            }
        }
    }
}

/// The literals every match of `pattern` contains, lowercased, as an AND of ORs: each inner set
/// is an OR, and every set is required. Empty when the pattern requires nothing three
/// characters long.
pub fn required_literals(pattern: &str) -> Result<Vec<Vec<String>>, StoreError> {
    let hir = regex_syntax::ParserBuilder::new()
        .multi_line(true)
        .build()
        .parse(pattern)
        .map_err(|err| refused(format!("the grep pattern does not parse: {err}")))?;
    let top = info(&hir);
    let mut required = top.required;
    if let Some(exact) = top.exact {
        flush(exact, &mut required);
    }
    let mut out: Vec<Vec<String>> = Vec::new();
    for clause in required {
        let clause: Vec<String> = clause.into_iter().collect();
        if !out.contains(&clause) {
            out.push(clause);
        }
    }
    Ok(out)
}

/// The candidate query: each literal a phrase of the column's trigrams, as the extraction says.
pub fn candidate_query(
    index: &Index,
    column: Field,
    literals: &[Vec<String>],
) -> Result<Option<Box<dyn Query>>, StoreError> {
    let mut tokenizer = index.tokenizer_for_field(column)?;
    let mut all: Vec<(Occur, Box<dyn Query>)> = Vec::new();
    for clause in literals {
        let mut either: Vec<(Occur, Box<dyn Query>)> = Vec::new();
        for literal in clause {
            let mut stream = tokenizer.token_stream(literal);
            let mut terms: Vec<(usize, Term)> = Vec::new();
            while let Some(token) = stream.next() {
                terms.push((token.position, Term::from_field_text(column, &token.text)));
            }
            let query: Box<dyn Query> = match terms.len() {
                0 => continue,
                1 => Box::new(TermQuery::new(terms.remove(0).1, IndexRecordOption::Basic)),
                _ => Box::new(PhraseQuery::new_with_offset(terms)),
            };
            either.push((Occur::Should, query));
        }
        if either.is_empty() {
            continue;
        }
        all.push((Occur::Must, Box::new(BooleanQuery::new(either))));
    }
    Ok((!all.is_empty()).then(|| Box::new(BooleanQuery::new(all)) as Box<dyn Query>))
}

/// The texts of `field` in a stored document: a string, or each string of a list.
pub fn field_texts<'a>(doc: &'a JsonValue, field: &str) -> Vec<&'a str> {
    match doc.get(field) {
        Some(JsonValue::String(text)) => vec![text.as_str()],
        Some(JsonValue::Array(items)) => items.iter().filter_map(JsonValue::as_str).collect(),
        _ => Vec::new(),
    }
}

/// Whether the pattern matches the document's text.
pub fn matches(regex: &regex::Regex, doc: &JsonValue, field: &str) -> bool {
    field_texts(doc, field)
        .into_iter()
        .any(|text| regex.is_match(text))
}

/// A hit's matching lines: `{"field", "lines": [{"line", "text", "ranges"}], "lines_total"}`.
///
/// `line` counts from 1 within the field's text (and `element` names the element of a list).
/// `ranges` are byte ranges within the line's `text`. A match across a line end marks each line
/// it touches with its part there. Past [`MAX_LINES_PER_HIT`] the lines stop and `lines_total`
/// says how many there were, as an array cut says its length.
pub fn grep_lines(regex: &regex::Regex, doc: &JsonValue, field: &str) -> JsonValue {
    let texts = field_texts(doc, field);
    let list = matches!(doc.get(field), Some(JsonValue::Array(_)));
    let mut lines: Vec<JsonValue> = Vec::new();
    let mut total = 0usize;
    for (element, text) in texts.into_iter().enumerate() {
        // Line starts, for the line a byte is on.
        let starts: Vec<usize> = std::iter::once(0)
            .chain(text.match_indices('\n').map(|(at, _)| at + 1))
            .collect();
        let line_of = |at: usize| starts.partition_point(|&start| start <= at) - 1;
        // Ranges per line, in order.
        let mut per_line: Vec<(usize, Vec<(usize, usize)>)> = Vec::new();
        for found in regex.find_iter(text) {
            let (start, end) = (found.start(), found.end());
            let first = line_of(start);
            let last = if end > start { line_of(end - 1) } else { first };
            for line in first..=last {
                let line_start = starts[line];
                let line_end = starts.get(line + 1).map_or(text.len(), |next| next - 1);
                let from = start.max(line_start) - line_start;
                let to = end.min(line_end).max(start.max(line_start)) - line_start;
                match per_line.last_mut() {
                    Some((at, ranges)) if *at == line => ranges.push((from, to)),
                    _ => per_line.push((line, vec![(from, to)])),
                }
            }
        }
        total += per_line.len();
        for (line, ranges) in per_line {
            if lines.len() >= MAX_LINES_PER_HIT {
                continue;
            }
            let line_start = starts[line];
            let line_end = starts.get(line + 1).map_or(text.len(), |next| next - 1);
            let body = &text[line_start..line_end];
            let body = body.strip_suffix('\r').unwrap_or(body);
            let mut cut = body.len().min(MAX_LINE_BYTES);
            while !body.is_char_boundary(cut) {
                cut -= 1;
            }
            let body = &body[..cut];
            let ranges: Vec<[usize; 2]> = ranges
                .into_iter()
                .filter(|&(from, _)| from <= body.len())
                .map(|(from, to)| [from, to.min(body.len())])
                .collect();
            let mut entry = json!({"line": line + 1, "text": body, "ranges": ranges});
            if list {
                entry["element"] = json!(element);
            }
            lines.push(entry);
        }
    }
    let mut out = json!({"field": field, "lines": lines});
    if total > MAX_LINES_PER_HIT {
        out["lines_total"] = json!(total);
    }
    out
}

/// A query matching exactly the documents verified, per segment, with no score of its own.
#[derive(Debug, Clone)]
pub struct VerifiedDocs {
    docs: Arc<HashMap<SegmentId, Vec<DocId>>>,
}

impl VerifiedDocs {
    pub fn new(docs: HashMap<SegmentId, Vec<DocId>>) -> Self {
        Self {
            docs: Arc::new(docs),
        }
    }

    /// `inner` restricted to the verified documents, scored as `inner` scores them.
    pub fn restrict(self, inner: Box<dyn Query>) -> Box<dyn Query> {
        Box::new(BooleanQuery::new(vec![
            (Occur::Must, inner),
            (
                Occur::Must,
                Box::new(ConstScoreQuery::new(Box::new(self), 0.0)),
            ),
        ]))
    }
}

impl Query for VerifiedDocs {
    fn weight(&self, _: EnableScoring<'_>) -> tantivy::Result<Box<dyn Weight>> {
        Ok(Box::new(VerifiedWeight {
            docs: Arc::clone(&self.docs),
        }))
    }
}

struct VerifiedWeight {
    docs: Arc<HashMap<SegmentId, Vec<DocId>>>,
}

impl Weight for VerifiedWeight {
    fn scorer(&self, reader: &SegmentReader, boost: Score) -> tantivy::Result<Box<dyn Scorer>> {
        match self.docs.get(&reader.segment_id()) {
            Some(docs) if !docs.is_empty() => Ok(Box::new(ConstScorer::new(
                SortedDocs {
                    docs: docs.clone(),
                    at: 0,
                },
                boost,
            ))),
            _ => Ok(Box::new(EmptyScorer)),
        }
    }

    fn explain(&self, reader: &SegmentReader, doc: DocId) -> tantivy::Result<Explanation> {
        let verified = self
            .docs
            .get(&reader.segment_id())
            .is_some_and(|docs| docs.binary_search(&doc).is_ok());
        if verified {
            Ok(Explanation::new("grep: verified", 0.0))
        } else {
            Err(tantivy::TantivyError::InvalidArgument(
                "not a verified document".to_string(),
            ))
        }
    }
}

/// Sorted document ids as a doc set.
struct SortedDocs {
    docs: Vec<DocId>,
    at: usize,
}

impl DocSet for SortedDocs {
    fn advance(&mut self) -> DocId {
        self.at += 1;
        self.doc()
    }

    fn doc(&self) -> DocId {
        self.docs.get(self.at).copied().unwrap_or(TERMINATED)
    }

    fn seek(&mut self, target: DocId) -> DocId {
        self.at += self.docs[self.at.min(self.docs.len())..].partition_point(|&doc| doc < target);
        self.doc()
    }

    fn size_hint(&self) -> u32 {
        self.docs.len().saturating_sub(self.at) as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lits(pattern: &str) -> Vec<Vec<String>> {
        required_literals(pattern).unwrap()
    }

    fn v(items: &[&[&str]]) -> Vec<Vec<String>> {
        items
            .iter()
            .map(|clause| clause.iter().map(|s| s.to_string()).collect())
            .collect()
    }

    #[test]
    fn literals_are_extracted_as_an_and_of_ors() {
        assert_eq!(lits(r"fn\s+\w+_reload\("), v(&[&["_reload("]]));
        assert_eq!(lits("(foo|bar)baz"), v(&[&["barbaz", "foobaz"]]));
        assert_eq!(lits(r"foo\d+bar"), v(&[&["foo"], &["bar"]]));
        assert_eq!(lits("KeyReloader"), v(&[&["keyreloader"]]));
        // Case-folded classes are one letter.
        assert_eq!(lits("(?i)reload"), v(&[&["reload"]]));
        // A small class multiplies; a wide one cuts.
        assert_eq!(lits("ab[cd]ef"), v(&[&["abcef", "abdef"]]));
        assert_eq!(lits("abc[a-z]def"), v(&[&["abc"], &["def"]]));
        // Repetition: one or more keeps what the part requires; zero or more keeps nothing.
        assert_eq!(lits("(abc)+x"), v(&[&["abc"]]));
        assert!(lits("(abc)*").is_empty());
        // Nothing three characters long.
        assert!(lits(r"\w+").is_empty());
        assert!(lits("a.b").is_empty());
        // An alternation with a branch that requires nothing requires nothing.
        assert!(lits(r"foo|\w+").is_empty());
        assert_eq!(lits(r"foo\d|bar\s"), v(&[&["bar", "foo"]]));
    }

    #[test]
    fn lines_carry_their_number_text_and_ranges() {
        let regex = compile(&GrepSpec {
            field: "text".into(),
            pattern: r"re\w+".into(),
            case_sensitive: false,
        })
        .unwrap();
        let doc = json!({"text": "fn a() {\n    reload(); Reset();\n}\nreturn"});
        let out = grep_lines(&regex, &doc, "text");
        assert_eq!(
            out,
            json!({"field": "text", "lines": [
                {"line": 2, "text": "    reload(); Reset();", "ranges": [[4, 10], [14, 19]]},
                {"line": 4, "text": "return", "ranges": [[0, 6]]},
            ]})
        );
        // A match across a line end marks both lines.
        let regex = compile(&GrepSpec {
            field: "text".into(),
            pattern: r"\{\s+reload".into(),
            case_sensitive: true,
        })
        .unwrap();
        let out = grep_lines(&regex, &doc, "text");
        assert_eq!(out["lines"][0]["line"], 1);
        assert_eq!(out["lines"][0]["ranges"], json!([[7, 8]]));
        assert_eq!(out["lines"][1]["ranges"], json!([[0, 10]]));
    }

    #[test]
    fn lines_past_the_cap_are_counted() {
        let regex = compile(&GrepSpec {
            field: "text".into(),
            pattern: "x".into(),
            case_sensitive: false,
        })
        .unwrap();
        let text: Vec<&str> = std::iter::repeat_n("x", 30).collect();
        let doc = json!({"text": text.join("\n")});
        let out = grep_lines(&regex, &doc, "text");
        assert_eq!(out["lines"].as_array().unwrap().len(), MAX_LINES_PER_HIT);
        assert_eq!(out["lines_total"], 30);
    }
}
