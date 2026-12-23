//! The texts an agent reads, by name, and what a host may put in their place.
//!
//! Every text this server sends as guidance has a name: `instructions` (returned by
//! `initialize`), `prompt.<name>`, `tool.<tool>` for a tool's description, and
//! `tool.<tool>.<argument>` for an argument's, a nested one under its parent's name
//! (`tool.search_index.sort.field`). The defaults are compiled in; a host answers
//! [`McpBackend::texts`](crate::McpBackend::texts) with the ones it replaces.
//!
//! A text is a template. What the node knows and the writer should not copy — the syntax
//! reference, the bounds the host enforces — is written as a placeholder, `{{syntax}}`, and
//! filled in when the text is sent, so an edited description still tells an agent the limits
//! this node has.
//!
//! What is *not* here is as deliberate: tool names, argument names and types, bounds, and which
//! arguments are required are what the dispatcher enforces, so no text can change them.

use std::{
    borrow::Cow,
    collections::{BTreeMap, HashMap},
    sync::LazyLock,
};

use serde_json::Value as JsonValue;

use crate::{
    guidance::{INSTRUCTIONS, ORCHESTRATOR_SKILL},
    tools::{
        schema::{MAX_QUERIES, ToolLimits},
        tool_templates,
    },
};

/// The name of the session guidance `initialize` returns.
pub(crate) const INSTRUCTIONS_TEXT: &str = "instructions";
/// The name of the one prompt's text.
pub(crate) const ORCHESTRATOR_TEXT: &str = "prompt.cameodb-orchestrator";

/// Placeholders a text may use, each with what it becomes.
pub const PLACEHOLDERS: &[(&str, &str)] = &[
    ("syntax", "the query syntax reference, in its short form"),
    (
        "max_search_limit",
        "the most hits one search may ask for on this node",
    ),
    (
        "max_array_limit",
        "the most elements of an array a hit may be asked to keep on this node",
    ),
    (
        "max_federated_indexes",
        "the most indexes one search_across_indexes call may name on this node",
    ),
    (
        "max_queries",
        "the most searches one search_index call may carry in `queries`",
    ),
];

/// Instructions past this many words draw a warning: every client holds them for the whole
/// session, whatever it asks.
const RESIDENT_WORDS: usize = 400;

/// What a text is for, which decides how long it may be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextKind {
    Instructions,
    Prompt,
    Tool,
    Argument,
}

impl TextKind {
    pub fn as_str(self) -> &'static str {
        match self {
            TextKind::Instructions => "instructions",
            TextKind::Prompt => "prompt",
            TextKind::Tool => "tool",
            TextKind::Argument => "argument",
        }
    }

    /// The most bytes a text of this kind may hold. Each is several times its longest default:
    /// a bound against a file sent by mistake, not a judgement of style.
    pub fn max_bytes(self) -> usize {
        match self {
            TextKind::Instructions | TextKind::Argument => 16 * 1024,
            TextKind::Tool => 32 * 1024,
            TextKind::Prompt => 128 * 1024,
        }
    }
}

/// One text as compiled in.
#[derive(Debug, Clone)]
pub struct DefaultText {
    pub kind: TextKind,
    /// The template, placeholders unfilled.
    pub text: String,
}

/// Every text there is, by name.
static DEFAULTS: LazyLock<BTreeMap<String, DefaultText>> = LazyLock::new(|| {
    let mut texts = BTreeMap::new();
    let mut add = |name: &str, kind, text: &str| {
        let text = text.to_string();
        texts.insert(name.to_string(), DefaultText { kind, text });
    };
    add(INSTRUCTIONS_TEXT, TextKind::Instructions, INSTRUCTIONS);
    add(ORCHESTRATOR_TEXT, TextKind::Prompt, ORCHESTRATOR_SKILL);
    for mut tool in tool_templates(ToolLimits::default()) {
        each_text(&mut tool, &mut |name, kind, text| add(name, kind, text));
    }
    texts
});

/// Every text an agent can be sent, by name, as compiled in.
pub fn default_texts() -> &'static BTreeMap<String, DefaultText> {
    &DEFAULTS
}

/// Visit each description of a catalogue entry with its name: the tool's, then its arguments'.
fn each_text(tool: &mut JsonValue, visit: &mut impl FnMut(&str, TextKind, &mut String)) {
    let name = format!("tool.{}", tool["name"].as_str().unwrap_or_default());
    if let Some(JsonValue::String(text)) = tool.get_mut("description") {
        visit(&name, TextKind::Tool, text);
    }
    each_argument(&mut tool["inputSchema"], &name, visit);
}

/// The arguments under `schema`. An array's items and a choice's alternatives are the argument
/// itself written out, so what they hold is named directly under it.
fn each_argument(
    schema: &mut JsonValue,
    under: &str,
    visit: &mut impl FnMut(&str, TextKind, &mut String),
) {
    let Some(schema) = schema.as_object_mut() else {
        return;
    };
    if let Some(JsonValue::Object(arguments)) = schema.get_mut("properties") {
        for (argument, shape) in arguments {
            let name = format!("{under}.{argument}");
            if let Some(JsonValue::String(text)) = shape.get_mut("description") {
                visit(&name, TextKind::Argument, text);
            }
            each_argument(shape, &name, visit);
        }
    }
    if let Some(items) = schema.get_mut("items") {
        each_argument(items, under, visit);
    }
    if let Some(JsonValue::Array(alternatives)) = schema.get_mut("oneOf") {
        for alternative in alternatives {
            each_argument(alternative, under, visit);
        }
    }
}

/// The texts a host sends in place of the defaults.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct McpTexts {
    edited: HashMap<String, String>,
}

impl McpTexts {
    /// `edited` by name. A name no text has is ignored: it belongs to a tool another version of
    /// this server offers.
    pub fn new(edited: impl IntoIterator<Item = (String, String)>) -> Self {
        Self {
            edited: edited
                .into_iter()
                .filter(|(name, _)| DEFAULTS.contains_key(name))
                .collect(),
        }
    }

    /// The text `name` as an agent receives it: the edited one or the default, filled in.
    pub(crate) fn rendered(&self, name: &str, limits: ToolLimits) -> String {
        let template = self
            .edited
            .get(name)
            .or_else(|| DEFAULTS.get(name).map(|default| &default.text));
        template.map_or_else(String::new, |template| fill(template, limits))
    }

    /// Put these texts, filled in, into a catalogue entry.
    pub(crate) fn render_tool(&self, tool: &mut JsonValue, limits: ToolLimits) {
        each_text(tool, &mut |name, _, text| {
            let template = self.edited.get(name).unwrap_or(text);
            *text = fill(template, limits);
        });
    }
}

/// `template` with its placeholders filled in. A `{{` that opens no placeholder is text.
pub(crate) fn fill(template: &str, limits: ToolLimits) -> String {
    let mut filled = String::with_capacity(template.len());
    for piece in pieces(template) {
        match piece {
            Piece::Text(text) => filled.push_str(text),
            Piece::Placeholder(name) => filled.push_str(&value_of(name, limits)),
        }
    }
    filled
}

/// What `name` becomes on this node. One this build does not know is left as it was written;
/// [`check_text`] refuses it before it is saved.
fn value_of(name: &str, limits: ToolLimits) -> Cow<'static, str> {
    match name {
        "syntax" => crate::syntax::compact_reference().into(),
        "max_search_limit" => limits.max_search_limit.to_string().into(),
        "max_array_limit" => limits.max_array_limit.to_string().into(),
        "max_federated_indexes" => limits.max_federated_indexes.to_string().into(),
        "max_queries" => MAX_QUERIES.to_string().into(),
        other => format!("{{{{{other}}}}}").into(),
    }
}

enum Piece<'a> {
    Text(&'a str),
    Placeholder(&'a str),
}

/// `template` split at its placeholders: `{{name}}`, a name being letters, digits and `_`, with
/// or without spaces around it. Anything else between double braces is text, so a JSON example
/// may be written as it is.
fn pieces(template: &str) -> Vec<Piece<'_>> {
    let mut pieces = Vec::new();
    let (mut start, mut from) = (0, 0);
    while let Some(open) = template[from..].find("{{").map(|at| from + at) {
        let inside = open + 2;
        let name = template[inside..].find("}}").map(|end| {
            let end = inside + end;
            (template[inside..end].trim(), end + 2)
        });
        match name {
            Some((name, after)) if is_placeholder_name(name) => {
                pieces.push(Piece::Text(&template[start..open]));
                pieces.push(Piece::Placeholder(name));
                (start, from) = (after, after);
            }
            // The next brace, not the one after it: `{{{syntax}}` opens at its second.
            _ => from = open + 1,
        }
    }
    pieces.push(Piece::Text(&template[start..]));
    pieces
}

fn is_placeholder_name(name: &str) -> bool {
    !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn placeholders_in(template: &str) -> Vec<&str> {
    pieces(template)
        .into_iter()
        .filter_map(|piece| match piece {
            Piece::Placeholder(name) => Some(name),
            Piece::Text(_) => None,
        })
        .collect()
}

/// Whether `text` may stand for `name`: why not, or what its writer should look at again.
///
/// Refused is what could not be sent as meant: a name no text has, an empty text, one past its
/// kind's bound, a placeholder nothing fills. The rest is the writer's to judge and comes back
/// as warnings, because a sentence saying a query form does *not* work names it too.
pub fn check_text(name: &str, text: &str) -> Result<Vec<String>, String> {
    let default = DEFAULTS
        .get(name)
        .ok_or_else(|| format!("there is no MCP text named '{name}'"))?;
    if text.trim().is_empty() {
        return Err(format!(
            "'{name}' would be empty; reset it to send the default"
        ));
    }
    let most = default.kind.max_bytes();
    if text.len() > most {
        return Err(format!(
            "'{name}' would take {} bytes; {} may take {most}",
            text.len(),
            match default.kind {
                TextKind::Instructions => "the instructions",
                TextKind::Prompt => "a prompt",
                TextKind::Tool => "a tool's description",
                TextKind::Argument => "an argument's description",
            }
        ));
    }
    let used = placeholders_in(text);
    if let Some(unknown) = used
        .iter()
        .find(|used| !PLACEHOLDERS.iter().any(|(known, _)| known == *used))
    {
        let known: Vec<String> = PLACEHOLDERS
            .iter()
            .map(|(name, _)| format!("{{{{{name}}}}}"))
            .collect();
        return Err(format!(
            "'{name}' uses {{{{{unknown}}}}}, which nothing fills in; the placeholders are {}",
            known.join(", ")
        ));
    }

    let mut warnings = Vec::new();
    let mut dropped: Vec<&str> = placeholders_in(&default.text);
    dropped.sort_unstable();
    dropped.dedup();
    for placeholder in dropped {
        if !used.contains(&placeholder) {
            let becomes = PLACEHOLDERS
                .iter()
                .find(|(known, _)| *known == placeholder)
                .map_or("", |(_, becomes)| becomes);
            warnings.push(format!(
                "the default carries {{{{{placeholder}}}}}, {becomes}, and this text does not"
            ));
        }
    }
    for form in crate::syntax::NOT_SUPPORTED {
        if text.matches(form.syntax).count() > default.text.matches(form.syntax).count() {
            warnings.push(format!(
                "this text names `{}`, a query form that does not work: {}",
                form.syntax, form.detail
            ));
        }
    }
    let words = text.split_whitespace().count();
    if default.kind == TextKind::Instructions && words > RESIDENT_WORDS {
        warnings.push(format!(
            "the instructions run to {words} words, and every client holds them for its whole \
             session; past {RESIDENT_WORDS}, detail belongs in the prompt or a tool's description"
        ));
    }
    Ok(warnings)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every default passes the check an edit does, warning-free, and leaves no placeholder
    /// unfilled when it is sent.
    #[test]
    fn every_default_is_a_text_that_could_be_saved() {
        for (name, default) in default_texts() {
            assert_eq!(check_text(name, &default.text), Ok(vec![]), "{name}");
            let sent = McpTexts::default().rendered(name, ToolLimits::default());
            assert!(!sent.contains("{{"), "{name} is sent as {sent}");
        }
    }

    #[test]
    fn the_names_cover_tools_and_nested_arguments() {
        for name in [
            "instructions",
            "prompt.cameodb-orchestrator",
            "tool.search_index",
            "tool.search_index.limit",
            "tool.search_index.sort.field",
            "tool.search_index.queries",
            "tool.search_index.queries.index",
            "tool.search_across_indexes.indexes.sort.order",
            "tool.describe_index.paths_under",
        ] {
            assert!(default_texts().contains_key(name), "{name} has no text");
        }
        // Whatever a tool is sent with is reachable by a name: nothing is left uneditable but
        // the two one-line labels of a bare-string alternative.
        let unnamed: usize = tool_templates(ToolLimits::default())
            .iter()
            .map(|tool| tool.to_string().matches("\"description\":").count())
            .sum::<usize>()
            - default_texts()
                .keys()
                .filter(|name| name.starts_with("tool."))
                .count();
        assert_eq!(unnamed, 2);
    }

    #[test]
    fn placeholders_are_filled_and_other_braces_are_text() {
        let limits = ToolLimits {
            max_search_limit: 25,
            ..ToolLimits::default()
        };
        for (template, sent) in [
            ("up to {{max_search_limit}}.", "up to 25."),
            ("up to {{ max_search_limit }}", "up to 25"),
            ("{{{max_search_limit}}}", "{25}"),
            (r#"{"a":{"b":1}}"#, r#"{"a":{"b":1}}"#),
            (r#"{{"a":1}} {{max_search_limit}}"#, r#"{{"a":1}} 25"#),
            ("{{unclosed", "{{unclosed"),
            ("č{{max_search_limit}}ž", "č25ž"),
        ] {
            assert_eq!(fill(template, limits), sent, "{template}");
        }
        assert!(fill("{{syntax}}", limits).contains("limit"));
    }

    #[test]
    fn an_edited_text_is_sent_in_place_of_its_default_alone() {
        let texts = McpTexts::new([
            (
                "tool.search_index.limit".to_string(),
                "At most {{max_search_limit}}.".to_string(),
            ),
            ("tool.gone".to_string(), "of another version".to_string()),
        ]);
        assert_eq!(texts.edited.len(), 1);
        let limits = ToolLimits {
            max_search_limit: 25,
            ..ToolLimits::default()
        };
        let mut edited = tool_templates(limits);
        let mut plain = edited.clone();
        for (edited, plain) in edited.iter_mut().zip(&mut plain) {
            texts.render_tool(edited, limits);
            McpTexts::default().render_tool(plain, limits);
        }
        let limit = &mut edited[0]["inputSchema"]["properties"]["limit"];
        assert_eq!(limit["description"], "At most 25.");
        assert_eq!(limit["maximum"], 25);
        limit["description"] =
            plain[0]["inputSchema"]["properties"]["limit"]["description"].clone();
        assert_eq!(edited, plain);
    }

    #[test]
    fn what_cannot_be_sent_as_meant_is_refused_and_the_rest_is_a_warning() {
        let refused = |name: &str, text: &str| check_text(name, text).unwrap_err();
        assert!(refused("tool.nope", "x").contains("no MCP text named 'tool.nope'"));
        assert!(refused("instructions", " \n").contains("empty"));
        assert!(refused("instructions", "see {{syntaks}}").contains("{{syntax}}"));
        assert!(refused("tool.search_index.limit", &"x".repeat(20_000)).contains("16384"));

        let warned = |name: &str, text: &str| check_text(name, text).unwrap().join("\n");
        assert!(warned("tool.search_index", "Search.").contains("{{syntax}}"));
        assert!(warned("instructions", "Find rows with `field:*`.").contains("does not work"));
        assert!(warned("instructions", &"word ".repeat(500)).contains("500 words"));
        assert_eq!(warned("instructions", "Search, then answer."), "");
    }
}
