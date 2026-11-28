//! Source code: the `code`, `code_ident` and `code_stem` analyzers.
//!
//! Code names one thing in many spellings — `KeyReloader`, `key_reloader`, `KEY_RELOADER`,
//! `keyReloader` — and prose about it writes `key reloader`. `default` splits on `_` but not at a
//! change of case, so it meets some of them and not others. These analyzers read identifiers the
//! way every programming language writes them, so one family serves them all:
//!
//! - [`CodeTokenizer::parts`] (`code`) cuts each identifier into its words at `_`, at a change from
//!   lower case or a digit to upper case, and before the last capital of a run followed by lower
//!   case (`HTTPServer` is `http`, `server`). The words take consecutive positions, so the phrase
//!   `"key reloader"` finds every spelling above and the words of a comment alike. Digits stay
//!   with the letters they follow (`sha256`, `u64`, `utf8`), and a run that starts with a digit is
//!   a number and stays whole.
//! - [`CodeTokenizer::identifiers`] (`code_ident`) keeps each identifier whole, `_` included, so
//!   `key_reloader` is one term and does not match `key reloader` in a comment.
//! - `code_stem` is `code` with English stemming, so `reload` finds `reloader` and `reloading`.
//!
//! Anything that is not a letter, a digit or `_` separates identifiers: operators, `::`, `.`,
//! `-` (so kebab-case splits too), sigils such as `$`, `@` and `#`. One analyzer reads two fields
//! at once because a word and its parts cannot share one column: tantivy has no position length,
//! so `keyreloader` at the position of `key` would break a phrase on one side or the other. A
//! schema that wants both declares two fields, two ghosts of one source if the text is stored
//! once.

use tantivy::tokenizer::{Token, TokenStream, Tokenizer};

/// The tokenizer behind `code` and `code_ident`; the lower-caser, the cap and the stemmer are
/// filters after it.
#[derive(Clone, Debug)]
pub(crate) struct CodeTokenizer {
    split: bool,
    token: Token,
    /// Byte ranges of the current text's tokens, kept between calls so a stream allocates only
    /// while its longest text grows.
    spans: Vec<(usize, usize)>,
}

impl CodeTokenizer {
    /// `code`: each identifier as its words.
    pub(crate) fn parts() -> Self {
        Self {
            split: true,
            token: Token::default(),
            spans: Vec::new(),
        }
    }

    /// `code_ident`: each identifier whole.
    pub(crate) fn identifiers() -> Self {
        Self {
            split: false,
            ..Self::parts()
        }
    }
}

fn is_ident(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Push the words of `ident`, which starts at byte `at` of the text, onto `spans`.
fn push_parts(ident: &str, at: usize, spans: &mut Vec<(usize, usize)>) {
    // A number (`1_000_000`, `0xFF`, `2024`) is one value, not words.
    if ident.starts_with(|c: char| c.is_ascii_digit()) {
        spans.push((at, at + ident.len()));
        return;
    }
    let chars: Vec<(usize, char)> = ident.char_indices().collect();
    let mut start: Option<usize> = None;
    for (i, &(offset, c)) in chars.iter().enumerate() {
        if c == '_' {
            if let Some(s) = start.take() {
                spans.push((at + s, at + offset));
            }
            continue;
        }
        if let Some(s) = start {
            let prev = chars[i - 1].1;
            let next = chars.get(i + 1).map(|&(_, n)| n);
            let boundary = c.is_uppercase()
                && (prev.is_lowercase()
                    || prev.is_numeric()
                    || (prev.is_uppercase() && next.is_some_and(char::is_lowercase)));
            if boundary {
                spans.push((at + s, at + offset));
                start = Some(offset);
            }
        } else {
            start = Some(offset);
        }
    }
    if let Some(s) = start {
        spans.push((at + s, at + ident.len()));
    }
}

impl Tokenizer for CodeTokenizer {
    type TokenStream<'a> = CodeTokenStream<'a>;

    fn token_stream<'a>(&'a mut self, text: &'a str) -> CodeTokenStream<'a> {
        self.spans.clear();
        let split = self.split;
        let mut start: Option<usize> = None;
        let emit = |s: usize, e: usize, spans: &mut Vec<(usize, usize)>| {
            let ident = &text[s..e];
            // A run of underscores alone is punctuation, not a name.
            if !ident.chars().any(char::is_alphanumeric) {
                return;
            }
            if split {
                push_parts(ident, s, spans);
            } else {
                spans.push((s, e));
            }
        };
        for (offset, c) in text.char_indices() {
            match (is_ident(c), start) {
                (true, None) => start = Some(offset),
                (false, Some(s)) => {
                    emit(s, offset, &mut self.spans);
                    start = None;
                }
                _ => {}
            }
        }
        if let Some(s) = start {
            emit(s, text.len(), &mut self.spans);
        }
        self.token.reset();
        CodeTokenStream {
            text,
            spans: &self.spans,
            next: 0,
            token: &mut self.token,
        }
    }
}

pub(crate) struct CodeTokenStream<'a> {
    text: &'a str,
    spans: &'a [(usize, usize)],
    next: usize,
    token: &'a mut Token,
}

impl TokenStream for CodeTokenStream<'_> {
    fn advance(&mut self) -> bool {
        let Some(&(from, to)) = self.spans.get(self.next) else {
            return false;
        };
        self.next += 1;
        self.token.text.clear();
        self.token.text.push_str(&self.text[from..to]);
        self.token.position = self.token.position.wrapping_add(1);
        self.token.offset_from = from;
        self.token.offset_to = to;
        true
    }

    fn token(&self) -> &Token {
        self.token
    }

    fn token_mut(&mut self) -> &mut Token {
        self.token
    }
}

#[cfg(test)]
mod tests {
    use crate::analysis::register_tokenizers;
    use tantivy::collector::TopDocs;
    use tantivy::query::QueryParser;
    use tantivy::schema::{
        IndexRecordOption, STORED, Schema, TextFieldIndexing, TextOptions, Value,
    };
    use tantivy::{Index, TantivyDocument, doc};

    fn tokens(tokenizer: &str, text: &str) -> Vec<(String, usize, usize, usize)> {
        let index = Index::create_in_ram(Schema::builder().build());
        register_tokenizers(&index);
        let mut analyzer = index.tokenizers().get(tokenizer).unwrap();
        let mut stream = analyzer.token_stream(text);
        let mut out = Vec::new();
        while stream.advance() {
            let t = stream.token();
            out.push((t.text.clone(), t.position, t.offset_from, t.offset_to));
        }
        out
    }

    fn terms(tokenizer: &str, text: &str) -> Vec<String> {
        tokens(tokenizer, text).into_iter().map(|t| t.0).collect()
    }

    #[test]
    fn code_splits_every_naming_convention_into_the_same_words() {
        for spelling in [
            "KeyReloader",
            "keyReloader",
            "key_reloader",
            "KEY_RELOADER",
            "key-reloader",
            "Key Reloader",
            "self.key_reloader",
            "crate::KeyReloader",
            "$keyReloader",
            "@KeyReloader",
            "__key_reloader__",
        ] {
            let words: Vec<String> = terms("code", spelling)
                .into_iter()
                .filter(|w| !matches!(w.as_str(), "self" | "crate"))
                .collect();
            assert_eq!(words, ["key", "reloader"], "{spelling}");
        }
    }

    #[test]
    fn code_reads_acronyms_and_keeps_digits_with_their_letters() {
        assert_eq!(terms("code", "HTTPServer"), ["http", "server"]);
        assert_eq!(
            terms("code", "parseHTTPRequest"),
            ["parse", "http", "request"]
        );
        assert_eq!(terms("code", "HTTP2Server"), ["http2", "server"]);
        assert_eq!(terms("code", "X509Certificate"), ["x509", "certificate"]);
        assert_eq!(terms("code", "sha256_digest"), ["sha256", "digest"]);
        assert_eq!(terms("code", "Ipv4Addr"), ["ipv4", "addr"]);
        assert_eq!(terms("code", "u64"), ["u64"]);
        assert_eq!(terms("code", "utf8Decode"), ["utf8", "decode"]);
        assert_eq!(
            terms("code", "MAX_INDEXED_TOKEN_LEN"),
            ["max", "indexed", "token", "len"]
        );
        assert_eq!(terms("code", "A"), ["a"]);
    }

    #[test]
    fn numbers_stay_whole_and_underscores_alone_are_punctuation() {
        assert_eq!(
            terms("code", "1_000_000 0xFF 2024"),
            ["1_000_000", "0xff", "2024"]
        );
        assert_eq!(terms("code", "let _ = __;"), ["let"]);
        assert_eq!(terms("code_ident", "let _ = __;"), ["let"]);
    }

    #[test]
    fn code_ident_keeps_each_identifier_whole() {
        assert_eq!(
            terms(
                "code_ident",
                "pub fn spawn(keys: Arc<KeyReloader>) -> key_reloader::Handle"
            ),
            [
                "pub",
                "fn",
                "spawn",
                "keys",
                "arc",
                "keyreloader",
                "key_reloader",
                "handle"
            ]
        );
        assert_eq!(
            terms("code_ident", "__init__ self.x_1"),
            ["__init__", "self", "x_1"]
        );
    }

    #[test]
    fn code_stem_stems_each_word() {
        assert_eq!(terms("code_stem", "KeyReloader"), ["key", "reload"]);
        assert_eq!(terms("code_stem", "reloading_keys"), ["reload", "key"]);
    }

    #[test]
    fn words_take_consecutive_positions_and_exact_offsets() {
        assert_eq!(
            tokens("code", "fn parseHTTPRequest()"),
            [
                ("fn".to_string(), 0, 0, 2),
                ("parse".to_string(), 1, 3, 8),
                ("http".to_string(), 2, 8, 12),
                ("request".to_string(), 3, 12, 19),
            ]
        );
        // Letters outside ASCII are letters: a Croatian comment reads as words.
        assert_eq!(terms("code", "// članak Županije"), ["članak", "županije"]);
    }

    #[test]
    fn a_long_identifier_is_dropped_as_by_every_tokenizing_analyzer() {
        let long = "a".repeat(200);
        assert!(terms("code_ident", &long).is_empty());
        assert_eq!(terms("code", &format!("short {long}")), ["short"]);
    }

    /// The point of the family, through the query parser: one phrase finds every spelling, and
    /// `code_ident` tells an identifier from the same words in prose.
    #[test]
    fn a_phrase_finds_every_spelling_and_an_identifier_only_itself() {
        let docs = [
            "let r = KeyReloader::new();",
            "fn key_reloader() {}",
            "// the key reloader runs on SIGHUP",
            "const KEY_RELOADER: u8 = 1;",
            "let reloader_key = 1;",
        ];
        let search = |tokenizer: &str, query: &str| -> Vec<u64> {
            let mut builder = Schema::builder();
            let indexing = TextFieldIndexing::default()
                .set_tokenizer(tokenizer)
                .set_index_option(IndexRecordOption::WithFreqsAndPositions);
            let body = builder.add_text_field(
                "body",
                TextOptions::default().set_indexing_options(indexing),
            );
            let id = builder.add_u64_field("id", STORED);
            let index = Index::create_in_ram(builder.build());
            register_tokenizers(&index);
            let mut writer = index.writer_with_num_threads(1, 15_000_000).unwrap();
            for (n, text) in docs.iter().enumerate() {
                writer
                    .add_document(doc!(body => *text, id => n as u64))
                    .unwrap();
            }
            writer.commit().unwrap();
            let searcher = index.reader().unwrap().searcher();
            let query = QueryParser::for_index(&index, vec![body])
                .parse_query(query)
                .unwrap();
            let mut found: Vec<u64> = searcher
                .search(&query, &TopDocs::with_limit(10).order_by_score())
                .unwrap()
                .into_iter()
                .map(|(_, address)| {
                    let doc: TantivyDocument = searcher.doc(address).unwrap();
                    doc.get_first(id).and_then(|v| v.as_u64()).unwrap()
                })
                .collect();
            found.sort();
            found
        };
        // A query term is analysed like the text, so the identifier itself is the phrase.
        assert_eq!(search("code", "KeyReloader"), [0, 1, 2, 3]);
        assert_eq!(search("code", "\"key reloader\""), [0, 1, 2, 3]);
        assert_eq!(search("code_ident", "key_reloader"), [1, 3]);
        assert_eq!(search("code_ident", "KeyReloader"), [0]);
        assert_eq!(search("code_stem", "\"key reload\""), [0, 1, 2, 3]);
    }
}
