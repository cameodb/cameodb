//! A sort on a path inside a json field (ROADMAP P7).
//!
//! A json field with paths keeps a fast column per path and kind of value: one for the numbers
//! written there (a segment's integers and floats share one column), and one each for dates, text
//! and booleans. A path is free to hold several kinds — an amount that is a number in most
//! documents and `"n/a"` in a few — so the order has to be one across them, and the same in every
//! segment, shard and node, or a merge above would be comparing numbers with strings.
//!
//! The order: numbers, then dates, then text, then booleans, each kind in the order asked, and a
//! document with no value at the path last. The kinds keep their order under `desc`: a descending
//! sort on amounts still puts the amounts first and the `"n/a"` after them, rather than leading
//! with the stray strings. A document with values of two kinds at the path (`[1, "a"]`) sorts by
//! the earlier kind, and one with several values of a kind by the first.
//!
//! Tantivy's own collectors do not serve this. Its typed sort checks the field's declared type,
//! which for a json field is json, and its type-erased sort fails on a segment that holds no
//! column at the path — every segment written before the path first appeared.

use std::cmp::Ordering;

use tantivy::collector::sort_key::NaturalComparator;
use tantivy::collector::{SegmentSortKeyComputer, SortKeyComputer};
use tantivy::columnar::{Column, ColumnType, DynamicColumn, MonotonicallyMappableToU64, StrColumn};
use tantivy::{DateTime, DocId, Score, SegmentReader};

use crate::SortKey;

/// The kinds of value a path holds, in the order a sort takes them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Number,
    Date,
    Text,
    Boolean,
}

impl Kind {
    /// The segment key's rank for a value of this kind: greater sorts first, and a document
    /// without a value ranks 0, below every kind.
    fn rank(self) -> u8 {
        4 - self as u8
    }
}

/// A value at the path, as the sort reads it.
#[derive(Debug, Clone, PartialEq)]
enum PathValue {
    I64(i64),
    U64(u64),
    F64(f64),
    /// Epoch seconds, as a date sort key carries them.
    Date(i64),
    Text(String),
    Boolean(bool),
}

impl PathValue {
    fn kind(&self) -> Kind {
        match self {
            PathValue::I64(_) | PathValue::U64(_) | PathValue::F64(_) => Kind::Number,
            PathValue::Date(_) => Kind::Date,
            PathValue::Text(_) => Kind::Text,
            PathValue::Boolean(_) => Kind::Boolean,
        }
    }

    /// Ascending order between two values of one kind. One segment's numbers share a column and
    /// so a type, but two segments may differ — integers in one, floats in another — so numbers
    /// compare across their types: exactly between integers, as floats once one is a float.
    fn cmp_within_kind(&self, other: &Self) -> Ordering {
        use PathValue::*;
        match (self, other) {
            (I64(a), I64(b)) | (Date(a), Date(b)) => a.cmp(b),
            (U64(a), U64(b)) => a.cmp(b),
            (I64(a), U64(b)) => i128::from(*a).cmp(&i128::from(*b)),
            (U64(a), I64(b)) => i128::from(*a).cmp(&i128::from(*b)),
            (Text(a), Text(b)) => a.cmp(b),
            (Boolean(a), Boolean(b)) => a.cmp(b),
            (a, b) => match (a.as_f64(), b.as_f64()) {
                (Some(a), Some(b)) => a.total_cmp(&b),
                _ => Ordering::Equal,
            },
        }
    }

    fn as_f64(&self) -> Option<f64> {
        match self {
            PathValue::I64(value) => Some(*value as f64),
            PathValue::U64(value) => Some(*value as f64),
            PathValue::F64(value) => Some(*value),
            _ => None,
        }
    }

    fn into_sort_key(self) -> SortKey {
        match self {
            PathValue::I64(value) => SortKey::I64(value),
            PathValue::U64(value) => SortKey::U64(value),
            PathValue::F64(value) => SortKey::F64(value),
            PathValue::Date(value) => SortKey::JsonDate(value),
            PathValue::Text(value) => SortKey::Str(value),
            PathValue::Boolean(value) => SortKey::Bool(value),
        }
    }
}

/// A document's place in a sort on a path. Greater sorts first, which is what tantivy's
/// collector keeps.
#[derive(Debug, Clone)]
pub(crate) struct PathSortKey {
    value: Option<PathValue>,
    descending: bool,
}

impl PathSortKey {
    /// The key the merges above order on; `None` for a document with no value at the path.
    pub(crate) fn into_sort_key(self) -> Option<SortKey> {
        self.value.map(PathValue::into_sort_key)
    }
}

impl PartialEq for PathSortKey {
    fn eq(&self, other: &Self) -> bool {
        self.partial_cmp(other) == Some(Ordering::Equal)
    }
}

impl PartialOrd for PathSortKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(match (&self.value, &other.value) {
            (None, None) => Ordering::Equal,
            (Some(_), None) => Ordering::Greater,
            (None, Some(_)) => Ordering::Less,
            (Some(left), Some(right)) => match left.kind().cmp(&right.kind()) {
                Ordering::Equal => {
                    let ascending = left.cmp_within_kind(right);
                    if self.descending {
                        ascending
                    } else {
                        ascending.reverse()
                    }
                }
                // An earlier kind sorts first, whichever way the values go.
                kinds => kinds.reverse(),
            },
        })
    }
}

/// Orders documents by the value at a path inside a json field.
pub(crate) struct SortByJsonPath {
    /// The path as the caller names it, field first: `cells.amount`. Tantivy resolves it to the
    /// path's columns itself, `\.` escapes and `expand_dots` included.
    column: String,
    descending: bool,
}

impl SortByJsonPath {
    pub(crate) fn new(column: impl Into<String>, descending: bool) -> Self {
        SortByJsonPath {
            column: column.into(),
            descending,
        }
    }
}

impl SortKeyComputer for SortByJsonPath {
    type SortKey = PathSortKey;
    type Child = PathSegmentKeys;
    type Comparator = NaturalComparator;

    fn segment_sort_key_computer(
        &self,
        segment: &SegmentReader,
    ) -> tantivy::Result<PathSegmentKeys> {
        let mut keys = PathSegmentKeys {
            number: None,
            date: None,
            text: None,
            boolean: None,
            descending: self.descending,
        };
        // A segment with no value at the path has no column for it, and every document in it
        // sorts as missing.
        for handle in segment.fast_fields().dynamic_column_handles(&self.column)? {
            let column_type = handle.column_type();
            match column_type {
                ColumnType::I64 | ColumnType::U64 | ColumnType::F64 if keys.number.is_none() => {
                    keys.number = handle
                        .open_u64_lenient()?
                        .map(|column| (column, column_type));
                }
                ColumnType::DateTime => keys.date = handle.open_u64_lenient()?,
                ColumnType::Bool => keys.boolean = handle.open_u64_lenient()?,
                ColumnType::Str => {
                    if let DynamicColumn::Str(column) = handle.open()? {
                        keys.text = Some(column);
                    }
                }
                // Bytes and ip columns: a json value never writes one.
                _ => {}
            }
        }
        Ok(keys)
    }
}

/// One segment's columns at the path, each as the order-preserving `u64` the column stores:
/// a number or date mapped monotonically, a string as its term ordinal, a boolean as 0 or 1.
pub(crate) struct PathSegmentKeys {
    number: Option<(Column<u64>, ColumnType)>,
    date: Option<Column<u64>>,
    text: Option<StrColumn>,
    boolean: Option<Column<u64>>,
    descending: bool,
}

impl SegmentSortKeyComputer for PathSegmentKeys {
    type SortKey = PathSortKey;
    /// The kind's rank, then the value ranked so that greater sorts first in the order asked.
    type SegmentSortKey = (u8, u64);
    type SegmentComparator = NaturalComparator;

    #[inline]
    fn segment_sort_key(&mut self, doc: DocId, _score: Score) -> (u8, u64) {
        let found = self
            .number
            .as_ref()
            .and_then(|(column, _)| column.first(doc))
            .map(|value| (Kind::Number, value))
            .or_else(|| {
                let column = self.date.as_ref()?;
                column.first(doc).map(|value| (Kind::Date, value))
            })
            .or_else(|| {
                let column = self.text.as_ref()?;
                column.ords().first(doc).map(|value| (Kind::Text, value))
            })
            .or_else(|| {
                let column = self.boolean.as_ref()?;
                column.first(doc).map(|value| (Kind::Boolean, value))
            });
        match found {
            None => (0, 0),
            Some((kind, value)) => (
                kind.rank(),
                if self.descending {
                    value
                } else {
                    u64::MAX - value
                },
            ),
        }
    }

    fn convert_segment_sort_key(&self, (rank, ranked): (u8, u64)) -> PathSortKey {
        let stored = if self.descending {
            ranked
        } else {
            u64::MAX - ranked
        };
        let value = if rank == Kind::Number.rank() {
            self.number
                .as_ref()
                .map(|(_, column_type)| match column_type {
                    ColumnType::I64 => PathValue::I64(i64::from_u64(stored)),
                    ColumnType::U64 => PathValue::U64(stored),
                    _ => PathValue::F64(f64::from_u64(stored)),
                })
        } else if rank == Kind::Date.rank() {
            Some(PathValue::Date(
                DateTime::from_u64(stored).into_timestamp_secs(),
            ))
        } else if rank == Kind::Text.rank() {
            self.text.as_ref().and_then(|column| {
                let mut text = String::new();
                column
                    .ord_to_str(stored, &mut text)
                    .ok()?
                    .then_some(PathValue::Text(text))
            })
        } else if rank == Kind::Boolean.rank() {
            Some(PathValue::Boolean(stored != 0))
        } else {
            None
        };
        PathSortKey {
            value,
            descending: self.descending,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(value: Option<PathValue>, descending: bool) -> PathSortKey {
        PathSortKey { value, descending }
    }

    /// The order a list of keys takes: greatest first, as the collector keeps them.
    fn ordered(mut keys: Vec<PathSortKey>) -> Vec<Option<PathValue>> {
        keys.sort_by(|a, b| b.partial_cmp(a).unwrap());
        keys.into_iter().map(|key| key.value).collect()
    }

    #[test]
    fn kinds_keep_their_order_whichever_way_the_values_go() {
        let values = || {
            vec![
                Some(PathValue::Text("n/a".into())),
                None,
                Some(PathValue::I64(5)),
                Some(PathValue::Boolean(true)),
                Some(PathValue::Date(100)),
                Some(PathValue::F64(2.5)),
            ]
        };
        let ascending = ordered(values().into_iter().map(|v| key(v, false)).collect());
        assert_eq!(
            ascending,
            vec![
                Some(PathValue::F64(2.5)),
                Some(PathValue::I64(5)),
                Some(PathValue::Date(100)),
                Some(PathValue::Text("n/a".into())),
                Some(PathValue::Boolean(true)),
                None,
            ]
        );
        let descending = ordered(values().into_iter().map(|v| key(v, true)).collect());
        assert_eq!(
            descending,
            vec![
                Some(PathValue::I64(5)),
                Some(PathValue::F64(2.5)),
                Some(PathValue::Date(100)),
                Some(PathValue::Text("n/a".into())),
                Some(PathValue::Boolean(true)),
                None,
            ]
        );
    }

    #[test]
    fn numbers_compare_across_their_types() {
        let big = PathValue::U64(u64::MAX);
        let negative = PathValue::I64(-1);
        assert_eq!(negative.cmp_within_kind(&big), Ordering::Less);
        assert_eq!(
            PathValue::I64(3).cmp_within_kind(&PathValue::F64(2.5)),
            Ordering::Greater
        );
    }
}
