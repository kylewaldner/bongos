//! Which files of the all-files diff start collapsed.
//!
//! A file starts as a one-line placeholder, loaded on request, when its changed lines or its blob
//! are large or when it is generated: its path matches `review.generated_patterns`, or git reports
//! `linguist-generated` for it. [`collapse_decision`] is a pure function of the file, the blob size
//! and the policy, so it is tested without a window.

use std::collections::HashSet;

use bongos_review_model::PrFile;
use globset::{Glob, GlobSet, GlobSetBuilder};

use crate::settings::ReviewSettings;

/// The numbers and patterns that decide what the all-files diff loads and what it collapses.
#[derive(Clone, Debug)]
pub struct CollapsePolicy {
    /// How many files, in list order, the all-files diff loads without being asked.
    pub eager_load_files: usize,
    /// A file with more added plus removed lines than this starts collapsed.
    pub collapse_changed_lines: u64,
    /// A file with a blob of more bytes than this starts collapsed.
    pub collapse_file_bytes: u64,
    by_name: GlobSet,
    by_path: GlobSet,
}

impl Default for CollapsePolicy {
    fn default() -> Self {
        Self::new(40, 1500, 1_048_576, &[])
    }
}

impl CollapsePolicy {
    /// A policy. A pattern with a `/` matches the whole path, any other one the file name.
    pub fn new(
        eager_load_files: usize,
        collapse_changed_lines: u64,
        collapse_file_bytes: u64,
        generated_patterns: &[String],
    ) -> Self {
        let mut by_name = GlobSetBuilder::new();
        let mut by_path = GlobSetBuilder::new();
        for pattern in generated_patterns {
            match Glob::new(pattern) {
                Ok(glob) if pattern.contains('/') => {
                    by_path.add(glob);
                }
                Ok(glob) => {
                    by_name.add(glob);
                }
                Err(error) => {
                    log::warn!("review.generated_patterns: bad pattern {pattern}: {error}")
                }
            }
        }
        Self {
            eager_load_files,
            collapse_changed_lines,
            collapse_file_bytes,
            by_name: by_name.build().unwrap_or_else(|_| GlobSet::empty()),
            by_path: by_path.build().unwrap_or_else(|_| GlobSet::empty()),
        }
    }

    pub fn from_settings(settings: &ReviewSettings) -> Self {
        Self::new(
            settings.eager_load_files as usize,
            u64::from(settings.collapse_changed_lines),
            settings.collapse_file_bytes,
            &settings.generated_patterns,
        )
    }

    /// Whether `path` matches one of the generated patterns.
    pub fn is_generated_path(&self, path: &str) -> bool {
        let name = path.rsplit('/').next().unwrap_or(path);
        self.by_name.is_match(name) || self.by_path.is_match(path)
    }
}

/// Why a file starts collapsed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CollapseReason {
    /// A generated file.
    Generated,
    /// More changed lines than `review.collapse_changed_lines`.
    Lines(u64),
    /// A blob of more bytes than `review.collapse_file_bytes`.
    Bytes(u64),
}

impl CollapseReason {
    /// The text of the placeholder line.
    pub fn text(self) -> String {
        match self {
            Self::Generated => "generated file, RET loads it".to_string(),
            Self::Lines(lines) => format!("{} lines changed, RET loads it", group_digits(lines)),
            Self::Bytes(bytes) => format!("{} bytes, RET loads it", group_digits(bytes)),
        }
    }
}

/// The placeholder line of a file that was not loaded yet.
pub const NOT_LOADED_TEXT: &str = "not loaded yet, RET loads it";

/// Whether `file` starts collapsed. `blob_bytes` is the larger of its two blobs, when they were
/// read; `generated_attr` is whether git reports `linguist-generated` for it. A binary file is
/// never collapsed: it shows `(binary file)`.
pub fn collapse_decision(
    file: &PrFile,
    blob_bytes: Option<u64>,
    generated_attr: bool,
    policy: &CollapsePolicy,
) -> Option<CollapseReason> {
    if file.binary {
        return None;
    }
    if generated_attr || policy.is_generated_path(&file.path) {
        return Some(CollapseReason::Generated);
    }
    let changed = file.added + file.removed;
    if changed > policy.collapse_changed_lines {
        return Some(CollapseReason::Lines(changed));
    }
    match blob_bytes {
        Some(bytes) if bytes > policy.collapse_file_bytes => Some(CollapseReason::Bytes(bytes)),
        _ => None,
    }
}

/// The paths of `files` that start collapsed before any blob is read.
pub fn collapsed_up_front(
    files: &[PrFile],
    generated_attr: &HashSet<String>,
    policy: &CollapsePolicy,
) -> Vec<(String, CollapseReason)> {
    files
        .iter()
        .filter_map(|file| {
            collapse_decision(file, None, generated_attr.contains(&file.path), policy)
                .map(|reason| (file.path.clone(), reason))
        })
        .collect()
}

/// `1920` as `1,920`.
pub fn group_digits(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}
