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
//!   before the firing starts ([`crate::RemoteTriggerMarks::fire_tip`]): the engine whose swap
//!   wins fires, so two engines that sweep one tip fire once. The local record keeps the tip too.
//!
//! Everything here is off while `github_lanes.enabled` is off: a push trigger declared then is
//! parsed and validated, but never evaluated. The repository's url and token come from the host
//! ([`crate::TriggerHost::push_remote`]).

use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Result, bail};
use bongos_confine::safe_git::SafeGit;
use bongos_pools_model::On;
use bongos_project_repo::GithubLanesSettings;
use gpui::{App, AsyncApp, Task};
use settings::Settings as _;

use crate::remote_triggers::RemoteTip;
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
            && self.hosted_role().sweeps_triggers()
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
        for decl in self.decls().iter() {
            let On::Push { repository, branch } = &decl.on else {
                continue;
            };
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
                Some(_) => async_cx.update(|cx| self.fire_push(name, tip, cx)),
            }
            return;
        };
        let fired = marks
            .fire_tip(name, tip, || async {
                async_cx.update(|cx| self.fire_push(name, tip, cx))
            })
            .await;
        match fired {
            Ok(RemoteTip::Fired(())) => {}
            // The remote holds the tip: this engine's record learns it without firing.
            Ok(RemoteTip::Recorded | RemoteTip::Unchanged { .. }) => {
                self.record_first_tip(name, tip)
            }
            Err(error) => log::warn!("triggers: {project}: marking {name} at tip {tip}: {error:#}"),
        }
    }

    /// Fires push trigger `name` for `tip` and logs a refusal or failure.
    fn fire_push(&self, name: &str, tip: &str, cx: &mut App) {
        let with = FireWith {
            tip: Some(tip.to_string()),
            ..FireWith::default()
        };
        match self.fire_with(
            name,
            Firing::Event {
                key: firing_key(tip),
            },
            with,
            cx,
        ) {
            FireOutcome::Refused { why } | FireOutcome::Failed { why } => log::warn!(
                "triggers: {}: firing {name} at tip {tip}: {why}",
                self.project()
            ),
            _ => {}
        }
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
