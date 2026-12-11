use std::fs::{self, File};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::answers::SetupAnswers;

/// The marker's file name inside the state directory.
pub const MARKER_FILE_NAME: &str = "first-run-setup.json";

const MARKER_VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MarkerState {
    /// Setup has not been finished; the setup screen shows on the next start.
    Pending,
    /// The answers were accepted and are being applied; a start that finds this resumes applying them.
    Applying,
    /// Setup is finished and never shows again.
    Done,
}

/// The first-run setup marker. Answers are carried only while the state is `Applying`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Marker {
    state: MarkerState,
    answers: Option<SetupAnswers>,
}

impl Marker {
    pub fn pending() -> Self {
        Self {
            state: MarkerState::Pending,
            answers: None,
        }
    }

    pub fn applying(answers: SetupAnswers) -> Self {
        Self {
            state: MarkerState::Applying,
            answers: Some(answers),
        }
    }

    pub fn done() -> Self {
        Self {
            state: MarkerState::Done,
            answers: None,
        }
    }

    pub fn state(&self) -> MarkerState {
        self.state
    }

    pub fn answers(&self) -> Option<&SetupAnswers> {
        self.answers.as_ref()
    }
}

/// What reading the marker found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MarkerRead {
    /// No marker file exists.
    Missing,
    Valid(Marker),
    /// A marker file exists but could not be read or understood (bad JSON, an unknown version,
    /// or any read error other than not-found). Treated as set up, so a damaged marker never
    /// shows the setup screen again.
    Unreadable,
}

#[derive(Serialize, Deserialize)]
struct MarkerFile {
    version: u32,
    state: MarkerState,
    answers: Option<SetupAnswers>,
}

pub fn marker_path(state_dir: &Path) -> PathBuf {
    state_dir.join(MARKER_FILE_NAME)
}

/// Reads `<state_dir>/first-run-setup.json`. Only the real file is read; a leftover temp file
/// from an interrupted write is never looked at.
pub fn read_marker(state_dir: &Path) -> MarkerRead {
    let bytes = match fs::read(marker_path(state_dir)) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return MarkerRead::Missing,
        Err(_) => return MarkerRead::Unreadable,
    };
    let Ok(file) = serde_json::from_slice::<MarkerFile>(&bytes) else {
        return MarkerRead::Unreadable;
    };
    if file.version != MARKER_VERSION {
        return MarkerRead::Unreadable;
    }
    let answers = match file.state {
        MarkerState::Applying => file.answers,
        MarkerState::Pending | MarkerState::Done => None,
    };
    MarkerRead::Valid(Marker {
        state: file.state,
        answers,
    })
}

/// Writes the marker to `<state_dir>/first-run-setup.json`, creating the directory if needed.
///
/// The content goes to a temp file first, which is then renamed over the marker. A rename within
/// one directory replaces the file in one step, so a crash or a failed write never leaves a
/// half-written marker: readers see either the earlier file whole or the new one whole.
///
/// The temp file is named `first-run-setup.json.<pid>.tmp` after this process, so two processes
/// writing at once never write into each other's temp file, and a temp file left behind by a
/// process that died is simply overwritten or ignored (`read_marker` never reads it).
///
/// On failure the error is returned and this process's temp file is removed when it was created.
pub fn write_marker(state_dir: &Path, marker: &Marker) -> io::Result<()> {
    let file = MarkerFile {
        version: MARKER_VERSION,
        state: marker.state,
        answers: match marker.state {
            MarkerState::Applying => marker.answers.clone(),
            MarkerState::Pending | MarkerState::Done => None,
        },
    };
    let mut bytes = serde_json::to_vec_pretty(&file).map_err(io::Error::other)?;
    bytes.push(b'\n');

    fs::create_dir_all(state_dir)?;
    let temp_path = state_dir.join(format!("{MARKER_FILE_NAME}.{}.tmp", std::process::id()));
    let mut temp_file = File::create(&temp_path)?;
    let result = temp_file
        .write_all(&bytes)
        .and_then(|()| temp_file.sync_all())
        .and_then(|()| fs::rename(&temp_path, marker_path(state_dir)));
    if result.is_err() {
        drop(temp_file);
        // Best effort: the write error is what the caller needs, and a temp file that survives
        // is ignored by readers and overwritten by this process's next write.
        fs::remove_file(&temp_path).ok();
    }
    result
}
