//! Files a node collects from the branches of a fan-out: the declarations, what a collection
//! records, and which nodes of a definition run inside a fan's branch.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::definition::{Definition, Target};

/// The most `files` entries one node declares.
pub const FILES_PER_NODE_MAX: usize = 8;
/// The most bytes of one file when its declaration sets no `max_bytes`.
pub const FILE_BYTES_DEFAULT: u64 = 262_144;
/// The most bytes any `max_bytes` may name.
pub const FILE_BYTES_MAX: u64 = 1_048_576;

const ON_BOUND_FAIL: &str = "fail";

/// One entry of a node's `files`, as written.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FileDecl {
    /// The name the file is known by; empty when not written as text.
    pub name: String,
    /// The path inside the branch's worktree; empty when not written as text.
    pub path: String,
    pub optional: bool,
    pub max_bytes: Option<u64>,
    /// The line the entry starts on.
    pub line: usize,
    /// The keys of the entry that the format does not know, in written order.
    pub unknown: Vec<String>,
}

impl FileDecl {
    /// The most bytes the file may hold: its `max_bytes`, else the default.
    pub fn limit(&self) -> u64 {
        self.max_bytes.unwrap_or(FILE_BYTES_DEFAULT)
    }
}

/// A file read from a branch's worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectedFile {
    pub name: String,
    pub path: String,
    pub bytes: u64,
    pub missing: bool,
    pub sha256: String,
    /// The content, when it is text.
    pub text: Option<String>,
}

/// A collected file as the run record keeps it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    pub name: String,
    pub path: String,
    pub bytes: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub missing: bool,
    pub sha256: String,
    /// The item index of the branch it came from; none for a file of a node that runs once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<u32>,
}

/// A collected file as the run's document lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocFile {
    pub branch: Option<u32>,
    pub round: u32,
    pub name: String,
    pub path: String,
    pub bytes: u64,
    #[serde(default)]
    pub missing: bool,
}

/// How a node relates to the fan it runs under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BranchRole {
    /// The node runs once per item of the fan `fan` (a node name), spread or not.
    Item { fan: String },
    /// The node runs once for the fan `fan`: a target of a list fan or a `beside` node.
    Once { fan: String },
}

/// The role of every node that runs inside a fan's branch. A node reached by two fans (or by
/// one fan in two roles) has none.
pub fn roles(definition: &Definition) -> BTreeMap<String, BranchRole> {
    let nodes = &definition.nodes;
    let position: BTreeMap<&str, usize> = nodes
        .iter()
        .enumerate()
        .map(|(at, node)| (node.name.as_str(), at))
        .collect();
    let is_join = |at: usize| nodes[at].join.is_some();

    // The nodes after `at` before a join: unbounded edges, nested fans left out.
    let region = |first: &str| -> BTreeSet<usize> {
        let mut region = BTreeSet::new();
        let Some(&first) = position.get(first) else {
            return region;
        };
        if is_join(first) {
            return region;
        }
        region.insert(first);
        let mut stack = vec![first];
        while let Some(at) = stack.pop() {
            let mut next: Vec<&str> = Vec::new();
            for route in &nodes[at].routes {
                let bounded = route.max_passes.is_some();
                if !bounded && let Some(Target::One(target)) = &route.to {
                    next.push(target);
                }
                if bounded
                    && let Some(on_bound) = &route.on_bound
                    && on_bound != ON_BOUND_FAIL
                {
                    next.push(on_bound);
                }
            }
            for target in next {
                if let Some(&to) = position.get(target)
                    && !is_join(to)
                    && region.insert(to)
                {
                    stack.push(to);
                }
            }
        }
        region
    };

    // For each node, the (fan node, route, once) triples that reach it: one per fan.
    let mut reached: BTreeMap<usize, BTreeSet<(&str, usize, bool)>> = BTreeMap::new();
    for source in nodes {
        for (number, route) in source.routes.iter().enumerate() {
            let mut add = |first: &str, once: bool| {
                for at in region(first) {
                    reached
                        .entry(at)
                        .or_default()
                        .insert((source.name.as_str(), number, once));
                }
            };
            if let Some(fan_out) = &route.fan_out {
                add(&fan_out.to, false);
                for side in &fan_out.beside {
                    add(side, true);
                }
            } else if let Some(Target::Many(targets)) = &route.to {
                for target in targets {
                    add(target, true);
                }
            }
        }
    }

    reached
        .into_iter()
        .filter_map(|(at, fans)| {
            let mut fans = fans.into_iter();
            let (fan, _, once) = fans.next()?;
            if fans.next().is_some() {
                return None;
            }
            let fan = fan.to_string();
            let role = if once {
                BranchRole::Once { fan }
            } else {
                BranchRole::Item { fan }
            };
            Some((nodes[at].name.clone(), role))
        })
        .collect()
}

/// A byte count for people: "N bytes" under 1 KiB, else KiB or MiB to one decimal.
pub fn size_text(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = KIB * 1024;
    if bytes < KIB {
        format!("{bytes} bytes")
    } else if bytes < MIB {
        format!("{:.1} KiB", bytes as f64 / KIB as f64)
    } else {
        format!("{:.1} MiB", bytes as f64 / MIB as f64)
    }
}
