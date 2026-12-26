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
//! - **What a pattern may cost.** A pattern longer than [`MAX_PATTERN_CHARS`], one that unrolls to
//!   more than [`MAX_PROGRAM_STEPS`], or one whose automaton passes the size tantivy's regex builder
//!   bounds, is refused as a whole query.
//! - **What a wide class compiles to.** tantivy builds a term regex as a DFA over UTF-8 bytes,
//!   and a Unicode class of hundreds of ranges — `\w`, `\W`, `\p{L}` — costs 250–400 ms to build
//!   and refuses `a\w{2,8}` outright. [`widen_classes`] writes each such class as its ASCII part
//!   and every non-ASCII character, which builds in under a millisecond. A term `\w` matched
//!   still matches; a term holding a non-ASCII symbol (`–`, `€`, `²`) can match too.

use std::borrow::Cow;
use std::collections::HashSet;

use regex_syntax::hir::{Class, Hir, HirKind};
use regex_syntax::utf8::Utf8Sequences;
use tantivy::query_grammar::{UserInputAst, UserInputLeaf};

use crate::StoreError;
use crate::query::rewrite_clauses;
use crate::schema::{IndexSchema, TantivyFieldType};

/// Longest pattern, in characters, a term regex may be.
pub(crate) const MAX_PATTERN_CHARS: usize = 1024;

/// Most steps a pattern may compile to, its repetitions written out: `(a?){1000}` is 4,001.
///
/// tantivy's builder recurses once per step of a chain of optional ones, on a read thread's 2 MiB
/// stack, and running out of that aborts the node. It also goes over every step for each of up to a
/// thousand states and 256 bytes. Its own bound, 10 MiB of steps, held neither: the 25 characters
/// of `((a?)?){100000}` stopped the node, and `(a?){200000}` ran for minutes. At this many it takes
/// under 512 KiB of stack and about a second; `[^\w]+`, the largest in ordinary use, is 9,881.
const MAX_PROGRAM_STEPS: usize = 1 << 14;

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

/// Refuse a query holding a pattern past a cap: too long, unrolling to too much to build, or
/// compiled into more than tantivy's regex builder allows. A pattern that is merely invalid is left
/// to the parser, which drops its clause and reports why, as for any clause it cannot run.
pub(crate) fn check_patterns(text: &str) -> Result<(), StoreError> {
    if !text.contains('/') {
        return Ok(());
    }
    let (ast, _) = crate::nesting::parse_lenient(text);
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
        } else if too_large(&widen_classes(pattern)) {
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

/// Whether building `pattern` costs more than a search may spend on it. Its size is worked out from
/// the parsed pattern first, since the build itself is what does not survive a large one.
fn too_large(pattern: &str) -> bool {
    let Ok(parsed) = regex_syntax::Parser::new().parse(pattern) else {
        return false;
    };
    program_steps(&parsed) > MAX_PROGRAM_STEPS
        // The error type is not public; its variants for a pattern that compiles too big are the
        // two this names, the rest being syntax the parser reports.
        || tantivy_fst::Regex::new(pattern).is_err_and(|error| {
            let kind = format!("{error:?}");
            kind.starts_with("CompiledTooBig") || kind.starts_with("TooManyStates")
        })
}

/// The steps tantivy's builder makes of a pattern, or a few more: one per byte or byte range, and
/// one or two per choice. Every part counts for one at least, so that repeating nothing costs too.
fn program_steps(pattern: &Hir) -> usize {
    let steps = match pattern.kind() {
        HirKind::Empty | HirKind::Look(_) | HirKind::Class(Class::Bytes(_)) => 0,
        HirKind::Literal(literal) => literal.0.len(),
        HirKind::Class(Class::Unicode(class)) => class
            .iter()
            .flat_map(|range| Utf8Sequences::new(range.start(), range.end()))
            .map(|sequence| sequence.len() + 2)
            .sum(),
        HirKind::Capture(group) => program_steps(&group.sub),
        HirKind::Repetition(repeated) => {
            let times = repeated.max.unwrap_or(repeated.min.saturating_add(1));
            program_steps(&repeated.sub).saturating_mul(times as usize)
        }
        HirKind::Concat(parts) | HirKind::Alternation(parts) => parts
            .iter()
            .map(program_steps)
            .fold(parts.len(), usize::saturating_add),
    };
    steps.saturating_add(1)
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

    /// A pattern is measured before it is built. These took the stack of the thread they were built
    /// on, and the node with it, or ran for minutes.
    #[test]
    fn a_pattern_that_unrolls_to_too_much_is_refused_unbuilt() {
        let started = std::time::Instant::now();
        for pattern in [
            "((a?)?){100000}",
            "(a?){200000}",
            "(((a{1000}){1000}){1000}){1000}",
            // Nothing, four billion times over.
            r"[^\x00-\x{10FFFF}]{4000000000}",
            r"([^\x00-\x{10FFFF}]{4000000000}){4000000000}",
        ] {
            let query = format!("f:/{pattern}/");
            let refused = check_patterns(&query).expect_err(pattern).to_string();
            assert!(refused.contains("too large"), "{refused}");
        }
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
    }

    /// What a search can build it still builds, the widest classes included.
    #[test]
    fn a_pattern_a_search_can_build_is_let_through() {
        for pattern in [
            r"\d{4}-\d{2}-\d{2}",
            r"[^\w]+",
            r"[\w--_]+",
            r"\w+_reload",
            "[0-9a-f]{64}",
            "(foo|bar|baz)+.*",
            "a{900}",
            // Left to the parser, which says what is wrong with it.
            "a(",
        ] {
            let checked = check_patterns(&format!("f:/{pattern}/"));
            assert!(checked.is_ok(), "{pattern}: {checked:?}");
        }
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
    fn a_widened_class_matches_what_unicode_word_matches_and_builds_fast() {
        let exact = regex::Regex::new(r"^\w+$").unwrap();
        let wide = regex::Regex::new(&format!("^{}$", widen_classes(r"\w+"))).unwrap();
        for term in ["functionhash", "žličnjak", "日本語", "naïve_x"] {
            assert!(exact.is_match(term) && wide.is_match(term), "{term}");
        }
        // A superset: a non-ASCII symbol is taken as a word character.
        for term in ["a–b", "x²"] {
            assert!(!exact.is_match(term) && wide.is_match(term), "{term}");
        }
        // Built as written, `a\w{2,8}` passes the automaton cap; widened, it builds.
        assert!(tantivy_fst::Regex::new(r"a\w{2,8}").is_err());
        // Both builds take ~15 ms in a debug build on a developer machine; unwidened, one
        // Unicode \w build took 250–400 ms in release. The bound sits between the two with
        // room for a shared CI runner running every test at once, where 100 ms was exceeded.
        let started = std::time::Instant::now();
        tantivy_fst::Regex::new(&widen_classes(r"a\w{2,8}")).unwrap();
        tantivy_fst::Regex::new(&widen_classes(r"Function[A-Z]\w*Hash\w*")).unwrap();
        let elapsed = started.elapsed();
        assert!(
            elapsed < std::time::Duration::from_secs(1),
            "two widened builds took {elapsed:?}"
        );
    }
}
