//! Files a node collects from the branches of a fan-out: the declarations, what a collection
//! records, and which nodes of a definition run inside a fan's branch.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::Digest;

use crate::definition::{Definition, Target};
use crate::record::{NodeKey, RunState};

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

/// The files a node landed that the run reads now: the round and the entries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LatestFiles {
    pub round: u32,
    /// In branch order (none first), each branch's in declared order.
    pub files: Vec<FileEntry>,
}

/// The landed files of each node, by node, built from the `FilesLanded` of `state`: only those of
/// each key's last successful finish count (a later try that landed none leaves the key none),
/// and of a node only its highest round. A file landed twice for one branch is listed once, as
/// it landed last.
pub fn latest(state: &RunState) -> BTreeMap<String, LatestFiles> {
    let mut succeeded: BTreeMap<&NodeKey, u32> = BTreeMap::new();
    for finished in &state.finished {
        if finished.succeeded() {
            succeeded.insert(&finished.key, finished.try_number);
        }
    }
    let mut by_node: BTreeMap<String, LatestFiles> = BTreeMap::new();
    for landed in &state.files_landed {
        if succeeded.get(&landed.key) != Some(&landed.try_number) {
            continue;
        }
        let entry = by_node
            .entry(landed.key.node.clone())
            .or_insert_with(|| LatestFiles {
                round: landed.round,
                files: Vec::new(),
            });
        if landed.round < entry.round {
            continue;
        }
        if landed.round > entry.round {
            *entry = LatestFiles {
                round: landed.round,
                files: Vec::new(),
            };
        }
        for file in &landed.files {
            match entry
                .files
                .iter_mut()
                .find(|held| held.branch == file.branch && held.name == file.name)
            {
                Some(held) => *held = file.clone(),
                None => entry.files.push(file.clone()),
            }
        }
    }
    for entry in by_node.values_mut() {
        entry.files.sort_by_key(|file| file.branch);
    }
    by_node
}

/// Whether any node of `definition` declares `files`: only then does a run land any, which
/// checking allows only with `workflows.branch_files` on.
pub fn declares_files(definition: &Definition) -> bool {
    definition.nodes.iter().any(|node| !node.files.is_empty())
}

/// Where `file` of `node` landed under the attempt's files folder `files_dir`:
/// `<node>/<name>`, or `<node>/<branch>/<name>` for a file of a branch.
pub fn landed_path(files_dir: &Path, node: &str, file: &FileEntry) -> PathBuf {
    let folder = files_dir.join(node);
    match file.branch {
        Some(branch) => folder.join(branch.to_string()).join(&file.name),
        None => folder.join(&file.name),
    }
}

/// The document's `files`: [`latest`] with each entry's absolute path under `files_dir`.
pub fn doc_files(state: &RunState, files_dir: &Path) -> BTreeMap<String, Vec<DocFile>> {
    latest(state)
        .into_iter()
        .map(|(node, latest)| {
            let files = latest
                .files
                .iter()
                .map(|file| DocFile {
                    branch: file.branch,
                    round: latest.round,
                    name: file.name.clone(),
                    path: landed_path(files_dir, &node, file)
                        .to_string_lossy()
                        .into_owned(),
                    bytes: file.bytes,
                    missing: file.missing,
                })
                .collect();
            (node, files)
        })
        .collect()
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

/// A file failure's text for a node: the node's name, then what went wrong.
pub fn failure_text(node: &str, detail: &str) -> String {
    format!("{node}: {detail}")
}

/// The lowercase hex SHA-256 of `content`.
pub fn sha256_text(content: &[u8]) -> String {
    sha2::Sha256::digest(content)
        .iter()
        .map(|byte| format!("{byte:02x}"))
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
