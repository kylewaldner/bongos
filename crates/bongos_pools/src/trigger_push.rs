//! Push triggers: `on = { push = { repository = "<name>", branch = "<branch>" } }`.
//!
//! A push trigger's mark is the branch tip it last fired for. Each sweep ([`Triggers::sweep_pushes`])
//! asks the declared repository's remote for the tip, `git ls-remote <url> refs/heads/<branch>`
//! through [`SafeGit`] with the repository's token (set in the environment of that one command and
//! read by the credential helper, so it is in no file, URL or argument), and then:
//!
//! - The first tip a trigger sees is recorded without firing, so a new trigger never fires for
//!   what was pushed before it.
//! - A tip equal to the mark fires nothing; a new tip fires once, with the tip as `push.sha` in
//!   the firing's inputs (and push fields).
//! - A failed or unanswered `ls-remote`, or a branch the remote does not have, fires nothing and
//!   changes no mark. The mark is never cleared: it is the last tip fired for.
//! - Under local authority the claim of the firing writes the record's `last_tip` and the firing
//!   marker in one transaction, so a crash leaves both or neither, and a claim whose run never
//!   started is handed back with the tip it replaced. Two sweeps of one tip claim once: the
//!   second sees the first's `last_tip`.
//! - Under a remote authority the mark is the remote `trigger/<name>` record, swapped to the tip
//!   with this engine's pending claim of the firing before the claim here
//!   ([`crate::RemoteTriggerMarks::mark_tip`]): the engine whose swap wins fires, so two engines
//!   that sweep one tip fire once. The local record keeps the tip too. A claim here that is
//!   written (claimed, a duplicate of a firing written before) settles the pending claim; one
//!   that is refused, skipped (busy) or fails gives the tip back on the remote, and so does the
//!   hand-back of a claim whose run never started ([`crate::Triggers::settle_markers`]): the mark
//!   holds the tip before it again and the next sweep that sees the tip fires it, here or on
//!   another engine. A crash between the swap and the claim leaves the pending claim: this engine
//!   takes it over at its next sweep, another once the claim is stale (see
//!   [`crate::RemoteTriggerMarks`]).
//!
//! Everything here is off while `github_lanes.enabled` is off: a push trigger declared then is
//! parsed and validated, but never evaluated. The repository's url and token come from the host
//! ([`crate::TriggerHost::push_remote`]).

use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Result, bail};
use bongos_confine::safe_git::SafeGit;
use bongos_pools_model::{Action, On};
use bongos_project_repo::GithubLanesSettings;
use gpui::{App, AsyncApp, Task};
use settings::Settings as _;

use crate::remote_triggers::TipOutcome;
use crate::triggers::{
    FireOutcome, FireWith, Firing, TriggerRecord, Triggers, get_record, put_record,
};

/// The longest one `ls-remote` may take before the sweep gives up on it.
pub const LS_REMOTE_LIMIT: Duration = Duration::from_secs(60);

/// A secret environment variable one `ls-remote` gets: the repository's token under the name of
/// its secret. The value is never shown.
#[derive(Clone)]
pub struct PushToken {
    pub variable: String,
    pub value: OsString,
}

impl std::fmt::Debug for PushToken {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PushToken")
            .field("variable", &self.variable)
            .field("value", &"<redacted>")
            .finish()
    }
}

/// Where and how a push trigger asks for a branch tip.
#[derive(Clone, Debug)]
pub struct PushRemote {
    /// The declared url of the repository; it holds no credential.
    pub url: String,
    /// A git directory for the command (git reads none of it for `ls-remote`, but the command
    /// runs against one); it must lie outside every job root.
    pub git_dir: PathBuf,
    /// The repository's token, when its secret is set here.
    pub token: Option<PushToken>,
    /// The `credential.helper` that answers git with the token variable's value.
    pub credential_helper: Option<String>,
    /// Extra environment for the command (tests isolate git's configuration with it).
    pub envs: Vec<(OsString, OsString)>,
}

/// The tip of `branch` on `remote`: `Ok(None)` when the remote answers and has no such branch.
/// The error is why the remote could not be asked.
pub async fn ls_remote_tip(remote: &PushRemote, branch: &str) -> Result<Option<String>> {
    let mut git = SafeGit::without_work_tree(&remote.git_dir);
    for (key, value) in &remote.envs {
        git = git.env(key, value);
    }
    git = git.env("GIT_ASKPASS", "").config("core.askPass", "");
    if let Some(helper) = &remote.credential_helper {
        git = git
            .config("credential.helper", "")
            .config("credential.helper", helper);
    }
    if let Some(token) = &remote.token {
        git = git.token_variable(&token.variable, &token.value);
    }
    let reference = format!("refs/heads/{branch}");
    let mut command = git
        .command(&["ls-remote", "--", remote.url.as_str(), reference.as_str()])
        .await?;
    command
        .stdin(util::command::Stdio::null())
        .stdout(util::command::Stdio::piped())
        .stderr(util::command::Stdio::piped());
    let output = command.output().await?;
    if !output.status.success() {
        let mut stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        if let Some(token) = remote.token.as_ref().and_then(|token| token.value.to_str())
            && !token.is_empty()
        {
            stderr = stderr.replace(token, "<redacted>");
        }
        bail!("git ls-remote failed: {stderr}");
    }
    let listing = String::from_utf8_lossy(&output.stdout);
    // The pattern matches the tail of a name, so only the exact name counts.
    let tip = listing.lines().find_map(|line| {
        let (sha, name) = line.split_once('\t')?;
        (name.trim() == reference).then(|| sha.trim().to_string())
    });
    match tip {
        Some(sha) if is_object_name(&sha) => Ok(Some(sha)),
        Some(sha) => bail!("git ls-remote answered \"{sha}\", which is not an object name"),
        None => Ok(None),
    }
}

fn is_object_name(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// The key of a push firing in the history of its trigger.
fn firing_key(tip: &str) -> String {
    format!("push {tip}")
}

impl Triggers {
    /// Whether push triggers are evaluated here now: `github_lanes.enabled`, a sweeping role, and
    /// no drain.
    fn pushes_on(&self, cx: &App) -> bool {
        GithubLanesSettings::try_get(cx).is_some_and(|settings| settings.enabled)
            && self.hosted_role().sweeps_timers()
            && !self.is_drained()
    }

    /// Sweeps every push trigger once: asks its remote for the branch tip and fires once for a
    /// new one (see the module documentation). Resolves when every trigger is dealt with. With
    /// `github_lanes.enabled` off, nothing is read or asked.
    pub fn sweep_pushes(&self, cx: &mut App) -> Task<()> {
        if !self.pushes_on(cx) {
            return Task::ready(());
        }
        let mut pushes = Vec::new();
        let hosted_runner = self.hosted_trigger_runner();
        let scope = bongos_lanes::EngineScope::current(cx);
        for decl in self.decls().iter() {
            let On::Push { repository, branch } = &decl.on else {
                continue;
            };
            if matches!(decl.action, Action::Workflow { .. })
                && let Some(label) = hosted_runner.as_deref()
                && scope.runner.as_deref() != Some(label)
            {
                log::debug!(
                    "triggers: {}: {}: runs on hosted runner {label}, not swept here",
                    self.project(),
                    decl.name
                );
                continue;
            }
            match self.0.parts.host.push_remote(repository, cx) {
                Some(remote) => pushes.push((decl.name.clone(), branch.clone(), remote)),
                None => log::warn!(
                    "triggers: {}: {}: repository {repository} has no url here; not swept",
                    self.project(),
                    decl.name
                ),
            }
        }
        if pushes.is_empty() {
            return Task::ready(());
        }
        let triggers = self.clone();
        let async_cx = cx.to_async();
        let background = self.0.parts.background.clone();
        self.0.parts.foreground.spawn(async move {
            for (name, branch, remote) in pushes {
                let asking = background.spawn(async move { ls_remote_tip(&remote, &branch).await });
                let limit = background.timer(LS_REMOTE_LIMIT);
                let tip = match futures::future::select(asking, limit).await {
                    futures::future::Either::Left((tip, _)) => tip,
                    futures::future::Either::Right(_) => Err(anyhow::anyhow!(
                        "git ls-remote did not answer in {} seconds",
                        LS_REMOTE_LIMIT.as_secs()
                    )),
                };
                match tip {
                    Err(error) => log::warn!(
                        "triggers: {}: {name}: asking for the branch tip failed: {error:#}",
                        triggers.project()
                    ),
                    Ok(None) => log::debug!(
                        "triggers: {}: {name}: the remote has no such branch",
                        triggers.project()
                    ),
                    Ok(Some(tip)) => triggers.sweep_tip(&name, &tip, &async_cx).await,
                }
            }
        })
    }

    /// The part of a sweep of push trigger `name` that sees `tip` on the remote.
    pub(crate) async fn sweep_tip(&self, name: &str, tip: &str, async_cx: &AsyncApp) {
        let project = self.project().to_string();
        let Some(marks) = self.remote_marks() else {
            let record = match self.record(name) {
                Ok(record) => record.unwrap_or_default(),
                Err(error) => {
                    log::error!("triggers: {project}: reading {name}: {error:#}");
                    return;
                }
            };
            match record.last_tip.as_deref() {
                None => self.record_first_tip(name, tip),
                Some(last) if last == tip => {}
                Some(_) => {
                    async_cx.update(|cx| self.fire_push(name, tip, cx));
                }
            }
            return;
        };
        match marks.mark_tip(name, tip).await {
            Ok(TipOutcome::Won { .. }) => {
                let outcome = async_cx.update(|cx| self.fire_push(name, tip, cx));
                // A firing written here (now, or before: a duplicate) keeps the tip, and so does
                // a skip (the run before is still active): the claim dealt with the tip, here as
                // on the remote, so it fires on no engine later. Any other outcome wrote no
                // firing, so the tip goes back for the next sweep to fire.
                let kept = matches!(
                    outcome,
                    FireOutcome::Claimed { .. }
                        | FireOutcome::Duplicate
                        | FireOutcome::Skipped { .. }
                );
                let settled = if kept {
                    marks.settle_tip(name, tip).await
                } else {
                    marks.give_back_tip(name, tip).await
                };
                if let Err(error) = settled {
                    // The pending claim stays: this engine's next sweep takes it over.
                    log::warn!(
                        "triggers: {project}: {} the firing of {name} at tip {tip}: {error:#}",
                        if kept { "settling" } else { "giving back" }
                    );
                }
            }
            // This engine moved the mark to the tip and its claim was handed back here, but the
            // give-back did not reach the remote: it is given back now, for the next sweep.
            Ok(TipOutcome::Unchanged { by })
                if by == *marks.engine() && self.handed_back_here(name, tip) =>
            {
                if let Err(error) = marks.give_back_tip(name, tip).await {
                    log::warn!(
                        "triggers: {project}: giving back the firing of {name} at tip {tip}: \
                         {error:#}"
                    );
                }
            }
            // The remote holds the tip: this engine's record learns it without firing.
            Ok(TipOutcome::Recorded | TipOutcome::Unchanged { .. }) => {
                self.record_first_tip(name, tip)
            }
            Ok(TipOutcome::Claimed { by }) => log::debug!(
                "triggers: {project}: {name}: the firing of tip {tip} is claimed by {by}"
            ),
            Err(error) => log::warn!("triggers: {project}: marking {name} at tip {tip}: {error:#}"),
        }
    }

    /// Fires push trigger `name` for `tip` and logs a refusal or failure.
    fn fire_push(&self, name: &str, tip: &str, cx: &mut App) -> FireOutcome {
        let with = FireWith {
            tip: Some(tip.to_string()),
            ..FireWith::default()
        };
        let outcome = self.fire_with(
            name,
            Firing::Event {
                key: firing_key(tip),
            },
            with,
            cx,
        );
        if let FireOutcome::Refused { why } | FireOutcome::Failed { why } = &outcome {
            log::warn!(
                "triggers: {}: firing {name} at tip {tip}: {why}",
                self.project()
            );
        }
        outcome
    }

    /// Whether this engine's record of push trigger `name` neither holds `tip` nor a firing of
    /// it: a claim of `tip` written here was handed back.
    fn handed_back_here(&self, name: &str, tip: &str) -> bool {
        let key = firing_key(tip);
        self.record(name).ok().flatten().is_some_and(|record| {
            record.last_tip.as_deref() != Some(tip)
                && record.firing.is_none()
                && !record
                    .history
                    .iter()
                    .any(|entry| entry.key.as_deref() == Some(key.as_str()))
        })
    }

    /// Records `tip` as push trigger `name`'s mark when it has none, without firing.
    fn record_first_tip(&self, name: &str, tip: &str) {
        let Some(writer) = self.writer() else {
            return;
        };
        let written = writer.transact(|tx| {
            let mut record: TriggerRecord = get_record(tx, name)?.unwrap_or_default();
            if record.last_tip.is_some() {
                return Ok(());
            }
            record.last_tip = Some(tip.to_string());
            put_record(tx, name, &record)
        });
        if let Err(error) = written {
            log::error!(
                "triggers: {}: recording the first tip of {name}: {error:#}",
                self.project()
            );
        }
    }
}
