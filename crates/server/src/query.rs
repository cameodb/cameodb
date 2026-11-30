//! The inline modifiers a query may carry after its text: `return`, `limit`, `offset`, `sort`,
//! `array`, `chars`, `matches`, `grep`, `top` and the `min(field)`/`max(field)`/`values(field)` metric
//! clauses.
//!
//! Shared by every surface — an HTTP search, an MCP tool call and the bundled client all accept
//! the same query string, so they have to agree on where the query ends and the modifiers begin.
//! `offset` is here rather than only in the request bodies for that reason: the client and the
//! REPL express a search *entirely* through this grammar, so a paging option that exists only as
//! a JSON field is a paging option they cannot reach.

use storage::{MetricsSpec, SortOrder, SortSpec};

/// The keywords that open an inline modifier clause.
const MODIFIER_KEYWORDS: [&str; 9] = [
    "return", "limit", "offset", "sort", "array", "chars", "matches", "grep", "top",
];

/// The openings of the metric clauses: which side each sets.
const METRIC_CLAUSES: [(&str, MetricSide); 3] = [
    ("min(", MetricSide::Min),
    ("max(", MetricSide::Max),
    ("values(", MetricSide::Values),
];

/// Which list of a [`MetricsSpec`] a metric clause adds its fields to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MetricSide {
    Min,
    Max,
    Values,
}

/// Whether a token opens a modifier clause — one of the keywords, or a `min(`/`max(` metric
/// clause, which is one clause spanning as few tokens as `min(price)` and as many as
/// `min(price, seen)`.
fn opens_modifier(token: &str) -> bool {
    MODIFIER_KEYWORDS.contains(&token)
        || METRIC_CLAUSES
            .iter()
            .any(|(opening, _)| token.starts_with(opening))
}

/// Whether a token has the shape of a field name, which rules out quoted text, groups and a
/// `field:value` clause.
fn is_field_name(token: &str) -> bool {
    !token.is_empty()
        && token
            .chars()
            .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '.' | '-'))
}

/// A `sort` clause's spec. An order suffix must be exactly `asc` or `desc`.
fn parse_sort_spec(token: &str) -> Option<SortSpec> {
    let (field, order) = match token.split_once(':') {
        Some((field, order)) => match order.to_ascii_lowercase().as_str() {
            "asc" => (field, SortOrder::Asc),
            "desc" => (field, SortOrder::Desc),
            _ => return None,
        },
        None => (token, SortOrder::Asc),
    };

    // A path inside a json field may name a key holding a dot, escaped: `cells.k8s\.node`.
    is_field_name(&field.replace("\\.", ".")).then(|| SortSpec {
        field: field.to_string(),
        order,
    })
}

/// The fields of a `return` clause.
///
/// The tokens must form one comma-separated list: adjacent names need a comma between them, so
/// `return name, price` is a projection of two fields while `return tax forms` is not a projection
/// at all.
fn parse_field_list(tokens: &[&str]) -> Option<Vec<String>> {
    if tokens.is_empty()
        || tokens
            .windows(2)
            .any(|pair| !pair[0].ends_with(',') && !pair[1].starts_with(','))
    {
        return None;
    }

    let mut names = Vec::new();
    for name in tokens.iter().flat_map(|token| token.split(',')) {
        let name = name.trim();
        if name.is_empty() {
            continue;
        }
        if !is_field_name(name) {
            return None;
        }
        names.push(name.to_string());
    }

    (!names.is_empty()).then_some(names)
}

/// A `min(...)`/`max(...)` clause: which side it sets, the fields it names, and how many
/// tokens it took — one for `min(price)`, several for `min(price, seen)`.
///
/// The field list ends at the token carrying the closing paren, and a comma must separate
/// names — `min(a, b)` is two fields while `min(a b)` is not a clause at all, the same rule a
/// `return` list holds its names to. Every name must be field-shaped, so `min(a)b)` and
/// `min()` fail to a query term rather than silently measuring another field.
fn parse_metric_clause(tokens: &[&str]) -> Option<(MetricSide, Vec<String>, usize)> {
    let first = tokens.first()?;
    let (side, mut inner) = METRIC_CLAUSES.iter().find_map(|(opening, side)| {
        first
            .strip_prefix(opening)
            .map(|rest| (*side, rest.to_string()))
    })?;
    let mut taken = 1;
    while !inner.ends_with(')') {
        // The list continues only across a comma, never across a bare space.
        if !inner.ends_with(',') {
            return None;
        }
        inner.push_str(tokens.get(taken)?);
        taken += 1;
    }
    inner.pop();

    let names: Vec<String> = inner
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .collect();
    (names.iter().all(|name| is_field_name(name)) && !names.is_empty())
        .then_some((side, names, taken))
}

/// What a run of inline modifiers set, and the query left in front of them.
///
/// A struct rather than a tuple because there are five optional values and three of them are
/// `Option<usize>` — `limit` and `offset` are adjacent, same-typed and mean opposite things, and
/// `array` is a third of the same type, so a positional call site is one transposition away from
/// paging by the page size.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct QueryModifiers {
    /// The query with its modifier run removed, or the whole query when there was none.
    pub query: String,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
    pub fields: Option<Vec<String>>,
    pub sort: Option<SortSpec>,
    /// Most elements kept of each array in a hit.
    pub array: Option<usize>,
    /// Most characters kept of each string in a hit.
    pub chars: Option<usize>,
    /// Whether a cut array leads with the elements the query matched.
    pub matches: Option<bool>,
    /// The fields `min(...)`/`max(...)` clauses measure over every match; `None` when the run
    /// held none. Repeatable — `min(a) min(b)` names both.
    pub metrics: Option<MetricsSpec>,
    /// `grep field:/pattern/`: a regex over the field's stored text (ROADMAP Y6). One token, so
    /// the pattern holds no space — `\s` or `\x20` stand for one — and case is ignored unless
    /// the pattern opens with `(?-i)`.
    pub grep: Option<storage::grep::GrepSpec>,
    /// `top N`: how many values each `values(field)` lists. Folded into `metrics` by
    /// [`parse_query_keywords`], so a caller reads it there; kept apart while the run parses
    /// because it may come before the clause it applies to.
    pub top: Option<usize>,
}

/// `field:/pattern/` as the inline grep writes it.
fn parse_grep_clause(token: &str) -> Option<storage::grep::GrepSpec> {
    let (field, rest) = token.split_once(':')?;
    let pattern = rest.strip_prefix('/')?.strip_suffix('/')?;
    (is_field_name(field) && !pattern.is_empty()).then(|| storage::grep::GrepSpec {
        field: field.to_string(),
        pattern: pattern.to_string(),
        case_sensitive: false,
    })
}

/// Parse `tokens` as an unbroken run of modifier clauses, in any order and at most one of each.
///
/// None unless every token belongs to a clause, which is what confines a keyword to a run that
/// reaches the end of the query. The answer's `query` is left empty for the caller to fill.
fn parse_modifier_run(tokens: &[&str]) -> Option<QueryModifiers> {
    let mut run = QueryModifiers::default();
    let mut idx = 0;

    while idx < tokens.len() {
        match tokens[idx] {
            "limit" if run.limit.is_none() => {
                run.limit = Some(tokens.get(idx + 1)?.parse().ok()?);
                idx += 2;
            }
            // Parsed as `usize`, so `offset -1` fails to parse and stays query text, the same
            // way `limit -5` does.
            "offset" if run.offset.is_none() => {
                run.offset = Some(tokens.get(idx + 1)?.parse().ok()?);
                idx += 2;
            }
            "grep" if run.grep.is_none() => {
                run.grep = Some(parse_grep_clause(tokens.get(idx + 1)?)?);
                idx += 2;
            }
            "array" if run.array.is_none() => {
                run.array = Some(tokens.get(idx + 1)?.parse().ok()?);
                idx += 2;
            }
            "chars" if run.chars.is_none() => {
                run.chars = Some(tokens.get(idx + 1)?.parse().ok()?);
                idx += 2;
            }
            // `on`/`off` or `true`/`false`; anything else leaves the run, and the words stay
            // query text, as `limit many` does.
            "matches" if run.matches.is_none() => {
                run.matches = Some(match *tokens.get(idx + 1)? {
                    "on" | "true" => true,
                    "off" | "false" => false,
                    _ => return None,
                });
                idx += 2;
            }
            "sort" if run.sort.is_none() => {
                let spec_token = tokens.get(idx + 1)?;
                let mut spec = parse_sort_spec(spec_token)?;
                idx += 2;
                // `sort seq asc` as well as `sort seq:asc`: the spaced order is how the recipes
                // in schema descriptions are written and how a reader writes it back, and read
                // as words it turned a sorted read of a record into an OR of three terms over the
                // whole index. Only after a field with no order of its own, and only `asc` or
                // `desc`, so `sort by date` stays query text.
                if !spec_token.contains(':')
                    && let Some(order) = tokens.get(idx).and_then(|token| {
                        match token.to_ascii_lowercase().as_str() {
                            "asc" => Some(SortOrder::Asc),
                            "desc" => Some(SortOrder::Desc),
                            _ => None,
                        }
                    })
                {
                    spec.order = order;
                    idx += 1;
                }
                run.sort = Some(spec);
            }
            "return" if run.fields.is_none() => {
                // The field list runs to the next clause, since only a clause can end it.
                let end = tokens[idx + 1..]
                    .iter()
                    .position(|token| opens_modifier(token))
                    .map_or(tokens.len(), |rel| idx + 1 + rel);
                run.fields = Some(parse_field_list(&tokens[idx + 1..end])?);
                idx = end;
            }
            "top" if run.top.is_none() => {
                run.top = Some(tokens.get(idx + 1)?.parse().ok()?);
                idx += 2;
            }
            token
                if METRIC_CLAUSES
                    .iter()
                    .any(|(opening, _)| token.starts_with(opening)) =>
            {
                let (side, fields, taken) = parse_metric_clause(&tokens[idx..])?;
                let spec = run.metrics.get_or_insert_with(MetricsSpec::default);
                match side {
                    MetricSide::Min => spec.min.extend(fields),
                    MetricSide::Max => spec.max.extend(fields),
                    MetricSide::Values => spec.values.extend(fields),
                }
                idx += taken;
            }
            _ => return None,
        }
    }

    // `top` applies to `values`, and alone is not a clause: the words stay query text.
    if let Some(top) = run.top {
        let spec = run
            .metrics
            .as_mut()
            .filter(|spec| !spec.values.is_empty())?;
        spec.top = Some(top);
    }
    Some(run)
}

/// Split a query from its trailing inline modifiers — `return`, `limit`, `offset`, `sort`,
/// `array`, `chars`, `matches`, `grep` and the metric clauses.
///
/// A keyword counts only where it opens a run of clauses that reaches the end of the query and
/// leaves at least one token in front of it. Everything else is query text, so a keyword used as a
/// word — `find tax return forms`, `sort by date`, `the offset of the margin` — stays in the
/// query.
///
pub(crate) fn parse_query_keywords(query: &str) -> QueryModifiers {
    let tokens: Vec<&str> = query.split_whitespace().collect();

    // Earliest start first, so `return a limit 5` is one run rather than a query ending in
    // `return a`.
    for start in 1..tokens.len() {
        if opens_modifier(tokens[start])
            && let Some(run) = parse_modifier_run(&tokens[start..])
        {
            return QueryModifiers {
                query: tokens[..start].join(" "),
                ..run
            };
        }
    }

    QueryModifiers {
        query: query.to_string(),
        ..QueryModifiers::default()
    }
}

/// Cut every string in a search response's hits to `max` characters, in place. See
/// [`storage::cap_document_strings`].
///
/// Applied by the node that answers the caller, on the page it is about to return: the shards
/// build whole documents, so a grep has run over whole text before anything is cut, and the
/// window is already taken, so only the hits the caller receives are walked.
pub(crate) fn cap_hit_strings(response: &mut serde_json::Value, max: usize) {
    if let Some(hits) = response.get_mut("hits").and_then(|h| h.as_array_mut()) {
        for hit in hits.iter_mut() {
            storage::cap_document_strings(hit, max);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_query_keywords_no_keywords() {
        let query = "title:rust";
        let m = parse_query_keywords(query);
        let cleaned = m.query;
        let limit = m.limit;
        let _offset = m.offset;
        let fields = m.fields;
        let parsed_sort = m.sort;
        assert_eq!(cleaned, "title:rust");
        assert_eq!(limit, None);
        assert_eq!(fields, None);
        assert_eq!(parsed_sort, None);
    }

    #[test]
    fn test_parse_query_keywords_limit_only() {
        let query = "title:rust limit 10";
        let m = parse_query_keywords(query);
        let cleaned = m.query;
        let limit = m.limit;
        let _offset = m.offset;
        let fields = m.fields;
        let parsed_sort = m.sort;
        assert_eq!(cleaned, "title:rust");
        assert_eq!(limit, Some(10));
        assert_eq!(fields, None);
        assert_eq!(parsed_sort, None);
    }

    #[test]
    fn test_parse_query_keywords_limit_zero() {
        let query = "title:rust limit 0";
        let m = parse_query_keywords(query);
        let cleaned = m.query;
        let limit = m.limit;
        let _offset = m.offset;
        let fields = m.fields;
        let parsed_sort = m.sort;
        assert_eq!(cleaned, "title:rust");
        assert_eq!(limit, Some(0));
        assert_eq!(fields, None);
        assert_eq!(parsed_sort, None);
    }

    #[test]
    fn test_parse_query_keywords_return_only() {
        let query = "title:rust return title,author,year";
        let m = parse_query_keywords(query);
        let cleaned = m.query;
        let limit = m.limit;
        let _offset = m.offset;
        let fields = m.fields;
        let parsed_sort = m.sort;
        assert_eq!(cleaned, "title:rust");
        assert_eq!(limit, None);
        assert_eq!(
            fields,
            Some(vec![
                "title".to_string(),
                "author".to_string(),
                "year".to_string()
            ])
        );
        assert_eq!(parsed_sort, None);
    }

    #[test]
    fn test_parse_query_keywords_both() {
        let query = "title:rust limit 5 return title,author";
        let m = parse_query_keywords(query);
        let cleaned = m.query;
        let limit = m.limit;
        let _offset = m.offset;
        let fields = m.fields;
        let parsed_sort = m.sort;
        assert_eq!(cleaned, "title:rust");
        assert_eq!(limit, Some(5));
        assert_eq!(
            fields,
            Some(vec!["title".to_string(), "author".to_string()])
        );
        assert_eq!(parsed_sort, None);
    }

    #[test]
    fn test_parse_query_keywords_reverse_order() {
        let query = "title:rust return title,author limit 5";
        let m = parse_query_keywords(query);
        let cleaned = m.query;
        let limit = m.limit;
        let _offset = m.offset;
        let fields = m.fields;
        let parsed_sort = m.sort;
        assert_eq!(cleaned, "title:rust");
        assert_eq!(limit, Some(5));
        assert_eq!(
            fields,
            Some(vec!["title".to_string(), "author".to_string()])
        );
        assert_eq!(parsed_sort, None);
    }

    #[test]
    fn test_parse_query_keywords_single_field() {
        let query = "title:rust return title";
        let m = parse_query_keywords(query);
        let cleaned = m.query;
        let limit = m.limit;
        let _offset = m.offset;
        let fields = m.fields;
        let parsed_sort = m.sort;
        assert_eq!(cleaned, "title:rust");
        assert_eq!(limit, None);
        assert_eq!(fields, Some(vec!["title".to_string()]));
        assert_eq!(parsed_sort, None);
    }

    #[test]
    fn test_parse_query_keywords_with_spaces() {
        // Test space-separated field list: "return title, author, year"
        let query = "title:rust return title, author, year";
        let m = parse_query_keywords(query);
        let cleaned = m.query;
        let limit = m.limit;
        let _offset = m.offset;
        let fields = m.fields;
        let parsed_sort = m.sort;
        assert_eq!(cleaned, "title:rust");
        assert_eq!(limit, None);
        assert_eq!(
            fields,
            Some(vec![
                "title".to_string(),
                "author".to_string(),
                "year".to_string()
            ])
        );
        assert_eq!(parsed_sort, None);
    }

    #[test]
    fn test_parse_query_keywords_complex_query() {
        let query = "title:rust AND author:smith limit 20 return title,author,year,isbn";
        let m = parse_query_keywords(query);
        let cleaned = m.query;
        let limit = m.limit;
        let _offset = m.offset;
        let fields = m.fields;
        let parsed_sort = m.sort;
        assert_eq!(cleaned, "title:rust AND author:smith");
        assert_eq!(limit, Some(20));
        assert_eq!(
            fields,
            Some(vec![
                "title".to_string(),
                "author".to_string(),
                "year".to_string(),
                "isbn".to_string()
            ])
        );
        assert_eq!(parsed_sort, None);
    }

    #[test]
    fn test_parse_query_keywords_invalid_limit() {
        let query = "title:rust limit abc";
        let m = parse_query_keywords(query);
        let cleaned = m.query;
        let limit = m.limit;
        let _offset = m.offset;
        let fields = m.fields;
        let parsed_sort = m.sort;
        // Invalid limit should not be parsed, query remains unchanged
        assert_eq!(cleaned, "title:rust limit abc");
        assert_eq!(limit, None);
        assert_eq!(fields, None);
        assert_eq!(parsed_sort, None);
    }

    #[test]
    fn test_parse_query_keywords_empty_field_list() {
        let query = "title:rust return ";
        let m = parse_query_keywords(query);
        let cleaned = m.query;
        let limit = m.limit;
        let _offset = m.offset;
        let fields = m.fields;
        let parsed_sort = m.sort;
        // No clause parsed, so the query is passed through as written.
        assert_eq!(cleaned, "title:rust return ");
        assert_eq!(limit, None);
        assert_eq!(fields, None);
        assert_eq!(parsed_sort, None);
    }

    #[test]
    fn test_parse_query_keywords_trailing_comma() {
        let query = "title:rust return title,author,";
        let m = parse_query_keywords(query);
        let cleaned = m.query;
        let limit = m.limit;
        let _offset = m.offset;
        let fields = m.fields;
        let parsed_sort = m.sort;
        assert_eq!(cleaned, "title:rust");
        assert_eq!(limit, None);
        // Trailing comma should be filtered out
        assert_eq!(
            fields,
            Some(vec!["title".to_string(), "author".to_string()])
        );
        assert_eq!(parsed_sort, None);
    }

    #[test]
    fn a_sort_on_a_json_path_may_escape_a_dot_in_a_key() {
        for (query, field) in [
            ("kn sort cells.amount:desc", "cells.amount"),
            (r"kn sort cells.k8s\.node", r"cells.k8s\.node"),
        ] {
            let sort = parse_query_keywords(query).sort.expect(query);
            assert_eq!(sort.field, field);
        }
        // Only an escaped dot: any other backslash is no field name.
        assert_eq!(parse_query_keywords(r"kn sort cells\x").sort, None);
    }

    #[test]
    fn test_parse_query_keywords_sort_desc() {
        let query = "title:rust sort year:desc";
        let m = parse_query_keywords(query);
        let cleaned = m.query;
        let limit = m.limit;
        let _offset = m.offset;
        let fields = m.fields;
        let parsed_sort = m.sort;
        assert_eq!(cleaned, "title:rust");
        assert_eq!(limit, None);
        assert_eq!(fields, None);
        assert_eq!(
            parsed_sort,
            Some(SortSpec {
                field: "year".to_string(),
                order: SortOrder::Desc,
            })
        );
    }

    #[test]
    fn test_parse_query_keywords_sort_asc() {
        let query = "title:rust sort year:asc";
        let m = parse_query_keywords(query);
        let cleaned = m.query;
        let limit = m.limit;
        let _offset = m.offset;
        let fields = m.fields;
        let parsed_sort = m.sort;
        assert_eq!(cleaned, "title:rust");
        assert_eq!(limit, None);
        assert_eq!(fields, None);
        assert_eq!(
            parsed_sort,
            Some(SortSpec {
                field: "year".to_string(),
                order: SortOrder::Asc,
            })
        );
    }

    #[test]
    fn test_parse_query_keywords_sort_default_order() {
        let query = "title:rust sort year";
        let m = parse_query_keywords(query);
        let cleaned = m.query;
        let limit = m.limit;
        let _offset = m.offset;
        let fields = m.fields;
        let parsed_sort = m.sort;
        assert_eq!(cleaned, "title:rust");
        assert_eq!(limit, None);
        assert_eq!(fields, None);
        assert_eq!(
            parsed_sort,
            Some(SortSpec {
                field: "year".to_string(),
                order: SortOrder::Asc,
            })
        );
    }

    #[test]
    fn test_parse_query_keywords_all_three() {
        let query = "title:rust return title,author limit 10 sort year:desc";
        let m = parse_query_keywords(query);
        let cleaned = m.query;
        let limit = m.limit;
        let _offset = m.offset;
        let fields = m.fields;
        let parsed_sort = m.sort;
        assert_eq!(cleaned, "title:rust");
        assert_eq!(limit, Some(10));
        assert_eq!(
            fields,
            Some(vec!["title".to_string(), "author".to_string()])
        );
        assert_eq!(
            parsed_sort,
            Some(SortSpec {
                field: "year".to_string(),
                order: SortOrder::Desc,
            })
        );
    }

    #[test]
    fn test_parse_query_keywords_sort_before_return() {
        let query = "title:rust sort year:asc return title,author";
        let m = parse_query_keywords(query);
        let cleaned = m.query;
        let limit = m.limit;
        let _offset = m.offset;
        let fields = m.fields;
        let parsed_sort = m.sort;
        assert_eq!(cleaned, "title:rust");
        assert_eq!(limit, None);
        assert_eq!(
            fields,
            Some(vec!["title".to_string(), "author".to_string()])
        );
        assert_eq!(
            parsed_sort,
            Some(SortSpec {
                field: "year".to_string(),
                order: SortOrder::Asc,
            })
        );
    }

    #[test]
    fn test_parse_query_keywords_sort_between_limit_and_return() {
        let query = "title:rust limit 5 sort timestamp:desc return title";
        let m = parse_query_keywords(query);
        let cleaned = m.query;
        let limit = m.limit;
        let _offset = m.offset;
        let fields = m.fields;
        let parsed_sort = m.sort;
        assert_eq!(cleaned, "title:rust");
        assert_eq!(limit, Some(5));
        assert_eq!(fields, Some(vec!["title".to_string()]));
        assert_eq!(
            parsed_sort,
            Some(SortSpec {
                field: "timestamp".to_string(),
                order: SortOrder::Desc,
            })
        );
    }

    #[test]
    fn test_parse_query_keywords_empty_query() {
        let query = "";
        let m = parse_query_keywords(query);
        let cleaned = m.query;
        let limit = m.limit;
        let _offset = m.offset;
        let fields = m.fields;
        let parsed_sort = m.sort;
        assert_eq!(cleaned, "");
        assert_eq!(limit, None);
        assert_eq!(fields, None);
        assert_eq!(parsed_sort, None);
    }

    /// A query that is left whole, because no run of clauses reaches its end.
    fn assert_no_modifiers(query: &str) {
        let m = parse_query_keywords(query);
        let cleaned = m.query;
        let limit = m.limit;
        let _offset = m.offset;
        let fields = m.fields;
        let parsed_sort = m.sort;
        assert_eq!(cleaned, query, "{query:?} lost text to a modifier");
        assert_eq!(limit, None, "{query:?}");
        assert_eq!(fields, None, "{query:?}");
        assert_eq!(parsed_sort, None, "{query:?}");
    }

    #[test]
    fn test_parse_query_keywords_a_keyword_used_as_a_word_stays_in_the_query() {
        for query in [
            "sort by date",
            "how to limit costs",
            "find tax return forms online",
            "the sort order of things",
        ] {
            assert_no_modifiers(query);
        }
    }

    #[test]
    fn test_parse_query_keywords_a_run_must_reach_the_end_of_the_query() {
        for query in [
            "title:rust limit 5 extra",
            "title:rust sort year:desc AND tag:active",
            "body:\"the limit 10 rule\"",
        ] {
            assert_no_modifiers(query);
        }
    }

    #[test]
    fn test_parse_query_keywords_a_run_may_not_consume_the_whole_query() {
        // `* limit 10` is the way to ask for a bare limit; on its own it is two terms.
        assert_no_modifiers("limit 10");

        let m = parse_query_keywords("* limit 10");
        let cleaned = m.query;
        let limit = m.limit;
        assert_eq!(cleaned, "*");
        assert_eq!(limit, Some(10));
    }

    #[test]
    fn test_parse_query_keywords_a_field_list_needs_its_commas() {
        assert_no_modifiers("title:rust return title author");
        assert_no_modifiers("title:rust return \"title\"");

        // Either side of the gap may carry the comma.
        let m = parse_query_keywords("title:rust return title ,author");
        let fields = m.fields;
        assert_eq!(
            fields,
            Some(vec!["title".to_string(), "author".to_string()])
        );
    }

    /// The spaced order, as schema descriptions write their recipes: `book_id:1342 sort seq asc`
    /// was three ORed words over 19.7M rows, a million hits by relevance.
    #[test]
    fn a_sort_order_may_follow_the_field_after_a_space() {
        let m = parse_query_keywords("book_id:1342 sort seq asc");
        assert_eq!(m.query, "book_id:1342");
        assert_eq!(
            m.sort,
            Some(SortSpec {
                field: "seq".to_string(),
                order: SortOrder::Asc,
            })
        );
        let m = parse_query_keywords("title:rust sort year DESC limit 5");
        assert_eq!(m.query, "title:rust");
        assert_eq!(m.limit, Some(5));
        assert_eq!(m.sort.map(|s| s.order), Some(SortOrder::Desc));
        // Not after an order already given, and not a word that is not an order.
        assert_no_modifiers("title:rust sort year:desc asc");
        assert_no_modifiers("title:rust sort by date");
    }

    #[test]
    fn test_parse_query_keywords_a_sort_order_must_be_asc_or_desc() {
        assert_no_modifiers("title:rust sort year:descending");
        assert_no_modifiers("title:rust sort year:1");
    }

    #[test]
    fn test_parse_query_keywords_a_limit_must_be_a_number() {
        assert_no_modifiers("title:rust limit many");
        assert_no_modifiers("title:rust limit -5");
    }

    #[test]
    fn test_parse_query_keywords_offset_only() {
        let m = parse_query_keywords("title:rust offset 20");
        let cleaned = m.query;
        let limit = m.limit;
        let offset = m.offset;
        let fields = m.fields;
        let sort = m.sort;
        assert_eq!(cleaned, "title:rust");
        assert_eq!(offset, Some(20));
        assert_eq!(limit, None);
        assert_eq!(fields, None);
        assert_eq!(sort, None);
    }

    /// The pair a caller actually writes to page: `limit` sets the page size, `offset` the page.
    #[test]
    fn test_parse_query_keywords_offset_pages_with_limit() {
        for (query, want_offset) in [
            ("title:rust limit 10 offset 0", 0),
            ("title:rust limit 10 offset 10", 10),
            ("title:rust offset 20 limit 10", 20),
        ] {
            let m = parse_query_keywords(query);
            let cleaned = m.query;
            let limit = m.limit;
            let offset = m.offset;
            assert_eq!(cleaned, "title:rust", "{query:?}");
            assert_eq!(limit, Some(10), "{query:?}");
            assert_eq!(offset, Some(want_offset), "{query:?}");
        }
    }

    #[test]
    fn test_parse_query_keywords_offset_with_every_other_modifier() {
        let m = parse_query_keywords(
            "title:rust return title,author limit 10 offset 30 sort year:desc",
        );
        let (cleaned, limit, offset, fields, sort) = (m.query, m.limit, m.offset, m.fields, m.sort);
        assert_eq!(cleaned, "title:rust");
        assert_eq!(limit, Some(10));
        assert_eq!(offset, Some(30));
        assert_eq!(
            fields,
            Some(vec!["title".to_string(), "author".to_string()])
        );
        assert_eq!(
            sort,
            Some(SortSpec {
                field: "year".to_string(),
                order: SortOrder::Desc,
            })
        );
    }

    /// `offset` is subject to every rule the other keywords are, so that adding it did not widen
    /// what counts as a modifier: it must open a run reaching the end, and take a number.
    #[test]
    fn test_parse_query_keywords_offset_is_a_word_like_any_other_keyword() {
        assert_no_modifiers("the offset of the margin");
        assert_no_modifiers("title:rust offset many");
        assert_no_modifiers("title:rust offset -1");
        assert_no_modifiers("title:rust offset 10 extra");
        assert_no_modifiers("offset 10");
    }

    /// A `return` list ends at `offset`, as it does at every other keyword — otherwise
    /// `return title offset 10` would project a field named `offset`.
    #[test]
    fn test_parse_query_keywords_a_field_list_ends_at_offset() {
        let m = parse_query_keywords("title:rust return title offset 10");
        let cleaned = m.query;
        let limit = m.limit;
        let offset = m.offset;
        let fields = m.fields;
        assert_eq!(cleaned, "title:rust");
        assert_eq!(fields, Some(vec!["title".to_string()]));
        assert_eq!(offset, Some(10));
        assert_eq!(limit, None);
    }

    #[test]
    fn an_array_clause_is_a_modifier_in_any_position_of_the_run() {
        let m = parse_query_keywords("string_ipv4:10.0.0.1 array 50");
        assert_eq!(m.query, "string_ipv4:10.0.0.1");
        assert_eq!(m.array, Some(50));

        let m = parse_query_keywords("title:rust limit 5 array 0 return title,ips");
        assert_eq!(m.query, "title:rust");
        assert_eq!(m.limit, Some(5));
        assert_eq!(m.array, Some(0));
        assert_eq!(m.fields, Some(vec!["title".to_string(), "ips".to_string()]));

        // `array` ends a `return` list the way any keyword does.
        let m = parse_query_keywords("title:rust return title array 3");
        assert_eq!(m.fields, Some(vec!["title".to_string()]));
        assert_eq!(m.array, Some(3));
    }

    /// The word used as a word stays query text: not followed by a count, or not at the end.
    #[test]
    fn array_as_a_word_stays_in_the_query() {
        for query in [
            "array of addresses",
            "an array of addresses",
            "an array -1",
            "array 5",
            "find array 5 hosts",
        ] {
            let m = parse_query_keywords(query);
            assert_eq!(m.query, query, "{query}");
            assert_eq!(m.array, None, "{query}");
        }
    }

    /// At most one of each clause per run, as for `limit`: a repeated `array` cannot be one run,
    /// so only the last clause is a modifier and the one before it stays query text.
    #[test]
    fn a_repeated_array_clause_keeps_only_the_last_as_a_modifier() {
        let m = parse_query_keywords("title:rust array 5 array 6");
        assert_eq!(m.array, Some(6));
        assert_eq!(m.query, "title:rust array 5");
    }

    #[test]
    fn a_chars_clause_caps_strings_and_stays_a_word_otherwise() {
        let m = parse_query_keywords("name:spawn return path,text chars 4000 limit 3");
        assert_eq!(m.query, "name:spawn");
        assert_eq!(m.chars, Some(4000));
        assert_eq!(m.fields, Some(vec!["path".to_string(), "text".to_string()]));
        assert_eq!(m.limit, Some(3));
        for query in ["count the chars", "chars 5", "x chars many"] {
            let m = parse_query_keywords(query);
            assert_eq!(m.query, query, "{query}");
            assert_eq!(m.chars, None, "{query}");
        }
    }

    #[test]
    fn a_matches_clause_takes_on_or_off() {
        for (query, expected) in [
            ("ips:10.0.0.1 matches off", false),
            ("ips:10.0.0.1 matches false", false),
            ("ips:10.0.0.1 array 5 matches on", true),
            ("ips:10.0.0.1 matches true array 5", true),
        ] {
            let m = parse_query_keywords(query);
            assert_eq!(m.query, "ips:10.0.0.1", "{query}");
            assert_eq!(m.matches, Some(expected), "{query}");
        }
    }

    /// Any other word after it, or none, leaves the words in the query.
    #[test]
    fn matches_as_a_word_stays_in_the_query() {
        for query in [
            "title matches",
            "what matches here",
            "title:x matches maybe",
        ] {
            let m = parse_query_keywords(query);
            assert_eq!(m.query, query, "{query}");
            assert_eq!(m.matches, None, "{query}");
        }
    }

    #[test]
    fn a_grep_clause_names_a_field_and_a_pattern() {
        let m = parse_query_keywords(r"path:src* grep text:/fn\s+\w+_reload\(/ limit 5");
        assert_eq!(m.query, "path:src*");
        assert_eq!(m.limit, Some(5));
        let grep = m.grep.expect("grep");
        assert_eq!(grep.field, "text");
        assert_eq!(grep.pattern, r"fn\s+\w+_reload\(");
        assert!(!grep.case_sensitive);
        // Not a clause: the words stay query text.
        for query in [
            "how to grep logs",
            "x grep text:/a",
            "x grep text:abc",
            "x grep :/a/",
        ] {
            let m = parse_query_keywords(query);
            assert!(m.grep.is_none(), "{query}");
            assert_eq!(m.query, query);
        }
    }

    #[test]
    fn min_and_max_clauses_parse_to_metrics() {
        let m = parse_query_keywords("title:rust min(price) max(price)");
        assert_eq!(m.query, "title:rust");
        let metrics = m.metrics.expect("metrics");
        assert_eq!(metrics.min, vec!["price".to_string()]);
        assert_eq!(metrics.max, vec!["price".to_string()]);
    }

    /// `min(a,b)` and `min(a, b)` are the same two fields; the clause is repeatable.
    #[test]
    fn a_metric_clause_lists_fields_and_repeats() {
        for (query, expected) in [
            ("* min(a,b)", vec!["a", "b"]),
            ("* min(a, b)", vec!["a", "b"]),
            ("* min(a) min(b)", vec!["a", "b"]),
        ] {
            let m = parse_query_keywords(query);
            assert_eq!(m.query, "*", "{query}");
            assert_eq!(
                m.metrics.expect("metrics").min,
                expected.into_iter().map(str::to_string).collect::<Vec<_>>(),
                "{query}"
            );
        }
    }

    /// A metric clause sits anywhere in the run, beside the keyword clauses, and a `return`
    /// list ends at it rather than swallowing it.
    #[test]
    fn metric_clauses_mix_with_the_keyword_modifiers() {
        let m = parse_query_keywords("title:rust return title min(price) limit 5 max(year)");
        assert_eq!(m.query, "title:rust");
        assert_eq!(m.fields, Some(vec!["title".to_string()]));
        assert_eq!(m.limit, Some(5));
        let metrics = m.metrics.expect("metrics");
        assert_eq!(metrics.min, vec!["price".to_string()]);
        assert_eq!(metrics.max, vec!["year".to_string()]);
    }

    /// `min` and `max` as plain words stay in the query — the clause is the parenthesized
    /// form, and a run still has to reach the end of the query.
    #[test]
    fn min_and_max_as_words_stay_in_the_query() {
        for query in [
            "the min and max",
            "title:rust min price",
            "find the max(price) of it",
            "determine(x) the value",
            "title:rust min()",
            "title:rust min(a b)",
            "title:rust min(a)b",
            "title:rust min(price) more",
        ] {
            let m = parse_query_keywords(query);
            assert_eq!(m.query, query, "{query}");
            assert!(m.metrics.is_none(), "{query}");
        }
    }

    /// `values(f)` lists like `min(f)`, and `top N` before or after it sets how many it lists.
    #[test]
    fn values_clauses_and_top_parse_to_metrics() {
        for query in [
            "refs:Context limit 0 values(path_dir, lang) top 20",
            "refs:Context top 20 values(path_dir,lang) limit 0",
        ] {
            let m = parse_query_keywords(query);
            assert_eq!(m.query, "refs:Context", "{query}");
            assert_eq!(m.limit, Some(0), "{query}");
            let metrics = m.metrics.expect("metrics");
            assert_eq!(
                metrics.values,
                vec!["path_dir".to_string(), "lang".to_string()]
            );
            assert_eq!(metrics.top, Some(20), "{query}");
        }
        let m = parse_query_keywords("* values(kind)");
        assert_eq!(m.metrics.expect("metrics").top, None, "the default applies");
    }

    /// `top` belongs to `values`: alone, or with no number, the words stay query text.
    #[test]
    fn top_without_values_stays_in_the_query() {
        for query in [
            "top secret files",
            "title:rust top 5",
            "* values(kind) top many",
        ] {
            let m = parse_query_keywords(query);
            assert_eq!(m.query, query, "{query}");
            assert!(m.metrics.is_none(), "{query}");
        }
    }
}
