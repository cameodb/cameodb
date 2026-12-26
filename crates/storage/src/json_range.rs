//! A range or comparison at a path inside a json field: `cells.amount:[1 TO 2.5]`.
//!
//! A path has no declared type. Each value at it is indexed as what it looks like — a number, a
//! date-time, a string — in a column of its own kind, and the whole numbers of one segment may be the
//! fractions of the next. Tantivy builds both bounds as one kind each and expects them to agree
//! with each other and with the column: `[1 TO 2.5]`, `[2024-01-01T00:00:00Z TO 2024-06-30]` and
//! `>false` ended the search in an error, `>2.5` found 2 among whole numbers, and `>2024-06-01` no date.
//!
//! So the bounds are read here as every kind that all of them can be, and the range is asked of the
//! values of each: `>2024-06-01` of the date-times and of the strings, `[1 TO 2.5]` of the numbers.

use std::ops::Bound;

use tantivy::columnar::ColumnType;
use tantivy::query::{
    BooleanQuery, BoundsRange, EmptyScorer, EnableScoring, Explanation, FastFieldRangeWeight,
    Query, RangeQuery, Scorer, Weight,
};
use tantivy::query_grammar::UserInputBound;
use tantivy::schema::{Field, FieldType, Schema};
use tantivy::{DateTime, DocId, Score, SegmentReader, Term};

use crate::schema::parse_date_str_to_tantivy;

/// The range `lower` to `upper` over the values at `path` of `field`; `None` where the bounds are
/// booleans, which have no order.
pub(crate) fn range_at_path(
    schema: &Schema,
    field: Field,
    path: &str,
    lower: &UserInputBound,
    upper: &UserInputBound,
) -> Option<Box<dyn Query>> {
    let FieldType::JsonObject(options) = schema.get_field_entry(field).field_type() else {
        return None;
    };
    let at = Term::from_field_json_path(field, path, options.is_expand_dots_enabled());
    let (lower, upper) = (bound(lower), bound(upper));
    let texts: Vec<&str> = [lower, upper]
        .iter()
        .filter_map(|bound| match bound {
            Bound::Included(text) | Bound::Excluded(text) => Some(*text),
            Bound::Unbounded => None,
        })
        .collect();
    let all = |test: fn(&str) -> bool| texts.iter().all(|text| test(text));
    if all(|text| matches!(text, "true" | "false")) {
        return None;
    }

    let mut kinds: Vec<Box<dyn Query>> = Vec::new();
    let numbers = all(|text| Number::read(text).is_some());
    if numbers {
        let number = |text| Number::read(text).expect("read above");
        kinds.push(Box::new(NumbersAtPath {
            column: at.get_full_path(schema),
            at: at.clone(),
            lower: lower.map(number),
            upper: upper.map(number),
        }));
    }
    if all(|text| date(text).is_some()) {
        let term = |text| {
            let mut term = at.clone();
            term.append_type_and_fast_value(date(text).expect("read above"));
            term
        };
        kinds.push(Box::new(RangeQuery::new(lower.map(term), upper.map(term))));
    }
    // A string that is a whole date-time is indexed as one, so there is none to compare with it.
    if !numbers && !all(|text| date_time(text).is_some()) {
        let term = |text: &str| {
            let mut term = at.clone();
            term.append_type_and_str(text);
            term
        };
        kinds.push(Box::new(RangeQuery::new(lower.map(term), upper.map(term))));
    }
    Some(match kinds.len() {
        1 => kinds.remove(0),
        _ => Box::new(BooleanQuery::union(kinds)),
    })
}

fn bound(bound: &UserInputBound) -> Bound<&str> {
    match bound {
        UserInputBound::Inclusive(text) => Bound::Included(text),
        UserInputBound::Exclusive(text) => Bound::Excluded(text),
        UserInputBound::Unbounded => Bound::Unbounded,
    }
}

fn date_time(text: &str) -> Option<DateTime> {
    let parsed = chrono::DateTime::parse_from_rfc3339(text).ok()?;
    Some(DateTime::from_timestamp_nanos(
        parsed.timestamp_nanos_opt()?,
    ))
}

/// A date literal in any of its forms. Of the bare numbers only a year, `2024`, is one here.
fn date(text: &str) -> Option<DateTime> {
    if text.len() != 4 && Number::read(text).is_some() {
        return None;
    }
    date_time(text).or_else(|| parse_date_str_to_tantivy(text).map(|(date, ..)| date))
}

/// A bound, as exact as it was written.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Number {
    Whole(i128),
    Fraction(f64),
}

impl Number {
    fn read(text: &str) -> Option<Self> {
        if let Ok(whole) = text.parse() {
            return Some(Self::Whole(whole));
        }
        let value = text.parse::<f64>().ok().filter(|value| value.is_finite())?;
        Some(match value.fract() == 0.0 {
            // As far as a column of whole numbers goes, and past it by a wide margin.
            true => Self::Whole(value as i128),
            false => Self::Fraction(value),
        })
    }

    fn as_f64(self) -> f64 {
        match self {
            Self::Whole(whole) => whole as f64,
            Self::Fraction(value) => value,
        }
    }
}

/// The least and the greatest whole number in the range.
fn whole_between(lower: Bound<Number>, upper: Bound<Number>) -> (i128, i128) {
    use Number::{Fraction, Whole};
    let least = match lower {
        Bound::Unbounded => i128::MIN,
        Bound::Included(Whole(whole)) => whole,
        Bound::Excluded(Whole(whole)) => whole.saturating_add(1),
        Bound::Included(Fraction(value)) | Bound::Excluded(Fraction(value)) => value.ceil() as i128,
    };
    let greatest = match upper {
        Bound::Unbounded => i128::MAX,
        Bound::Included(Whole(whole)) => whole,
        Bound::Excluded(Whole(whole)) => whole.saturating_sub(1),
        Bound::Included(Fraction(value)) | Bound::Excluded(Fraction(value)) => {
            value.floor() as i128
        }
    };
    (least, greatest)
}

/// The numbers in a range, whichever of the three columns of numbers a segment keeps them in.
#[derive(Debug, Clone)]
struct NumbersAtPath {
    column: String,
    /// The path, for a bound to be written behind.
    at: Term,
    lower: Bound<Number>,
    upper: Bound<Number>,
}

impl NumbersAtPath {
    fn term<T: tantivy::fastfield::FastValue>(&self, value: T) -> Term {
        let mut term = self.at.clone();
        term.append_type_and_fast_value(value);
        term
    }

    /// The bounds as whole numbers of a column that holds `least` to `greatest`.
    fn whole<T: tantivy::fastfield::FastValue + TryFrom<i128> + Into<i128>>(
        &self,
        least: T,
        greatest: T,
    ) -> Option<BoundsRange<Term>> {
        let (from, to) = whole_between(self.lower, self.upper);
        let (from, to) = (from.max(least.into()), to.min(greatest.into()));
        let term = |value| T::try_from(value).ok().map(|value| self.term(value));
        (from <= to).then_some(())?;
        Some(BoundsRange::new(
            Bound::Included(term(from)?),
            Bound::Included(term(to)?),
        ))
    }
}

impl Query for NumbersAtPath {
    fn weight(&self, _: EnableScoring<'_>) -> tantivy::Result<Box<dyn Weight>> {
        Ok(Box::new(self.clone()))
    }
}

impl Weight for NumbersAtPath {
    fn scorer(&self, reader: &SegmentReader, boost: Score) -> tantivy::Result<Box<dyn Scorer>> {
        let numbers = [ColumnType::I64, ColumnType::U64, ColumnType::F64];
        let column = reader
            .fast_fields()
            .u64_lenient_for_type(Some(&numbers), &self.column)?;
        let bounds = match column {
            Some((_, ColumnType::I64)) => self.whole(i64::MIN, i64::MAX),
            Some((_, ColumnType::U64)) => self.whole(u64::MIN, u64::MAX),
            Some(_) => {
                let term = |number: Number| self.term(number.as_f64());
                Some(BoundsRange::new(self.lower.map(term), self.upper.map(term)))
            }
            None => None,
        };
        match bounds {
            Some(bounds) => FastFieldRangeWeight::new(bounds).scorer(reader, boost),
            None => Ok(Box::new(EmptyScorer)),
        }
    }

    fn explain(&self, reader: &SegmentReader, doc: DocId) -> tantivy::Result<Explanation> {
        let mut scorer = self.scorer(reader, 1.0)?;
        if scorer.seek(doc) != doc {
            return Err(tantivy::TantivyError::InvalidArgument(format!(
                "Document #({doc}) does not match"
            )));
        }
        Ok(Explanation::new("numbers at a json path", scorer.score()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fraction_bounds_whole_numbers_by_the_ones_beyond_it() {
        let number = |text: &str| Number::read(text).unwrap();
        for (lower, upper, wanted) in [
            (Bound::Excluded("2.5"), Bound::Unbounded, (3, i128::MAX)),
            (Bound::Included("-2.5"), Bound::Included("2.5"), (-2, 2)),
            (Bound::Excluded("1"), Bound::Excluded("3.0"), (2, 2)),
            (Bound::Unbounded, Bound::Excluded("-0.5"), (i128::MIN, -1)),
        ] {
            assert_eq!(
                whole_between(lower.map(number), upper.map(number)),
                wanted,
                "{lower:?} {upper:?}"
            );
        }
        assert_eq!(Number::read("nan"), None);
        assert_eq!(Number::read("inf"), None);
        assert_eq!(Number::read("1e400"), None);
        let tenth_of_the_way = Number::Whole(10_000_000_000_000_000_000);
        assert_eq!(number("1e19"), tenth_of_the_way);
    }

    #[test]
    fn only_a_year_is_a_date_among_the_bare_numbers() {
        assert!(date("2024").is_some());
        assert!(date("2024-06").is_some());
        assert!(date("1718445600").is_none());
        assert!(date("20240615").is_none());
    }
}
