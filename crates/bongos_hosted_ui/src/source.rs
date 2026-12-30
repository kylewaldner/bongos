//! What the three commands read, behind [`HostedSource`], and [`produce`], which picks what a
//! command shows: the refusal under local authority, else its buffer.

use bongos_hosted::github_words::AUTHORITY_REFUSAL;
use bongos_hosted_model::requirements::Requirement;
use bongos_lanes::github_host::HostedView;
use bongos_project_repo_model::authority::{Provenance, UnixSeconds};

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
    /// The token section, filled only while `workflows.scoped_tokens` is on.
    pub token_section: Option<String>,
}

/// What the commands read. Every method may block: a source is used off the main thread.
pub trait HostedSource {
    /// Whether the project's shared writes are made in its own transaction (local authority),
    /// where no hosted command acts.
    fn local_authority(&self) -> bool;
    fn requirements(&self) -> Result<RequirementsData, String>;
    fn status(&self) -> Result<StatusData, String>;
    fn sync(&self) -> Result<SyncData, String>;
    /// A fresh remote read of what the Lanes view, the dry run, the worked-on marks and the Runs
    /// panel show of the hosted lanes.
    fn hosted_view(&self) -> Result<HostedView, String> {
        Err("this source reads no hosted view".to_string())
    }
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
    produce_buffer(command, source, now, source.local_authority())
}

/// [`produce`], and for `status` and `sync` under a remote authority the hosted view read fresh
/// after the command's own read (a sync refreshes the shared state first), for the caller to
/// publish: the desktop has no dispatcher pass to fill it. A view that cannot be read is `Err`.
pub fn produce_with_view(
    command: Command,
    source: &dyn HostedSource,
    now: UnixSeconds,
) -> (Buffer, Option<Result<HostedView, String>>) {
    let local = source.local_authority();
    let buffer = produce_buffer(command, source, now, local);
    let reads_view = !local && matches!(command, Command::Status | Command::Sync);
    (buffer, reads_view.then(|| source.hosted_view()))
}

fn produce_buffer(
    command: Command,
    source: &dyn HostedSource,
    now: UnixSeconds,
    local: bool,
) -> Buffer {
    if local {
        return Buffer {
            title: REFUSAL_TITLE.to_string(),
            text: format!("{AUTHORITY_REFUSAL}\n"),
        };
    }
    let (title, read) = match command {
        Command::Requirements => (
            REQUIREMENTS_TITLE,
            source.requirements().map(|data| {
                let mut text = requirements_text(&data.list, &data.provenance, now);
                if let Some(section) = &data.token_section {
                    text.push_str(section);
                }
                text
            }),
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
