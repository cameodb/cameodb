//! How deep a query nests, read as tantivy's lenient grammar reads it.
//!
//! The grammar, its AST rewrite and the query built from it recurse once per level on a read-pool
//! thread's 2 MiB stack, and running out of it aborts the node rather than panicking. So the depth
//! is counted here, without recursion, before the grammar sees the text.
//!
//! What makes that a scan of its own is where text stops being structure. A `"` opens a phrase
//! only where a clause's value starts: in `x"` it is a letter, and every `(` after it is a group.
//! A count that took it for a phrase would miss them all. [`Scan`] therefore steps over each value
//! as the grammar's own rule for it does, and the tests hold it to the grammar.

use tantivy::query_grammar::{LenientError, UserInputAst, parse_query_lenient};

use crate::StoreError;

/// How deep a query may nest before it is refused. Each `(` — a group or a `field:( ... )` —
/// is a level until its `)`, and each `NOT` a level until the leaf it negates ends.
///
/// Through validate, search and count the stack ran out at 186 levels in a debug build and 468
/// in release, `field:(` groups and `NOT (` nests reaching it first. 64 keeps a wide margin
/// under both and is far deeper than any query written by hand.
pub(crate) const MAX_QUERY_DEPTH: usize = 64;

/// What the passes between a query and the grammar may add to its depth: a bare `pre*` becomes a
/// group of ranges, and a `NOT` a `(* -x)`.
const REWRITE_LEVELS: usize = 8;

/// Refuse a query nested past [`MAX_QUERY_DEPTH`].
pub(crate) fn check_depth(query: &str) -> Result<(), StoreError> {
    refuse_past(query, MAX_QUERY_DEPTH)
}

/// Refuse a rewritten query that [`parse_lenient`] would not parse.
pub(crate) fn check_rewritten_depth(text: &str) -> Result<(), StoreError> {
    refuse_past(text, MAX_QUERY_DEPTH + REWRITE_LEVELS)
}

fn refuse_past(query: &str, limit: usize) -> Result<(), StoreError> {
    let depth = query_depth(query);
    if depth <= limit {
        return Ok(());
    }
    Err(StoreError::QueryParser(
        tantivy::query::QueryParserError::SyntaxError(format!(
            "query nests {depth} levels deep, past the limit of {MAX_QUERY_DEPTH}; each \
             parenthesised group and each NOT is a level"
        )),
    ))
}

/// The one way to the grammar. A text too deep for the stack comes back empty instead of parsed;
/// [`check_rewritten_depth`] is what tells the caller.
pub(crate) fn parse_lenient(text: &str) -> (UserInputAst, Vec<LenientError>) {
    if query_depth(text) > MAX_QUERY_DEPTH + REWRITE_LEVELS {
        return (UserInputAst::Clause(Vec::new()), Vec::new());
    }
    parse_query_lenient(text)
}

/// The deepest nesting in `query`, counted as [`MAX_QUERY_DEPTH`] describes.
///
/// A `NOT` stays open until the term after it ends or, when it negates a group, until the
/// group closes: `a AND NOT b AND NOT c` is one level deep and `NOT (NOT (a))` four. Never less
/// than what the grammar would recurse, and more only past the point where it gives up on a text.
pub(crate) fn query_depth(query: &str) -> usize {
    let mut scan = Scan {
        text: query.as_bytes(),
        at: 0,
    };
    // Per open group, the levels it added: its own and those of the `NOT`s in front of it.
    let mut groups: Vec<usize> = Vec::new();
    let mut depth = 0usize;
    // `NOT`s still waiting on the leaf they negate.
    let mut pending = 0usize;
    let mut deepest = 0usize;
    loop {
        scan.skip_space();
        let start = scan.at;
        match scan.peek() {
            None => return deepest,
            Some(b')') => {
                scan.at += 1;
                scan.boost();
                depth -= groups.pop().unwrap_or(0);
                pending = 0;
                continue;
            }
            Some(_) => {}
        }
        let (nots, leaf) = scan.operand();
        pending += nots;
        deepest = deepest.max(depth + pending);
        match leaf {
            Leaf::Group => {
                let added = 1 + pending;
                groups.push(added);
                depth += added;
                deepest = deepest.max(depth);
                pending = 0;
            }
            Leaf::Not => pending += 1,
            Leaf::Value => pending = 0,
        }
        // The grammar stops at what it can read as nothing, such as a `^` with no number. The
        // count goes on past it.
        if scan.at == start {
            scan.at += 1;
        }
    }
}

/// What an operand came to.
enum Leaf {
    /// A `(` or a `field:(`, now open.
    Group,
    /// The word `NOT` with something other than a space after it. The grammar reads a term, and
    /// `normalize_not_clauses` the operator, so it counts as one.
    Not,
    /// A value, stepped over; or nothing.
    Value,
}

/// The characters a field name holds only escaped, as the grammar lists them.
const SPECIAL: &[u8] = b"+^`:{}\"'[]()!\\* ";

/// The characters after `field:*` that end it as a presence test.
const ENDS_PRESENCE: &[u8] = b"^`:{}\"'[]()\\";

/// A cursor over the query. Each method steps over what one rule of the grammar takes.
struct Scan<'a> {
    text: &'a [u8],
    at: usize,
}

impl Scan<'_> {
    fn peek(&self) -> Option<u8> {
        self.text.get(self.at).copied()
    }

    fn take(&mut self, literal: &[u8]) -> bool {
        let found = self.text[self.at..].starts_with(literal);
        if found {
            self.at += literal.len();
        }
        found
    }

    fn skip_space(&mut self) {
        self.at = self.after_space(self.at);
    }

    fn after_space(&self, mut at: usize) -> usize {
        while self.text.get(at).is_some_and(u8::is_ascii_whitespace) {
            at += 1;
        }
        at
    }

    /// An operator, a sign, any `NOT`s and the leaf they stand before, with its boost: how many
    /// `NOT`s, and the leaf.
    fn operand(&mut self) -> (usize, Leaf) {
        if self.take(b"AND ") || self.take(b"OR ") {
            self.skip_space();
        }
        if matches!(self.peek(), Some(b'+' | b'-')) {
            self.at += 1;
        }
        let mut nots = 0;
        while self.take(b"NOT ") {
            nots += 1;
            self.skip_space();
        }
        let leaf = self.leaf();
        if !matches!(leaf, Leaf::Group) {
            self.boost();
        }
        (nots, leaf)
    }

    fn leaf(&mut self) -> Leaf {
        if self.take(b"(") {
            return Leaf::Group;
        }
        let next = self.text.get(self.at + 1);
        if self.peek() == Some(b'*') && next.is_none_or(|c| c.is_ascii_whitespace() || *c == b')') {
            self.at += 1;
            return Leaf::Value;
        }
        let mut named = false;
        if let Some(value) = self.after_field_name() {
            named = true;
            self.at = value;
            if self.take(b"(") {
                return Leaf::Group;
            }
            let next = self.text.get(value + 1);
            if self.peek() == Some(b'*')
                && next.is_none_or(|c| c.is_ascii_whitespace() || ENDS_PRESENCE.contains(c))
            {
                self.at += 1;
                return Leaf::Value;
            }
        }
        // A sign may stand apart from its value, and the value then names no field.
        self.skip_space();
        let start = self.at;
        self.value();
        if !named && &self.text[start..self.at] == b"NOT" {
            return Leaf::Not;
        }
        Leaf::Value
    }

    /// Where the value of `name:` starts, when what stands here is a field name.
    fn after_field_name(&self) -> Option<usize> {
        let special = |at: usize| self.text.get(at).is_some_and(|c| SPECIAL.contains(c));
        let mut at = self.at;
        match self.text.get(at)? {
            b'\\' if special(at + 1) => at += 2,
            b'-' => return None,
            c if SPECIAL.contains(c) => return None,
            _ => at += 1,
        }
        while let Some(c) = self.text.get(at) {
            match c {
                b'\\' if special(at + 1) => at += 2,
                b'\\' => at += 1,
                c if SPECIAL.contains(c) => break,
                _ => at += 1,
            }
        }
        let colon = self.after_space(at);
        (self.text.get(colon) == Some(&b':')).then(|| self.after_space(colon + 1))
    }

    /// A set, a range, a regex, a phrase or a word: told apart by how it starts, and by nothing
    /// that comes later.
    fn value(&mut self) {
        if self.text[self.at..].starts_with(b"IN") {
            let bracket = self.after_space(self.at + 2);
            if self.text.get(bracket) == Some(&b'[') {
                self.at = bracket + 1;
                return self.set();
            }
        }
        match self.peek() {
            Some(b'[' | b'{') => self.range(),
            Some(b'<' | b'>') => {
                self.at += 1;
                self.take(b"=");
                self.word(b")");
            }
            Some(b'/') => self.regex(),
            Some(quote @ (b'"' | b'\'')) => {
                self.quoted(quote);
                self.slop();
            }
            _ => self.word(b")^"),
        }
    }

    /// Up to a space or one of `ends`, a `\` taking the character after it along.
    fn word(&mut self, ends: &[u8]) {
        self.skip_space();
        while let Some(c) = self.peek() {
            match c {
                b'\\' => self.escaped(),
                c if c.is_ascii_whitespace() || ends.contains(&c) => return,
                _ => self.at += 1,
            }
        }
    }

    /// To the quote that closes it, or to the end of the query.
    fn quoted(&mut self, quote: u8) {
        self.at += 1;
        while let Some(c) = self.peek() {
            match c {
                b'\\' => self.escaped(),
                c => {
                    self.at += 1;
                    if c == quote {
                        return;
                    }
                }
            }
        }
    }

    /// A `\` and the character after it, which may be the end.
    fn escaped(&mut self) {
        self.at = (self.at + 2).min(self.text.len());
    }

    /// `"a phrase"*` or `"a phrase"~2`. A number too large for one is a word of its own.
    fn slop(&mut self) {
        if self.take(b"*") || self.peek() != Some(b'~') {
            return;
        }
        let end = self.after_digits(self.at + 1);
        let digits = std::str::from_utf8(&self.text[self.at + 1..end]);
        if digits.is_ok_and(|digits| digits.parse::<u32>().is_ok()) {
            self.at = end;
        }
    }

    /// `^2` or `^1.5`.
    fn boost(&mut self) {
        let whole = self.after_digits(self.at + 1);
        if self.peek() != Some(b'^') || whole == self.at + 1 {
            return;
        }
        self.at = whole;
        let fraction = self.after_digits(whole + 1);
        if self.peek() == Some(b'.') && fraction > whole + 1 {
            self.at = fraction;
        }
    }

    fn after_digits(&self, mut at: usize) -> usize {
        while self.text.get(at).is_some_and(u8::is_ascii_digit) {
            at += 1;
        }
        at
    }

    /// Two bounds and a `TO`, each of which may be missing: `[a b (` has ended before the `(`.
    fn range(&mut self) {
        self.at += 1;
        self.word(b"]}");
        self.skip_space();
        let to = self.at + 2;
        if self.text[self.at..].starts_with(b"TO")
            && self.text.get(to).is_none_or(u8::is_ascii_whitespace)
        {
            self.at = to;
        }
        self.word(b"]}");
        if matches!(self.peek(), Some(b']' | b'}')) {
            self.at += 1;
        }
    }

    /// The elements of `IN [`, to its `]`. The first is a phrase only right after the bracket.
    fn set(&mut self) {
        loop {
            match self.peek() {
                None => return,
                Some(b']') => {
                    self.at += 1;
                    return;
                }
                Some(quote @ (b'"' | b'\'')) => self.quoted(quote),
                Some(_) => self.word(b"]"),
            }
            self.skip_space();
        }
    }

    /// To the `/` that closes it, or to the end of the query. Only a `/` can be escaped.
    fn regex(&mut self) {
        self.at += 1;
        while !self.take(b"/") {
            if self.peek().is_none() {
                return;
            }
            if !self.take(b"\\/") {
                self.at += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Groups nest by their parentheses, a `field:( ... )` group like any other.
    #[test]
    fn a_group_is_a_level_until_it_closes() {
        assert_eq!(query_depth("a b"), 0);
        assert_eq!(query_depth("(a) (b)"), 1);
        assert_eq!(query_depth("((a) OR title:(b c))"), 2);
        assert_eq!(query_depth("(a)^2(b)^1.5(c)"), 1);
    }

    /// A `NOT` lasts as long as its leaf: a term ends it, a group carries it to its `)`.
    #[test]
    fn a_not_is_a_level_until_its_leaf_ends() {
        assert_eq!(query_depth("a AND NOT b AND NOT c"), 1);
        assert_eq!(query_depth("NOT NOT a"), 2);
        assert_eq!(query_depth("NOT (NOT (a))"), 4);
        assert_eq!(query_depth("NOT\t(NOT\n(a))"), 4);
        assert_eq!(query_depth("x -NOT title:(a)"), 2);
    }

    /// Inside a phrase, a range, a set or a regex, brackets and `NOT` are text.
    #[test]
    fn quoted_and_bracketed_text_does_not_nest() {
        assert_eq!(query_depth("title:\"((NOT a\""), 0);
        assert_eq!(query_depth("title:'((' f:/((/"), 0);
        assert_eq!(query_depth("f:[( TO (] g: IN [NOT (]"), 0);
        assert_eq!(query_depth("a\\(b"), 0);
        // One bracket left open in each of many phrases is no nesting either.
        let phrases = "f:\"g(\" OR don't OR a/b OR ".repeat(100);
        assert_eq!(query_depth(&phrases), 0);
    }

    /// A quote or a bracket opens something only where a value starts. Anywhere else it is a
    /// letter, and what follows it nests. The same for each way a value ends sooner than it looks.
    #[test]
    fn text_that_only_looks_quoted_nests() {
        for before in [
            "x\"",
            "x'",
            "a[",
            "a{",
            "a/",
            "f:x\"",
            "f:g:\"",
            "+ f:\"",
            "AND :\"",
            "[a b",
            "f:[a b",
            "IN [ \"a ]",
            "\"a\"~99999999999\"",
            "/a/\"b\"\"c\"",
            ">\"",
        ] {
            let query = format!("{before} {}", "(".repeat(100));
            assert_eq!(query_depth(&query), 100, "{query}");
        }
        // And a `)` that is text closes nothing.
        for text in ["\"))))\"", "'))))'", "/))))/", "[)) TO ))]", "IN [)) ))]"] {
            assert_eq!(query_depth(&format!("(((( {text} ((((")), 8, "{text}");
        }
    }

    /// How deep the grammar goes in `query`. It names each group a text leaves open, so what it
    /// says of every beginning of the text is how many were open there.
    fn grammar_depth(query: &str) -> usize {
        let open = |end: usize| {
            let (_, errors) = parse_query_lenient(&query[..end]);
            errors
                .iter()
                .filter(|e| e.message == "expected ')'")
                .count()
        };
        (1..=query.len())
            .filter(|end| query.is_char_boundary(*end))
            .map(open)
            .max()
            .unwrap_or(0)
    }

    /// The scan goes as deep as the grammar in any text, whatever it is made of. Without a `NOT`,
    /// which the grammar's errors do not show, it goes no deeper either, up to the point where the
    /// grammar gives up.
    #[test]
    fn the_scan_agrees_with_the_grammar() {
        const PIECES: &[&str] = &[
            "(",
            "(",
            "(",
            ")",
            "((",
            "\"",
            "'",
            "[",
            "]",
            "{",
            "}",
            "/",
            "\\",
            ":",
            "a",
            "f:",
            "f:(",
            " ",
            " ",
            " ",
            "\t",
            "IN",
            " IN [",
            "TO",
            " TO ",
            "AND ",
            "OR ",
            "NOT ",
            "NOT",
            "NOT\t",
            "+",
            "-",
            "*",
            "~",
            "~2",
            "~99999999999",
            "^",
            "^2",
            "^1.5",
            ">",
            "<=",
            "é",
            "`",
            "!",
        ];
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut below = |n: usize| {
            state ^= state >> 12;
            state ^= state << 25;
            state ^= state >> 27;
            (state.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 33) as usize % n
        };
        for _ in 0..rounds() {
            let query: String = (0..1 + below(14))
                .map(|_| PIECES[below(PIECES.len())])
                .collect();
            let (scanned, parsed) = (query_depth(&query), grammar_depth(&query));
            assert!(scanned >= parsed, "{query:?}: {scanned} is under {parsed}");
            let (_, errors) = parse_query_lenient(&query);
            let read_whole = errors.iter().all(|e| e.message != "unparsed end of query");
            if read_whole && !query.contains("NOT") {
                assert_eq!(scanned, parsed, "{query:?}");
            }
        }
    }

    fn rounds() -> usize {
        std::env::var("NESTING_ROUNDS").map_or(5_000, |n| n.parse().unwrap())
    }
}
