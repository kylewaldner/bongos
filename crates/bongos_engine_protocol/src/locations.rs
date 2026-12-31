//! Reading the per-machine record of where each project's parts live.

use std::path::{Path, PathBuf};

use serde::Deserialize;

/// The record's file name inside the per-machine state directory.
pub const LOCATIONS_FILE: &str = "project-repositories.toml";

/// One project of the record; the fields the command line needs.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct LocationEntry {
    pub id: String,
    pub folder: PathBuf,
    pub state: PathBuf,
}

#[derive(Deserialize)]
struct Record {
    #[serde(default, rename = "project")]
    projects: Vec<LocationEntry>,
}

/// The projects of the record at `path`; none when it does not exist.
pub fn read_entries(path: &Path) -> Result<Vec<LocationEntry>, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("reading {}: {error}", path.display())),
    };
    let record: Record =
        toml::from_str(&text).map_err(|error| format!("reading {}: {error}", path.display()))?;
    Ok(record.projects)
}
