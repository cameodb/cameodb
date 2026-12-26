//! How deep a query nests, read as tantivy's lenient grammar reads it.
//!
//! The grammar, its AST rewrite and the query built from it recurse once per level on a read-pool
//! thread's 2 MiB stack, and running out of it aborts the node rather than panicking. So the depth
//! is counted here, without recursion, before the grammar sees the text.
//!
//! What makes the count hard is where text stops being structure: see [`crate::lexer`]. The tests
//! here hold the lexer to the grammar.

use tantivy::query_grammar::{
    LenientError, UserInputAst, UserInputBound, UserInputLeaf, parse_query_lenient,
};

use crate::StoreError;
use crate::lexer::{Leaf, Lexer, Piece};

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
///
/// The grammar is not shown whitespace from outside ASCII. Where a set's element would start it can
/// neither step over such a character nor take it, and tries again for ever, adding an error each
/// time until the process is out of memory: `IN[\u{a0}` was enough. So a stand-in is parsed in its
/// place, and what the grammar made of the text gets the character back.
pub(crate) fn parse_lenient(text: &str) -> (UserInputAst, Vec<LenientError>) {
    if query_depth(text) > MAX_QUERY_DEPTH + REWRITE_LEVELS {
        return (UserInputAst::Clause(Vec::new()), Vec::new());
    }
    if !text.contains(is_foreign_space) {
        return parse_query_lenient(text);
    }
    let hidden: String = text
        .chars()
        .map(|c| match is_foreign_space(c) {
            true => char::from_u32(STAND_INS + c as u32).unwrap_or(' '),
            false => c,
        })
        .collect();
    let (mut ast, errors) = parse_query_lenient(&hidden);
    restore_space(&mut ast);
    (ast, errors)
}

/// Whitespace the grammar does not step over.
pub(crate) fn is_foreign_space(c: char) -> bool {
    c.is_whitespace() && !matches!(c, ' ' | '\t' | '\n' | '\r')
}

/// Where the stand-ins for whitespace start: a plane left to private use.
const STAND_INS: u32 = 0xF_0000;

/// Put the whitespace [`parse_lenient`] hid back into everything the grammar read.
fn restore_space(ast: &mut UserInputAst) {
    let original = |c: char| {
        let space = (c as u32)
            .checked_sub(STAND_INS)
            .and_then(char::from_u32)
            .filter(|space| is_foreign_space(*space));
        space.unwrap_or(c)
    };
    let restore = |text: &mut String| *text = text.chars().map(original).collect();
    match ast {
        UserInputAst::Clause(clauses) => {
            clauses
                .iter_mut()
                .for_each(|(_, clause)| restore_space(clause));
        }
        UserInputAst::Boost(inner, _) => restore_space(inner),
        UserInputAst::Leaf(leaf) => match leaf.as_mut() {
            UserInputLeaf::Literal(literal) => {
                literal.field_name.iter_mut().for_each(restore);
                restore(&mut literal.phrase);
            }
            UserInputLeaf::All => {}
            UserInputLeaf::Range {
                field,
                lower,
                upper,
            } => {
                field.iter_mut().for_each(restore);
                for bound in [lower, upper] {
                    if let UserInputBound::Inclusive(text) | UserInputBound::Exclusive(text) = bound
                    {
                        restore(text);
                    }
                }
            }
            UserInputLeaf::Set { field, elements } => {
                field.iter_mut().chain(elements).for_each(restore);
            }
            UserInputLeaf::Exists { field } => restore(field),
            UserInputLeaf::Regex { field, pattern } => {
                field.iter_mut().for_each(restore);
                restore(pattern);
            }
        },
    }
}

/// The deepest nesting in `query`, counted as [`MAX_QUERY_DEPTH`] describes.
///
/// A `NOT` stays open until the term after it ends or, when it negates a group, until the
/// group closes: `a AND NOT b AND NOT c` is one level deep and `NOT (NOT (a))` four. Never less
/// than what the grammar would recurse, and more only past the point where it gives up on a text.
pub(crate) fn query_depth(query: &str) -> usize {
    // Per open group, the levels it added: its own and those of the `NOT`s in front of it.
    let mut groups: Vec<usize> = Vec::new();
    let mut depth = 0usize;
    // `NOT`s still waiting on the leaf they negate.
    let mut pending = 0usize;
    let mut deepest = 0usize;
    for piece in Lexer::as_the_grammar(query) {
        let operand = match piece {
            Piece::Close { .. } => {
                depth -= groups.pop().unwrap_or(0);
                pending = 0;
                continue;
            }
            Piece::Operand(operand) => operand,
        };
        pending += operand.nots;
        deepest = deepest.max(depth + pending);
        match operand.leaf {
            Leaf::Group => {
                let added = 1 + pending;
                groups.push(added);
                depth += added;
                deepest = deepest.max(depth);
                pending = 0;
            }
            Leaf::Not => pending += 1,
            Leaf::Word | Leaf::Text => pending = 0,
        }
    }
    deepest
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whitespace from outside ASCII comes through the grammar where the caller quoted it, and
    /// nowhere holds it up.
    #[test]
    fn foreign_whitespace_is_read_and_never_loops() {
        let (ast, _) = parse_lenient("f:\"a\u{3000}b\" g: IN [\"c\u{a0}d\" e] h:/x\u{2028}y/");
        assert_eq!(
            format!("{ast:?}"),
            "(*\"f\":\"a\u{3000}b\" *\"g\": IN [\"c\u{a0}d\" \"e\"] *\"h\":/x\u{2028}y/)"
        );
        for query in [
            "IN[\u{a0}",
            "f: IN [\u{b}x",
            "f: IN [a\u{2003}\u{3000}",
            "\u{85}f:x",
        ] {
            parse_lenient(query);
        }
    }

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
