//! How many clauses a query holds, against the node's limit (`[search] max_query_clauses`).
//!
//! While a query runs, tantivy keeps some 2 KB for each term it looks up, in each field and segment it
//! looks in, whether or not the term is there. A request may be 128 MB, so without a limit one query of
//! a megabyte took gigabytes, and a key that may only read could use up a node's memory.
//!
//! A clause is one value as the caller wrote it: a word, a phrase, a range, a regex. A group is none,
//! since what it costs is what stands in it. A set, `field: IN [a b c]`, is one however long, because it
//! runs as one walk over the field's terms — but not at a path of a json field or on a trigram field,
//! where it is built as a clause for each element ([`crate::query_build`], [`crate::query`]'s screen).
//!
//! **A value that takes more than [`CLAUSE_BYTES`] is a clause for each of them:** a phrase of more than
//! [`CLAUSE_TERMS`] words, or as many characters on a trigram field, and a regex with a large automaton.
//! So 1,024 clauses take a gigabyte at most on a node of four shards, whatever they are.

use std::collections::HashMap;

use tantivy::Index;
use tantivy::schema::{Field, FieldType, Schema};
use tantivy::tokenizer::{TextAnalyzer, TokenStream};

use crate::StoreError;
use crate::lexer::{Leaf, Lexer, Operand, Piece};
use crate::query::{field_name, holds_trigrams};
use crate::term_regex::TermAutomaton;

/// What a clause may take on a shard while the query runs.
const CLAUSE_BYTES: usize = 256 << 10;

/// The terms a clause may look up: each takes some 2 KB, for its postings and where they are read.
const CLAUSE_TERMS: usize = CLAUSE_BYTES / (2 << 10);

/// The clauses of one query, counted and held to the limit as its passes come to them.
pub(crate) struct ClauseCount<'a> {
    index: &'a Index,
    columns: Schema,
    /// The fields a value that names none is looked up in.
    default_fields: &'a [Field],
    /// `0` is no limit.
    limit: usize,
    clauses: usize,
    /// `None` for a field whose values are not analysed.
    analyzers: HashMap<Field, Option<TextAnalyzer>>,
}

/// What a value counts for.
#[derive(Default)]
struct Cost {
    clauses: usize,
    terms: usize,
}

impl Cost {
    fn of(terms: usize) -> Self {
        Self {
            clauses: terms.div_ceil(CLAUSE_TERMS),
            terms,
        }
    }

    fn add(&mut self, other: Self) {
        self.clauses += other.clauses;
        self.terms += other.terms;
    }
}

impl<'a> ClauseCount<'a> {
    pub(crate) fn new(index: &'a Index, default_fields: &'a [Field], limit: usize) -> Self {
        Self {
            index,
            columns: index.schema(),
            default_fields,
            limit,
            clauses: 0,
            analyzers: HashMap::new(),
        }
    }

    /// Count the values of `query`, a regex as one: see [`regex`](Self::regex).
    ///
    /// Read from the text as the caller wrote it, before a pass rewrites it or the grammar builds a
    /// tree of it.
    pub(crate) fn query(&mut self, query: &str) -> Result<(), StoreError> {
        // Text this short holds half as many clauses at most, of a few terms each, which spares an
        // ordinary query the count.
        if self.limit == 0 || query.len() <= self.limit && !query.contains('/') {
            return Ok(());
        }
        let limit = self.limit;
        let cost = self.cost(Lexer::new(query), query, |cost| cost.clauses > limit);
        self.clauses = cost.clauses;
        self.check(cost.clauses)
    }

    /// Count what `automaton` takes past the one clause it was counted for.
    pub(crate) fn regex(&mut self, automaton: &TermAutomaton) -> Result<(), StoreError> {
        self.clauses += automaton.bytes().div_ceil(CLAUSE_BYTES).saturating_sub(1);
        self.check(self.clauses)
    }

    /// Hold the text the grammar is about to read, as it reads it, to the terms the clauses may take.
    ///
    /// Text that is no query can be cut one way by the passes and another by the grammar, `\` before a
    /// line break in front of a field's name for one, and what was read as one value is then many. It
    /// is the terms that are held to, because the passes add clauses of their own: a bare `pre*` is a
    /// range on each default field by now.
    pub(crate) fn rewritten(&mut self, text: &str) -> Result<(), StoreError> {
        if self.limit == 0 || text.len() <= self.limit {
            return Ok(());
        }
        let terms = self.rewritten_terms(text);
        self.check(terms.div_ceil(CLAUSE_TERMS))
    }

    /// The terms of `text` as the grammar reads it, or as many as pass the limit.
    pub(crate) fn rewritten_terms(&mut self, text: &str) -> usize {
        let most = self.limit.saturating_mul(CLAUSE_TERMS);
        let lexer = Lexer::as_the_grammar(text);
        self.cost(lexer, text, |cost| cost.terms > most).terms
    }

    /// Counting stops at the limit, so what the refusal names is the least the query holds.
    fn check(&self, clauses: usize) -> Result<(), StoreError> {
        if self.limit == 0 || clauses <= self.limit {
            return Ok(());
        }
        let refusal = tantivy::query::QueryParserError::SyntaxError(format!(
            "query holds at least {clauses} clauses, past this node's limit of {} ([search] \
             max_query_clauses); each word, phrase, range and regex is one, and a phrase of more than \
             {CLAUSE_TERMS} words or a large regex several; a set of any length, `field: IN [a b c]`, is \
             one, except at a path of a json field and on a trigram field, where each of its values is \
             one",
            self.limit
        ));
        Err(StoreError::QueryParser(refusal))
    }

    /// What the values `lexer` reads count for. Once the cost is `past` the limit the values left count
    /// one each, unread.
    fn cost(&mut self, lexer: Lexer<'_>, query: &str, past: impl Fn(&Cost) -> bool) -> Cost {
        let mut cost = Cost::default();
        for piece in lexer {
            let Piece::Operand(operand) = piece else {
                continue;
            };
            // The grammar reads nothing in some of them.
            if operand.leaf == Leaf::Group || operand.value.is_empty() {
                continue;
            }
            cost.add(match past(&cost) {
                true => Cost::of(1),
                false => self.value(query, &operand),
            });
        }
        cost
    }

    fn value(&mut self, query: &str, operand: &Operand) -> Cost {
        let value = &query[operand.value.clone()];
        let field = operand
            .field
            .clone()
            .map(|written| self.column(&field_name(&query[written])));
        // Of all that is not a word, only a set starts with a letter, and only a phrase with a quote.
        match (operand.leaf, value.as_bytes()[0]) {
            (Leaf::Text, b'I') => match field.flatten() {
                Some(column) if column.splits_sets => {
                    let mut cost = Cost::default();
                    for element in Lexer::verbatim(value) {
                        cost.add(Cost::of(self.terms(column.field, &value[element])));
                    }
                    match cost.clauses {
                        0 => Cost::of(1),
                        _ => cost,
                    }
                }
                _ => Cost::of(1),
            },
            (Leaf::Text, b'"' | b'\'') | (Leaf::Word, _) => Cost::of(match field {
                Some(column) => column.map_or(1, |column| self.terms(column.field, value)),
                None => {
                    let fields = self.default_fields;
                    let terms: usize = fields.iter().map(|field| self.terms(*field, value)).sum();
                    terms.max(1)
                }
            }),
            _ => Cost::of(1),
        }
    }

    /// The terms `value` is looked up as in `field`.
    fn terms(&mut self, field: Field, value: &str) -> usize {
        let analyzer = self
            .analyzers
            .entry(field)
            .or_insert_with(|| self.index.tokenizer_for_field(field).ok());
        let Some(analyzer) = analyzer else {
            return 1;
        };
        let past = self.limit.saturating_mul(CLAUSE_TERMS);
        let mut stream = analyzer.token_stream(value);
        let mut terms = 0;
        while terms <= past && stream.advance() {
            terms += 1;
        }
        terms.max(1)
    }

    /// The column a clause on `name` runs over: the field of that name, or the json field `name` is a
    /// path in.
    fn column(&self, name: &str) -> Option<Column> {
        if let Ok(field) = self.columns.get_field(name) {
            return Some(Column {
                field,
                splits_sets: holds_trigrams(self.columns.get_field_entry(field)),
            });
        }
        let holds_path = |column: &str| {
            name.strip_prefix(column)
                .is_some_and(|path| path.starts_with('.'))
        };
        self.columns
            .fields()
            .find(|(_, entry)| {
                matches!(entry.field_type(), FieldType::JsonObject(_)) && holds_path(entry.name())
            })
            .map(|(field, _)| Column {
                field,
                splits_sets: true,
            })
    }
}

#[derive(Clone, Copy)]
struct Column {
    field: Field,
    /// Whether a set on it is built as a clause for each element.
    splits_sets: bool,
}

#[cfg(test)]
mod tests {
    use tantivy::schema::{STRING, TEXT, TextFieldIndexing, TextOptions};

    use super::*;
    use crate::query::TRIGRAM;

    fn index() -> Index {
        let mut schema = Schema::builder();
        schema.add_text_field("title", TEXT);
        schema.add_text_field("body", TEXT);
        schema.add_text_field("k8s.node", STRING);
        schema.add_json_field("cells", TEXT);
        schema.add_json_field("k8s", TEXT);
        let windows = TextFieldIndexing::default().set_tokenizer(TRIGRAM);
        let windows = TextOptions::default().set_indexing_options(windows);
        schema.add_text_field("code", windows);
        let index = Index::create_in_ram(schema.build());
        crate::analysis::register_tokenizers(&index);
        index
    }

    /// The clauses `query` holds, a value that names no field looked up in the first `fields`.
    fn clauses(index: &Index, query: &str, fields: usize) -> usize {
        let defaults: Vec<Field> = index.schema().fields().map(|(field, _)| field).collect();
        let mut count = ClauseCount::new(index, &defaults[..fields], 1 << 20);
        count.cost(Lexer::new(query), query, |_| false).clauses
    }

    fn check(query: &str, limit: usize) -> Result<(), String> {
        let index = index();
        let mut count = ClauseCount::new(&index, &[], limit);
        count.query(query).map_err(|refusal| refusal.to_string())
    }

    #[test]
    fn a_clause_is_a_value_as_the_caller_wrote_it() {
        let index = index();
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
            for fields in [0, 2] {
                assert_eq!(clauses(&index, query, fields), expected, "{query}");
            }
        }
    }

    /// What a value is looked up as is its field's to say: the words of a text, the windows of a
    /// trigram field, one term of a string.
    #[test]
    fn a_value_of_many_terms_is_a_clause_for_each_128_of_them() {
        let index = index();
        let words = |count: usize| format!("\"{}\"", vec!["w"; count].join(" "));
        let path = vec!["w"; 129].join("/");
        for (query, fields, expected) in [
            (format!("title:{}", words(128)), 0, 1),
            (format!("title:{}", words(129)), 0, 2),
            (format!("title:{}~3 title:a", words(1270)), 0, 11),
            (format!("title:{path}"), 0, 2),
            (format!("title:\\{path}"), 0, 2),
            (format!("k8s\\.node:{}", words(1280)), 0, 1),
            (format!("cells.unit:{}", words(1280)), 0, 10),
            (format!("cells.unit: IN [a {}]", words(1280)), 0, 11),
            (format!("title: IN [a {}]", words(1280)), 0, 1),
            // A trigram for each character but the last two.
            (format!("code:{}", "x".repeat(130)), 0, 1),
            (format!("code:{}", "x".repeat(131)), 0, 2),
            // In each default field.
            (words(128), 1, 1),
            (words(128), 2, 2),
        ] {
            assert_eq!(clauses(&index, &query, fields), expected, "{query:.40}");
        }
    }

    #[test]
    fn a_query_at_the_limit_runs_and_one_past_it_is_refused() {
        let words = |count: usize| vec!["w"; count].join(" ");
        assert!(check(&words(5), 5).is_ok());
        let refusal = check(&words(6), 5).unwrap_err();
        assert!(refusal.contains("at least 6 clauses"), "{refusal}");
        assert!(refusal.contains("max_query_clauses"), "{refusal}");
        assert!(check(&words(100_000), 0).is_ok());

        let phrase = |count: usize| format!("title:\"{}\"", words(count));
        assert!(check(&phrase(5 * CLAUSE_TERMS), 5).is_ok());
        assert!(check(&phrase(5 * CLAUSE_TERMS + 1), 5).is_err());
    }

    /// A bare prefix written out for three default fields is still one clause of the caller's. Text
    /// that only the grammar reads as many clauses is held to what they take.
    #[test]
    fn the_rewritten_text_is_held_to_the_terms_the_clauses_may_take() {
        let index = index();
        let check = |text: &str, limit| ClauseCount::new(&index, &[], limit).rewritten(text);
        let prefix = "(a:[p TO q} OR b:[p TO q} OR c:[p TO q})";
        assert!(check(&[prefix; 5].join(" "), 5).is_ok());

        let words = format!("\\\ntitle:\"{}\"", vec!["w"; 5 * CLAUSE_TERMS].join(" "));
        assert_eq!(clauses(&index, &words, 0), 1);
        assert!(check(&words, 6).is_ok());
        assert!(check(&words, 4).is_err());
        assert!(check(&words, 0).is_ok());
    }

    #[test]
    fn a_regex_is_a_clause_for_each_256_kb_of_its_automaton() {
        let index = index();
        let count = |query: &str, limit| {
            let mut count = ClauseCount::new(&index, &[], limit);
            count.query(query)?;
            crate::term_regex::build_patterns(query, |regex| count.regex(regex))?;
            Ok::<usize, StoreError>(count.clauses)
        };
        let small = "title:/.*w12[a-z]{1,30}.*/ title:/(foo|bar)+[0-9]{4}/ title:/\\w+_reload/";
        assert_eq!(count(small, 1024).unwrap(), 3);
        // Every Unicode letter as it is, in a bracket that keeps it from being widened.
        let large = r"title:/[\p{L}--a]{1,12}/";
        let held = count(large, 1024).unwrap();
        assert!((2..=16).contains(&held), "{held}");
        assert!(count(large, held).is_ok());
        assert!(count(large, held - 1).is_err());
        // The same pattern is built once.
        assert_eq!(count(&format!("{large} {large}"), 1024).unwrap(), held + 1);
    }
}
