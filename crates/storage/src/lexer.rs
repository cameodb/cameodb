//! A query cut into the pieces tantivy's lenient grammar reads in it: groups, operators and values.
//!
//! The passes that rewrite a query, read its field names or count its depth have to know where text
//! stops being structure, and the text does not say so plainly. A `"` or a `'` opens a phrase only
//! where a clause's value starts, and in `x"` it is a letter; a range, a set and a regex each end by
//! a rule of their own; a `\` takes the character after it along. [`Lexer`] steps over each value as
//! the grammar's rule for it does, and [`crate::nesting`]'s tests hold it to the grammar.

use std::ops::Range;

/// One piece of a query, in the order they stand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Piece {
    /// A `)`, whether or not a group is open, and the boost behind it: where both end.
    Close {
        end: usize,
    },
    Operand(Operand),
}

/// A leaf and what stands in front of it: `AND -NOT title:"a b"^2`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Operand {
    /// The `AND` or `OR` it began with.
    pub(crate) join: Option<Join>,
    /// Whether a `+` or a `-` stands right before `start`.
    pub(crate) signed: bool,
    /// Where the first `NOT` starts, or the leaf when there is none.
    pub(crate) start: usize,
    /// How many `NOT`s stand before the leaf.
    pub(crate) nots: usize,
    pub(crate) leaf: Leaf,
    /// The field name in front of the leaf's `:`, as written.
    pub(crate) name: Option<Range<usize>>,
    /// The name of the field the leaf is asked of: its own, or that of the `field:( ... )` it stands
    /// in.
    pub(crate) field: Option<Range<usize>>,
    /// The leaf with its field name and its boost; of a group, only up to its `(`.
    pub(crate) span: Range<usize>,
    /// The leaf's value alone. Empty for a group.
    pub(crate) value: Range<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Join {
    And,
    Or,
}

/// What an operand came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Leaf {
    /// A `(`, or a `field:(`, now open.
    Group,
    /// The word `NOT` with something other than a space after it, which is a term.
    Not,
    /// A term, a prefix or a comparison; or nothing, where the grammar reads nothing.
    Word,
    /// A phrase, a range, a set or a regex: spaces, brackets and colons in it are its own.
    Text,
}

/// The characters a field name holds only escaped, as the grammar lists them.
const SPECIAL: &[u8] = b"+^`:{}\"'[]()!\\* ";

/// The characters after `field:*` that end it as a presence test.
const ENDS_PRESENCE: &[u8] = b"^`:{}\"'[]()\\";

/// A cursor over the query. Each method steps over what one rule of the grammar takes.
pub(crate) struct Lexer<'a> {
    query: &'a str,
    text: &'a [u8],
    at: usize,
    /// Whether a value is read as the passes before the grammar take it: see [`Lexer::new`].
    as_meant: bool,
    /// Per open group, the field asked of what stands in it.
    groups: Vec<Option<Range<usize>>>,
    /// Where the text stepped over is the caller's own: see [`Lexer::verbatim`].
    verbatim: Vec<Range<usize>>,
}

impl<'a> Lexer<'a> {
    /// The pieces of a query as written, before the passes that prepare it for the grammar.
    ///
    /// Four things are read here as those passes take them, not as the grammar would:
    ///
    /// - A tab or a line break parts words as a space does. The grammar has it in a field's name, and
    ///   sees no operator in front of it ([`crate::query::fold_line_breaks`]).
    /// - A path, `path:/usr/lib`, is a word where the grammar would run on as a regex to the next
    ///   `/` ([`crate::term_regex::separate_path_values`]).
    /// - A range keeps its quoted bounds, which the grammar cannot read
    ///   ([`crate::query::quoted_range_at`]).
    /// - A set's first element may stand apart from the `[`, where the grammar would read a phrase as
    ///   words ([`crate::query::lay_out`]).
    pub(crate) fn new(query: &'a str) -> Self {
        Self {
            as_meant: true,
            ..Self::as_the_grammar(query)
        }
    }

    /// The pieces the grammar itself reads in this text.
    pub(crate) fn as_the_grammar(query: &'a str) -> Self {
        Self {
            query,
            text: query.as_bytes(),
            at: 0,
            as_meant: false,
            groups: Vec::new(),
            verbatim: Vec::new(),
        }
    }

    /// Where the query's text stands for itself, in order: each name, word, phrase and pattern. What
    /// lies between is operators, brackets and space. A range or a set gives its bounds or elements,
    /// but a bare bound only of a range the grammar reads.
    pub(crate) fn verbatim(query: &'a str) -> Vec<Range<usize>> {
        let mut lexer = Self::new(query);
        lexer.by_ref().for_each(drop);
        lexer.verbatim
    }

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

    /// An operator and the space that makes it one.
    fn take_operator(&mut self, operator: &[u8]) -> bool {
        let found = self.text[self.at..]
            .strip_prefix(operator)
            .and_then(<[u8]>::first)
            .is_some_and(|c| *c == b' ' || self.as_meant && c.is_ascii_whitespace());
        self.at += if found { operator.len() + 1 } else { 0 };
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

    /// An operator, a sign, any `NOT`s and the leaf they stand before, with its boost.
    fn operand(&mut self) -> Operand {
        let join = if self.take_operator(b"AND") {
            Some(Join::And)
        } else if self.take_operator(b"OR") {
            Some(Join::Or)
        } else {
            None
        };
        if join.is_some() {
            self.skip_space();
        }
        let signed = matches!(self.peek(), Some(b'+' | b'-'));
        self.at += usize::from(signed);
        let start = self.at;
        let mut nots = 0;
        while self.take_operator(b"NOT") {
            nots += 1;
            self.skip_space();
        }
        let leaf_start = self.at;
        let named = self.after_field_name();
        let name = named.map(|(end, _)| leaf_start..end);
        self.verbatim.extend(name.clone());
        let group = self.groups.last().cloned().flatten();
        let field = name.clone().or(group);
        let (leaf, value) = self.leaf(named.map(|(_, value)| value), field.is_some());
        let value = value..self.at;
        match leaf {
            Leaf::Group => self.groups.push(field.clone()),
            _ => self.boost(),
        }
        Operand {
            join,
            signed,
            start,
            nots,
            leaf,
            name,
            field,
            span: leaf_start..self.at,
            value,
        }
    }

    /// The leaf that stands here and where its value starts, `named` being where that is when a
    /// field name stands in front of it, and `fielded` whether it is asked of a field.
    fn leaf(&mut self, named: Option<usize>, fielded: bool) -> (Leaf, usize) {
        if let Some(value) = named {
            self.at = value;
        }
        if self.take(b"(") {
            return (Leaf::Group, self.at);
        }
        let ends_star = |c: &u8| {
            c.is_ascii_whitespace()
                || match named {
                    Some(_) => ENDS_PRESENCE.contains(c),
                    None => *c == b')',
                }
        };
        if self.peek() == Some(b'*') && self.text.get(self.at + 1).is_none_or(ends_star) {
            self.at += 1;
            return (Leaf::Word, self.at - 1);
        }
        // A sign may stand apart from its value, and the value then names no field.
        self.skip_space();
        let start = self.at;
        let leaf = self.value(fielded);
        if named.is_none() && &self.text[start..self.at] == b"NOT" {
            return (Leaf::Not, start);
        }
        (leaf, start)
    }

    /// Where the name ends and its value starts, when a `name:` stands here.
    fn after_field_name(&self) -> Option<(usize, usize)> {
        let ends = |c: &u8| SPECIAL.contains(c) || self.as_meant && c.is_ascii_whitespace();
        let special = |at: usize| self.text.get(at).is_some_and(ends);
        let mut at = self.at;
        match self.text.get(at)? {
            b'\\' if special(at + 1) => at += 2,
            b'-' => return None,
            c if ends(c) => return None,
            _ => at += 1,
        }
        while let Some(c) = self.text.get(at) {
            match c {
                b'\\' if special(at + 1) => at += 2,
                b'\\' => at += 1,
                c if ends(c) => break,
                _ => at += 1,
            }
        }
        let colon = self.after_space(at);
        (self.text.get(colon) == Some(&b':')).then(|| (at, self.after_space(colon + 1)))
    }

    /// A set, a range, a regex, a phrase or a word: told apart by how it starts, and by nothing
    /// that comes later.
    fn value(&mut self, fielded: bool) -> Leaf {
        if self.text[self.at..].starts_with(b"IN") {
            let bracket = self.after_space(self.at + 2);
            if self.text.get(bracket) == Some(&b'[') {
                self.at = bracket + 1;
                self.set();
                return Leaf::Text;
            }
        }
        if fielded && self.as_meant && self.value_as_meant() {
            return Leaf::Text;
        }
        match self.peek() {
            Some(b'[' | b'{') => self.range(),
            Some(b'<' | b'>') => {
                self.at += 1;
                self.take(b"=");
                self.word(b")");
                return Leaf::Word;
            }
            Some(b'/') => self.regex(),
            Some(quote @ (b'"' | b'\'')) => {
                self.quoted(quote);
                self.slop();
            }
            _ => {
                self.word(b")^");
                return Leaf::Word;
            }
        }
        Leaf::Text
    }

    /// Step over a value the passes before the grammar read their own way, if this is one.
    fn value_as_meant(&mut self) -> bool {
        // A `\` before a character of several bytes can leave the cursor inside it.
        let Some(rest) = self.query.get(self.at..) else {
            return false;
        };
        match self.peek() {
            Some(b'/') => {
                let Some(len) = crate::term_regex::path_len(rest) else {
                    return false;
                };
                self.verbatim.push(self.at..self.at + len);
                self.at += len;
            }
            Some(b'[' | b'{' | b'<' | b'>') => {
                let Some((_, _, len)) = crate::query::quoted_range_at(rest) else {
                    return false;
                };
                let end = self.at + len;
                while self.at < end {
                    match self.peek() {
                        Some(b'"') => self.quoted(b'"'),
                        _ => self.at += 1,
                    }
                }
            }
            _ => return false,
        }
        true
    }

    /// Up to a space or one of `ends`, a `\` taking the character after it along.
    fn word(&mut self, ends: &[u8]) {
        self.skip_space();
        let start = self.at;
        while let Some(c) = self.peek() {
            match c {
                b'\\' => self.escaped(),
                c if c.is_ascii_whitespace() || ends.contains(&c) => break,
                _ => self.at += 1,
            }
        }
        self.verbatim.push(start..self.at);
    }

    /// To the quote that closes it, or to the end of the query.
    fn quoted(&mut self, quote: u8) {
        let start = self.at;
        self.at += 1;
        while let Some(c) = self.peek() {
            match c {
                b'\\' => self.escaped(),
                c => {
                    self.at += 1;
                    if c == quote {
                        break;
                    }
                }
            }
        }
        self.verbatim.push(start..self.at);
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

    /// The elements of `IN [`, to its `]`. The grammar reads the first as a phrase only right after the
    /// bracket.
    fn set(&mut self) {
        if self.as_meant {
            self.skip_space();
        }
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
        let start = self.at;
        self.at += 1;
        while self.peek().is_some() && !self.take(b"/") {
            if !self.take(b"\\/") {
                self.at += 1;
            }
        }
        self.verbatim.push(start..self.at);
    }
}

impl Iterator for Lexer<'_> {
    type Item = Piece;

    fn next(&mut self) -> Option<Piece> {
        self.skip_space();
        let start = self.at;
        if self.peek()? == b')' {
            self.at += 1;
            self.groups.pop();
            self.boost();
            return Some(Piece::Close { end: self.at });
        }
        let operand = self.operand();
        // The grammar stops at what it can read as nothing, such as a `^` with no number. The
        // pieces go on past it.
        if self.at == start {
            self.at += 1;
        }
        Some(Piece::Operand(operand))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each operand as `join sign nots|name|value|leaf`, the name in `( )` when it is its group's, and a
    /// `)` for a group's end.
    fn pieces(lexer: Lexer<'_>) -> Vec<String> {
        let query = lexer.query;
        lexer
            .map(|piece| match piece {
                Piece::Close { .. } => ")".to_string(),
                Piece::Operand(o) => format!(
                    "{}{}{}|{}|{}|{:?}",
                    o.join.map_or(String::new(), |join| format!("{join:?} ")),
                    if o.signed { "±" } else { "" },
                    o.nots,
                    match (o.name, o.field) {
                        (Some(name), _) => query[name].to_string(),
                        (None, Some(group)) => format!("({})", &query[group]),
                        (None, None) => String::new(),
                    },
                    &query[o.value],
                    o.leaf
                ),
            })
            .collect()
    }

    #[test]
    fn a_query_is_cut_where_the_grammar_cuts_it() {
        assert_eq!(
            pieces(Lexer::new("a AND -title:\"b c\"~2^3 OR NOT (d)^2")),
            [
                "0||a|Word",
                "And ±0|title|\"b c\"~2|Text",
                "Or 1|||Group",
                "0||d|Word",
                ")"
            ]
        );
        assert_eq!(
            pieces(Lexer::new("k8s\\.node : x f:(don't 5\") f:*")),
            [
                "0|k8s\\.node|x|Word",
                "0|f||Group",
                "0|(f)|don't|Word",
                "0|(f)|5\"|Word",
                ")",
                "0|f|*|Word"
            ]
        );
        assert_eq!(
            pieces(Lexer::new("f: IN [a \"b ]\"] g:[1 TO 2] h:>=3 i:/a b/")),
            [
                "0|f|IN [a \"b ]\"]|Text",
                "0|g|[1 TO 2]|Text",
                "0|h|>=3|Word",
                "0|i|/a b/|Text"
            ]
        );
    }

    /// The readings that [`Lexer::new`] names, beside the grammar's.
    #[test]
    fn a_query_is_read_as_the_passes_before_the_grammar_take_it() {
        for (query, meant, grammar) in [
            (
                "a\nf:b",
                &["0||a|Word", "0|f|b|Word"][..],
                &["0|a\nf|b|Word"][..],
            ),
            (
                "f:/a OR f:/b",
                &["0|f|/a|Text", "Or 0|f|/b|Text"],
                &["0|f|/a OR f:/|Text", "0||b|Word"],
            ),
            (
                "f:>\"a b\"",
                &["0|f|>\"a b\"|Text"],
                &["0|f|>\"a|Word", "0||b\"|Word"],
            ),
            (
                "f:(\"x\" g:(>\"a b\") /a)",
                &[
                    "0|f||Group",
                    "0|(f)|\"x\"|Text",
                    "0|g||Group",
                    "0|(g)|>\"a b\"|Text",
                    ")",
                    "0|(f)|/a|Text",
                    ")",
                ],
                &[
                    "0|f||Group",
                    "0|(f)|\"x\"|Text",
                    "0|g||Group",
                    "0|(g)|>\"a|Word",
                    "0|(g)|b\"|Word",
                    ")",
                    "0|(f)|/a)|Text",
                ],
            ),
            (
                "f: IN [ \"a ] b\" ]",
                &["0|f|IN [ \"a ] b\" ]|Text"],
                &["0|f|IN [ \"a ]|Text", "0||b\"|Word", "0||]|Word"],
            ),
        ] {
            assert_eq!(pieces(Lexer::new(query)), meant, "{query:?}");
            assert_eq!(pieces(Lexer::as_the_grammar(query)), grammar, "{query:?}");
        }
    }

    /// What is the caller's own text: all but operators, brackets and the space between.
    #[test]
    fn names_words_phrases_and_patterns_are_verbatim() {
        for (query, own) in [
            ("a AND NOT f:b^2", &["a", "f", "b"][..]),
            ("f:(\"a b\"~2 g:/x y/)", &["f", "\"a b\"", "g", "/x y/"]),
            ("f: IN [ 'a b' c\\ d ]", &["f", "'a b'", "c\\ d"]),
            ("f:[a TO b] g:/a/b", &["f", "a", "b", "g", "/a/b"]),
            (
                "f:[a TO \"b c\"] g:>=\"d e\"",
                &["f", "\"b c\"", "g", "\"d e\""],
            ),
        ] {
            let found: Vec<&str> = Lexer::verbatim(query)
                .into_iter()
                .map(|own| &query[own])
                .collect();
            assert_eq!(found, own, "{query:?}");
        }
    }
}
