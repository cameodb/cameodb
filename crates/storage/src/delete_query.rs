//! What a delete by query removes from one shard (ROADMAP S1).
//!
//! A delete by id names its document; a delete by query names a condition, and every shard
//! deletes the matching documents it holds — so no routing key is needed, whatever the routing
//! field. This module finds them: it screens the query, collects every match (not a page of
//! them), resolves their ids, and for a `text` clause checks each candidate against its stored
//! value. The deleting itself goes through the shard's writer, as any delete does.
//!
//! **Exact clauses only.** A search answers a near miss with a lower score; a delete answers it by
//! removing the document. So the clauses allowed are those that match a value exactly — on
//! `string`, numeric, `date`, `ip` and `boolean` fields, and on the document key — and a `text`
//! clause only as a quoted phrase, required, whose candidates are checked against the stored
//! value: analysis lowercases and stems, so the index alone cannot tell `"Acme Corp"` from
//! `"acme corps"`.
//!
//! **A dropped clause refuses the delete.** A search runs what is left of a query and reports
//! the rest; under `AND`, what is left matches more, and a delete would remove it.
//!
//! **Bounded by the cap, not by the match count.** The walk examines candidates a chunk at a
//! time — ids resolved, checked, kept or dropped — and holds no set of every match: a count
//! keeps a number, and a delete keeps at most its cap of ids and counts the candidates past it,
//! which the request that continues it finds again. A count with nothing to check — no `text`
//! clause, no delete since the last commit — is the index's own count, and resolves no id.

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::Value as JsonValue;
use tantivy::collector::Count;
use tantivy::query::{EnableScoring, Query};
use tantivy::query_grammar::{Delimiter, Occur, UserInputAst, UserInputLeaf};
use tantivy::schema::Value as TantivyValue;
use tantivy::{DocAddress, DocId, Searcher, SegmentOrdinal};

use crate::query::{describe_discarded_all, prepare_query_parser};
use crate::schema::StoredDocOwned;
use crate::search::{deadline_or, with_deadline};
use crate::*;

/// The candidates a `text` clause's stored-value check reads in one redb transaction.
const EXACT_CHECK_BATCH: usize = 1024;

/// The candidates the walk resolves and checks at a time: what it holds beyond the ids it
/// keeps, and how often it reads the clock between the walk's own checks.
const WALK_CHUNK: usize = 4096;

/// What a delete by query found on one shard.
#[derive(Debug, Default, Clone)]
pub struct DeleteMatches {
    /// The ids to delete, in index order.
    pub ids: Vec<String>,
    /// Candidates the index matched that a `text` clause's exact check turned away.
    pub skipped_inexact: usize,
    /// Candidates past the cap: walked and counted, neither resolved nor checked. Left for
    /// the request that continues the delete — which is why a `text` clause's are counted
    /// before the stored-value check that may yet turn some away.
    pub unexamined: usize,
}

/// What a delete by query would remove from one shard: the count, with no id kept.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct DeleteCount {
    /// Documents the query matches exactly.
    pub matched: usize,
    /// Candidates the index matched that a `text` clause's exact check turned away.
    pub skipped_inexact: usize,
}

/// A screened delete query, ready to walk one shard's last commit.
struct DeleteWalk {
    searcher: Searcher,
    fields: SchemaFields,
    query: Box<dyn Query>,
    exact: Vec<ExactText>,
    /// Whether the index has deletes since its last commit — see `keep_exact`.
    uncommitted: bool,
}

/// A required `text` clause: the field's stored value, or one element of it, must equal this.
#[derive(Debug)]
struct ExactText {
    field: String,
    value: String,
}

fn refused(reason: impl std::fmt::Display) -> StoreError {
    StoreError::QueryParser(tantivy::query::QueryParserError::UnsupportedQuery(format!(
        "not a query a delete can run, so nothing was deleted: {reason}"
    )))
}

impl HybridStore {
    /// How many documents of `index` on this shard `query` would delete — the count phase of
    /// a delete by query, and a dry run's answer.
    ///
    /// The index's own count when there is nothing to check; otherwise every candidate is
    /// resolved and checked, a chunk at a time, and only the tally is kept.
    pub fn delete_query_count(
        &self,
        index: &str,
        query: &str,
        deadline: Option<&SearchDeadline>,
    ) -> Result<DeleteCount, StoreError> {
        let Some(walk) = self.prepare_delete_walk(index, query, deadline)? else {
            return Ok(DeleteCount::default());
        };
        if walk.exact.is_empty() && !walk.uncommitted {
            let matched = deadline_or(walk.searcher.search(&walk.query, &Count), deadline)?;
            return Ok(DeleteCount {
                matched,
                skipped_inexact: 0,
            });
        }
        let mut count = DeleteCount::default();
        self.walk_delete(index, &walk, deadline, &mut |part| {
            count.matched += part.ids.len();
            count.skipped_inexact += part.skipped_inexact;
            true
        })?;
        Ok(count)
    }

    /// The documents of `index` on this shard that `query` matches as a delete: screened,
    /// ids resolved, `text` clauses checked against the stored value — up to about `cap` ids,
    /// with the candidates past it counted in [`DeleteMatches::unexamined`]. The cap is
    /// checked a chunk at a time, so the ids kept can run past it by up to one chunk.
    ///
    /// Reads the last committed searcher, so a document written since is not among them. A
    /// shard that holds no part of the index yet answers nothing to delete.
    pub fn delete_query_matches(
        &self,
        index: &str,
        query: &str,
        cap: usize,
        deadline: Option<&SearchDeadline>,
    ) -> Result<DeleteMatches, StoreError> {
        let Some(walk) = self.prepare_delete_walk(index, query, deadline)? else {
            return Ok(DeleteMatches::default());
        };
        let mut found = DeleteMatches::default();
        let unexamined = self.walk_delete(index, &walk, deadline, &mut |part| {
            found.ids.extend(part.ids);
            found.skipped_inexact += part.skipped_inexact;
            found.ids.len() < cap
        })?;
        found.unexamined = unexamined;
        Ok(found)
    }

    /// Screen and parse `query` against `index`'s last commit on this shard; `None` when the
    /// shard holds no part of the index yet.
    fn prepare_delete_walk(
        &self,
        index: &str,
        query: &str,
        deadline: Option<&SearchDeadline>,
    ) -> Result<Option<DeleteWalk>, StoreError> {
        let Some((reader, fields)) = self.get_reader(index)? else {
            return Ok(None);
        };
        let schema = self
            .get_schema_cached(index)?
            .unwrap_or_else(|| Arc::new(IndexSchema::default()));
        // Read before the searcher is taken. A commit reloads the reader before it resets the
        // count, so a count of zero read here means the searcher below holds every delete made
        // so far: every match it holds is in the store, and the presence check in `keep_exact`
        // has nothing to drop.
        //
        // Deletes, not writes of any kind. A put since the commit removes no row, so it gives
        // the check nothing to find — and an index under continuous ingestion always has puts
        // waiting, which made every delete by query on one pay a point read per match and walk
        // every candidate just to count them.
        let uncommitted = self.get_uncommitted_deletes(index) > 0;
        let searcher = reader.searcher();
        let tantivy_index = searcher.index();

        // No prefix is expanded: one left as written is a dropped clause, and refused below.
        let policy = QueryPolicy {
            min_prefix_length: usize::MAX,
            expand_unqualified_prefix: false,
            ..self.config.query.clone()
        };
        let prepared = prepare_query_parser(tantivy_index, &fields, &schema, query, &policy)?;
        let exact = screen(&prepared.screened_ast(), &schema)?;

        let (parsed, errors, range_notes) = prepared.parse();
        let mut discarded = describe_discarded_all(&errors, &prepared.named, &schema);
        discarded.extend(prepared.notes.iter().cloned());
        discarded.extend(range_notes);
        if !discarded.is_empty() {
            return Err(refused(format!(
                "a clause was dropped, and a dropped clause can widen what a delete removes — {}",
                discarded.join("; ")
            )));
        }

        Ok(Some(DeleteWalk {
            query: with_deadline(parsed, deadline),
            searcher,
            fields,
            exact,
            uncommitted,
        }))
    }

    /// Walk every candidate of `walk`, segment by segment, and hand each chunk's survivors to
    /// `take` once they are resolved and checked; once `take` answers `false` the candidates
    /// left are only counted, and that count is returned.
    ///
    /// The walk is tantivy's unscored one, with the deadline sampled inside it, and deleted
    /// documents skipped as a collector would. A store error stops the examining at once; the
    /// walk it happened in runs out unexamined and the error is the answer.
    fn walk_delete(
        &self,
        index: &str,
        walk: &DeleteWalk,
        deadline: Option<&SearchDeadline>,
        take: &mut dyn FnMut(DeleteMatches) -> bool,
    ) -> Result<usize, StoreError> {
        let searcher = &walk.searcher;
        let weight = walk
            .query
            .weight(EnableScoring::disabled_from_searcher(searcher))?;
        let mut examining = true;
        let mut unexamined = 0usize;
        let mut failed: Option<StoreError> = None;
        let mut chunk: Vec<DocId> = Vec::with_capacity(WALK_CHUNK);
        for (ord, segment) in searcher.segment_readers().iter().enumerate() {
            let ord = ord as SegmentOrdinal;
            let alive = segment.alive_bitset();
            let column = segment.fast_fields().str("id").ok().flatten();
            let mut examine = |chunk: &mut Vec<DocId>| -> Result<bool, StoreError> {
                if let Some(deadline) = deadline {
                    deadline.check()?;
                }
                let ids = resolve_ids(searcher, &walk.fields, ord, column.as_ref(), chunk)?;
                chunk.clear();
                let part = self.keep_exact(index, ids, &walk.exact, walk.uncommitted, deadline)?;
                Ok(take(part))
            };
            let walked = weight.for_each_no_score(segment, &mut |docs: &[DocId]| {
                if failed.is_some() {
                    return;
                }
                for &doc in docs {
                    if alive.is_some_and(|alive| !alive.is_alive(doc)) {
                        continue;
                    }
                    if examining {
                        chunk.push(doc);
                    } else {
                        unexamined += 1;
                    }
                }
                if examining && chunk.len() >= WALK_CHUNK {
                    match examine(&mut chunk) {
                        Ok(more) => examining = more,
                        Err(err) => failed = Some(err),
                    }
                }
            });
            if let Some(err) = failed {
                return Err(err);
            }
            deadline_or(walked, deadline)?;
            if examining && !chunk.is_empty() {
                examining = examine(&mut chunk)?;
            }
        }
        Ok(unexamined)
    }

    /// `ids` narrowed to the documents the store still holds, and whose stored values equal
    /// every required `text` clause.
    ///
    /// The searcher is the last commit's, and a document deleted since — by a delete by query
    /// its budget stopped, whose commit is posted rather than awaited — is still in it. Counting
    /// those would make the request that continues the delete report matches it cannot delete
    /// and deletes it did not make, so with `uncommitted` deletes on the index each id is looked
    /// up in the store. With none, the lookup is skipped — a point read per match, the largest
    /// cost of the find — and an id the index holds and the store does not is kept, so the
    /// delete removes it from the index, as a batch delete of it would.
    ///
    /// A `text` clause reads each body anyway, which answers presence too.
    fn keep_exact(
        &self,
        index: &str,
        ids: Vec<String>,
        exact: &[ExactText],
        uncommitted: bool,
        deadline: Option<&SearchDeadline>,
    ) -> Result<DeleteMatches, StoreError> {
        let mut kept = DeleteMatches::default();
        if exact.is_empty() {
            let mut ids = ids;
            if uncommitted {
                let present = self.keys_present_with(index, &ids, deadline)?;
                let mut keep = present.into_iter();
                ids.retain(|_| keep.next().unwrap_or(false));
            }
            kept.ids = ids;
            return Ok(kept);
        }
        for chunk in ids.chunks(EXACT_CHECK_BATCH) {
            let rows: HashMap<String, Vec<u8>> = self
                .get_batch_by_keys_with(index, chunk, deadline)?
                .into_iter()
                .collect();
            for id in chunk {
                // A row deleted since the commit has nothing left to delete.
                let Some(bytes) = rows.get(id) else {
                    continue;
                };
                let stored: StoredDocOwned = serde_json::from_slice(bytes)
                    .map_err(|e| StoreError::Serialization(e.to_string()))?;
                let body = stored.json_blob.unwrap_or(JsonValue::Null);
                if exact.iter().all(|clause| holds_exactly(&body, clause)) {
                    kept.ids.push(id.clone());
                } else {
                    kept.skipped_inexact += 1;
                }
            }
        }
        Ok(kept)
    }
}

/// Whether `body`'s value for the clause's field, or one element of it, is the clause's text.
fn holds_exactly(body: &JsonValue, clause: &ExactText) -> bool {
    match body.get(&clause.field) {
        Some(JsonValue::String(value)) => *value == clause.value,
        Some(JsonValue::Array(items)) => items
            .iter()
            .any(|item| item.as_str() == Some(clause.value.as_str())),
        _ => false,
    }
}

/// The ids behind one segment's `docs`: from the segment's fast `id` column where it has one,
/// from the stored document otherwise.
fn resolve_ids(
    searcher: &Searcher,
    fields: &SchemaFields,
    segment_ord: SegmentOrdinal,
    column: Option<&tantivy::columnar::StrColumn>,
    docs: &[DocId],
) -> Result<Vec<String>, StoreError> {
    let mut ids = Vec::with_capacity(docs.len());
    let mut text = String::new();
    for &doc_id in docs {
        let from_column = column.and_then(|column| {
            let ord = column.term_ords(doc_id).next()?;
            text.clear();
            column
                .ord_to_str(ord, &mut text)
                .ok()
                .filter(|found| *found)
                .map(|_| text.clone())
        });
        let id = match from_column {
            Some(id) => Some(id),
            None => {
                let doc: tantivy::TantivyDocument =
                    searcher.doc(DocAddress::new(segment_ord, doc_id))?;
                doc.get_first(fields.id)
                    .and_then(|value| value.as_str())
                    .map(str::to_string)
            }
        };
        if let Some(id) = id {
            ids.push(id);
        }
    }
    Ok(ids)
}

/// Refuse what a delete cannot run, and return the `text` clauses to check against stored
/// values. See the module documentation for the rules.
fn screen(ast: &UserInputAst, schema: &IndexSchema) -> Result<Vec<ExactText>, StoreError> {
    let mut screen = Screen {
        schema,
        exact: Vec::new(),
        positive: 0,
    };
    // Which clauses are required at the top: a lone leaf, the `AND`ed members of the outer
    // group, or the one member of a group of one.
    match unboost(ast) {
        UserInputAst::Clause(clauses) => {
            let alone = clauses.len() == 1;
            for (occur, clause) in clauses {
                let negated = *occur == Some(Occur::MustNot);
                let required = !negated && (*occur == Some(Occur::Must) || alone);
                screen.node(clause, negated, required)?;
            }
        }
        node => screen.node(node, false, true)?,
    }
    if screen.positive == 0 {
        return Err(refused(
            "it names nothing to match — a delete needs at least one clause that is not negated",
        ));
    }
    Ok(screen.exact)
}

fn unboost(ast: &UserInputAst) -> &UserInputAst {
    match ast {
        UserInputAst::Boost(inner, _) => unboost(inner),
        other => other,
    }
}

struct Screen<'a> {
    schema: &'a IndexSchema,
    exact: Vec<ExactText>,
    positive: usize,
}

/// What kind of field a clause names, as far as a delete is concerned.
enum Kind {
    /// The document key, or a shadow of it.
    Key,
    /// Matched exactly by the index: string, numeric, date, ip, boolean.
    Exact,
    /// Analyzed text: a quoted phrase checked against the stored value.
    Text,
}

impl Screen<'_> {
    fn node(
        &mut self,
        ast: &UserInputAst,
        negated: bool,
        required: bool,
    ) -> Result<(), StoreError> {
        match ast {
            UserInputAst::Clause(clauses) => {
                for (occur, clause) in clauses {
                    let negated = negated || *occur == Some(Occur::MustNot);
                    self.node(clause, negated, false)?;
                }
                Ok(())
            }
            UserInputAst::Boost(inner, _) => self.node(inner, negated, required),
            UserInputAst::Leaf(leaf) => {
                self.leaf(leaf, negated, required)?;
                if !negated {
                    self.positive += 1;
                }
                Ok(())
            }
        }
    }

    fn leaf(
        &mut self,
        leaf: &UserInputLeaf,
        negated: bool,
        required: bool,
    ) -> Result<(), StoreError> {
        match leaf {
            UserInputLeaf::Literal(literal) => {
                let Some(field) = literal.field_name.as_deref() else {
                    return Err(refused(format!(
                        "'{}' names no field; a delete matches named fields only, as field:value",
                        literal.phrase
                    )));
                };
                if literal.prefix || literal.phrase.ends_with('*') {
                    return Err(refused(format!(
                        "{field}:{}* is a prefix; a delete matches whole values only",
                        literal.phrase.trim_end_matches('*')
                    )));
                }
                // A leading wildcard runs on a ghost in a search (ROADMAP Y4), never here.
                if literal.phrase.starts_with('*') {
                    return Err(refused(format!(
                        "{field}:{} is a wildcard; a delete matches whole values only",
                        literal.phrase
                    )));
                }
                if literal.slop > 0 {
                    return Err(refused(format!(
                        "{field}:\"{}\"~{} is a phrase with slop; a delete matches whole values only",
                        literal.phrase, literal.slop
                    )));
                }
                match self.kind(field)? {
                    Kind::Key | Kind::Exact => Ok(()),
                    Kind::Text => {
                        if literal.delimiter != Delimiter::DoubleQuotes {
                            return Err(refused(format!(
                                "{field} is a text field, matched in a delete only as a quoted \
                                 phrase equal to the whole value: {field}:\"{}\"",
                                literal.phrase
                            )));
                        }
                        if negated || !required {
                            return Err(refused(format!(
                                "the text clause on {field} must be required — joined to the rest \
                                 with AND, not negated or one alternative of an OR — so each \
                                 match can be checked against the stored value"
                            )));
                        }
                        self.exact.push(ExactText {
                            field: field.to_string(),
                            value: literal.phrase.clone(),
                        });
                        Ok(())
                    }
                }
            }
            UserInputLeaf::Range { field, .. } => {
                let field = field.as_deref().unwrap_or("*");
                match self.kind(field)? {
                    Kind::Exact => Ok(()),
                    Kind::Key => Err(refused(format!(
                        "a range on {field}, the document key, is not allowed; name the ids, as \
                         {field}: IN [a b]"
                    ))),
                    Kind::Text => Err(refused(format!(
                        "a range on {field}, a text field, matches analyzed terms, not values"
                    ))),
                }
            }
            UserInputLeaf::Set { field, .. } => {
                let field = field.as_deref().unwrap_or("*");
                match self.kind(field)? {
                    Kind::Key | Kind::Exact => Ok(()),
                    Kind::Text => Err(refused(format!(
                        "an IN set on {field}, a text field, matches analyzed terms, not values"
                    ))),
                }
            }
            UserInputLeaf::All => Err(refused(
                "'*' matches every document; name what to delete, or drop the index",
            )),
            UserInputLeaf::Exists { field } => Err(refused(format!(
                "a presence test on {field} is not a value to match"
            ))),
            UserInputLeaf::Regex { field, .. } => Err(refused(format!(
                "a regex on {} matches patterns, not values",
                field.as_deref().unwrap_or("a field")
            ))),
        }
    }

    fn kind(&self, field: &str) -> Result<Kind, StoreError> {
        if field == "id" || self.schema.is_shadow_field(field) {
            return Ok(Kind::Key);
        }
        let Some(def) = self.schema.fields.get(field) else {
            return Err(refused(format!("{field} is not a field of this index")));
        };
        if def.is_ghost() {
            return Err(refused(format!(
                "{field} is a ghost field, an analyzed column of another field; match the source"
            )));
        }
        if !def.indexed {
            return Err(refused(format!(
                "{field} is not indexed, so nothing can match it"
            )));
        }
        match def.field_type {
            TantivyFieldType::String
            | TantivyFieldType::I64
            | TantivyFieldType::U64
            | TantivyFieldType::F64
            | TantivyFieldType::Date
            | TantivyFieldType::Ip
            | TantivyFieldType::Boolean => Ok(Kind::Exact),
            TantivyFieldType::Text => Ok(Kind::Text),
            TantivyFieldType::Json | TantivyFieldType::Bytes | TantivyFieldType::Facet => {
                Err(refused(format!(
                    "{field} is a {} field, which a delete does not match",
                    match def.field_type {
                        TantivyFieldType::Json => "json",
                        TantivyFieldType::Bytes => "bytes",
                        _ => "facet",
                    }
                )))
            }
        }
    }
}
