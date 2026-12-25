//! One listing of the cluster's indexes from its nodes' own.

use std::collections::BTreeMap;

use serde_json::{Map as JsonMap, Value as JsonValue};

/// What a node counts of an index, and the cluster holds the sum of.
const SUMMED: &[&str] = &[
    "document_count",
    "index_size_bytes",
    "memory_bytes",
    "data_size_bytes",
    "total_size_bytes",
    "shard_count",
    "warm_shards",
];

/// What a field can do when any node's column can: a search reaches every node, and each answers
/// from what it has.
const HELD_ANYWHERE: &[&str] = &["searchable", "sortable"];

/// The indexes of every node's listing, each once and by name.
///
/// An index is described as a node describes it. The first node to say a thing about it is taken
/// at its word, whatever that is, so a key a listing gains is in the cluster's as well.
pub(super) fn merge_listings(nodes: &[JsonValue]) -> Vec<JsonValue> {
    let mut merged: BTreeMap<&str, JsonMap<String, JsonValue>> = BTreeMap::new();
    let listed = nodes
        .iter()
        .filter_map(|node| node.get("indexes")?.as_array())
        .flatten()
        .filter_map(JsonValue::as_object);
    for index in listed {
        let Some(name) = index.get("name").and_then(JsonValue::as_str) else {
            continue;
        };
        match merged.get_mut(name) {
            Some(into) => merge_index(into, index),
            None => {
                merged.insert(name, index.clone());
            }
        }
    }
    merged.into_values().map(JsonValue::Object).collect()
}

fn merge_index(into: &mut JsonMap<String, JsonValue>, from: &JsonMap<String, JsonValue>) {
    for (key, value) in from {
        match into.get_mut(key) {
            None => {
                into.insert(key.clone(), value.clone());
            }
            Some(sum) if SUMMED.contains(&key.as_str()) => {
                let count = |value: &JsonValue| value.as_u64().unwrap_or(0);
                *sum = JsonValue::from(count(sum) + count(value));
            }
            Some(JsonValue::Array(fields)) if key == "fields" => {
                merge_fields(fields, value.as_array().map_or(&[], Vec::as_slice));
            }
            Some(_) => {}
        }
    }
    let fields = into.get("fields").and_then(JsonValue::as_array);
    if let Some(count) = fields.map(Vec::len) {
        into.insert("field_count".to_string(), JsonValue::from(count));
    }
}

fn merge_fields(into: &mut Vec<JsonValue>, from: &[JsonValue]) {
    let name = |field: &JsonValue| field["name"].as_str().unwrap_or_default().to_string();
    let mut fields: BTreeMap<(bool, String), JsonValue> = BTreeMap::new();
    for field in into.drain(..).chain(from.iter().cloned()) {
        // `id` first, then by name: the order a node uses.
        let name = name(&field);
        match fields.get_mut(&(name != "id", name.clone())) {
            Some(held) => {
                for &flag in HELD_ANYWHERE {
                    if field[flag] == JsonValue::Bool(true) {
                        held[flag] = JsonValue::Bool(true);
                    }
                }
            }
            None => {
                fields.insert((name != "id", name), field);
            }
        }
    }
    into.extend(fields.into_values());
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The cluster's listing says of an index all that a node's does. Built again key by key, it
    /// left out the owner and the fields a bare term searches.
    #[test]
    fn a_merged_index_keeps_all_that_a_node_says_of_it() {
        let node = |documents: u64, fields: JsonValue| {
            json!({"node_id": "n", "indexes": [{
                "name": "acme-books", "description": "Books", "tenant": "acme",
                "default_fields": ["title"], "default_fields_truncated": true,
                "document_count": documents, "shard_count": 2, "warm_shards": 1,
                "fields": fields, "field_count": fields.as_array().unwrap().len(),
            }]})
        };
        let id = json!({"name": "id", "searchable": true, "sortable": false});
        let one = node(
            3,
            json!([id, {"name": "title", "searchable": false, "sortable": true, "type": "text"}]),
        );
        let two = node(
            4,
            json!([id, {"name": "author", "searchable": true}, {"name": "title", "searchable": true}]),
        );

        // One node's listing is the cluster's.
        let alone = merge_listings(std::slice::from_ref(&one));
        assert_eq!(alone, *one["indexes"].as_array().unwrap());

        assert_eq!(
            merge_listings(&[one, json!({"indexes": []}), two]),
            [json!({
                "name": "acme-books", "description": "Books", "tenant": "acme",
                "default_fields": ["title"], "default_fields_truncated": true,
                "document_count": 7, "shard_count": 4, "warm_shards": 2,
                "field_count": 3,
                "fields": [
                    id,
                    {"name": "author", "searchable": true},
                    {"name": "title", "searchable": true, "sortable": true, "type": "text"},
                ],
            })]
        );
    }
}
