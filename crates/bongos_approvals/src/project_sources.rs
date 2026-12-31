//! What approvals keep per project on this machine, outside the project's folder: the last
//! verify result and the verify dumps, which removing the project counts and then deletes.
//! Both are named after the project's file stem ([`crate::verify_view`]), so another project's
//! files are never matched.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Result;
use bongos_project_repo::{MachineRecordSource, ProjectHooks, remove_files};

use crate::approvals_dir;
use crate::verify_view::{file_stem, last_verify_path};

/// The name of the source.
pub const SOURCE_NAME: &str = "approvals";

/// The directory of the verify dumps below the data directory.
fn dumps_dir(data_dir: &Path) -> PathBuf {
    approvals_dir(data_dir).join("dumps")
}

/// Whether `stamp` has the shape `write_dump` gives: `YYYYMMDDTHHMMSSZ`.
fn is_stamp(stamp: &str) -> bool {
    let bytes = stamp.as_bytes();
    bytes.len() == 16
        && bytes[8] == b'T'
        && bytes[15] == b'Z'
        && bytes[..8].iter().all(u8::is_ascii_digit)
        && bytes[9..15].iter().all(u8::is_ascii_digit)
}

/// The existing dump files of `project_id`: exactly `<stem>-<stamp>.toml`.
fn dump_paths(data_dir: &Path, project_id: &str) -> Vec<PathBuf> {
    let stem = file_stem(project_id);
    let Ok(entries) = std::fs::read_dir(dumps_dir(data_dir)) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok())
        .filter(|entry| {
            let name = entry.file_name();
            name.to_str()
                .and_then(|name| name.strip_prefix(stem.as_str()))
                .and_then(|rest| rest.strip_prefix('-'))
                .and_then(|rest| rest.strip_suffix(".toml"))
                .is_some_and(is_stamp)
        })
        .map(|entry| entry.path())
        .collect();
    paths.sort();
    paths
}

/// The last verify result and the dumps of a project.
pub struct ApprovalRecords {
    data_dir: PathBuf,
}

impl ApprovalRecords {
    pub fn new(data_dir: PathBuf) -> Self {
        Self { data_dir }
    }

    fn last_verify(&self, project_id: &str) -> Option<PathBuf> {
        Some(last_verify_path(&self.data_dir, project_id)).filter(|path| path.is_file())
    }
}

impl MachineRecordSource for ApprovalRecords {
    fn name(&self) -> &str {
        SOURCE_NAME
    }

    fn count(&self, project_id: &str) -> Vec<(String, usize)> {
        vec![
            (
                "verify results".to_string(),
                usize::from(self.last_verify(project_id).is_some()),
            ),
            (
                "verify dumps".to_string(),
                dump_paths(&self.data_dir, project_id).len(),
            ),
        ]
    }

    fn paths(&self, project_id: &str) -> Vec<PathBuf> {
        self.last_verify(project_id)
            .into_iter()
            .chain(dump_paths(&self.data_dir, project_id))
            .collect()
    }

    fn forget(&self, project_id: &str) -> Result<()> {
        remove_files(&self.paths(project_id))
    }
}

/// Registers the approvals source over `data_dir` in `hooks`.
pub fn init(data_dir: &Path, hooks: &ProjectHooks) {
    hooks
        .machine_record_sources
        .push(Arc::new(ApprovalRecords::new(data_dir.to_path_buf())));
}
