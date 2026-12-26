//! The text of a text column's values, which hold it as the number of a term in a sorted dictionary.
//!
//! Tantivy reads one term by unpacking the dictionary block it is in and walking that from its
//! beginning, so many terms read one at a time unpack the same few blocks again and again. Read
//! together they are one walk ([`read_terms`]).
//!
//! A sort learns the terms it wants one at a time, when the numbers of a segment's best hits are
//! turned into the text that the segments are merged by (quickwit-oss/tantivy#2776). But the hits
//! of a page sorted by that text are neighbours in the dictionary, so a term is read with those
//! around it ([`TextColumn`]). One at a time, a page of a thousand spent most of its search there.

use std::cell::RefCell;
use std::collections::HashMap;
use std::io;

use tantivy::collector::sort_key::NaturalComparator;
use tantivy::collector::{SegmentSortKeyComputer, SortKeyComputer};
use tantivy::columnar::{Column, StrColumn};
use tantivy::{DocId, Score, SegmentReader};

/// Read the terms in `wanted`, each given by its number and with what it is for, in one walk over the
/// dictionary, and hand them to `take` in the dictionary's order. One that is not there is left out.
pub(crate) fn read_terms<T>(
    column: &StrColumn,
    mut wanted: Vec<(u64, T)>,
    mut take: impl FnMut(T, &str),
) -> io::Result<()> {
    wanted.sort_unstable_by_key(|&(ord, _)| ord);
    let (ords, uses): (Vec<u64>, Vec<T>) = wanted.into_iter().unzip();
    let mut uses = uses.into_iter();
    let dictionary = column.dictionary();
    dictionary.sorted_ords_to_term_cb(ords.into_iter(), |term| {
        let term = std::str::from_utf8(term).map_err(io::Error::other)?;
        if let Some(used_for) = uses.next() {
            take(used_for, term);
        }
        Ok(())
    })?;
    Ok(())
}

/// Terms read at once. A dictionary block holds some hundreds, and most of what a read costs is to
/// unpack one, so a hit with no neighbour on the page pays little for the terms read beside it.
const STRETCH: u64 = 128;

/// The most text kept of the terms read, in one segment. A page of neighbours is far below it; one
/// of hits spread over a large dictionary would keep [`STRETCH`] terms for each of them.
const KEPT_BYTES: usize = 1 << 20;

/// A run of [`STRETCH`] neighbouring terms, or fewer at the dictionary's end.
struct Stretch {
    text: String,
    /// Where each term ends in `text`.
    ends: Vec<usize>,
}

impl Stretch {
    fn term(&self, at: usize) -> Option<&str> {
        let begin = match at {
            0 => 0,
            _ => *self.ends.get(at - 1)?,
        };
        self.text.get(begin..*self.ends.get(at)?)
    }
}

/// What has been read of a dictionary, by the number of the stretch.
#[derive(Default)]
struct Read {
    stretches: HashMap<u64, Stretch>,
    bytes: usize,
}

/// One segment's text column, with the terms read so far.
pub(crate) struct TextColumn {
    column: StrColumn,
    read: RefCell<Read>,
}

impl TextColumn {
    pub(crate) fn new(column: StrColumn) -> Self {
        Self {
            column,
            read: RefCell::default(),
        }
    }

    pub(crate) fn ords(&self) -> &Column<u64> {
        self.column.ords()
    }

    /// The text of the term `ord`; `None` when it cannot be read.
    pub(crate) fn term(&self, ord: u64) -> Option<String> {
        let mut read = self.read.borrow_mut();
        let (number, at) = (ord / STRETCH, (ord % STRETCH) as usize);
        if !read.stretches.contains_key(&number) {
            let stretch = self.read_stretch(number);
            if read.bytes > KEPT_BYTES {
                *read = Read::default();
            }
            read.bytes += stretch.text.len();
            read.stretches.insert(number, stretch);
        }
        read.stretches[&number].term(at).map(str::to_string)
    }

    /// As far as it can be read: a term beyond that is missing from it.
    fn read_stretch(&self, number: u64) -> Stretch {
        let dictionary = self.column.dictionary();
        let first = number * STRETCH;
        let end = first
            .saturating_add(STRETCH)
            .min(dictionary.num_terms() as u64);
        let mut stretch = Stretch {
            text: String::new(),
            ends: Vec::with_capacity(STRETCH as usize),
        };
        let _ = dictionary.sorted_ords_to_term_cb(first..end, |term| {
            stretch.text.push_str(&String::from_utf8_lossy(term));
            stretch.ends.push(stretch.text.len());
            Ok(())
        });
        stretch
    }
}

/// Orders documents by the first value of a text column; one without a value has no key.
pub(crate) struct SortByText {
    column: String,
}

impl SortByText {
    pub(crate) fn new(column: impl Into<String>) -> Self {
        Self {
            column: column.into(),
        }
    }
}

impl SortKeyComputer for SortByText {
    type SortKey = Option<String>;
    type Child = TextSegmentKeys;
    type Comparator = NaturalComparator;

    fn segment_sort_key_computer(
        &self,
        segment: &SegmentReader,
    ) -> tantivy::Result<TextSegmentKeys> {
        let column = segment.fast_fields().str(&self.column)?;
        Ok(TextSegmentKeys(column.map(TextColumn::new)))
    }
}

/// One segment's column, `None` in a segment that has none.
pub(crate) struct TextSegmentKeys(Option<TextColumn>);

impl SegmentSortKeyComputer for TextSegmentKeys {
    type SortKey = Option<String>;
    type SegmentSortKey = Option<u64>;
    type SegmentComparator = NaturalComparator;

    #[inline(always)]
    fn segment_sort_key(&mut self, doc: DocId, _score: Score) -> Option<u64> {
        self.0.as_ref()?.ords().first(doc)
    }

    fn convert_segment_sort_key(&self, ord: Option<u64>) -> Option<String> {
        self.0.as_ref()?.term(ord?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tantivy::collector::TopDocs;
    use tantivy::query::AllQuery;
    use tantivy::schema::{FAST, STRING, Schema};
    use tantivy::{Index, IndexWriter, Order, doc};

    /// Every term of a column comes back as tantivy itself reads it, in any order asked and with
    /// more text than is kept, and one that is not there does not.
    #[test]
    fn a_column_s_terms_are_the_ones_tantivy_reads() {
        let mut schema = Schema::builder();
        let name = schema.add_text_field("name", STRING | FAST);
        let index = Index::create_in_ram(schema.build());
        let mut writer: IndexWriter = index.writer_with_num_threads(1, 20_000_000).unwrap();
        let count = 3 * STRETCH + 17;
        // Long enough together to be let go of on the way.
        let term = |n: u64| format!("ž{n:05}-{}", "x".repeat(KEPT_BYTES / 300));
        for n in 0..count {
            writer.add_document(doc!(name => term(n))).unwrap();
        }
        writer.commit().unwrap();
        let searcher = index.reader().unwrap().searcher();
        let fast = searcher.segment_reader(0).fast_fields();
        let column = TextColumn::new(fast.str("name").unwrap().unwrap());
        for step in 0..2 * count {
            let ord = step * 101 % count;
            assert_eq!(column.term(ord), Some(term(ord)), "{ord}");
            assert!(column.read.borrow().bytes <= 2 * KEPT_BYTES);
        }
        assert_eq!(column.term(count), None);
        assert_eq!(column.term(u64::MAX), None);

        let wanted = vec![(count - 1, 'd'), (5, 'b'), (0, 'a'), (5, 'c')];
        let mut read = Vec::new();
        read_terms(&column.column, wanted, |used_for, text| {
            read.push((text.to_string(), used_for));
        })
        .unwrap();
        read.sort_by_key(|(_, used_for)| *used_for);
        let expected = [(0, 'a'), (5, 'b'), (5, 'c'), (count - 1, 'd')];
        assert_eq!(read, expected.map(|(ord, used_for)| (term(ord), used_for)));
    }

    /// The same page as tantivy's own sort, both ways, over several segments of which one has no
    /// value at all: a document without one comes last.
    #[test]
    fn a_page_is_the_one_tantivy_s_own_sort_gives() {
        let mut schema = Schema::builder();
        let name = schema.add_text_field("name", STRING | FAST);
        let index = Index::create_in_ram(schema.build());
        let mut writer: IndexWriter = index.writer_with_num_threads(1, 20_000_000).unwrap();
        writer.set_merge_policy(Box::new(tantivy::merge_policy::NoMergePolicy));
        for segment in 0..4u64 {
            for n in 0..500 {
                let mut document = doc!();
                if segment != 3 && n % 7 != 0 {
                    document.add_text(name, format!("name {}", n * (segment + 3) % 611));
                }
                writer.add_document(document).unwrap();
            }
            writer.commit().unwrap();
        }
        let searcher = index.reader().unwrap().searcher();
        assert_eq!(searcher.segment_readers().len(), 4);
        for order in [Order::Asc, Order::Desc] {
            for limit in [1, 10, 700, 2000] {
                let top = || TopDocs::with_limit(limit);
                let own = top().order_by((SortByText::new("name"), order));
                let theirs = top().order_by_string_fast_field("name", order);
                assert_eq!(
                    searcher.search(&AllQuery, &own).unwrap(),
                    searcher.search(&AllQuery, &theirs).unwrap(),
                    "{order:?} {limit}"
                );
            }
        }
    }
}
