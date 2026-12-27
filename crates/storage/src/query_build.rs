//! The query a search runs, built from the grammar's tree one clause at a time.
//!
//! **A clause runs whole, or it is dropped and named.** Tantivy's own builder keeps what it could
//! make of a clause it only half understood: a range with one bad bound runs open at that end, a
//! value with no word in it leaves its conjunction as if it had not been written, and either way
//! the answer is a wider one than was asked for. Here the parser builds each clause alone, so what
//! it could not build is known clause by clause.
//!
//! **An exclusion takes from what stands beside it.** In a group of exclusions alone — `(-b)`, the
//! `NOT b` of `a OR NOT b` — that is every document, which tantivy fills in at the top of a query
//! and nowhere below it: nested, such a group matched nothing. [`complete_exclusions`] fills it
//! in, for the groups written that way. One that a dropped clause left with its exclusions alone
//! never had every document to take from, and does not get them.

use tantivy::query::{
    AllQuery, BooleanQuery, BoostQuery, EmptyQuery, Occur, Query, QueryParser, QueryParserError,
};
use tantivy::query_grammar::{
    Delimiter, UserInputAst, UserInputBound, UserInputLeaf, UserInputLiteral,
};
use tantivy::schema::{Field, Schema};

use crate::term_regex::{TermAutomata, TermRegexQuery};

pub(crate) type Members = Vec<(Option<Occur>, UserInputAst)>;

/// Whether `ast` is a group that says only what to leave out.
pub(crate) fn excludes_only(ast: &UserInputAst) -> bool {
    let UserInputAst::Clause(group) = ast else {
        return false;
    };
    let mut excluded = group
        .iter()
        .map(|(occur, _)| *occur == Some(Occur::MustNot));
    !group.is_empty() && excluded.all(|excluded| excluded)
}

/// `ast` with every document to take from, where it is exclusions alone.
fn from_everything(mut ast: UserInputAst) -> UserInputAst {
    if excludes_only(&ast)
        && let UserInputAst::Clause(group) = &mut ast
    {
        let everything = UserInputAst::Leaf(Box::new(UserInputLeaf::All));
        group.push((Some(Occur::Should), everything));
    }
    ast
}

/// Give every nested group of exclusions alone what it takes from: the clauses it is `AND`ed with,
/// or every document. The outermost group is left as written, for [`build`] to complete, so that
/// a delete by query, which reads this tree, sees a query that names nothing to match.
pub(crate) fn complete_exclusions(ast: UserInputAst) -> UserInputAst {
    match ast {
        UserInputAst::Clause(members) => {
            let members: Members = members
                .into_iter()
                .map(|(occur, member)| (occur, complete_exclusions(member)))
                .collect();
            // Beside a required clause an exclusion says the same without its group, and costs no
            // walk over every document.
            let joined = members
                .iter()
                .any(|(occur, member)| *occur == Some(Occur::Must) && !excludes_only(member));
            let mut completed = Vec::with_capacity(members.len());
            for (occur, member) in members {
                let joins = joined && occur == Some(Occur::Must) && excludes_only(&member);
                match member {
                    UserInputAst::Clause(group) if joins => completed.extend(group),
                    member => completed.push((occur, from_everything(member))),
                }
            }
            UserInputAst::Clause(completed)
        }
        UserInputAst::Boost(inner, boost) => {
            let inner = from_everything(complete_exclusions(*inner));
            UserInputAst::Boost(Box::new(inner), boost)
        }
        leaf => leaf,
    }
}

/// Build `ast`, whose nested exclusions are complete, with `parser`; `None` when nothing the query
/// asked to match is left to run. What is dropped is named in `errors`, where the parser says why,
/// and in `notes`.
///
/// `exclusions` is whether the whole query is exclusions as it was written, which take from every
/// document.
pub(crate) fn build(
    parser: &QueryParser,
    schema: &Schema,
    regexes: &TermAutomata,
    ast: UserInputAst,
    exclusions: bool,
    errors: &mut Vec<QueryParserError>,
    notes: &mut Vec<String>,
) -> Option<Box<dyn Query>> {
    let mut builder = Builder {
        parser,
        schema,
        regexes,
        errors,
        notes,
    };
    match builder.part(ast) {
        Part::Runs(query) => Some(query),
        Part::Exclusions(mut group) if exclusions => {
            group.push((Occur::Should, Box::new(AllQuery)));
            Some(Box::new(BooleanQuery::new(group)))
        }
        Part::FindsNothing(value) => {
            builder.no_words(&value);
            None
        }
        Part::Exclusions(_) | Part::Dropped => None,
    }
}

/// One node of the tree, built.
enum Part {
    Runs(Box<dyn Query>),
    /// Exclusions alone, whose group lost the clauses they were written beside.
    Exclusions(Vec<(Occur, Box<dyn Query>)>),
    /// A value with no word in it, named here: it finds nothing. An alternative that finds nothing
    /// is no loss, and neither is an exclusion, so only a required one is dropped and noted.
    FindsNothing(String),
    /// Dropped, and named already.
    Dropped,
}

struct Builder<'a> {
    parser: &'a QueryParser,
    schema: &'a Schema,
    regexes: &'a TermAutomata,
    errors: &'a mut Vec<QueryParserError>,
    notes: &'a mut Vec<String>,
}

impl Builder<'_> {
    fn part(&mut self, ast: UserInputAst) -> Part {
        match ast {
            UserInputAst::Leaf(leaf) => self.leaf(*leaf),
            UserInputAst::Boost(inner, boost) => match self.part(*inner) {
                Part::Runs(query) => {
                    let boost = boost.into_inner() as tantivy::Score;
                    Part::Runs(Box::new(BoostQuery::new(query, boost)))
                }
                rest => rest,
            },
            UserInputAst::Clause(members) => self.group(members),
        }
    }

    fn group(&mut self, members: Members) -> Part {
        let mut parts: Vec<(Occur, Box<dyn Query>)> = Vec::with_capacity(members.len());
        let mut finds_nothing = None;
        for (occur, member) in members {
            let occur = occur.unwrap_or(Occur::Should);
            match self.part(member) {
                Part::Runs(query) => parts.push((occur, query)),
                // `AND`ed, what a group leaves out is left out of the whole.
                Part::Exclusions(group) if occur == Occur::Must => parts.extend(group),
                Part::FindsNothing(value) if occur == Occur::Must => self.no_words(&value),
                Part::FindsNothing(value) => finds_nothing = finds_nothing.or(Some(value)),
                Part::Exclusions(_) | Part::Dropped => {}
            }
        }
        if parts.iter().any(|(occur, _)| *occur != Occur::MustNot) {
            return Part::Runs(Box::new(BooleanQuery::new(parts)));
        }
        match finds_nothing {
            Some(value) => Part::FindsNothing(value),
            None if parts.is_empty() => Part::Dropped,
            None => Part::Exclusions(parts),
        }
    }

    fn leaf(&mut self, leaf: UserInputLeaf) -> Part {
        // With a json field among the default ones, the parser reads a name the schema does not
        // have as a path in that field, and the clause runs and finds nothing.
        if let Some(name) = named(&leaf)
            && self.schema.find_field(name).is_none()
        {
            let unknown = QueryParserError::FieldDoesNotExist(name.to_string());
            self.errors.push(unknown);
            return Part::Dropped;
        }
        if let UserInputLeaf::Regex { field, pattern } = &leaf
            && let Some(part) = self.regex(field.as_deref(), pattern)
        {
            return part;
        }
        let leaf = match (self.json_path(&leaf), leaf) {
            (
                Some((column, path)),
                UserInputLeaf::Range {
                    field: Some(field),
                    lower,
                    upper,
                },
            ) => return self.range_at_path(&field, column, &path, &lower, &upper),
            // Each element as the value it is alone: by its words, a number or a date.
            (Some(_), UserInputLeaf::Set { field, elements }) => {
                return self.group(alternatives(field, elements));
            }
            (
                None,
                UserInputLeaf::Set {
                    field: Some(field),
                    elements,
                },
            ) => return self.set(field, elements),
            (_, leaf) => leaf,
        };
        let value = match &leaf {
            UserInputLeaf::Literal(literal) => Some(match &literal.field_name {
                Some(name) => format!("{name}:{:?}", literal.phrase),
                None => format!("{:?}", literal.phrase),
            }),
            _ => None,
        };
        let (query, errors) = self.leaf_query(leaf);
        // Half a clause is none: a range keeps the bound that could be read.
        if !errors.is_empty() {
            self.errors.extend(errors);
            return Part::Dropped;
        }
        match value {
            Some(value) if query.is::<EmptyQuery>() => Part::FindsNothing(value),
            _ => Part::Runs(query),
        }
    }

    /// The json field a leaf names, and the path inside it.
    fn json_path(&self, leaf: &UserInputLeaf) -> Option<(Field, String)> {
        let (field, path) = self.schema.find_field(named(leaf)?)?;
        let json = self.schema.get_field_entry(field).field_type().is_json();
        (json && !path.is_empty()).then(|| (field, path.to_string()))
    }

    /// The regex of a clause on a text or string field; on any other the parser says why it cannot run.
    /// The parser is not given one to build: see [`crate::term_regex`].
    fn regex(&mut self, name: Option<&str>, pattern: &str) -> Option<Part> {
        let (field, _) = self.schema.find_field(name?)?;
        if !self.schema.get_field_entry(field).field_type().is_str() {
            return None;
        }
        let reason = match self.regexes.get(pattern) {
            Some(Ok(automaton)) => {
                let automaton = automaton.clone();
                return Some(Part::Runs(Box::new(TermRegexQuery { field, automaton })));
            }
            Some(Err(reason)) => reason,
            None => "it was not built",
        };
        let invalid = QueryParserError::UnsupportedQuery(format!("Invalid regex: {reason}"));
        self.errors.push(invalid);
        Some(Part::Dropped)
    }

    fn range_at_path(
        &mut self,
        name: &str,
        field: Field,
        path: &str,
        lower: &UserInputBound,
        upper: &UserInputBound,
    ) -> Part {
        match crate::json_range::range_at_path(self.schema, field, path, lower, upper) {
            Some(query) => Part::Runs(query),
            None => {
                self.notes.push(format!(
                    "the range on `{name}` is bounded by a boolean, which has no order, so the \
                         clause was dropped; match it, `{name}:true`"
                ));
                Part::Dropped
            }
        }
    }

    fn leaf_query(&self, leaf: UserInputLeaf) -> (Box<dyn Query>, Vec<QueryParserError>) {
        self.parser
            .build_query_from_user_input_ast_lenient(UserInputAst::Leaf(Box::new(leaf)))
    }

    /// A set is any of its elements, so it runs with those its field can hold, the others named.
    fn set(&mut self, field: String, elements: Vec<String>) -> Part {
        let set = |elements| UserInputLeaf::Set {
            field: Some(field.clone()),
            elements,
        };
        let (query, errors) = self.leaf_query(set(elements.clone()));
        if errors.is_empty() {
            return match elements.is_empty() {
                false => Part::Runs(query),
                true => Part::FindsNothing(format!("{field}: IN []")),
            };
        }
        // A name the index cannot search is the clause's fault, not an element's.
        if let Some(error) = errors
            .iter()
            .position(|error| matches!(error, QueryParserError::FieldNotIndexed(_)))
        {
            self.errors
                .push(errors.into_iter().nth(error).expect("found above"));
            return Part::Dropped;
        }
        let (held, foreign): (Vec<String>, Vec<String>) = elements
            .into_iter()
            .partition(|element| self.leaf_query(set(vec![element.clone()])).1.is_empty());
        let foreign: Vec<String> = foreign.iter().map(|value| format!("`{value}`")).collect();
        let foreign = foreign.join(", ");
        if held.is_empty() {
            self.notes.push(format!(
                "`{field}` can hold none of the values in its set — {foreign} — so the clause \
                     was dropped"
            ));
            return Part::Dropped;
        }
        self.notes.push(format!(
            "the set on `{field}` ran without {foreign}, which the field cannot hold: a set \
                 takes single values of the field's type, and on a text field single words"
        ));
        Part::Runs(self.leaf_query(set(held)).0)
    }

    fn no_words(&mut self, value: &str) {
        self.notes.push(format!(
            "`{value}` holds nothing the index could match, no letter and no digit, so the \
                 clause was dropped"
        ));
    }
}

/// Any of `elements` as values of `field`.
pub(crate) fn alternatives(field: Option<String>, elements: Vec<String>) -> Members {
    let literal = |phrase| UserInputLiteral {
        field_name: field.clone(),
        phrase,
        delimiter: Delimiter::DoubleQuotes,
        slop: 0,
        prefix: false,
    };
    elements
        .into_iter()
        .map(|element| UserInputLeaf::Literal(literal(element)))
        .map(|leaf| (Some(Occur::Should), UserInputAst::Leaf(Box::new(leaf))))
        .collect()
}

/// The field a leaf names.
fn named(leaf: &UserInputLeaf) -> Option<&str> {
    match leaf {
        UserInputLeaf::Literal(literal) => literal.field_name.as_deref(),
        UserInputLeaf::Range { field, .. }
        | UserInputLeaf::Set { field, .. }
        | UserInputLeaf::Regex { field, .. } => field.as_deref(),
        UserInputLeaf::Exists { field } => Some(field),
        UserInputLeaf::All => None,
    }
}

#[cfg(test)]
mod tests {
    use tantivy::collector::DocSetCollector;
    use tantivy::schema::{INDEXED, NumericOptions, STRING, TEXT};
    use tantivy::{Index, TantivyDocument};

    use super::*;
    use crate::nesting::parse_lenient;

    const WORDS: [&str; 4] = ["a", "b", "c", "d"];

    /// Sixteen documents, `n` holding the words of its set bits, and a json field among the default
    /// ones when `json`.
    fn index(json: bool) -> (Index, QueryParser) {
        let mut schema = Schema::builder();
        let words = schema.add_text_field("w", TEXT);
        let number = schema.add_u64_field("n", NumericOptions::from(INDEXED));
        schema.add_text_field("tag", STRING);
        let cells = schema.add_json_field("cells", TEXT);
        let index = Index::create_in_ram(schema.build());
        let mut writer = index.writer_with_num_threads(1, 15_000_000).unwrap();
        for n in 0..16u64 {
            let mut doc = TantivyDocument::new();
            let held: Vec<&str> = (0..4)
                .filter(|i| n >> i & 1 == 1)
                .map(|i| WORDS[i])
                .collect();
            doc.add_text(words, held.join(" "));
            doc.add_u64(number, n);
            writer.add_document(doc).unwrap();
        }
        writer.commit().unwrap();
        let defaults = if json {
            vec![words, cells]
        } else {
            vec![words]
        };
        let mut parser = QueryParser::for_index(&index, defaults);
        parser.allow_regexes();
        (index, parser)
    }

    struct Answer {
        /// `None` when nothing was left to run.
        found: Option<Vec<u32>>,
        lost: Vec<String>,
    }

    fn ask((index, parser): &(Index, QueryParser), query: &str) -> Answer {
        let ast = complete_exclusions(parse_lenient(query).0);
        let exclusions = excludes_only(&ast);
        let (mut errors, mut notes) = (Vec::new(), Vec::new());
        let built = build(
            parser,
            &index.schema(),
            &TermAutomata::new(),
            ast,
            exclusions,
            &mut errors,
            &mut notes,
        );
        let searcher = index.reader().unwrap().searcher();
        let found = built.map(|query| {
            let mut docs: Vec<u32> = searcher
                .search(&query, &DocSetCollector)
                .unwrap()
                .iter()
                .map(|address| address.doc_id)
                .collect();
            docs.sort_unstable();
            docs
        });
        let lost = errors
            .iter()
            .map(ToString::to_string)
            .chain(notes)
            .collect();
        Answer { found, lost }
    }

    fn holding(test: impl Fn(u32) -> bool) -> Vec<u32> {
        (0..16).filter(|n| test(*n)).collect()
    }

    enum Expression {
        Word(usize),
        Not(Box<Expression>),
        And(Vec<Expression>),
        Or(Vec<Expression>),
        /// `a b -c`: any of the first, none of the second.
        Beside(Vec<Expression>, Vec<Expression>),
    }

    impl Expression {
        fn random(below: &mut impl FnMut(usize) -> usize, depth: usize) -> Self {
            let kind = if depth == 0 { 0 } else { below(6) };
            // No part twice, which the grammar would take for one.
            let mut some = |least: usize| {
                let mut parts: Vec<Self> = Vec::new();
                for _ in 0..least + below(2) {
                    let part = Self::random(below, depth - 1);
                    if parts.iter().all(|other| other.text() != part.text()) {
                        parts.push(part);
                    }
                }
                parts
            };
            match kind {
                0 | 1 => Self::Word(below(4)),
                2 => Self::Not(Box::new(Self::random(below, depth - 1))),
                3 | 4 => match (some(2), kind) {
                    (mut one, _) if one.len() == 1 => one.remove(0),
                    (all, 3) => Self::And(all),
                    (any, _) => Self::Or(any),
                },
                _ => {
                    // A `NOT` beside another clause is an exclusion, in brackets or not.
                    let (none, any): (Vec<_>, Vec<_>) = some(1)
                        .into_iter()
                        .partition(|part| matches!(part, Self::Not(_)));
                    match any.is_empty() {
                        true => Self::Word(below(4)),
                        false => Self::Beside(any, none.into_iter().chain(some(1)).collect()),
                    }
                }
            }
        }

        fn holds(&self, n: u32) -> bool {
            match self {
                Self::Word(word) => n >> word & 1 == 1,
                Self::Not(inner) => !inner.holds(n),
                Self::And(all) => all.iter().all(|part| part.holds(n)),
                Self::Or(any) => any.iter().any(|part| part.holds(n)),
                Self::Beside(any, none) => {
                    any.iter().any(|part| part.holds(n)) && !none.iter().any(|part| part.holds(n))
                }
            }
        }

        /// As an operand: a word, or in brackets, with a `NOT` or a `-` in front.
        fn operand(&self, minus: bool) -> String {
            match self {
                Self::Word(word) => WORDS[*word].to_string(),
                Self::Not(inner) if minus => format!("-{}", inner.grouped()),
                Self::Not(inner) => format!("NOT {}", inner.operand(false)),
                _ => self.grouped(),
            }
        }

        fn grouped(&self) -> String {
            match self {
                Self::Word(word) => WORDS[*word].to_string(),
                _ => format!("({})", self.text()),
            }
        }

        fn text(&self) -> String {
            let joined = |parts: &[Self], by: &str| {
                let parts: Vec<String> = parts
                    .iter()
                    .enumerate()
                    .map(|(at, part)| part.operand(at % 2 == 1))
                    .collect();
                parts.join(by)
            };
            match self {
                Self::Word(_) | Self::Not(_) => self.operand(false),
                Self::And(all) => joined(all, " AND "),
                Self::Or(any) => joined(any, " OR "),
                Self::Beside(any, none) => {
                    let any = any.iter().map(Self::grouped);
                    let none = none.iter().map(|part| format!("-{}", part.grouped()));
                    any.chain(none).collect::<Vec<_>>().join(" ")
                }
            }
        }
    }

    /// `NOT`, `-`, `AND`, `OR` and brackets in any arrangement find what they read as.
    #[test]
    fn exclusions_find_what_they_read_as() {
        let index = index(false);
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut below = |n: usize| {
            state ^= state >> 12;
            state ^= state << 25;
            state ^= state >> 27;
            (state.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 33) as usize % n
        };
        for _ in 0..3_000 {
            let expression = Expression::random(&mut below, 3);
            let wanted = holding(|n| expression.holds(n));
            let text = expression.text();
            for query in [text.clone(), format!("w:({text})")] {
                let answer = ask(&index, &query);
                assert_eq!(answer.found.as_ref(), Some(&wanted), "{query}");
                assert_eq!(answer.lost, [""; 0], "{query}");
            }
        }
    }

    /// A clause that cannot run whole does not run in part, and is named once.
    #[test]
    fn a_clause_runs_whole_or_is_dropped_and_named() {
        let a = holding(|n| n & 1 == 1);
        for json in [false, true] {
            let index = index(json);
            for clause in [
                "nosuch:x",
                "nosuch:x^2",
                "nosuch:[1 TO 2]",
                "nosuch: IN [1 2]",
                "n:[3 TO abc]",
                "n:[abc TO 3]",
                "n:abc",
                "n: IN [abc def]",
                "w:\"=>\"",
                "\"=>\"^3",
                "(\"=>\" OR w:\"!!\")",
                "(-nosuch:x)",
                "w:/a(/",
            ] {
                let answer = ask(&index, &format!("a AND {clause}"));
                assert_eq!(answer.found.as_ref(), Some(&a), "{clause}, json {json}");
                assert_eq!(answer.lost.len(), 1, "{clause}: {:?}", answer.lost);
                if clause != "(-nosuch:x)" {
                    let answer = ask(&index, clause);
                    assert_eq!(answer.found, None, "{clause}, json {json}");
                    assert!(!answer.lost.is_empty(), "{clause}");
                }
            }
        }
    }

    /// A value that finds nothing takes nothing from a disjunction and nothing from an exclusion, so
    /// there it goes without a note.
    #[test]
    fn a_value_without_a_word_is_no_loss_as_an_alternative() {
        let index = index(false);
        let a = holding(|n| n & 1 == 1);
        for query in [
            "a OR \"=>\"",
            "a & \"=>\"",
            "a -\"=>\"",
            "a OR (\"=>\" OR \"!\")",
        ] {
            let answer = ask(&index, query);
            assert_eq!(answer.found.as_ref(), Some(&a), "{query}");
            assert_eq!(answer.lost, [""; 0], "{query}");
        }
    }

    /// A set runs with the elements its field can hold, and names the others.
    #[test]
    fn a_set_runs_without_what_its_field_cannot_hold() {
        let index = index(false);
        let answer = ask(&index, "n: IN [3 abc 5]");
        assert_eq!(answer.found, Some(vec![3, 5]));
        assert_eq!(answer.lost.len(), 1);
        assert!(answer.lost[0].contains("`abc`"), "{:?}", answer.lost);
        let answer = ask(&index, "w: IN [a \"b c\"]");
        assert_eq!(answer.found, Some(holding(|n| n & 1 == 1)));
        assert!(answer.lost[0].contains("`b c`"), "{:?}", answer.lost);
    }

    /// Exclusions left without the clause they were written beside do not take from every document.
    #[test]
    fn exclusions_take_from_every_document_only_as_written() {
        let index = index(false);
        let not_b = holding(|n| n & 2 == 0);
        for query in ["-b", "NOT b", "NOT (b)", "-b -nosuch:x"] {
            assert_eq!(ask(&index, query).found.as_ref(), Some(&not_b), "{query}");
        }
        assert_eq!(ask(&index, "nosuch:x AND NOT b").found, None);
        let a = holding(|n| n & 1 == 1);
        let answer = ask(&index, "a OR (nosuch:x AND NOT b)");
        assert_eq!(answer.found, Some(a));
        assert_eq!(answer.lost.len(), 1);
        let answer = ask(&index, "a AND (nosuch:x AND NOT b)");
        assert_eq!(answer.found, Some(holding(|n| n & 3 == 1)));
    }
}
