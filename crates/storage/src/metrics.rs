//! The lowest and highest value of a field over the documents a query matches (ROADMAP K1).
//!
//! Read from the field's fast column, segment by segment, with the query's own matching set:
//! the same parse, the same discarded clauses, the same "nothing survived means nothing
//! matched" rule a search applies. Not Tantivy's aggregation API, which answers every metric
//! as an `f64` — an `i64` or `u64` past 2⁵³ comes back wrong, and a date as nanoseconds in a
//! float. The column holds the exact value in its own type, so that is what is kept: an
//! integer extreme is exact at any magnitude, and a date is rendered as RFC 3339.
//!
//! Not `Column::min_value()`/`max_value()` either, which need no scan and answer a different
//! question: what the column ever held, deleted documents and the query both ignored.
//!
//! The same walk counts a field's values (ROADMAP A10): how many matching documents hold each
//! value, most frequent first. From the field's fast column when it has one; otherwise from its
//! postings — each term's documents intersected with the matches, after the walk — which is why
//! a string field needs no column to be counted, only to be counted faster over few matches.

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};

use chrono::{SecondsFormat, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as JsonValue};
use tantivy::columnar::{Column, StrColumn};
use tantivy::schema::{Field, FieldType, IndexRecordOption, Schema};
use tantivy::{DateTime, DocId, DocSet, Score, SegmentReader, TERMINATED};

use crate::StoreError;

/// How many values of each field an answer lists when the request does not say (ROADMAP A10).
pub const DEFAULT_VALUES_TOP: usize = 10;
/// The most values of a field a request may ask to be listed.
pub const MAX_VALUES_TOP: usize = 1000;
/// How many values of a field a source sends to the merge — a shard to its node, a node to
/// the node merging a broadcast. A source holding more distinct values among its matches
/// sends its most frequent this many, and the answer says its counts are not exact.
pub const SOURCE_VALUES: usize = 1000;

/// Which fields a search measures: `{"min": [...], "max": [...], "values": [...], "top": N}`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MetricsSpec {
    /// Fields whose lowest value is wanted.
    #[serde(default)]
    pub min: Vec<String>,
    /// Fields whose highest value is wanted.
    #[serde(default)]
    pub max: Vec<String>,
    /// Fields whose most frequent values over the matches are wanted, each with the number of
    /// matching documents holding it (ROADMAP A10). Skipped on the wire when empty, so a peer on
    /// a build that predates it reads every other request as before.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub values: Vec<String>,
    /// How many values of each field `values` lists; [`DEFAULT_VALUES_TOP`] when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top: Option<usize>,
}

impl MetricsSpec {
    /// Every field whose extremes are asked for, once, in the order first named.
    pub fn fields(&self) -> Vec<&str> {
        let mut fields: Vec<&str> = Vec::new();
        for name in self.min.iter().chain(&self.max) {
            if !fields.contains(&name.as_str()) {
                fields.push(name);
            }
        }
        fields
    }

    /// Every field whose values are asked for, once, in the order first named.
    pub fn value_fields(&self) -> Vec<&str> {
        let mut fields: Vec<&str> = Vec::new();
        for name in &self.values {
            if !fields.contains(&name.as_str()) {
                fields.push(name);
            }
        }
        fields
    }

    /// How many values of each field the answer lists.
    pub fn values_top(&self) -> usize {
        self.top.unwrap_or(DEFAULT_VALUES_TOP)
    }

    /// The spec as a source of a merge is asked it: every value it can send, up to
    /// [`SOURCE_VALUES`], so the merge counts across sources before it cuts to `top`.
    pub fn for_sources(mut self) -> Self {
        if !self.values.is_empty() {
            self.top = Some(SOURCE_VALUES.max(self.values_top()));
        }
        self
    }

    /// The refusal for a `top` past [`MAX_VALUES_TOP`] or of zero, as the message a caller reads.
    pub fn top_refusal(&self) -> Option<String> {
        match self.top {
            Some(0) => Some("`top` must be at least 1".into()),
            Some(top) if top > MAX_VALUES_TOP => Some(format!(
                "`top` is at most {MAX_VALUES_TOP}, the most values of a field an answer lists"
            )),
            _ => None,
        }
    }
}

/// How many matching documents hold one value of a field.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ValueCount {
    /// The value as a hit shows it: a string, a number, `true`/`false`, or a date in RFC 3339.
    pub value: JsonValue,
    pub count: u64,
}

/// A field's most frequent values over the matches, most frequent first.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ValueCounts {
    pub counts: Vec<ValueCount>,
    /// The counts of the values not listed, summed.
    #[serde(default)]
    pub other: u64,
    /// A source held more distinct values than it could send, so a listed count may be lower
    /// than the truth and a value just past the list may belong on it.
    #[serde(default)]
    pub cut: bool,
}

impl ValueCounts {
    /// A walk's counts, ranked and cut at a source to `keep`, with what its segments left off.
    pub(crate) fn ranked(tally: Tally, keep: usize) -> Self {
        let mut counts: Vec<ValueCount> = tally
            .counts
            .into_values()
            .map(|(value, count)| ValueCount { value, count })
            .collect();
        counts.sort_by(rank);
        let mut ranked = Self {
            counts,
            other: tally.other,
            cut: tally.cut,
        };
        ranked.cut |= ranked.keep(keep);
        ranked
    }

    /// Keep the first `n`, folding the rest into `other`; whether anything was dropped.
    fn keep(&mut self, n: usize) -> bool {
        if self.counts.len() <= n {
            return false;
        }
        self.other += self.counts.drain(n..).map(|c| c.count).sum::<u64>();
        true
    }

    /// Take in another source's counts of the same field: each value's counts summed.
    pub fn merge(&mut self, other: &ValueCounts) {
        let mut tally: HashMap<String, usize> = self
            .counts
            .iter()
            .enumerate()
            .map(|(at, c)| (c.value.to_string(), at))
            .collect();
        for theirs in &other.counts {
            match tally.get(&theirs.value.to_string()) {
                Some(&at) => self.counts[at].count += theirs.count,
                None => {
                    tally.insert(theirs.value.to_string(), self.counts.len());
                    self.counts.push(theirs.clone());
                }
            }
        }
        self.other += other.other;
        self.cut |= other.cut;
        self.counts.sort_by(rank);
    }

    /// `{"counts": [{"value", "count"}...], "other": N, "exact": false}`, `other` only when
    /// something was left off and `exact` only when a source cut its list.
    pub fn to_json(&self) -> JsonValue {
        let mut out = Map::new();
        out.insert(
            "counts".into(),
            serde_json::to_value(&self.counts).unwrap_or_default(),
        );
        if self.other > 0 {
            out.insert("other".into(), JsonValue::from(self.other));
        }
        if self.cut {
            out.insert("exact".into(), JsonValue::Bool(false));
        }
        JsonValue::Object(out)
    }

    /// Read back what [`to_json`](Self::to_json) wrote.
    pub fn from_json(value: &JsonValue) -> Self {
        Self {
            counts: value
                .get("counts")
                .and_then(|c| serde_json::from_value(c.clone()).ok())
                .unwrap_or_default(),
            other: value.get("other").and_then(JsonValue::as_u64).unwrap_or(0),
            cut: value.get("exact").and_then(JsonValue::as_bool) == Some(false),
        }
    }
}

/// Most frequent first; a tie in the value's own order — numbers by number, the rest by text —
/// so the same counts list the same way from every node.
fn rank(a: &ValueCount, b: &ValueCount) -> Ordering {
    b.count
        .cmp(&a.count)
        .then_with(|| match (&a.value, &b.value) {
            (JsonValue::Number(x), JsonValue::Number(y)) => compare_rendered(&a.value, &b.value)
                .unwrap_or_else(|| x.to_string().cmp(&y.to_string())),
            (JsonValue::String(x), JsonValue::String(y)) => x.cmp(y),
            _ => a.value.to_string().cmp(&b.value.to_string()),
        })
}

/// One extreme, in the type of the column it was read from.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "lowercase")]
pub enum MetricValue {
    I64(i64),
    U64(u64),
    F64(f64),
    /// Seconds since the epoch, the precision every date is written at.
    Date(i64),
}

impl MetricValue {
    /// The order of two values of one field. Values of one field share a type; across types —
    /// which only a schema that disagrees between shards could produce — they compare as
    /// numbers, exactly while both are integers.
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::I64(a), Self::I64(b)) | (Self::Date(a), Self::Date(b)) => a.cmp(b),
            (Self::U64(a), Self::U64(b)) => a.cmp(b),
            (Self::F64(a), Self::F64(b)) => a.total_cmp(b),
            _ => match (self.as_i128(), other.as_i128()) {
                (Some(a), Some(b)) => a.cmp(&b),
                _ => self.as_f64().total_cmp(&other.as_f64()),
            },
        }
    }

    fn as_i128(&self) -> Option<i128> {
        match *self {
            Self::I64(v) | Self::Date(v) => Some(i128::from(v)),
            Self::U64(v) => Some(i128::from(v)),
            Self::F64(_) => None,
        }
    }

    fn as_f64(&self) -> f64 {
        match *self {
            Self::I64(v) | Self::Date(v) => v as f64,
            Self::U64(v) => v as f64,
            Self::F64(v) => v,
        }
    }

    /// The value as a caller reads it: a JSON number, or an RFC 3339 string for a date.
    pub fn to_json(&self) -> JsonValue {
        match *self {
            Self::I64(v) => JsonValue::from(v),
            Self::U64(v) => JsonValue::from(v),
            Self::F64(v) => serde_json::Number::from_f64(v)
                .map(JsonValue::Number)
                .unwrap_or(JsonValue::Null),
            Self::Date(secs) => Utc
                .timestamp_opt(secs, 0)
                .single()
                .map(|at| JsonValue::String(at.to_rfc3339_opts(SecondsFormat::Secs, true)))
                .unwrap_or(JsonValue::Null),
        }
    }
}

/// The lowest and highest value seen of one field.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Extremes {
    min: Option<MetricValue>,
    max: Option<MetricValue>,
}

impl Extremes {
    fn offer(&mut self, value: MetricValue) {
        if self.min.is_none_or(|min| value.cmp(&min) == Ordering::Less) {
            self.min = Some(value);
        }
        if self
            .max
            .is_none_or(|max| value.cmp(&max) == Ordering::Greater)
        {
            self.max = Some(value);
        }
    }

    fn merge(&mut self, other: &Extremes) {
        for value in [other.min, other.max].into_iter().flatten() {
            self.offer(value);
        }
    }
}

/// What a search measured: per field asked for, its extreme over the matching documents, or
/// `None` when no matching document holds a value — no minimum, which is not `0`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FieldMetrics {
    pub min: BTreeMap<String, Option<MetricValue>>,
    pub max: BTreeMap<String, Option<MetricValue>>,
    /// Per field asked for in `values`, its counted values; skipped on the wire when none were
    /// asked, so a node on a build that predates it reads the extremes as before.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub values: BTreeMap<String, ValueCounts>,
    /// How many values of each field [`to_json`](Self::to_json) lists; the request's `top`.
    #[serde(skip)]
    pub top: usize,
}

impl FieldMetrics {
    /// The answer for documents that hold no value at all: every field asked for, `None`.
    pub fn nothing(spec: &MetricsSpec) -> Self {
        let none = |names: &[String]| names.iter().map(|name| (name.clone(), None)).collect();
        Self {
            min: none(&spec.min),
            max: none(&spec.max),
            values: spec
                .value_fields()
                .into_iter()
                .map(|name| (name.to_string(), ValueCounts::default()))
                .collect(),
            top: spec.values_top(),
        }
    }

    /// Take in another shard's answer to the same request: the lowest of the lows, the highest
    /// of the highs, each value's counts summed, and a shard that matched nothing changing
    /// nothing.
    pub fn merge(&mut self, other: &FieldMetrics) {
        merge_side(&mut self.min, &other.min, Ordering::Less);
        merge_side(&mut self.max, &other.max, Ordering::Greater);
        for (field, counts) in &other.values {
            self.values.entry(field.clone()).or_default().merge(counts);
        }
    }

    /// `{"min": {field: value | null}, "max": {...}, "values": {field: counts}}`, each side
    /// present only when asked for, each field's values cut to `top`.
    pub fn to_json(&self) -> JsonValue {
        let side = |values: &BTreeMap<String, Option<MetricValue>>| -> JsonValue {
            JsonValue::Object(
                values
                    .iter()
                    .map(|(field, value)| {
                        (
                            field.clone(),
                            value.map_or(JsonValue::Null, |v| v.to_json()),
                        )
                    })
                    .collect(),
            )
        };
        let mut out = Map::new();
        if !self.min.is_empty() {
            out.insert("min".into(), side(&self.min));
        }
        if !self.max.is_empty() {
            out.insert("max".into(), side(&self.max));
        }
        if !self.values.is_empty() {
            let values = self
                .values
                .iter()
                .map(|(field, counts)| {
                    let mut counts = counts.clone();
                    counts.keep(self.top.max(1));
                    (field.clone(), counts.to_json())
                })
                .collect();
            out.insert("values".into(), JsonValue::Object(values));
        }
        JsonValue::Object(out)
    }
}

/// Cut each field's rendered `values` to `top`, folding the rest into `other` — the last step
/// of a merge whose sources each sent up to [`SOURCE_VALUES`].
pub fn finish_metrics_json(metrics: &mut JsonValue, top: usize) {
    let Some(values) = metrics.get_mut("values").and_then(JsonValue::as_object_mut) else {
        return;
    };
    for rendered in values.values_mut() {
        let mut counts = ValueCounts::from_json(rendered);
        if counts.keep(top.max(1)) {
            *rendered = counts.to_json();
        }
    }
}

fn merge_side(
    into: &mut BTreeMap<String, Option<MetricValue>>,
    from: &BTreeMap<String, Option<MetricValue>>,
    keep: Ordering,
) {
    for (field, value) in from {
        let slot = into.entry(field.clone()).or_insert(None);
        if let Some(value) = value
            && slot.is_none_or(|held| value.cmp(&held) == keep)
        {
            *slot = Some(*value);
        }
    }
}

/// Merge one node's rendered `metrics` into another's, as the cluster merges node answers.
///
/// Node answers cross the wire as the JSON a caller reads, so the merge reads that: numbers
/// compare exactly while both are integers, dates by the instant their RFC 3339 names, and a
/// `null` — a node that matched nothing — changes nothing.
pub fn merge_metrics_json(into: &mut JsonValue, from: &JsonValue) {
    let (Some(into), Some(from)) = (into.as_object_mut(), from.as_object()) else {
        return;
    };
    for (side, keep) in [("min", Ordering::Less), ("max", Ordering::Greater)] {
        let Some(from_side) = from.get(side).and_then(JsonValue::as_object) else {
            continue;
        };
        let into_side = into
            .entry(side)
            .or_insert_with(|| JsonValue::Object(Map::new()));
        let Some(into_side) = into_side.as_object_mut() else {
            continue;
        };
        for (field, value) in from_side {
            let slot = into_side.entry(field.clone()).or_insert(JsonValue::Null);
            if !value.is_null() && (slot.is_null() || compare_rendered(value, slot) == Some(keep)) {
                *slot = value.clone();
            }
        }
    }
    // Each value's counts summed, uncut: the node answering the caller cuts to `top` once every
    // source is in (`finish_metrics_json`).
    if let Some(from_values) = from.get("values").and_then(JsonValue::as_object) {
        let into_values = into
            .entry("values")
            .or_insert_with(|| JsonValue::Object(Map::new()));
        if let Some(into_values) = into_values.as_object_mut() {
            for (field, theirs) in from_values {
                let mut merged = into_values
                    .get(field)
                    .map(ValueCounts::from_json)
                    .unwrap_or_default();
                merged.merge(&ValueCounts::from_json(theirs));
                into_values.insert(field.clone(), merged.to_json());
            }
        }
    }
}

/// The order of two rendered extremes of one field; `None` when they cannot be compared.
fn compare_rendered(a: &JsonValue, b: &JsonValue) -> Option<Ordering> {
    match (a, b) {
        (JsonValue::Number(a), JsonValue::Number(b)) => {
            let exact = |n: &serde_json::Number| {
                n.as_i64()
                    .map(i128::from)
                    .or_else(|| n.as_u64().map(i128::from))
            };
            match (exact(a), exact(b)) {
                (Some(a), Some(b)) => Some(a.cmp(&b)),
                _ => Some(a.as_f64()?.total_cmp(&b.as_f64()?)),
            }
        }
        (JsonValue::String(a), JsonValue::String(b)) => {
            match (
                chrono::DateTime::parse_from_rfc3339(a),
                chrono::DateTime::parse_from_rfc3339(b),
            ) {
                (Ok(a), Ok(b)) => Some(a.cmp(&b)),
                _ => Some(a.cmp(b)),
            }
        }
        _ => None,
    }
}

/// The column type a metric reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ColumnKind {
    I64,
    U64,
    F64,
    Date,
}

/// Where a counted field's values are read from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TallySource {
    /// A numeric or date fast column.
    Column(ColumnKind),
    /// A string fast column, counted by term ordinal.
    StrColumn,
    /// The field's postings, each term's documents intersected with the matches: a string field
    /// with no column, or a boolean field, which never has one.
    Postings { field: Field, boolean: bool },
}

/// One field's counts: keyed by the value's JSON text, with the value itself, plus what was left
/// off — a segment keeps only its most frequent values, as a source does.
#[derive(Default, Clone)]
pub(crate) struct Tally {
    counts: HashMap<String, (JsonValue, u64)>,
    /// The counts of the values a segment left off, summed.
    other: u64,
    /// A segment left values off, so a count may be low.
    cut: bool,
}

impl Tally {
    fn add(&mut self, value: JsonValue, count: u64) {
        self.counts
            .entry(value.to_string())
            .or_insert_with(|| (value, 0))
            .1 += count;
    }

    fn merge(&mut self, other: Tally) {
        for (_, (value, count)) in other.counts {
            self.add(value, count);
        }
        self.other += other.other;
        self.cut |= other.cut;
    }
}

/// What one walk measured: the extremes per measured field, the counts per counted field, and
/// the first error a segment met reading them.
#[derive(Default)]
pub(crate) struct Measured {
    extremes: Vec<Extremes>,
    tallies: Vec<Tally>,
    error: Option<String>,
}

/// Collects the extremes of `fields` and the counted values of `values` over the documents a
/// query matches.
#[derive(Clone)]
pub(crate) struct MetricsCollector {
    fields: Vec<(String, ColumnKind)>,
    values: Vec<(String, TallySource)>,
    /// How many values of a field a segment keeps: what its shard may send.
    keep: usize,
    spec: MetricsSpec,
    /// The search's budget, checked by the postings walk, which runs after the matches are
    /// collected and so outside the walk the query's own deadline checks.
    deadline: Option<crate::deadline::SearchDeadline>,
}

impl MetricsCollector {
    /// The collector for `spec` over an index built with `schema`, or the refusal for a field
    /// it cannot measure: one the index does not have, one with no fast column, one whose type
    /// has no order a min or max means anything in — or, for `values`, one with neither a
    /// column nor postings to count from.
    pub(crate) fn new(schema: &Schema, spec: &MetricsSpec) -> Result<Self, StoreError> {
        let mut fields = Vec::new();
        for name in spec.fields() {
            let field = schema
                .get_field(name)
                .map_err(|_| StoreError::FieldNotFound(name.to_string()))?;
            let entry = schema.get_field_entry(field);
            let kind = match entry.field_type() {
                FieldType::I64(_) => ColumnKind::I64,
                FieldType::U64(_) => ColumnKind::U64,
                FieldType::F64(_) => ColumnKind::F64,
                FieldType::Date(_) => ColumnKind::Date,
                other => {
                    return Err(invalid(format!(
                        "Field '{name}' is of type {:?}; min and max apply to i64, u64, f64 and \
                         date fields",
                        other.value_type()
                    )));
                }
            };
            if !entry.is_fast() {
                return Err(invalid(format!(
                    "Field '{name}' has no fast column, so it has no min or max: declare it \
                     fast, which takes effect when the index is built"
                )));
            }
            fields.push((name.to_string(), kind));
        }
        if let Some(refusal) = spec.top_refusal() {
            return Err(invalid(refusal));
        }
        let mut values = Vec::new();
        for name in spec.value_fields() {
            let field = schema
                .get_field(name)
                .map_err(|_| StoreError::FieldNotFound(name.to_string()))?;
            let entry = schema.get_field_entry(field);
            let numeric = match entry.field_type() {
                FieldType::I64(_) => Some(ColumnKind::I64),
                FieldType::U64(_) => Some(ColumnKind::U64),
                FieldType::F64(_) => Some(ColumnKind::F64),
                FieldType::Date(_) => Some(ColumnKind::Date),
                _ => None,
            };
            let source = match (entry.field_type(), numeric) {
                (_, Some(kind)) if entry.is_fast() => TallySource::Column(kind),
                (_, Some(_)) => {
                    return Err(invalid(format!(
                        "Field '{name}' has no fast column, so its values cannot be counted: \
                         declare it fast, which takes effect when the index is built"
                    )));
                }
                (FieldType::Str(_), _) if entry.is_fast() => TallySource::StrColumn,
                (FieldType::Str(_), _) if entry.is_indexed() => TallySource::Postings {
                    field,
                    boolean: false,
                },
                (FieldType::Bool(_), _) if entry.is_indexed() => TallySource::Postings {
                    field,
                    boolean: true,
                },
                (other, _) => {
                    return Err(invalid(format!(
                        "Field '{name}' ({:?}) has no values to count: values apply to indexed \
                         string and boolean fields, and to i64, u64, f64 and date fields with a \
                         fast column",
                        other.value_type()
                    )));
                }
            };
            values.push((name.to_string(), source));
        }
        Ok(Self {
            fields,
            values,
            keep: SOURCE_VALUES.max(spec.values_top()),
            spec: spec.clone(),
            deadline: None,
        })
    }

    /// The collector bounded by `deadline` where it walks outside the query.
    pub(crate) fn with_deadline(
        mut self,
        deadline: Option<&crate::deadline::SearchDeadline>,
    ) -> Self {
        self.deadline = deadline.cloned();
        self
    }

    /// What the walk measured, as the request asked for it.
    pub(crate) fn metrics_from(&self, measured: Measured) -> FieldMetrics {
        let by_field: BTreeMap<&str, Extremes> = self
            .fields
            .iter()
            .map(|(name, _)| name.as_str())
            .zip(measured.extremes)
            .collect();
        let pick = |names: &[String], side: fn(&Extremes) -> Option<MetricValue>| {
            names
                .iter()
                .map(|name| (name.clone(), by_field.get(name.as_str()).and_then(side)))
                .collect()
        };
        FieldMetrics {
            min: pick(&self.spec.min, |e| e.min),
            max: pick(&self.spec.max, |e| e.max),
            values: self
                .values
                .iter()
                .map(|(name, _)| name.clone())
                .zip(measured.tallies)
                .map(|(name, tally)| (name, ValueCounts::ranked(tally, self.keep)))
                .collect(),
            top: self.spec.values_top(),
        }
    }

    fn reads_postings(&self) -> bool {
        self.values
            .iter()
            .any(|(_, source)| matches!(source, TallySource::Postings { .. }))
    }
}

fn invalid(message: String) -> StoreError {
    StoreError::Io(std::io::Error::new(
        std::io::ErrorKind::InvalidInput,
        message,
    ))
}

/// One segment's columns of the measured fields.
enum TypedColumn {
    I64(Column<i64>),
    U64(Column<u64>),
    F64(Column<f64>),
    Date(Column<DateTime>),
}

/// One segment's reading of a counted field, and its counts so far.
enum SegmentTally {
    I64(Column<i64>, HashMap<i64, u64>),
    U64(Column<u64>, HashMap<u64, u64>),
    /// Keyed by the value's bits; only finite values are counted.
    F64(Column<f64>, HashMap<u64, u64>),
    /// Keyed by seconds since the epoch, the precision every date is written at.
    Date(Column<DateTime>, HashMap<i64, u64>),
    Str(StrColumn, HashMap<u64, u64>),
    /// Counted at harvest, from the postings and the matches.
    Postings {
        field: Field,
        boolean: bool,
    },
    /// The segment holds no column for the field: nothing to count.
    Empty,
}

pub(crate) struct SegmentMetrics {
    columns: Vec<TypedColumn>,
    extremes: Vec<Extremes>,
    tallies: Vec<SegmentTally>,
    /// The matching documents, one bit each, kept only when a tally reads postings.
    matched: Option<Vec<u64>>,
    segment: Option<SegmentReader>,
    keep: usize,
    deadline: Option<crate::deadline::SearchDeadline>,
}

impl tantivy::collector::Collector for MetricsCollector {
    type Fruit = Measured;
    type Child = SegmentMetrics;

    fn for_segment(
        &self,
        _segment_local_id: u32,
        segment: &SegmentReader,
    ) -> tantivy::Result<SegmentMetrics> {
        let fast = segment.fast_fields();
        let columns = self
            .fields
            .iter()
            .map(|(name, kind)| {
                Ok(match kind {
                    ColumnKind::I64 => TypedColumn::I64(fast.i64(name)?),
                    ColumnKind::U64 => TypedColumn::U64(fast.u64(name)?),
                    ColumnKind::F64 => TypedColumn::F64(fast.f64(name)?),
                    ColumnKind::Date => TypedColumn::Date(fast.date(name)?),
                })
            })
            .collect::<tantivy::Result<Vec<_>>>()?;
        let tallies = self
            .values
            .iter()
            .map(|(name, source)| {
                Ok(match *source {
                    TallySource::Column(ColumnKind::I64) => {
                        SegmentTally::I64(fast.i64(name)?, HashMap::new())
                    }
                    TallySource::Column(ColumnKind::U64) => {
                        SegmentTally::U64(fast.u64(name)?, HashMap::new())
                    }
                    TallySource::Column(ColumnKind::F64) => {
                        SegmentTally::F64(fast.f64(name)?, HashMap::new())
                    }
                    TallySource::Column(ColumnKind::Date) => {
                        SegmentTally::Date(fast.date(name)?, HashMap::new())
                    }
                    TallySource::StrColumn => match fast.str(name)? {
                        Some(column) => SegmentTally::Str(column, HashMap::new()),
                        None => SegmentTally::Empty,
                    },
                    TallySource::Postings { field, boolean } => {
                        SegmentTally::Postings { field, boolean }
                    }
                })
            })
            .collect::<tantivy::Result<Vec<_>>>()?;
        let postings = self.reads_postings();
        Ok(SegmentMetrics {
            extremes: vec![Extremes::default(); columns.len()],
            columns,
            tallies,
            matched: postings.then(|| vec![0u64; (segment.max_doc() as usize).div_ceil(64)]),
            segment: postings.then(|| segment.clone()),
            keep: self.keep,
            deadline: self.deadline.clone(),
        })
    }

    fn requires_scoring(&self) -> bool {
        false
    }

    fn merge_fruits(&self, segment_fruits: Vec<Measured>) -> tantivy::Result<Measured> {
        let mut merged = Measured {
            extremes: vec![Extremes::default(); self.fields.len()],
            tallies: vec![Tally::default(); self.values.len()],
            error: None,
        };
        for fruit in segment_fruits {
            if let Some(error) = fruit.error {
                return Err(tantivy::TantivyError::InternalError(error));
            }
            for (into, from) in merged.extremes.iter_mut().zip(&fruit.extremes) {
                into.merge(from);
            }
            for (into, from) in merged.tallies.iter_mut().zip(fruit.tallies) {
                into.merge(from);
            }
        }
        Ok(merged)
    }
}

/// Count each distinct value of one document once, so a list holding a value twice is one
/// document holding it.
fn count_distinct<K: Ord + std::hash::Hash + Copy>(
    mut values: impl Iterator<Item = K>,
    counts: &mut HashMap<K, u64>,
) {
    let Some(first) = values.next() else {
        return;
    };
    let Some(second) = values.next() else {
        *counts.entry(first).or_insert(0) += 1;
        return;
    };
    let mut all: Vec<K> = [first, second].into_iter().chain(values).collect();
    all.sort_unstable();
    all.dedup();
    for value in all {
        *counts.entry(value).or_insert(0) += 1;
    }
}

/// A segment's `keep` most frequent of `counts` — ties to the lower key, which is the value's
/// order for a column of numbers and a string column's ordinals alike — with the counts left
/// off summed into the tally's `other`. Selected on the keys, before any is made a value, so a
/// field whose every value is distinct costs a selection, not a string per value.
fn top_of<K: Ord + Copy>(counts: HashMap<K, u64>, keep: usize, tally: &mut Tally) -> Vec<(K, u64)> {
    let mut all: Vec<(K, u64)> = counts.into_iter().collect();
    let by_rank = |a: &(K, u64), b: &(K, u64)| b.1.cmp(&a.1).then(a.0.cmp(&b.0));
    if all.len() > keep {
        all.select_nth_unstable_by(keep, by_rank);
        tally.other += all[keep..].iter().map(|(_, n)| n).sum::<u64>();
        tally.cut = true;
        all.truncate(keep);
    }
    all
}

/// An `f64`'s bits in its numeric order, so the tie-break of [`top_of`] reads values the way
/// [`rank`] does.
fn ordered_bits(bits: u64) -> i64 {
    let signed = bits as i64;
    signed ^ (((signed >> 63) as u64) >> 1) as i64
}

impl tantivy::collector::SegmentCollector for SegmentMetrics {
    type Fruit = Measured;

    fn collect(&mut self, doc: DocId, _score: Score) {
        // Every value of a document counts, so an array field's extreme is over its elements.
        for (column, extremes) in self.columns.iter().zip(self.extremes.iter_mut()) {
            match column {
                TypedColumn::I64(c) => c
                    .values_for_doc(doc)
                    .for_each(|v| extremes.offer(MetricValue::I64(v))),
                TypedColumn::U64(c) => c
                    .values_for_doc(doc)
                    .for_each(|v| extremes.offer(MetricValue::U64(v))),
                // A value JSON cannot carry (NaN, an infinity) is not an extreme anyone can be
                // answered with.
                TypedColumn::F64(c) => c
                    .values_for_doc(doc)
                    .filter(|v| v.is_finite())
                    .for_each(|v| extremes.offer(MetricValue::F64(v))),
                TypedColumn::Date(c) => c
                    .values_for_doc(doc)
                    .for_each(|v| extremes.offer(MetricValue::Date(v.into_timestamp_secs()))),
            }
        }
        for tally in &mut self.tallies {
            match tally {
                SegmentTally::I64(c, counts) => count_distinct(c.values_for_doc(doc), counts),
                SegmentTally::U64(c, counts) => count_distinct(c.values_for_doc(doc), counts),
                SegmentTally::F64(c, counts) => count_distinct(
                    c.values_for_doc(doc)
                        .filter(|v| v.is_finite())
                        .map(f64::to_bits),
                    counts,
                ),
                SegmentTally::Date(c, counts) => count_distinct(
                    c.values_for_doc(doc).map(DateTime::into_timestamp_secs),
                    counts,
                ),
                SegmentTally::Str(c, counts) => count_distinct(c.term_ords(doc), counts),
                SegmentTally::Postings { .. } | SegmentTally::Empty => {}
            }
        }
        if let Some(matched) = self.matched.as_mut() {
            matched[doc as usize / 64] |= 1u64 << (doc % 64);
        }
    }

    fn harvest(self) -> Measured {
        let mut measured = Measured {
            extremes: self.extremes,
            tallies: Vec::with_capacity(self.tallies.len()),
            error: None,
        };
        let keep = self.keep;
        for segment_tally in self.tallies {
            let mut tally = Tally::default();
            let counted: Result<(), String> = match segment_tally {
                SegmentTally::I64(_, counts) => {
                    for (v, n) in top_of(counts, keep, &mut tally) {
                        tally.add(MetricValue::I64(v).to_json(), n);
                    }
                    Ok(())
                }
                SegmentTally::U64(_, counts) => {
                    for (v, n) in top_of(counts, keep, &mut tally) {
                        tally.add(MetricValue::U64(v).to_json(), n);
                    }
                    Ok(())
                }
                SegmentTally::F64(_, counts) => {
                    let ordered = counts
                        .into_iter()
                        .map(|(bits, n)| ((ordered_bits(bits), bits), n))
                        .collect();
                    for ((_, bits), n) in top_of(ordered, keep, &mut tally) {
                        tally.add(MetricValue::F64(f64::from_bits(bits)).to_json(), n);
                    }
                    Ok(())
                }
                SegmentTally::Date(_, counts) => {
                    for (secs, n) in top_of(counts, keep, &mut tally) {
                        tally.add(MetricValue::Date(secs).to_json(), n);
                    }
                    Ok(())
                }
                SegmentTally::Str(column, counts) => {
                    let kept = top_of(counts, keep, &mut tally);
                    str_values(&column, kept, &mut tally)
                }
                SegmentTally::Postings { field, boolean } => match (&self.segment, &self.matched) {
                    (Some(segment), Some(matched)) => postings_values(
                        segment,
                        field,
                        boolean,
                        matched,
                        keep,
                        self.deadline.as_ref(),
                        &mut tally,
                    ),
                    _ => Ok(()),
                },
                SegmentTally::Empty => Ok(()),
            };
            if let Err(error) = counted {
                measured.error.get_or_insert(error);
            }
            measured.tallies.push(tally);
        }
        measured
    }
}

/// A string column's kept counts by ordinal, as the strings the ordinals stand for.
fn str_values(column: &StrColumn, kept: Vec<(u64, u64)>, tally: &mut Tally) -> Result<(), String> {
    let mut text = String::new();
    for (ord, count) in kept {
        text.clear();
        if column
            .ord_to_str(ord, &mut text)
            .map_err(|err| format!("reading a counted value: {err}"))?
        {
            tally.add(JsonValue::String(text.clone()), count);
        }
    }
    Ok(())
}

/// Terms walked between two reads of the clock, as the query's own walk checks per documents.
const TERMS_PER_DEADLINE_CHECK: usize = 4096;

/// Each term of `field` with the number of matching documents its postings hold, the `keep`
/// most frequent kept — ties to the earlier term, the value's order — and the rest summed into
/// `other`. A walk over every posting of the field in the segment, which is what a field with no
/// column costs to count, so it answers to the search's deadline: a spent budget ends it with an
/// error the caller reads as the deadline's.
fn postings_values(
    segment: &SegmentReader,
    field: Field,
    boolean: bool,
    matched: &[u64],
    keep: usize,
    deadline: Option<&crate::deadline::SearchDeadline>,
    tally: &mut Tally,
) -> Result<(), String> {
    use std::cmp::Reverse;
    use std::collections::BinaryHeap;

    let fail = |err: &dyn std::fmt::Display| format!("counting the values of a field: {err}");
    if matched.iter().all(|word| *word == 0) {
        return Ok(());
    }
    let inverted = segment.inverted_index(field).map_err(|e| fail(&e))?;
    let mut terms = inverted.terms().stream().map_err(|e| fail(&e))?;
    // The lowest count kept on top, and among equal counts the latest term, which is the one a
    // later term of the same count does not displace: terms stream in order, ties go earlier.
    let mut kept: BinaryHeap<Reverse<(u64, Reverse<Vec<u8>>)>> = BinaryHeap::new();
    let mut walked = 0usize;
    while terms.advance() {
        walked += 1;
        if walked.is_multiple_of(TERMS_PER_DEADLINE_CHECK) && deadline.is_some_and(|d| d.expired())
        {
            return Err("counting the values of a field: the search deadline passed".into());
        }
        let mut postings = inverted
            .read_postings_from_terminfo(terms.value(), IndexRecordOption::Basic)
            .map_err(|e| fail(&e))?;
        let mut count = 0u64;
        let mut doc = postings.doc();
        while doc != TERMINATED {
            if matched[doc as usize / 64] & (1u64 << (doc % 64)) != 0 {
                count += 1;
            }
            doc = postings.advance();
        }
        if count == 0 {
            continue;
        }
        if kept.len() < keep {
            kept.push(Reverse((count, Reverse(terms.key().to_vec()))));
            continue;
        }
        let lowest = kept.peek().map_or(0, |Reverse((n, _))| *n);
        if count > lowest {
            if let Some(Reverse((dropped, _))) = kept.pop() {
                tally.other += dropped;
            }
            kept.push(Reverse((count, Reverse(terms.key().to_vec()))));
        } else {
            tally.other += count;
        }
        tally.cut = true;
    }
    for Reverse((count, Reverse(key))) in kept {
        let value = if boolean {
            match <[u8; 8]>::try_from(key.as_slice()) {
                Ok(bytes) => JsonValue::Bool(u64::from_be_bytes(bytes) != 0),
                Err(_) => continue,
            }
        } else {
            JsonValue::String(String::from_utf8_lossy(&key).into_owned())
        };
        tally.add(value, count);
    }
    Ok(())
}
