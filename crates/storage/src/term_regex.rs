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
//! - **What a pattern costs.** Its automaton says how much memory it takes, and it counts for that much
//!   against the clauses a query may hold ([`crate::clause_limit`]); an ordinary one is one clause. A
//!   pattern longer than [`MAX_PATTERN_CHARS`], or one whose automaton passes [`MAX_AUTOMATON_BYTES`],
//!   refuses the query. tantivy's own builder is not used: it keeps 4 KB for each state where this one
//!   keeps a few bytes, is ten times as slow, and recurses once for each step of a chain of optional
//!   ones, which ran a read thread out of its stack.
//! - **What a wide class compiles to.** A Unicode class of hundreds of ranges — `\w`, `\W`, `\p{L}` —
//!   takes a hundred times the memory of a plain one, and `\w{1,64}` passes the bound. [`widen_classes`]
//!   writes each such class as its ASCII part and every non-ASCII character. A term `\w` matched still
//!   matches; a term holding a non-ASCII symbol (`–`, `€`, `²`) can match too.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use regex_automata::dfa::{Automaton as _, StartKind, dense};
use regex_automata::nfa::thompson;
use regex_automata::util::primitives::StateID;
use regex_automata::{Anchored, MatchKind};
use tantivy::query::{AutomatonWeight, EnableScoring, Query, Weight};
use tantivy::query_grammar::{UserInputAst, UserInputLeaf};
use tantivy::schema::Field;

use crate::StoreError;
use crate::query::rewrite_clauses;
use crate::schema::{IndexSchema, TantivyFieldType};

/// Longest pattern, in characters, a term regex may be.
pub(crate) const MAX_PATTERN_CHARS: usize = 1024;

/// The largest automaton a pattern may make. Patterns written by hand stay under a tenth of it.
const MAX_AUTOMATON_BYTES: usize = 4 << 20;

/// The most memory a pattern may take with its repetitions written out, the step before the automaton.
/// It bounds the time as well: `((a?)?){100000}` is given up within milliseconds.
const MAX_BUILD_BYTES: usize = 2 << 20;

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

/// Bytes of the path `text` opens with, or `None` when that is a regex literal: one whose closing
/// slash is followed by whitespace, a `)` or the end. A path is a word, and ends as one does.
pub(crate) fn path_len(text: &str) -> Option<usize> {
    let ends = |c: char| c.is_whitespace() || c == ')';
    if regex_len(text).is_some_and(|end| text[end..].chars().next().is_none_or(ends)) {
        return None;
    }
    let mut escaped = false;
    let end = text.find(|c: char| {
        let end = !escaped && ends(c);
        escaped = !escaped && c == '\\';
        end
    });
    Some(end.unwrap_or(text.len()))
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
    let text = rewrite_clauses(query, |field, value| {
        if !value.starts_with('/') || path_len(value).is_none() {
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
        next += 1;
        let placeholder = format!("pathvalue{next}");
        out.notes.push(format!(
            "`{field}:{value}` opens with `/` but is not a regex — a regex ends where its clause \
             does, `{field}:/pattern/`, so the clause was dropped; quote a path stored as text, \
             `{field}:\"{value}\"`"
        ));
        out.dropped.insert((field.to_string(), placeholder.clone()));
        out.written.push((placeholder.clone(), value.to_string()));
        Some((None, placeholder))
    });
    out.text = text;
    out
}

/// A pattern built to run over a field's terms, matching a term whole.
#[derive(Debug)]
pub(crate) struct TermAutomaton {
    dfa: dense::DFA<Vec<u32>>,
    start: StateID,
}

/// Why a pattern was not built.
#[derive(Debug)]
enum Unbuilt {
    /// It passes [`MAX_AUTOMATON_BYTES`] or [`MAX_BUILD_BYTES`].
    TooLarge,
    /// It is not a pattern, or none that can run over terms.
    Invalid(String),
}

impl TermAutomaton {
    fn build(pattern: &str) -> Result<Self, Unbuilt> {
        let parsed = regex_syntax::Parser::new()
            .parse(&widen_classes(pattern))
            .map_err(|error| Unbuilt::Invalid(error.to_string()))?;
        if !parsed.properties().look_set().is_empty() {
            let reason = "a regex matches a whole term, and takes no `^`, `$` or `\\b`";
            return Err(Unbuilt::Invalid(reason.to_string()));
        }
        let nfa = thompson::Config::new()
            .nfa_size_limit(Some(MAX_BUILD_BYTES))
            .which_captures(thompson::WhichCaptures::None);
        let nfa = thompson::Compiler::new()
            .configure(nfa)
            .build_from_hir(&parsed)
            .map_err(|_| Unbuilt::TooLarge)?;
        let dfa = dense::Config::new()
            .start_kind(StartKind::Anchored)
            .match_kind(MatchKind::All)
            .dfa_size_limit(Some(MAX_AUTOMATON_BYTES))
            .determinize_size_limit(Some(MAX_AUTOMATON_BYTES));
        let dfa = dense::Builder::new()
            .configure(dfa)
            .build_from_nfa(&nfa)
            .map_err(|_| Unbuilt::TooLarge)?;
        // Every pattern that looks at nothing around it has one.
        let start = dfa.universal_start_state(Anchored::Yes);
        let start = start.ok_or(Unbuilt::TooLarge)?;
        Ok(Self { dfa, start })
    }

    /// The memory it takes for as long as the query runs.
    pub(crate) fn bytes(&self) -> usize {
        self.dfa.memory_usage()
    }
}

impl tantivy_fst::Automaton for TermAutomaton {
    type State = StateID;

    fn start(&self) -> StateID {
        self.start
    }

    // The automaton tells a match one byte late, or at the end of the text.
    fn is_match(&self, state: &StateID) -> bool {
        self.dfa.is_match_state(self.dfa.next_eoi_state(*state))
    }

    fn can_match(&self, state: &StateID) -> bool {
        !self.dfa.is_dead_state(*state)
    }

    fn accept(&self, state: &StateID, byte: u8) -> StateID {
        self.dfa.next_state(*state, byte)
    }
}

/// The documents with a term of `field` that `automaton` matches.
#[derive(Debug, Clone)]
pub(crate) struct TermRegexQuery {
    pub(crate) field: Field,
    pub(crate) automaton: Arc<TermAutomaton>,
}

impl Query for TermRegexQuery {
    fn weight(&self, _scoring: EnableScoring<'_>) -> tantivy::Result<Box<dyn Weight>> {
        let automaton = self.automaton.clone();
        Ok(Box::new(AutomatonWeight::<TermAutomaton>::new(
            self.field, automaton,
        )))
    }
}

/// The patterns of a query, each built, or why it was not.
pub(crate) type TermAutomata = HashMap<String, Result<Arc<TermAutomaton>, String>>;

/// Build the patterns of `text`, the query as the grammar reads it. Each is given to `count`, which
/// refuses the query once its patterns take too much.
///
/// A pattern past a cap refuses the query too. One that is merely invalid has its clause dropped, with
/// the reason, as any clause that cannot run ([`crate::query_build`]).
pub(crate) fn build_patterns(
    text: &str,
    mut count: impl FnMut(&TermAutomaton) -> Result<(), StoreError>,
) -> Result<TermAutomata, StoreError> {
    let mut patterns = TermAutomata::new();
    if !text.contains('/') {
        return Ok(patterns);
    }
    let (ast, _) = crate::nesting::parse_lenient(text);
    let mut written = Vec::new();
    visit(&ast, &mut |pattern| written.push(pattern.to_string()));
    for pattern in written {
        if patterns.contains_key(&pattern) {
            continue;
        }
        let length = pattern.chars().count();
        if length > MAX_PATTERN_CHARS {
            return Err(refusal(format!(
                "a regex of {length} characters is past the limit of {MAX_PATTERN_CHARS}"
            )));
        }
        let built = match TermAutomaton::build(&pattern) {
            Ok(automaton) => {
                count(&automaton)?;
                Ok(Arc::new(automaton))
            }
            Err(Unbuilt::Invalid(reason)) => Err(reason),
            Err(Unbuilt::TooLarge) => {
                return Err(refusal(
                    "a regex is too large: its automaton passes the size a search may build; write a \
                     shorter pattern or fewer alternatives and repetitions"
                        .to_string(),
                ));
            }
        };
        patterns.insert(pattern, built);
    }
    Ok(patterns)
}

fn refusal(message: String) -> StoreError {
    StoreError::QueryParser(tantivy::query::QueryParserError::SyntaxError(message))
}

/// A class with more non-ASCII ranges than this is widened: Unicode `\w` holds about 770 of
/// them, `\p{L}` about 650; `\d`, at about 70, builds in a millisecond and is left exact.
const WIDE_CLASS_RANGES: usize = 100;

/// Every non-ASCII character, as a class item.
const NON_ASCII: &str = r"\x{80}-\x{10FFFF}";

/// The pattern with each wide Unicode class (see [`WIDE_CLASS_RANGES`]) written as its ASCII part
/// and every non-ASCII character — a superset, so what the class matched it still matches. A
/// class only widens where that widens the pattern: not inside a negated bracket, nor on either
/// side of a class set operation (`&&`, `--`, `~~`). A pattern that does not parse is returned as
/// written, for the parser to report.
pub(crate) fn widen_classes(pattern: &str) -> Cow<'_, str> {
    use regex_syntax::ast::{self, Ast};

    // Cheap way out: a wide class is written with `\w`, `\W`, `\p` or `\P`.
    if !pattern.contains('\\') {
        return Cow::Borrowed(pattern);
    }
    let Ok(parsed) = ast::parse::Parser::new().parse(pattern) else {
        return Cow::Borrowed(pattern);
    };

    #[derive(Default)]
    struct Found {
        /// `(start, end, bracketed)` byte spans of the classes to widen; `bracketed` when the
        /// class is an item inside `[...]`, so the replacement carries no brackets of its own.
        spans: Vec<(usize, usize, bool)>,
        case_insensitive: bool,
    }

    fn flags(items: &[ast::FlagsItem], found: &mut Found) {
        let mut negated = false;
        for item in items {
            match item.kind {
                ast::FlagsItemKind::Negation => negated = true,
                ast::FlagsItemKind::Flag(ast::Flag::CaseInsensitive) if !negated => {
                    found.case_insensitive = true
                }
                _ => {}
            }
        }
    }

    fn walk(ast: &Ast, found: &mut Found) {
        match ast {
            Ast::ClassPerl(class) => {
                found
                    .spans
                    .push((class.span.start.offset, class.span.end.offset, false))
            }
            Ast::ClassUnicode(class) => {
                found
                    .spans
                    .push((class.span.start.offset, class.span.end.offset, false))
            }
            Ast::ClassBracketed(class) => bracket(class, found),
            Ast::Flags(set) => flags(&set.flags.items, found),
            Ast::Repetition(rep) => walk(&rep.ast, found),
            Ast::Group(group) => {
                if let ast::GroupKind::NonCapturing(f) = &group.kind {
                    flags(&f.items, found);
                }
                walk(&group.ast, found)
            }
            Ast::Alternation(alt) => alt.asts.iter().for_each(|a| walk(a, found)),
            Ast::Concat(concat) => concat.asts.iter().for_each(|a| walk(a, found)),
            _ => {}
        }
    }

    fn bracket(class: &ast::ClassBracketed, found: &mut Found) {
        if class.negated {
            return;
        }
        if let ast::ClassSet::Item(item) = &class.kind {
            class_item(item, found);
        }
    }

    fn class_item(item: &ast::ClassSetItem, found: &mut Found) {
        match item {
            ast::ClassSetItem::Perl(class) => {
                found
                    .spans
                    .push((class.span.start.offset, class.span.end.offset, true))
            }
            ast::ClassSetItem::Unicode(class) => {
                found
                    .spans
                    .push((class.span.start.offset, class.span.end.offset, true))
            }
            ast::ClassSetItem::Bracketed(class) => bracket(class, found),
            ast::ClassSetItem::Union(union) => {
                union.items.iter().for_each(|i| class_item(i, found))
            }
            _ => {}
        }
    }

    let mut found = Found::default();
    walk(&parsed, &mut found);
    if found.spans.is_empty() {
        return Cow::Borrowed(pattern);
    }

    let mut out = String::with_capacity(pattern.len() + 64);
    let mut at = 0;
    for (start, end, bracketed) in found.spans {
        let Some(ascii) = wide_ascii_part(&pattern[start..end], found.case_insensitive) else {
            continue;
        };
        out.push_str(&pattern[at..start]);
        if !bracketed {
            out.push('[');
        }
        out.push_str(&ascii);
        out.push_str(NON_ASCII);
        if !bracketed {
            out.push(']');
        }
        at = end;
    }
    if at == 0 {
        return Cow::Borrowed(pattern);
    }
    out.push_str(&pattern[at..]);
    Cow::Owned(out)
}

/// For one class written alone (`\w`, `\p{L}`), its ASCII ranges as class items when it is wide,
/// `None` when it is narrow enough to build as written.
fn wide_ascii_part(class: &str, case_insensitive: bool) -> Option<String> {
    use regex_syntax::hir::{Class, HirKind};
    use std::fmt::Write;

    let hir = regex_syntax::ParserBuilder::new()
        .case_insensitive(case_insensitive)
        .build()
        .parse(class)
        .ok()?;
    let HirKind::Class(Class::Unicode(set)) = hir.kind() else {
        return None;
    };
    let wide = set.ranges().iter().filter(|r| r.end() > '\x7f').count();
    if wide <= WIDE_CLASS_RANGES {
        return None;
    }
    let mut ascii = String::new();
    for range in set.ranges().iter().filter(|r| r.start() <= '\x7f') {
        let end = range.end().min('\x7f');
        let _ = write!(
            ascii,
            r"\x{{{:x}}}-\x{{{:x}}}",
            range.start() as u32,
            end as u32
        );
    }
    Some(ascii)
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

    fn build(pattern: &str) -> Result<TermAutomaton, String> {
        TermAutomaton::build(pattern).map_err(|unbuilt| format!("{unbuilt:?}"))
    }

    /// Whether `automaton` matches `term`, as the walk over a field's terms asks it: a term none of
    /// whose beginnings `can_match` is not reached.
    fn matches<A: tantivy_fst::Automaton>(automaton: &A, term: &str) -> bool {
        let mut state = automaton.start();
        for byte in term.bytes() {
            if !automaton.can_match(&state) {
                return false;
            }
            state = automaton.accept(&state, byte);
        }
        automaton.is_match(&state)
    }

    /// These took the stack of the thread they were built on, and the node with it, or ran for
    /// minutes.
    #[test]
    fn a_pattern_that_unrolls_to_too_much_is_refused_at_once() {
        let started = std::time::Instant::now();
        for pattern in [
            "((a?)?){100000}",
            "(a?){200000}",
            "(((a{1000}){1000}){1000}){1000}",
            // Nothing, four billion times over.
            r"[^\x00-\x{10FFFF}]{4000000000}",
            r"([^\x00-\x{10FFFF}]{4000000000}){4000000000}",
        ] {
            let refused = build_patterns(&format!("f:/{pattern}/"), |_| Ok(()));
            let refused = refused.expect_err(pattern).to_string();
            assert!(refused.contains("too large"), "{refused}");
        }
        let elapsed = started.elapsed();
        assert!(elapsed < std::time::Duration::from_secs(1), "{elapsed:?}");
    }

    #[test]
    fn a_pattern_a_search_can_build_is_let_through() {
        for pattern in [
            r"\d{4}-\d{2}-\d{2}",
            r"[^\w]+",
            r"[\w--_]+",
            r"\w+_reload",
            r"\w{1,64}",
            "[0-9a-f]{64}",
            "(foo|bar|baz)+.*",
            "a{900}",
            // tantivy's own builder refuses these.
            ".*error.{8}",
            ".{0,60}",
            "(([a-z]|[0-9])?){990}",
        ] {
            let built = build(pattern).expect(pattern);
            assert!(built.bytes() <= MAX_AUTOMATON_BYTES, "{pattern}");
        }
        for pattern in ["a(", "^a", "a$", r"a\b"] {
            let built = build_patterns(&format!("f:/{pattern}/"), |_| Ok(())).unwrap();
            assert!(built[pattern].is_err(), "{pattern}");
        }
    }

    /// The automaton matches what tantivy's own does, on patterns and terms put together at random.
    #[test]
    fn an_automaton_matches_what_the_pattern_says() {
        const PIECES: [&str; 14] = [
            "a", "b", "ž", ".", "[ab]", "[^a]", "[a-ž]", r"\d", "(a|bb)", "(ab)?", "b*", "(a|ž)+",
            "a{2,3}", "(b?a){2}",
        ];
        const LETTERS: [&str; 6] = ["a", "b", "ž", "1", "日", "-"];
        let mut seed = 0x2545_F491_4F6C_DD1D_u64;
        let mut next = |below: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % below as u64) as usize
        };
        let (mut matched, mut missed) = (0, 0);
        for _ in 0..400 {
            let mut pattern: String = (0..1 + next(4)).map(|_| PIECES[next(14)]).collect();
            if next(3) == 0 {
                pattern = format!("({pattern})*|{}", PIECES[next(14)]);
            }
            let ours = build(&pattern).expect(&pattern);
            let tantivys = tantivy_fst::Regex::new(&pattern).expect(&pattern);
            for _ in 0..60 {
                let term: String = (0..next(7)).map(|_| LETTERS[next(6)]).collect();
                let expected = matches(&tantivys, &term);
                assert_eq!(matches(&ours, &term), expected, "{pattern} on {term:?}");
                match expected {
                    true => matched += 1,
                    false => missed += 1,
                }
            }
        }
        assert!(matched > 1000 && missed > 1000, "{matched} {missed}");
    }

    #[test]
    fn a_wide_class_is_written_as_ascii_and_every_non_ascii_character() {
        let word = r"[\x{30}-\x{39}\x{41}-\x{5a}\x{5f}-\x{5f}\x{61}-\x{7a}\x{80}-\x{10FFFF}]";
        assert_eq!(widen_classes(r"a\w+b"), format!("a{word}+b"));
        assert_eq!(
            widen_classes(r"Function[A-Z]\w*Hash\w*"),
            format!("Function[A-Z]{word}*Hash{word}*")
        );
        // Inside a bracket, as items of it.
        assert_eq!(
            widen_classes(r"[\w-]+"),
            format!("[{}-]+", &word[1..word.len() - 1])
        );
        // `\W` keeps every ASCII non-word character and gains the rest.
        let widened = widen_classes(r"\W");
        assert!(widened.starts_with(r"[\x{0}-\x{2f}"), "{widened}");
        assert!(widened.ends_with(r"\x{80}-\x{10FFFF}]"), "{widened}");
        assert!(widen_classes(r"\p{L}+").contains(r"\x{41}-\x{5a}\x{61}-\x{7a}\x{80}"));
        // Case-insensitive, `\p{Lu}` keeps the lowercase ASCII letters it matches.
        assert!(widen_classes(r"(?i)\p{Lu}").contains(r"\x{61}-\x{7a}"));
        assert!(!widen_classes(r"\p{Lu}").contains(r"\x{61}-\x{7a}"));
    }

    #[test]
    fn a_class_is_left_where_widening_would_narrow_or_gains_nothing() {
        for pattern in [
            r"[^\w]+",   // negated: a wider item is a narrower class
            r"[\w--_]+", // a set operation
            r"\d+",      // narrow enough to build as written
            r"\s",
            r"[A-Za-z0-9_]+",
            "plain",
            r"[a-/", // does not parse: left for the parser to report
        ] {
            assert!(
                matches!(widen_classes(pattern), Cow::Borrowed(p) if p == pattern),
                "{pattern}"
            );
        }
    }

    #[test]
    fn a_widened_class_matches_what_unicode_word_matches_and_stays_small() {
        let exact = regex::Regex::new(r"^\w+$").unwrap();
        let wide = regex::Regex::new(&format!("^{}$", widen_classes(r"\w+"))).unwrap();
        for term in ["functionhash", "žličnjak", "日本語", "naïve_x"] {
            assert!(exact.is_match(term) && wide.is_match(term), "{term}");
        }
        // A superset: a non-ASCII symbol is taken as a word character.
        for term in ["a–b", "x²"] {
            assert!(!exact.is_match(term) && wide.is_match(term), "{term}");
        }
        // As written it takes a hundred times the memory, and the longer one is refused.
        assert!(build(r"a\w{2,8}").unwrap().bytes() < 32 << 10);
        assert!(build(r"\w{1,64}").unwrap().bytes() < 256 << 10);
    }
}
