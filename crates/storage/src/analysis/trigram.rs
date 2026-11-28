//! Substrings: the `trigram` analyzer.
//!
//! Every window of three characters in the text, spaces and punctuation included, each one position
//! after the last: `reload` is `rel` `elo` `loa` `oad` at positions 0 to 3. Because the windows of a
//! string overlap and stand at consecutive positions, a substring of three characters or more is
//! exactly a phrase of its trigrams. That phrase matches only where those characters stand together
//! in that order — inside `KeyReloader`, across `fn spawn(`, wherever — so a substring is found
//! exactly, with no verification step, in any case once the lower-caser has run.
//!
//! Tantivy's own `NgramTokenizer` puts every gram at position 0, which turns a query into an
//! unordered bag of grams that matches text holding them anywhere; this one exists for the
//! positions. Characters are Unicode scalar values, so a window never splits one, and offsets are
//! the bytes the window covers.
//!
//! A text of one or two characters has no trigram and writes nothing; a query value that short is
//! dropped and reported (`screen_clauses`), not run as a clause that cannot match.

use tantivy::tokenizer::{Token, TokenStream, Tokenizer};

/// Characters in a window.
const WIDTH: usize = 3;

/// The tokenizer behind `trigram`; the lower-caser is a filter after it.
#[derive(Clone, Debug, Default)]
pub(crate) struct TrigramTokenizer {
    token: Token,
    /// Byte offset of each character of the current text, then the text's length, kept between
    /// calls so a stream allocates only while its longest text grows.
    bounds: Vec<usize>,
}

impl Tokenizer for TrigramTokenizer {
    type TokenStream<'a> = TrigramTokenStream<'a>;

    fn token_stream<'a>(&'a mut self, text: &'a str) -> TrigramTokenStream<'a> {
        self.bounds.clear();
        self.bounds.extend(text.char_indices().map(|(at, _)| at));
        self.bounds.push(text.len());
        self.token.reset();
        TrigramTokenStream {
            text,
            bounds: &self.bounds,
            next: 0,
            token: &mut self.token,
        }
    }
}

pub(crate) struct TrigramTokenStream<'a> {
    text: &'a str,
    bounds: &'a [usize],
    /// The character the next window starts at.
    next: usize,
    token: &'a mut Token,
}

impl TokenStream for TrigramTokenStream<'_> {
    fn advance(&mut self) -> bool {
        // `bounds` holds one entry per character and one for the end, so a window starting at
        // character `next` ends at `bounds[next + WIDTH]`.
        let (Some(&from), Some(&to)) = (
            self.bounds.get(self.next),
            self.bounds.get(self.next + WIDTH),
        ) else {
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

    fn tokens(text: &str) -> Vec<(String, usize, usize, usize)> {
        let index = Index::create_in_ram(Schema::builder().build());
        register_tokenizers(&index);
        let mut analyzer = index.tokenizers().get("trigram").unwrap();
        let mut stream = analyzer.token_stream(text);
        let mut out = Vec::new();
        while stream.advance() {
            let t = stream.token();
            out.push((t.text.clone(), t.position, t.offset_from, t.offset_to));
        }
        out
    }

    fn terms(text: &str) -> Vec<String> {
        tokens(text).into_iter().map(|t| t.0).collect()
    }

    #[test]
    fn every_window_of_three_characters_at_consecutive_positions() {
        assert_eq!(terms("Reload"), ["rel", "elo", "loa", "oad"]);
        assert_eq!(terms("fn x("), ["fn ", "n x", " x("]);
        assert_eq!(terms("abc"), ["abc"]);
        // Too short for a window: nothing at all.
        assert!(terms("ab").is_empty());
        assert!(terms("").is_empty());
        let positions: Vec<usize> = tokens("reload").into_iter().map(|t| t.1).collect();
        assert_eq!(positions, [0, 1, 2, 3]);
    }

    /// Offsets are the bytes each window covers, so a character outside ASCII is never split and
    /// a highlight lands on whole characters.
    #[test]
    fn offsets_cover_whole_characters() {
        assert_eq!(
            tokens("Žup"),
            [("žup".to_string(), 0, 0, 4)],
            "Ž is two bytes"
        );
        assert_eq!(
            tokens("čaša"),
            [("čaš".to_string(), 0, 0, 5), ("aša".to_string(), 1, 2, 6),]
        );
    }

    /// Through the query parser: a substring is a phrase of its trigrams, found inside a word and
    /// across punctuation and spaces, and not where its characters stand apart.
    #[test]
    fn a_substring_is_found_as_a_phrase_and_only_where_it_stands_together() {
        let docs = [
            "let r = KeyReloader::new();",
            "pub fn spawn(keys: Arc<Keys>)",
            "rel ... oad elo loa",
            "fn spawner() {}",
        ];
        let mut builder = Schema::builder();
        let indexing = TextFieldIndexing::default()
            .set_tokenizer("trigram")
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
        let search = |query: &str| -> Vec<u64> {
            let query = QueryParser::for_index(&index, vec![body])
                .parse_query(query)
                .unwrap();
            let mut found: Vec<u64> = searcher
                .search(&query, &TopDocs::with_limit(10).order_by_score())
                .unwrap()
                .into_iter()
                .map(|(_, address)| {
                    let doc: TantivyDocument = searcher.doc(address).unwrap();
                    doc.get_first(id).unwrap().as_u64().unwrap()
                })
                .collect();
            found.sort();
            found
        };

        // Inside an identifier, in any case; the grams of doc 2 stand apart and do not match.
        assert_eq!(search("RELOAD"), [0]);
        assert_eq!(search("eyrel"), [0]);
        // Across a space and punctuation, quoted so the grammar keeps it one value.
        assert_eq!(search(r#""fn spawn(""#), [1]);
        assert_eq!(search(r#""fn spawn""#), [1, 3]);
        assert_eq!(search(r#""Arc<Key""#), [1]);
        // Three characters is one trigram, a plain term.
        assert_eq!(search("oad"), [0, 2]);
    }
}
