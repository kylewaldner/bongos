//! The text of a rebalance ([`report`]): what the proposal changes and why, and the graph's
//! numbers before and after.

use std::fmt::Write as _;

use super::analyze::{Analysis, Conflict, Numbers};
use super::proposal::{Proposal, SplitPart};

/// The report of a rebalance that turned `before` into `after` with `proposal`: each edge, tag,
/// size and split with its reason, the lane rules, how many lanes can be busy at once (uncapped,
/// and capped by the table's lanes), the critical path in jobs and the top tags. Pure.
pub fn report(before: &Analysis, after: &Analysis, proposal: &Proposal) -> String {
    let mut out = String::new();
    let mut section = |title: &str, lines: Vec<String>| {
        if lines.is_empty() {
            return;
        }
        let _ = writeln!(out, "{title}:");
        for line in lines {
            let _ = writeln!(out, "- {line}");
        }
    };
    section(
        "Edges",
        proposal
            .edges
            .iter()
            .map(|edge| {
                let verb = if edge.add { "add" } else { "remove" };
                format!(
                    "{verb} {} edge from {} to {}: {}",
                    edge.kind.as_str(),
                    edge.from,
                    edge.to,
                    edge.reason
                )
            })
            .collect(),
    );
    section(
        "Tags",
        proposal
            .areas
            .iter()
            .map(|entry| {
                let areas = if entry.areas.is_empty() {
                    "no areas".to_string()
                } else {
                    entry
                        .areas
                        .iter()
                        .map(|tag| format!("`{tag}`"))
                        .collect::<Vec<_>>()
                        .join(", ")
                };
                format!("{} gets {areas}: {}", entry.task, entry.reason)
            })
            .collect(),
    );
    section(
        "Sizes",
        proposal
            .sizes
            .iter()
            .map(|entry| {
                format!(
                    "{} gets size {}: {}",
                    entry.task,
                    plural(entry.size, "job"),
                    entry.reason
                )
            })
            .collect(),
    );
    section(
        "Splits",
        proposal
            .splits
            .iter()
            .map(|split| {
                let parts: Vec<String> = split
                    .parts
                    .iter()
                    .map(|part| match part {
                        SplitPart::Todos(part) => part.todos.join(", "),
                        SplitPart::Children(part) => part.children.join(", "),
                    })
                    .map(|items| format!("[{items}]"))
                    .collect();
                format!(
                    "{} into {}: {}: {}",
                    split.task,
                    plural(count(parts.len()), "part"),
                    parts.join(" "),
                    split.reason
                )
            })
            .collect(),
    );
    if let Some(rules) = &proposal.lane_rules {
        section(
            "Lane rules",
            vec![format!(
                "{} and {}: {}",
                plural(count(rules.pins.len()), "pin"),
                plural(count(rules.exempt.len()), "exemption"),
                rules.reason
            )],
        );
    }
    section(
        "Dependencies against the planned order",
        after
            .conflicts
            .iter()
            .filter_map(|conflict| match conflict {
                Conflict::DependencyBehindArea {
                    from,
                    to,
                    tag,
                    mention,
                } => Some(if *mention {
                    format!(
                        "{from} names {to}, which comes later and shares area `{tag}` (mention)"
                    )
                } else {
                    format!("{from} depends on {to}, which comes later and shares area `{tag}`")
                }),
                _ => None,
            })
            .collect(),
    );
    section("Before", numbers(&before.numbers));
    section("After", numbers(&after.numbers));
    out
}

fn numbers(numbers: &Numbers) -> Vec<String> {
    let busy = if numbers.parallel == 1 {
        "1 lane can be busy at once".to_string()
    } else {
        format!("{} lanes can be busy at once", numbers.parallel)
    };
    let mut lines = vec![
        format!(
            "{busy} ({} with the table's {})",
            numbers.parallel_capped(),
            plural(numbers.lanes, "lane")
        ),
        format!("critical path: {}", plural(numbers.critical_path, "job")),
        format!(
            "{} ready of {}",
            numbers.ready,
            plural(numbers.tasks, "task")
        ),
    ];
    lines.extend(numbers.top_tags.iter().map(|tag| {
        format!(
            "area `{}` holds {} of {} tasks",
            tag.tag, tag.tasks, numbers.tasks
        )
    }));
    lines
}

fn plural(n: u32, noun: &str) -> String {
    if n == 1 {
        format!("1 {noun}")
    } else {
        format!("{n} {noun}s")
    }
}

fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}
