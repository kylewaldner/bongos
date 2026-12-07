//! What the Review tab says about refreshing: the banners for the state of the GitHub CLI, for a
//! refresh that failed or found GitHub unreachable, and for a head that moved.
//!
//! The banners are made from plain values ([`BannerInputs`]) so their texts can be tested without
//! a window. The CLI banners carry the fix (`gh auth login`); a refresh that did not give a new
//! copy keeps the old one and the banner names the fetch that failed.

use std::time::SystemTime;

use bongos_review_model::github::FIX_OFFLINE;
use bongos_review_model::{GhError, GhStatus};

use crate::store::{HeadMoved, RefreshProblem};
use crate::strip::short_sha;

/// What a banner is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BannerKind {
    /// The GitHub CLI is missing or logged out.
    Cli,
    /// GitHub cannot be reached.
    Offline,
    /// A fetch of a refresh failed.
    Failed,
    /// The head of the pull request moved.
    HeadMoved,
}

/// One line under the top bar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Banner {
    pub kind: BannerKind,
    pub text: String,
}

/// What the banners are made from.
pub struct BannerInputs<'a> {
    pub status: Option<GhStatus>,
    pub problem: Option<&'a RefreshProblem>,
    /// When the copy shown was fetched, if there is one.
    pub as_of: Option<SystemTime>,
    pub head_moved: Option<&'a HeadMoved>,
    /// Whether the diff is not rebuilt yet because an editor is open.
    pub rebuild_waiting: bool,
}

/// `14:02 UTC`: the time of day of `time`.
pub fn time_of_day(time: SystemTime) -> String {
    let seconds = time
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|since| since.as_secs())
        .unwrap_or_default();
    let minutes = seconds % 86_400 / 60;
    format!("{:02}:{:02} UTC", minutes / 60, minutes % 60)
}

/// What the cache is worth saying: `as of 14:02 UTC`, or that nothing was fetched yet.
fn cache_text(as_of: Option<SystemTime>) -> String {
    match as_of {
        Some(time) => format!("as of {}", time_of_day(time)),
        None => "nothing fetched yet".to_string(),
    }
}

/// The banners to show, the most important first.
pub fn banners(inputs: &BannerInputs<'_>) -> Vec<Banner> {
    let mut banners = Vec::new();
    let cli_broken = matches!(
        inputs.status,
        Some(GhStatus::Missing | GhStatus::LoggedOut)
    );
    match inputs.status {
        Some(GhStatus::Missing) => banners.push(Banner {
            kind: BannerKind::Cli,
            text: format!("{}. Notes still save.", GhError::Missing),
        }),
        Some(GhStatus::LoggedOut) => banners.push(Banner {
            kind: BannerKind::Cli,
            text: format!("{}. Notes still save.", GhError::LoggedOut),
        }),
        _ => {}
    }
    let offline = inputs.status == Some(GhStatus::Offline)
        || inputs.problem == Some(&RefreshProblem::Offline);
    if offline && !cli_broken {
        banners.push(Banner {
            kind: BannerKind::Offline,
            text: format!(
                "{FIX_OFFLINE} ({}). Posting is off until GitHub is back.",
                cache_text(inputs.as_of)
            ),
        });
    }
    if let Some(RefreshProblem::Failed(error)) = inputs.problem
        && !cli_broken
        && !offline
    {
        banners.push(Banner {
            kind: BannerKind::Failed,
            text: format!(
                "The refresh failed, so this is the copy {}: {error}",
                cache_text(inputs.as_of)
            ),
        });
    }
    if let Some(moved) = inputs.head_moved {
        let files = moved.changed_files.len();
        let mut text = format!(
            "The head moved from {} to {}: {files} {} changed.",
            short_sha(&moved.old),
            short_sha(&moved.new),
            if files == 1 { "file" } else { "files" },
        );
        if inputs.rebuild_waiting {
            text.push_str(" The diff updates when you close the editor.");
        }
        banners.push(Banner {
            kind: BannerKind::HeadMoved,
            text,
        });
    }
    banners
}
