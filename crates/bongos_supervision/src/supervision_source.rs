//! What the supervision view and its commands read of a project and what they send to its
//! writer ([`SupervisionSource`]), and the source over an open project repository
//! ([`StoreSupervision`]).
//!
//! The rows are read from the project's state, so a window that is a client of an engine host
//! shows them before any event arrives. Nothing here writes state: the commands go to the
//! writer through `EngineAccess::extension` (which runs the handler in this process when this
//! window is the writer), and a definition edit is written into a working copy the person lands.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow};
use bongos_engine_host::EngineAccesses;
use bongos_lanes::{LanesStatus, status_from_read};
use bongos_lanes_model::LaneState;
use bongos_project_repo::{ProjectRepo, StateEvent, ValueSource};
use bongos_project_repo_model::layout::DEFINITIONS_DIR;
use bongos_supervision_model::bounds::{HealBounds, HealLimits, ProjectHeal};
use bongos_supervision_model::compat::DECLARATION_FILE;
use bongos_supervision_model::heal::HealLogRow;
use bongos_supervision_model::snapshot::{Snapshot, Timestamp};
use bongos_unattended::UnattendedRuns;
use bongos_unattended::decisions::read_all;
use bongos_unattended::waiting::{pending_first, waiting_in};
use bongos_unattended_model::decisions::DecisionStatus;
use bongos_unattended_model::waiting::{GROUP_ENVIRONMENT, WaitingKind, WaitingRow};
use bongos_work::OpenProjectRepos;
use bongos_work_model::Author;
use bongos_work_model::commands::Context as WorkContext;
use futures::channel::mpsc;
use gpui::{App, AppContext as _, Task};
use serde_json::Value;
use settings::Settings as _;

use crate::SupervisionSettings;
use crate::declaration_edit::{FileEdit, write_into_copy};
use crate::heal::hand_off::{self, HandOffInput, OpenDecision};
use crate::heal::heal_command_engine::{HealCommand, SUPERVISION_COMMAND_NAMESPACE};
use crate::roll::roll_coordinator::roll_message;
use crate::roll::roll_rollout::Agreement;
use crate::sections::{DeclaredWatcher, LaneCounts, SectionsInput, SupervisionSections};
use crate::supervision_rows::SupervisionRows;
use crate::watch::watcher_folder::{
    WATCHERS_FOLDER, check_declaration, declaration_name, describe,
};

/// What the view reads and what its keys send.
pub trait SupervisionSource {
    /// The project the view shows.
    fn project(&self) -> String;
    /// The project's state folder, where `notices.md` and the hand-offs live.
    fn state_dir(&self) -> Option<PathBuf>;
    /// What the sections are built from, as of `now`.
    fn input(&self, now: Timestamp, cx: &App) -> Result<SectionsInput>;
    /// The decisions waiting for a person.
    fn decisions(&self, cx: &App) -> Result<Vec<OpenDecision>>;
    /// A file of the definitions at master's verified commit (`supervision/compatibility.toml`);
    /// `None` when there is none.
    fn definition_text(&self, relative: &str) -> Option<String>;
    /// The text of the change `commit` (`git show`).
    fn change_text(&self, commit: &str) -> Result<String>;
    /// The diff of the change a heal log row records: the commit when it landed, else the diff of
    /// its working copy's branch.
    fn heal_diff(&self, row: &HealLogRow) -> String;
    /// Sends `command` to the writer (or runs it here, in the writer); what it answered.
    fn send(&self, command: &HealCommand, cx: &mut App) -> Task<Result<Value>>;
    /// Agrees, as the person of `ctx`, to every ask to stop every lane first.
    fn agree(&self, ctx: WorkContext, cx: &mut App) -> Task<Result<String>>;
    /// Writes `edit` into a new working copy called `name`; the path of the file written.
    fn write_edit(
        &self,
        edit: FileEdit,
        name: String,
        author: Author,
        cx: &mut App,
    ) -> Task<Result<PathBuf>>;
    /// The watch snapshot the writer last wrote, which a `stuck-holder` row is looked up in; `None`
    /// when there is none.
    fn watch_snapshot(&self) -> Option<Snapshot> {
        None
    }
    /// The project's `[heal]` tables (its layer over the app settings); empty when it has none.
    fn project_heal(&self) -> bongos_supervision_model::bounds::ProjectHeal {
        Default::default()
    }
    /// A stream that yields whenever the project's state changed, so the view reads again.
    fn changes(&self) -> Option<mpsc::UnboundedReceiver<StateEvent>> {
        None
    }
}

/// How many lanes are in each state. A waiting lane is on a person when it asks one or its wait
/// row is in "Waiting on you", on the environment when its wait row is in "Waiting on
/// environment"; a lane that waits on other work is not counted.
pub fn lane_counts(status: &LanesStatus, waits: &[WaitingRow]) -> LaneCounts {
    let mut counts = LaneCounts::default();
    for lane in &status.lanes {
        match lane.state {
            LaneState::Running => counts.running += 1,
            LaneState::Stopped | LaneState::Halted | LaneState::Paused => counts.stopped += 1,
            LaneState::Waiting => {
                let wait = waits.iter().find(|row| {
                    row.kind == WaitingKind::Lane
                        && row.run.strip_prefix("lane:") == Some(lane.id.to_string().as_str())
                });
                if lane.asked.is_some() || wait.is_some_and(WaitingRow::needs_you) {
                    counts.waiting_on_you += 1;
                } else if wait.is_some_and(|row| row.in_group(GROUP_ENVIRONMENT)) {
                    counts.waiting_on_environment += 1;
                }
            }
            LaneState::Idle => {}
        }
    }
    counts
}

/// The watchers the project declares, from its `watchers/` files (path relative to the
/// definitions folder, text); a declaration that does not check is listed as failed.
pub fn declared_watchers(files: &BTreeMap<String, String>) -> Vec<DeclaredWatcher> {
    files
        .iter()
        .filter_map(|(path, text)| {
            let name = declaration_name(path)?.to_string();
            Some(match check_declaration(path, text) {
                Ok(declaration) => DeclaredWatcher {
                    name,
                    script: declaration.program.is_some(),
                    enabled: declaration.enabled,
                    failed: None,
                },
                Err(errors) => DeclaredWatcher {
                    name,
                    script: false,
                    enabled: true,
                    failed: Some(
                        errors
                            .iter()
                            .map(|error| describe(&error.kind))
                            .collect::<Vec<_>>()
                            .join("; "),
                    ),
                },
            })
        })
        .collect()
}

/// The bounds a `[heal]` or `[heal.workflow.<name>]` table of `project.toml` sets.
fn heal_bounds_of(table: &toml::Table) -> HealBounds {
    let number = |key: &str| {
        table
            .get(key)
            .and_then(toml::Value::as_integer)
            .and_then(|n| u32::try_from(n).ok())
    };
    let flag = |key: &str| table.get(key).and_then(toml::Value::as_bool);
    let review = table.get("review").and_then(toml::Value::as_table);
    HealBounds {
        enabled: flag("enabled"),
        max_per_job: number("max_per_job"),
        same_key_limit: number("same_key_limit"),
        fix_rounds: number("fix_rounds"),
        timeout_minutes: number("timeout_minutes"),
        rerun: flag("rerun"),
        review_rounds: review
            .and_then(|review| review.get("rounds"))
            .and_then(toml::Value::as_integer)
            .and_then(|n| u32::try_from(n).ok()),
        review_tier: review
            .and_then(|review| review.get("tier"))
            .and_then(toml::Value::as_str)
            .map(str::to_string),
    }
}

/// The project's healing layer from the `[heal]` table of its `project.toml` (`None` when it has
/// none): the general bounds, the limits only the project and app layers have, and each
/// `[heal.workflow.<name>]`. A key of the wrong type is left unset.
pub fn project_heal_of(heal: Option<&toml::Value>) -> ProjectHeal {
    let Some(table) = heal.and_then(toml::Value::as_table) else {
        return ProjectHeal::default();
    };
    let number = |key: &str| {
        table
            .get(key)
            .and_then(toml::Value::as_integer)
            .and_then(|n| u32::try_from(n).ok())
    };
    let text = |key: &str| {
        table
            .get(key)
            .and_then(toml::Value::as_str)
            .map(str::to_string)
    };
    let workflow = table
        .get("workflow")
        .and_then(toml::Value::as_table)
        .map(|workflows| {
            workflows
                .iter()
                .filter_map(|(name, value)| Some((name.clone(), heal_bounds_of(value.as_table()?))))
                .collect()
        })
        .unwrap_or_default();
    ProjectHeal {
        workflow,
        general: heal_bounds_of(table),
        limits: HealLimits {
            context_limit_percent: number("context_limit_percent"),
            notes_path: text("notes_path"),
            notes_max_lines: number("notes_max_lines"),
            recurrence_runs: number("recurrence_runs"),
            recurrence_days: number("recurrence_days"),
            triage_tier: text("triage_tier"),
            fix_tier: text("fix_tier"),
            overrun_cancel: table.get("overrun_cancel").and_then(toml::Value::as_bool),
        },
    }
}

/// How many watch intervals a watcher host may go without a pass before the view calls it silent.
pub const SILENT_INTERVALS: i64 = 3;

/// Whether the watcher host is silent: work is live (the writer's last snapshot says so) and the
/// host's record is missing or its last pass is more than [`SILENT_INTERVALS`] watch intervals
/// old. A host that has not passed yet is starting, not silent; with no live work no host need run.
pub fn host_silent_at(
    live: bool,
    record: Option<&crate::watch::watcher_host::HostRecord>,
    now: Timestamp,
    interval_ms: i64,
) -> bool {
    if !live {
        return false;
    }
    match record {
        None => true,
        Some(record) => record
            .last_pass
            .is_some_and(|at| now - at > SILENT_INTERVALS * interval_ms),
    }
}

/// The source over an open project repository.
pub struct StoreSupervision {
    repo: ProjectRepo,
}

impl StoreSupervision {
    pub fn new(repo: ProjectRepo) -> Self {
        Self { repo }
    }

    fn state(&self) -> Result<&bongos_project_repo::StateHandle> {
        self.repo
            .state()
            .ok_or_else(|| anyhow!("this project has no state to read"))
    }

    fn git(&self, args: &[&str]) -> Result<String> {
        let output = bongos_git::run_blocking(
            self.repo
                .git()
                .run_raw(&self.repo.location().repository, args),
        )
        .map_err(|error| anyhow!("{error}"))?;
        Ok(String::from_utf8_lossy(&output).into_owned())
    }

    /// Whether the project's watcher host is silent now ([`host_silent_at`]).
    fn host_silent(&self, now: Timestamp, cx: &App) -> bool {
        let paths = crate::watch::watcher_host::HostPaths::new(&self.repo.location().state);
        let live = std::fs::read_to_string(paths.snapshot())
            .ok()
            .and_then(|text| Snapshot::from_json(&text).ok())
            .is_some_and(|snapshot| snapshot.live);
        let record = std::fs::read_to_string(paths.host_json())
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok());
        let interval_ms = SupervisionSettings::try_get(cx).map_or(60_000, |settings| {
            settings.watch.interval.as_millis() as i64
        });
        host_silent_at(live, record.as_ref(), now, interval_ms)
    }

    fn verified_commit(&self) -> Option<String> {
        self.state()
            .ok()?
            .read(|read| read.verified_commit())
            .ok()?
    }

    /// The files of the project's `workflows/<dir>` at the verified commit, by path relative to it.
    pub fn workflow_files(&self, dir: &str) -> bongos_supervision_model::FileSet {
        let folder = format!("workflows/{dir}");
        let prefix = format!("{folder}/");
        bongos_supervision_model::FileSet::new(
            self.definition_files(&folder)
                .into_iter()
                .filter_map(|(path, text)| Some((path.strip_prefix(&prefix)?.to_string(), text))),
        )
    }

    /// The workflows of the project's definitions at the verified commit, each with the `[heal]`
    /// table of its definition.
    pub(crate) fn project_workflow_decls(
        &self,
    ) -> Vec<(String, Option<bongos_workflow_model::definition::HealDecl>)> {
        let Some(commit) = self.verified_commit() else {
            return Vec::new();
        };
        let tree = format!("{DEFINITIONS_DIR}/workflows");
        let Ok(listing) = self.git(&["ls-tree", "-r", "--name-only", &commit, "--", &tree]) else {
            return Vec::new();
        };
        listing
            .lines()
            .filter_map(|path| path.strip_prefix(&format!("{DEFINITIONS_DIR}/")))
            .filter(|relative| {
                relative.ends_with("/workflow.toml") && relative.matches('/').count() == 2
            })
            .filter_map(|relative| self.definition_text(relative))
            .filter_map(|text| bongos_workflow_model::definition::parse(&text).ok())
            .map(|parsed| (parsed.name, parsed.heal))
            .collect()
    }

    /// The files of `folder` of the definitions at the verified commit, by path relative to the
    /// definitions folder.
    fn definition_files(&self, folder: &str) -> BTreeMap<String, String> {
        let Some(commit) = self.verified_commit() else {
            return BTreeMap::new();
        };
        let tree = format!("{DEFINITIONS_DIR}/{folder}");
        let Ok(listing) = self.git(&["ls-tree", "-r", "--name-only", &commit, "--", &tree]) else {
            return BTreeMap::new();
        };
        listing
            .lines()
            .filter_map(|path| path.strip_prefix(&format!("{DEFINITIONS_DIR}/")))
            .filter_map(|relative| Some((relative.to_string(), self.definition_text(relative)?)))
            .collect()
    }
}

impl SupervisionSource for StoreSupervision {
    fn project(&self) -> String {
        self.repo.location().id.clone()
    }

    fn state_dir(&self) -> Option<PathBuf> {
        Some(self.repo.location().state.clone())
    }

    fn input(&self, now: Timestamp, cx: &App) -> Result<SectionsInput> {
        let state = self.state()?;
        let rows = state.read(SupervisionRows::read)?;
        let status = state.read(status_from_read)?;
        // The writer builds the waiting list from the runs it holds; every other process reads
        // the rows the writer kept.
        let waits = match UnattendedRuns::global(cx) {
            Some(runs) if state.writer().is_some() => runs.waiting_list(&self.project(), cx),
            _ => state.read(waiting_in)?,
        };
        let declared = declared_watchers(&self.definition_files(WATCHERS_FOLDER));
        let mut notes = BTreeMap::new();
        for workflow in rows.lines.keys().chain(rows.active.keys()) {
            if let Some(text) = self.definition_text(&format!("healing/{workflow}.md")) {
                notes.insert(workflow.clone(), text);
            }
        }
        Ok(SectionsInput {
            lanes: lane_counts(&status, &waits),
            declared,
            healing_on: SupervisionSettings::try_get(cx)
                .is_some_and(|settings| settings.heal.enabled),
            host_silent: self.host_silent(now, cx),
            notes,
            now,
            rows,
        })
    }

    fn decisions(&self, _cx: &App) -> Result<Vec<OpenDecision>> {
        Ok(pending_first(self.state()?.read(read_all)?)
            .into_iter()
            .filter(|decision| decision.status == DecisionStatus::Pending)
            .map(|decision| OpenDecision {
                summary: format!("{} (took {})", decision.question, decision.default),
                id: decision.id,
            })
            .collect())
    }

    fn definition_text(&self, relative: &str) -> Option<String> {
        let commit = self.verified_commit()?;
        self.git(&["show", &format!("{commit}:{DEFINITIONS_DIR}/{relative}")])
            .ok()
    }

    fn change_text(&self, commit: &str) -> Result<String> {
        self.git(&["show", commit])
    }

    fn heal_diff(&self, row: &HealLogRow) -> String {
        if let Some(commit) = row.commit.as_deref().filter(|_| row.outcome == "landed") {
            return self
                .change_text(commit)
                .unwrap_or_else(|error| format!("(no diff: {error})"));
        }
        let branch = row.change_id.as_deref().and_then(|id| {
            self.state()
                .ok()?
                .read(|read| read.change(id))
                .ok()
                .flatten()
                .map(|change| change.branch)
        });
        match (branch, self.verified_commit()) {
            (Some(branch), Some(base)) => self
                .git(&["diff", &format!("{base}...{branch}")])
                .unwrap_or_else(|error| format!("(no diff: {error})")),
            _ => "(no change)".to_string(),
        }
    }

    fn send(&self, command: &HealCommand, cx: &mut App) -> Task<Result<Value>> {
        match EngineAccesses::get(&self.project(), cx) {
            Some(access) => access.extension(SUPERVISION_COMMAND_NAMESPACE, command.payload(), cx),
            None => Task::ready(Err(anyhow!("no engine host serves this project"))),
        }
    }

    fn agree(&self, mut ctx: WorkContext, cx: &mut App) -> Task<Result<String>> {
        let project = self.project();
        let roll = crate::roll::roll_hub::RollHub::global(cx).roll(&project);
        let writer = self
            .repo
            .state()
            .is_some_and(|state| state.writer().is_some());
        if let (true, Some(roll)) = (writer, roll) {
            // This window holds the writer: the person at its keyboard agrees here.
            return Task::ready(
                roll.apply(Agreement::Keyboard(&mut ctx))
                    .map(|applied| roll_message(&applied))
                    .map_err(|error| anyhow!(error)),
            );
        }
        let sending = self.send(
            &HealCommand::RollApply {
                person: ctx.author.name,
            },
            cx,
        );
        cx.background_spawn(async move { Ok(message_of(&sending.await?)) })
    }

    fn write_edit(
        &self,
        edit: FileEdit,
        name: String,
        author: Author,
        cx: &mut App,
    ) -> Task<Result<PathBuf>> {
        let repo = self.repo.clone();
        cx.spawn(async move |_| {
            let prefix = repo.land_options().branch_prefix;
            let copy = repo
                .create_working_copy(&name, &prefix, &author, chrono::Utc::now())
                .await?;
            write_into_copy(&copy.path, &edit).map_err(|error| anyhow!(error))?;
            Ok(copy.path.join(DEFINITIONS_DIR).join(&edit.path))
        })
    }

    fn watch_snapshot(&self) -> Option<Snapshot> {
        let paths = crate::watch::watcher_host::HostPaths::new(&self.repo.location().state);
        Snapshot::from_json(&std::fs::read_to_string(paths.snapshot()).ok()?).ok()
    }

    fn project_heal(&self) -> ProjectHeal {
        let value = self.repo.project_value("heal");
        match value.source {
            ValueSource::ProjectFile => project_heal_of(value.value.as_ref()),
            _ => ProjectHeal::default(),
        }
    }

    fn changes(&self) -> Option<mpsc::UnboundedReceiver<StateEvent>> {
        Some(self.repo.state()?.opened_writer()?.subscribe())
    }
}

/// What a host command answered.
pub fn message_of(answer: &Value) -> String {
    answer
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("Done")
        .to_string()
}

/// The source of the only project repository open in this process; `None` when there is not
/// exactly one.
pub fn only_source(cx: &App) -> Option<StoreSupervision> {
    let repos = OpenProjectRepos::listed(cx);
    let [loaded] = repos.as_slice() else {
        return None;
    };
    Some(StoreSupervision::new(loaded.repo().clone()))
}

/// The author the project repository recorded for the landed change `seq` of the roll, from the
/// change row of the open project `project`; `None` when the change has no change row.
pub(crate) fn recorded_author_of(
    project: &str,
    roll: &crate::roll::roll_coordinator::RollCoordinator,
    seq: u64,
    cx: &App,
) -> Result<Option<crate::core::roll_error::RecordedAuthor>> {
    let changes = roll.changes().map_err(|error| anyhow!(error))?;
    let Some(change) = changes.into_iter().find(|change| change.seq == seq) else {
        return Err(anyhow!("change {seq} is not classified"));
    };
    if change.change_id.is_empty() {
        return Ok(None);
    }
    let repo = OpenProjectRepos::listed(cx)
        .into_iter()
        .map(|loaded| loaded.repo().clone())
        .find(|repo| repo.location().id == project)
        .ok_or_else(|| crate::core::heal_error::HealError::NotOpenHere {
            project: project.to_string(),
        })?;
    Ok(repo
        .change(&change.change_id)?
        .map(|row| crate::core::roll_error::RecordedAuthor {
            kind: row.author.kind(),
            name: row.author.name,
        }))
}

/// The newest hand-off file of `dir`, as Unix milliseconds of its modification time.
fn last_hand_off(dir: &Path) -> Option<Timestamp> {
    std::fs::read_dir(dir.join(hand_off::HAND_OFF_FOLDER))
        .ok()?
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("hand-off-"))
        .filter_map(|entry| entry.metadata().ok()?.modified().ok())
        .filter_map(|modified| {
            Some(
                modified
                    .duration_since(std::time::UNIX_EPOCH)
                    .ok()?
                    .as_millis() as Timestamp,
            )
        })
        .max()
}

/// Writes the hand-off of `source` as of `now` into its state folder; the path of the file.
pub fn write_hand_off(source: &dyn SupervisionSource, now: Timestamp, cx: &App) -> Result<PathBuf> {
    let state_dir = source
        .state_dir()
        .ok_or_else(|| anyhow!("this project has no state folder"))?;
    let input = source.input(now, cx)?;
    let sections = SupervisionSections::build(&input);
    let decisions = source.decisions(cx)?;
    let notes_paths = BTreeMap::new();
    hand_off::write(
        &state_dir,
        &HandOffInput {
            sections: &sections,
            rows: &input.rows,
            decisions: &decisions,
            last_hand_off: last_hand_off(&state_dir),
            notes_paths: &notes_paths,
            now,
        },
    )
    .map_err(|error| anyhow!(error))
}

/// [`write_hand_off`] for the open project `project`, on the clock of the system.
pub fn write_hand_off_of(project: &str, cx: &App) -> Result<PathBuf> {
    let repo = OpenProjectRepos::listed(cx)
        .into_iter()
        .map(|loaded| loaded.repo().clone())
        .find(|repo| repo.location().id == project)
        .ok_or_else(|| crate::core::heal_error::HealError::NotOpenHere {
            project: project.to_string(),
        })?;
    write_hand_off(
        &StoreSupervision::new(repo),
        crate::watch::supervision_participant::system_clock()(),
        cx,
    )
}

/// Whether the source has no compatibility declaration (the view offers to add one).
pub fn compatibility_missing(source: &dyn SupervisionSource) -> bool {
    source.definition_text(DECLARATION_FILE).is_none()
}
