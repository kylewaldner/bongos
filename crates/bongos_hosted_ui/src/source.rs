//! What the three commands read, behind [`HostedSource`], and [`produce`], which picks what a
//! command shows: the refusal under local authority, else its buffer.

use bongos_hosted::github_words::AUTHORITY_REFUSAL;
use bongos_project_repo_model::authority::{Provenance, UnixSeconds};
use bongos_hosted_model::requirements::Requirement;

use crate::render::{
    REFUSAL_TITLE, REQUIREMENTS_TITLE, STATUS_TITLE, SYNC_TITLE, StatusData, SyncData,
    requirements_text, status_text, sync_text,
};

/// The three commands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Requirements,
    Status,
    Sync,
}

/// The requirements with where their presence comes from.
pub struct RequirementsData {
    pub list: Vec<Requirement>,
    pub provenance: Provenance,
}

/// What the commands read. Every method may block: a source is used off the main thread.
pub trait HostedSource {
    /// Whether the project's shared writes are made in its own transaction (local authority),
    /// where no hosted command acts.
    fn local_authority(&self) -> bool;
    fn requirements(&self) -> Result<RequirementsData, String>;
    fn status(&self) -> Result<StatusData, String>;
    fn sync(&self) -> Result<SyncData, String>;
}

/// A buffer to open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Buffer {
    pub title: String,
    pub text: String,
}

/// The buffer of `command`: the refusal first under local authority, else what the command reads
/// as of `now`; a read that fails shows its error.
pub fn produce(command: Command, source: &dyn HostedSource, now: UnixSeconds) -> Buffer {
    if source.local_authority() {
        return Buffer {
            title: REFUSAL_TITLE.to_string(),
            text: format!("{AUTHORITY_REFUSAL}\n"),
        };
    }
    let (title, read) = match command {
        Command::Requirements => (
            REQUIREMENTS_TITLE,
            source
                .requirements()
                .map(|data| requirements_text(&data.list, &data.provenance, now)),
        ),
        Command::Status => (
            STATUS_TITLE,
            source.status().map(|data| status_text(&data, now)),
        ),
        Command::Sync => (SYNC_TITLE, source.sync().map(|data| sync_text(&data, now))),
    };
    Buffer {
        title: title.to_string(),
        text: read.unwrap_or_else(|error| format!("{error}\n")),
    }
}
