//! Starting a run at a node: which nodes are handed back, and whether the start is allowed.

use std::collections::BTreeSet;
use std::path::Path;

use crate::definition::{Definition, Node, NodeKind, Target};
use crate::template;

/// What a request to start at a node comes to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartAt {
    /// The run begins at `node`; every name in `handed_back` is recorded as succeeded with no
    /// result.
    At {
        node: String,
        handed_back: Vec<String>,
    },
    /// The run begins at its start node, with no note: no node was asked for, or the node the
    /// request names is not in the workflow.
    FromStart,
    /// The run begins at its start node because the node or a node after it reads the result of
    /// an ancestor. `note` is the text to record.
    Dropped { note: String },
}

/// Decides how a run of `definition` starts when asked to start at `start_at`. `prompt_dir` is
/// the directory the agent prompts are read from; a prompt that cannot be read is scanned as its
/// path.
pub fn resolve_start_at(
    definition: &Definition,
    prompt_dir: Option<&Path>,
    start_at: Option<&str>,
) -> StartAt {
    let Some(node) = start_at else {
        return StartAt::FromStart;
    };
    if definition.node(node).is_none() {
        return StartAt::FromStart;
    }
    let ancestors = ancestors_of(definition, node);
    if ancestors.is_empty() {
        return StartAt::At {
            node: node.to_string(),
            handed_back: Vec::new(),
        };
    }
    let mut at_or_after = descendants_of(definition, node);
    at_or_after.insert(node.to_string());
    for name in &at_or_after {
        let Some(reader) = definition.node(name) else {
            continue;
        };
        if let Some(read) = read_nodes(reader, prompt_dir)
            .into_iter()
            .find(|read| ancestors.contains(read))
        {
            return StartAt::Dropped {
                note: format!("handed back at the start: {name} reads {read}"),
            };
        }
    }
    StartAt::At {
        node: node.to_string(),
        handed_back: ancestors.into_iter().collect(),
    }
}

fn targets(node: &Node) -> Vec<&str> {
    let mut out = Vec::new();
    for route in &node.routes {
        match &route.to {
            Some(Target::One(to)) => out.push(to.as_str()),
            Some(Target::Many(many)) => out.extend(many.iter().map(String::as_str)),
            None => {}
        }
        if let Some(fan_out) = &route.fan_out {
            out.push(fan_out.to.as_str());
            out.extend(fan_out.beside.iter().map(String::as_str));
        }
    }
    out
}

/// The nodes reachable from `from` by routes, not counting `from` unless a cycle returns to it.
fn descendants_of(definition: &Definition, from: &str) -> BTreeSet<String> {
    let mut seen = BTreeSet::new();
    let mut pending = vec![from.to_string()];
    while let Some(name) = pending.pop() {
        let Some(node) = definition.node(&name) else {
            continue;
        };
        for to in targets(node) {
            if definition.node(to).is_some() && seen.insert(to.to_string()) {
                pending.push(to.to_string());
            }
        }
    }
    seen
}

/// The nodes that reach `node` by routes and are not reached from it (a node in a loop with it
/// runs again after it starts, so it is not handed back).
fn ancestors_of(definition: &Definition, node: &str) -> BTreeSet<String> {
    let after = descendants_of(definition, node);
    definition
        .nodes
        .iter()
        .map(|candidate| candidate.name.as_str())
        .filter(|name| *name != node && !after.contains(*name))
        .filter(|name| descendants_of(definition, name).contains(node))
        .map(str::to_string)
        .collect()
}

/// The nodes whose results `node` reads: by `{{nodes.<node>.<field>}}` in its prompt, gate
/// question or `with` values, and by `with.items_from`.
fn read_nodes(node: &Node, prompt_dir: Option<&Path>) -> Vec<String> {
    let prompt_text = node
        .prompt
        .as_ref()
        .filter(|_| node.kind.value == NodeKind::Agent)
        .map(|prompt| {
            prompt_dir
                .and_then(|dir| std::fs::read_to_string(dir.join(&prompt.value)).ok())
                .unwrap_or_else(|| prompt.value.clone())
        });
    let mut texts: Vec<&str> = Vec::new();
    texts.extend(prompt_text.as_deref());
    texts.extend(node.gate.iter().map(|gate| gate.question.as_str()));
    for value in node.with.values() {
        collect_strings(value, &mut texts);
    }
    let mut read = Vec::new();
    for text in texts {
        for reference in template::references(text).unwrap_or_default() {
            if let Some(rest) = reference.name.strip_prefix("nodes.")
                && let Some((name, _)) = rest.split_once('.')
            {
                read.push(name.to_string());
            }
        }
    }
    if let Some((source, _)) = node
        .with
        .get("items_from")
        .and_then(|value| value.as_str())
        .and_then(|reference| reference.split_once('.'))
    {
        read.push(source.to_string());
    }
    read
}

fn collect_strings<'a>(value: &'a toml::Value, out: &mut Vec<&'a str>) {
    match value {
        toml::Value::String(text) => out.push(text),
        toml::Value::Array(items) => items.iter().for_each(|item| collect_strings(item, out)),
        toml::Value::Table(table) => table.values().for_each(|item| collect_strings(item, out)),
        _ => {}
    }
}
