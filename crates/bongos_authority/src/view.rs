//! The text of `project: authority` and `project: refresh from remote`, and what the first
//! needs of a forged flip ([`crate::flip`]) put in front of a person.
//!
//! Everything is built from a [`ViewSystem`], so a fake stands in for an opened system in tests:
//! [`collect`] reads the facts once, [`render`] and [`refresh_text`] are pure, [`confirm_flip`]
//! is what the confirm button runs, and [`post_needs_you`] hands the "needs you" item of a
//! stopped flip to an [`AttentionSink`].

use std::sync::Arc;

use anyhow::Result;
use bongos_project_repo::{Adoption, AuthoritySystem, RefreshReport};
use bongos_project_repo_model::PersonAtKeyboard;
use bongos_project_repo_model::authority::UnixSeconds;
pub use bongos_project_repo_model::authority::age_ago as age;
use bongos_workflow_model::Attention;
use futures::future::BoxFuture;

use crate::flip::{CONFIRM_NEEDS_A_PERSON, FlipNeedsYou};
use crate::github::GithubAuthority;

/// The name of the system that keeps the state on this machine.
pub const LOCAL: &str = "local";

/// The sentence the refresh report says under the local authority.
pub const NOTHING_TO_REFRESH: &str = "nothing to refresh under local authority";

/// What the first check for a forged flip found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FlipState {
    /// The first check has not decided yet; writes wait for it.
    Pending,
    /// No flip stops writes.
    Clear,
    /// A flip of the authority nobody confirmed stops writes.
    Stopped(FlipNeedsYou),
}

/// An engine with a ledger on the remote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EngineRow {
    pub engine: String,
    /// When its ledger was last written, `None` when that cannot be read.
    pub last_write: Option<UnixSeconds>,
}

/// What the views need from an opened authority system.
pub trait ViewSystem: Send + Sync {
    /// The system's name, `local` or `github`.
    fn system(&self) -> String;
    fn handoff(&self) -> u64;
    fn remote(&self) -> Option<String>;
    /// The system's one sentence about where the state lives.
    fn sentence(&self) -> String;
    fn flip(&self) -> FlipState;
    /// The engines with ledger refs; an error says why they cannot be listed.
    fn engines(&self) -> BoxFuture<'static, Result<Vec<EngineRow>, String>>;
    fn refresh(&self) -> BoxFuture<'static, Result<RefreshReport, String>>;
    /// Confirms the flip at `commit`, for a person at a window.
    fn confirm_flip(
        &self,
        person: PersonAtKeyboard,
        commit: String,
    ) -> BoxFuture<'static, Result<Adoption>>;
}

/// An opened [`AuthoritySystem`] seen through [`ViewSystem`].
pub struct OpenedView(pub Arc<dyn AuthoritySystem>);

impl OpenedView {
    fn github(&self) -> Option<&GithubAuthority> {
        self.0.as_any()?.downcast_ref::<GithubAuthority>()
    }
}

impl ViewSystem for OpenedView {
    fn system(&self) -> String {
        self.0.record().system.clone()
    }

    fn handoff(&self) -> u64 {
        self.0.record().handoff
    }

    fn remote(&self) -> Option<String> {
        self.0.record().remote.clone()
    }

    fn sentence(&self) -> String {
        self.0.sentence()
    }

    fn flip(&self) -> FlipState {
        let Some(github) = self.github() else {
            return FlipState::Clear;
        };
        match github.flips().needs_you() {
            Some(item) => FlipState::Stopped(item),
            None if github.flips().check_pending() => FlipState::Pending,
            None => FlipState::Clear,
        }
    }

    fn engines(&self) -> BoxFuture<'static, Result<Vec<EngineRow>, String>> {
        let Some(github) = self.github() else {
            return Box::pin(std::future::ready(Ok(Vec::new())));
        };
        let listed = github.store().ledger_writes();
        Box::pin(async move {
            let writes = listed.await.map_err(|error| error.to_string())?;
            Ok(writes
                .into_iter()
                .map(|(engine, last_write)| EngineRow {
                    engine: engine.to_string(),
                    last_write,
                })
                .collect())
        })
    }

    fn refresh(&self) -> BoxFuture<'static, Result<RefreshReport, String>> {
        let refreshed = self.0.refresh();
        Box::pin(async move { refreshed.await.map_err(|error| format!("{error:#}")) })
    }

    fn confirm_flip(
        &self,
        person: PersonAtKeyboard,
        commit: String,
    ) -> BoxFuture<'static, Result<Adoption>> {
        if person.is_refused() {
            return Box::pin(std::future::ready(Err(anyhow::anyhow!(
                CONFIRM_NEEDS_A_PERSON
            ))));
        }
        let Some(github) = self.github() else {
            return Box::pin(std::future::ready(Err(anyhow::anyhow!(
                "this project's authority has no flip to confirm"
            ))));
        };
        let flips = github.flips().clone();
        Box::pin(async move { flips.confirm_flip(person, &commit).await })
    }
}

/// Everything the authority view shows, read once.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Facts {
    pub system: String,
    pub handoff: u64,
    pub remote: Option<String>,
    pub sentence: String,
    pub engines: Result<Vec<EngineRow>, String>,
    pub flip: FlipState,
}

/// Reads the facts of `system`.
pub async fn collect(system: &dyn ViewSystem) -> Facts {
    let engines = system.engines();
    Facts {
        system: system.system(),
        handoff: system.handoff(),
        remote: system.remote(),
        sentence: system.sentence(),
        engines: engines.await,
        flip: system.flip(),
    }
}

/// The confirm button of a stopped flip.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfirmButton {
    /// The main commit the button confirms.
    pub commit: String,
    pub label: String,
}

/// The rows of the authority view and its button.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthorityRows {
    pub rows: Vec<String>,
    pub confirm: Option<ConfirmButton>,
}

impl AuthorityRows {
    /// The rows as the text of the view; a button shows as a `[label]` line.
    pub fn text(&self) -> String {
        let mut lines = self.rows.clone();
        if let Some(button) = &self.confirm {
            lines.push(format!("[{}]", button.label));
        }
        let mut text = lines.join("\n");
        text.push('\n');
        text
    }
}

/// The rows of `project: authority` at `now`.
pub fn render(facts: &Facts, now: UnixSeconds) -> AuthorityRows {
    let mut rows = vec![
        format!("System: {}", facts.system),
        format!("Handoff: {}", facts.handoff),
        format!("Remote: {}", facts.remote.as_deref().unwrap_or("(none)")),
    ];
    match &facts.engines {
        Ok(engines) if engines.is_empty() => rows.push("Engines: (none)".to_string()),
        Ok(engines) => {
            rows.push("Engines:".to_string());
            for engine in engines {
                let written = match engine.last_write {
                    Some(at) => format!("last wrote {}", age(now, at)),
                    None => "last write unknown".to_string(),
                };
                rows.push(format!("  {}: {written}", engine.engine));
            }
        }
        Err(why) => rows.push(format!("Engines: cannot be listed ({why})")),
    }
    rows.push(facts.sentence.clone());
    let mut confirm = None;
    match &facts.flip {
        FlipState::Pending => {
            rows.push("Checking the remote main for a change of authority...".to_string());
        }
        FlipState::Clear => {}
        FlipState::Stopped(item) => {
            rows.push(format!("Writes are stopped: {}", item.message));
            rows.push(format!("To go on: {}", item.action));
            confirm = Some(ConfirmButton {
                commit: item.commit.clone(),
                label: format!(
                    "Confirm the handoff of main commit {}",
                    item.commit.get(..7).unwrap_or(&item.commit)
                ),
            });
        }
    }
    AuthorityRows { rows, confirm }
}

/// What `project: refresh from remote` says after `outcome`, under `system`.
pub fn refresh_text(system: &str, outcome: &Result<RefreshReport, String>) -> String {
    if system == LOCAL {
        return NOTHING_TO_REFRESH.to_string();
    }
    match outcome {
        Err(why) => format!("Refresh from remote failed: {why}"),
        Ok(report) if report.changed.is_empty() => {
            "Refreshed from the remote: nothing changed".to_string()
        }
        Ok(report) => {
            let names: Vec<String> = report.changed.iter().map(|key| key.ref_name()).collect();
            format!(
                "Refreshed from the remote: {} changed ({})",
                names.len(),
                names.join(", ")
            )
        }
    }
}

/// What the confirm button runs: confirms the flip at `button`'s commit through `system`. A
/// marker refused because an attached agent drives the window (or agent input runs) is refused
/// with [`CONFIRM_NEEDS_A_PERSON`] before `system` is asked, so nothing is recorded.
pub async fn confirm_flip(
    system: &dyn ViewSystem,
    person: PersonAtKeyboard,
    button: &ConfirmButton,
) -> Result<Adoption> {
    if person.is_refused() {
        anyhow::bail!(CONFIRM_NEEDS_A_PERSON);
    }
    system.confirm_flip(person, button.commit.clone()).await
}

/// The attention item of a stopped flip.
pub fn flip_attention(item: &FlipNeedsYou) -> Attention {
    Attention::WaitingOnYou(format!(
        "Waiting on you: project {}: {}; {}",
        item.project_id, item.message, item.action
    ))
}

/// Where attention items go.
pub trait AttentionSink {
    fn post(&self, project_id: &str, attention: Attention);
}

/// Posts the "needs you" item of `system`'s stopped flip, if it has one; true when it posted.
pub fn post_needs_you(system: &dyn ViewSystem, project_id: &str, sink: &dyn AttentionSink) -> bool {
    match system.flip() {
        FlipState::Stopped(item) => {
            sink.post(project_id, flip_attention(&item));
            true
        }
        FlipState::Pending | FlipState::Clear => false,
    }
}
