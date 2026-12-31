//! The artifacts strip of the Review tab: one chip per artifact the review's workflows made (and
//! the pull request's notes), the watcher that records where each came from when a run succeeds,
//! the stale marking when the head of the pull request moves, and regenerating an artifact.
//!
//! A chip shows the kind's icon, the file name, the word `stale` in the warning color and a
//! dashed border when the artifact is stale, and a lock when the artifact is human-only. When a
//! review run succeeds its output files (`pr-explanation.md`, `review-findings.md`) are recorded
//! in the view state with the run, the pull request and the head, and the notes of the findings
//! file written `by: agent` are added to the pull request's notes file as drafts, once per run.
//! When the head moves, every artifact made against another head is marked stale and its
//! description gets the suffix ` (stale: head moved to <short sha>)`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use bongos_review_model::PrKey;
use bongos_review_model::notes::{NewNote, NoteEdit, NoteState, NotesDoc};
use bongos_review_model::snapshot::artifact_key;
use bongos_work_model::artifacts::read_task_artifacts;
use bongos_work_model::commands::{Change, Context as WorkContext, Outcome, Write};
use bongos_work_model::store::WorkTree;
use bongos_work_model::{Artifact, ArtifactsFile, Extra, HistoryEntry, Visibility};
use bongos_workflow::task_link::TaskWrites;
use bongos_workflow::{RunStatus, WorkflowEngine, WorkflowEvent};
use gpui::{
    App, AppContext as _, Context, Global, SharedString, Task, Window, div, prelude::*, px,
};
use settings::Settings as _;
use theme::ActiveTheme as _;
use ui::{Color, Icon, IconName, IconSize, Label, LabelCommon as _, LabelSize, Tooltip, h_flex};

use crate::start_dialog::{StartDialog, StartInput, Started};
use crate::view::ReviewView;
use bongos_review::ReviewSettings;
use bongos_review::snapshots::SNAPSHOT_AUTHOR;
use bongos_review::state::{ArtifactProvenance, ViewState};

/// The kind of a pull request explanation.
pub const EXPLANATION: &str = "explanation";
/// The kind of a findings file.
pub const FINDINGS: &str = "findings";
/// The kind of a diagram file.
pub const DIAGRAM: &str = "diagram";
/// The kind of the pull request's notes.
pub const NOTES: &str = "notes";
/// The file the explain workflow delivers.
pub const EXPLANATION_FILE: &str = "pr-explanation.md";
/// The file the findings workflow delivers.
pub const FINDINGS_FILE: &str = "review-findings.md";
/// The notes file of a pull request, as the chip names it.
const NOTES_FILE: &str = "notes.md";
/// The author of the notes a findings file brings in.
const AGENT: &str = "agent";

/// The kinds of artifact the strip knows and the icon each chip shows. Other features add their
/// kinds (a diagram, say) with [`ReviewArtifactKinds::register`], and those chips are marked
/// stale with the rest.
#[derive(Default)]
pub struct ReviewArtifactKinds {
    icons: BTreeMap<String, IconName>,
}

impl Global for ReviewArtifactKinds {}

impl ReviewArtifactKinds {
    /// Makes chips of `kind` show `icon`.
    pub fn register(kind: &str, icon: IconName, cx: &mut App) {
        cx.default_global::<Self>()
            .icons
            .insert(kind.to_string(), icon);
    }

    /// The icon of `kind`: the registered one, a built-in one, or a plain file.
    pub fn icon(kind: &str, cx: &App) -> IconName {
        cx.try_global::<Self>()
            .and_then(|kinds| kinds.icons.get(kind).copied())
            .unwrap_or_else(|| builtin_icon(kind))
    }
}

fn builtin_icon(kind: &str) -> IconName {
    match kind {
        EXPLANATION => IconName::FileTextOutlined,
        FINDINGS => IconName::Warning,
        NOTES => IconName::Pencil,
        _ => IconName::File,
    }
}

/// The kind of artifact a review workflow delivers under `name`, a file name in the task's
/// directory. A file that was delivered again under a free name (`pr-explanation-2.md`) has the
/// kind of the original. A `.canvas` file is a diagram, wherever in the task's directory it is.
pub fn kind_of_output(name: &str) -> Option<&'static str> {
    if let Some(stem) = name.strip_suffix(".canvas") {
        return stem
            .rsplit('/')
            .next()
            .is_some_and(|base| !base.is_empty())
            .then_some(DIAGRAM);
    }
    let stem = name.strip_suffix(".md")?;
    let is = |base: &str| {
        stem == base
            || stem
                .strip_prefix(base)
                .and_then(|rest| rest.strip_prefix('-'))
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|byte| byte.is_ascii_digit()))
    };
    if is("pr-explanation") {
        Some(EXPLANATION)
    } else if is("review-findings") {
        Some(FINDINGS)
    } else {
        None
    }
}

/// The first seven characters of a sha.
pub fn short_sha(sha: &str) -> &str {
    sha.get(..7).unwrap_or(sha)
}

/// The suffix a stale artifact's description gets when the head moved to `new`.
pub fn stale_suffix(new: &str) -> String {
    format!(" (stale: head moved to {})", short_sha(new))
}

fn kind_label(kind: &str) -> &str {
    match kind {
        EXPLANATION => "PR explanation",
        FINDINGS => "Review findings",
        other => other,
    }
}

/// The description of an artifact with `provenance`, with the stale suffix when it is stale.
pub fn describe(provenance: &ArtifactProvenance) -> String {
    let mut text = format!(
        "{} of {} at {}",
        kind_label(&provenance.kind),
        provenance.pr,
        short_sha(&provenance.head)
    );
    if let Some(new) = &provenance.stale_head {
        text.push_str(&stale_suffix(new));
    } else if provenance.superseded {
        text.push_str(" (stale: regenerated)");
    }
    text
}

/// One chip of the strip.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chip {
    /// The artifact's key in the task's directory.
    pub file: String,
    /// What the chip says: the file name.
    pub title: String,
    pub kind: String,
    pub icon: IconName,
    pub stale: bool,
    /// Whether the artifact is human-only.
    pub locked: bool,
    pub description: String,
}

/// The chips of the pull request `key`: its workflow artifacts in the order they were made, then
/// its notes. `visibility` answers for a manifest key, `None` when the manifest says nothing.
pub fn build_chips(
    state: &ViewState,
    key: &PrKey,
    has_notes: bool,
    visibility: &dyn Fn(&str) -> Option<Visibility>,
    icon: &dyn Fn(&str) -> IconName,
) -> Vec<Chip> {
    let locked = |file: &str| visibility(file) == Some(Visibility::HumanOnly);
    let mut chips: Vec<Chip> = state
        .artifacts
        .iter()
        .filter(|provenance| &provenance.pr == key)
        .map(|provenance| Chip {
            file: provenance.file.clone(),
            title: provenance
                .file
                .rsplit('/')
                .next()
                .unwrap_or(&provenance.file)
                .to_string(),
            kind: provenance.kind.clone(),
            icon: icon(&provenance.kind),
            stale: provenance.stale_head.is_some() || provenance.superseded,
            locked: locked(&provenance.file),
            description: describe(provenance),
        })
        .collect();
    if has_notes {
        let file = artifact_key(key, NOTES_FILE);
        chips.push(Chip {
            locked: locked(&file),
            file,
            title: NOTES_FILE.to_string(),
            kind: NOTES.to_string(),
            icon: icon(NOTES),
            stale: false,
            description: format!("{key}: review notes"),
        });
    }
    chips
}

/// The notes of a findings file that say `by: agent`, as new notes in the `draft` state. A note
/// by anyone else is left out: the file is the agent's report, not a way to write as someone else.
pub fn findings_to_notes(text: &str) -> Vec<NewNote> {
    NotesDoc::parse(text)
        .notes()
        .iter()
        .filter(|note| note.by() == Some(AGENT))
        .map(|note| NewNote {
            author: AGENT.to_string(),
            heading: note.heading().to_string(),
            anchor: note.anchor().clone(),
            snippet: note.snippet().map(<[String]>::to_vec),
            state: Some(NoteState::Draft),
            body: note.body().to_string(),
        })
        .collect()
}

/// Sets the description of each of `entries` (manifest key, description) in `manifest`, adding an
/// entry (without a visibility) for a file the manifest does not list. Returns whether anything
/// changed.
pub fn describe_in(manifest: &mut ArtifactsFile, entries: &[(String, String)]) -> bool {
    let mut changed = false;
    for (path, description) in entries {
        match manifest
            .artifacts
            .iter_mut()
            .find(|entry| entry.path == *path)
        {
            Some(entry) if entry.description == *description => {}
            Some(entry) => {
                entry.description = description.clone();
                changed = true;
            }
            None => {
                manifest.artifacts.push(Artifact {
                    path: path.clone(),
                    description: description.clone(),
                    visibility: None,
                    extra: Extra::new(),
                });
                changed = true;
            }
        }
    }
    changed
}

/// The command that writes the descriptions of `entries` into the `artifacts.toml` of the task
/// `task_id`. Refused when nothing would change, and like every command when the task cannot be
/// written.
pub fn describe_artifacts(
    tree: &WorkTree,
    ctx: &WorkContext,
    task_id: &str,
    entries: &[(String, String)],
) -> Outcome {
    let task = tree
        .task_by_id(task_id)
        .ok_or_else(|| format!("no task {task_id} is loaded"))?;
    task.check_writable()
        .map_err(|refused| refused.to_string())?;
    let mut manifest = task.artifacts.clone().unwrap_or_default();
    if !describe_in(&mut manifest, entries) {
        return Err("the artifact descriptions are already written".to_string());
    }
    let dir = task.dir.clone();
    Ok(Change {
        dir: dir.clone(),
        writes: vec![Write::Artifacts {
            dir,
            file: manifest,
        }],
        entry: HistoryEntry {
            at: ctx.at,
            by: ctx.by.clone(),
            event: "artifacts described".to_string(),
            detail: None,
            extra: Extra::new(),
        },
        moves: Vec::new(),
    })
}

/// The output files of review workflows in the top of `task_dir`, by name, with their kind.
fn output_files(task_dir: &Path) -> Vec<(String, &'static str)> {
    let Ok(entries) = std::fs::read_dir(task_dir) else {
        return Vec::new();
    };
    let mut found: Vec<(String, &'static str)> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .filter_map(|entry| {
            let name = entry.file_name().to_str()?.to_string();
            let kind = kind_of_output(&name)?;
            Some((name, kind))
        })
        .collect();
    found.sort();
    found
}

/// What the strip shows now.
#[derive(Default)]
pub struct StripState {
    pub chips: Vec<Chip>,
    /// The chip `review: regenerate artifact` acts on.
    pub selected: Option<usize>,
}

/// The lines `review: dump state` adds for the strip.
pub fn dump_artifacts(strip: &StripState) -> String {
    let mut out = String::new();
    for chip in &strip.chips {
        out.push_str(&format!(
            "artifact: {} {}{}{}: {}\n",
            chip.title,
            chip.kind,
            if chip.stale { " stale" } else { "" },
            if chip.locked { " locked" } else { "" },
            chip.description
        ));
    }
    out
}

impl ReviewView {
    /// The chips of the strip.
    pub fn artifact_chips(&self) -> &[Chip] {
        &self.strip.chips
    }

    /// Whether the strip is shown.
    pub fn artifacts_strip_shown(&self, cx: &App) -> bool {
        self.review.read(cx).state.show_artifacts_strip
    }

    /// The artifacts recorded for the open pull request that are stale, by key.
    pub fn stale_artifacts(&self) -> Vec<String> {
        self.strip
            .chips
            .iter()
            .filter(|chip| chip.stale)
            .map(|chip| chip.file.clone())
            .collect()
    }

    /// Applies `change` to the state of the tab and to the saved state, which the files column
    /// writes too.
    fn update_state(&mut self, cx: &mut App, change: impl Fn(&mut ViewState)) {
        self.review
            .update(cx, |review, cx| review.update_state(cx, change));
    }

    /// Builds the chips again from the view state and the task's manifest.
    pub(crate) fn refresh_strip(&mut self, cx: &mut Context<Self>) {
        let visibility: BTreeMap<String, Visibility> = self
            .task_dir
            .as_deref()
            .and_then(|dir| read_task_artifacts(dir).ok())
            .map(|list| {
                list.artifacts
                    .into_iter()
                    .filter_map(|artifact| Some((artifact.path, artifact.visibility?)))
                    .collect()
            })
            .unwrap_or_default();
        let key = self.session.read(cx).key().clone();
        let has_notes = self.task_dir.is_some() || self.review.read(cx).notes.is_some();
        let chips = build_chips(
            &self.review.read(cx).state,
            &key,
            has_notes,
            &|file| visibility.get(file).copied(),
            &|kind| ReviewArtifactKinds::icon(kind, cx),
        );
        self.strip.selected = self
            .strip
            .selected
            .filter(|index| *index < chips.len())
            .or_else(|| chips.iter().rposition(|chip| chip.kind != NOTES));
        self.strip.chips = chips;
        cx.notify();
    }

    /// Records an artifact some feature made for the open pull request, so its chip shows and is
    /// marked stale when the head moves.
    pub fn record_artifact(&mut self, provenance: ArtifactProvenance, cx: &mut Context<Self>) {
        let entry = provenance.clone();
        self.update_state(cx, move |state| {
            if !state.artifacts.iter().any(|known| known.file == entry.file) {
                state.artifacts.push(entry.clone());
            }
        });
        self.write_descriptions(vec![(provenance.file.clone(), describe(&provenance))], cx);
        self.refresh_strip(cx);
    }

    /// Hears a workflow event. A review run that succeeded has its output files recorded with
    /// where they came from, and the agent notes of its findings file added to the notes, once per
    /// run: a second event for the same run changes nothing. `workflow` is the name of the run's
    /// workflow.
    pub fn on_workflow_event(
        &mut self,
        event: &WorkflowEvent,
        workflow: &str,
        cx: &mut Context<Self>,
    ) {
        let WorkflowEvent::Changed {
            run,
            task_id,
            state,
        } = event;
        if *state != RunStatus::Succeeded
            || *task_id != self.task_id
            || self.review.read(cx).state.handled_runs.contains(run)
        {
            return;
        }
        let Some(task_dir) = self.task_dir.clone() else {
            return;
        };
        let known: BTreeSet<String> = self
            .review
            .read(cx)
            .state
            .artifacts
            .iter()
            .map(|provenance| provenance.file.clone())
            .collect();
        let key = self.session.read(cx).key().clone();
        let head = self
            .session
            .read(cx)
            .data()
            .map(|data| data.pr.head_oid.clone())
            .unwrap_or_default();
        let made: Vec<ArtifactProvenance> = output_files(&task_dir)
            .into_iter()
            .filter(|(name, _)| !known.contains(name.as_str()))
            .map(|(file, kind)| ArtifactProvenance {
                run: run.clone(),
                workflow: workflow.to_string(),
                pr: key.clone(),
                head: head.clone(),
                kind: kind.to_string(),
                file,
                stale_head: None,
                superseded: false,
            })
            .collect();
        if made.is_empty() {
            return;
        }
        let findings = made
            .iter()
            .find(|provenance| provenance.kind == FINDINGS)
            .map(|provenance| task_dir.join(&provenance.file));
        let descriptions = made
            .iter()
            .map(|provenance| (provenance.file.clone(), describe(provenance)))
            .collect();
        let run_id = run.clone();
        self.update_state(cx, move |state| {
            for provenance in &made {
                if !state
                    .artifacts
                    .iter()
                    .any(|known| known.file == provenance.file)
                {
                    state.artifacts.push(provenance.clone());
                }
            }
            if !state.handled_runs.contains(&run_id) {
                state.handled_runs.push(run_id.clone());
            }
        });
        self.write_descriptions(descriptions, cx);
        self.refresh_strip(cx);
        if let Some(path) = findings {
            self.import_findings(run.clone(), path, cx);
        }
    }

    /// The succeeded runs of this task that the engine knows, as `(run, workflow)`.
    fn succeeded_runs(&self, cx: &App) -> Vec<(String, String)> {
        let Some(engine) = cx.try_global::<WorkflowEngine>() else {
            return Vec::new();
        };
        let lifecycle = engine.lifecycle();
        lifecycle
            .all_runs()
            .into_iter()
            .filter(|run| {
                lifecycle.task_of(run) == Some(self.task_id.as_str())
                    && lifecycle.status(run) == Some(RunStatus::Succeeded)
            })
            .map(|run| {
                let workflow = lifecycle
                    .record(&run)
                    .map(|record| record.workflow.clone())
                    .unwrap_or_default();
                (run, workflow)
            })
            .collect()
    }

    /// A tab opened for a task whose runs ended while no tab was open: records the outputs of
    /// those runs, once each, as if their events had been heard.
    /// Waits until the pull request's data is loaded, so an artifact is never recorded with an
    /// empty head, and does nothing once it has run.
    pub(crate) fn catch_up_runs(&mut self, cx: &mut Context<Self>) {
        if self.caught_up || self.session.read(cx).data().is_none() {
            return;
        }
        self.caught_up = true;
        let runs = self.succeeded_runs(cx);
        self.catch_up_with(runs, cx);
    }

    /// Hears a `Succeeded` event for each of `runs` (`(run, workflow)`) that is one of the review
    /// workflows, once the pull request's data is loaded.
    pub(crate) fn catch_up_with(&mut self, runs: Vec<(String, String)>, cx: &mut Context<Self>) {
        if self.session.read(cx).data().is_none() {
            return;
        }
        let review = ReviewSettings::get_global(cx).workflows.clone();
        for (run, workflow) in runs {
            if !review.contains(&workflow) {
                continue;
            }
            let event = WorkflowEvent::Changed {
                run,
                task_id: self.task_id.clone(),
                state: RunStatus::Succeeded,
            };
            self.on_workflow_event(&event, &workflow, cx);
        }
    }

    /// Adds the agent notes of the findings file at `path` to the notes, as drafts.
    fn import_findings(&mut self, run: String, path: std::path::PathBuf, cx: &mut Context<Self>) {
        let Some(notes) = self.notes(cx) else {
            log::warn!("the findings of run {run} wait for the notes file to open");
            self.update_state(cx, |state| {
                state.handled_runs.retain(|handled| *handled != run)
            });
            return;
        };
        cx.spawn(async move |this, cx| {
            let text = cx
                .background_spawn(async move { std::fs::read_to_string(path) })
                .await;
            let imported = match text {
                Ok(text) => {
                    let list = findings_to_notes(&text);
                    if list.is_empty() {
                        return;
                    }
                    let write = notes.update(cx, |notes, cx| {
                        notes.apply_edit(
                            move |doc| {
                                for note in &list {
                                    doc.apply(NoteEdit::Add(note.clone()))?;
                                }
                                Ok(list.len())
                            },
                            cx,
                        )
                    });
                    write.await.map(|_| ()).map_err(|error| error.to_string())
                }
                Err(error) => Err(error.to_string()),
            };
            if let Err(error) = imported {
                log::warn!("could not import the findings of run {run}: {error}");
                this.update(cx, |this, cx| {
                    this.update_state(cx, |state| {
                        state.handled_runs.retain(|handled| *handled != run);
                    });
                })
                .ok();
            }
        })
        .detach();
    }

    /// The head moved to `new`: marks every artifact made against another head stale, in the strip
    /// and in the descriptions of the manifest.
    pub(crate) fn mark_artifacts_stale(&mut self, new: &str, cx: &mut Context<Self>) {
        let key = self.session.read(cx).key().clone();
        let marked = self.review.update(cx, |review, _| {
            let mut marked = Vec::new();
            for provenance in &mut review.state.artifacts {
                if provenance.pr == key
                    && provenance.head != new
                    && provenance.stale_head.as_deref() != Some(new)
                {
                    provenance.stale_head = Some(new.to_string());
                    marked.push((provenance.file.clone(), describe(provenance)));
                }
            }
            marked
        });
        if marked.is_empty() {
            return;
        }
        let new = new.to_string();
        let files: BTreeSet<String> = marked.iter().map(|(file, _)| file.clone()).collect();
        self.update_state(cx, move |state| {
            for provenance in &mut state.artifacts {
                if files.contains(&provenance.file) {
                    provenance.stale_head = Some(new.clone());
                }
            }
        });
        self.write_descriptions(marked, cx);
        self.refresh_strip(cx);
    }

    /// Marks the artifact in `file` as replaced by a newer run.
    pub(crate) fn supersede_artifact(&mut self, file: &str, cx: &mut Context<Self>) {
        let file = file.to_string();
        let described = self.review.update(cx, |review, _| {
            let provenance = review
                .state
                .artifacts
                .iter_mut()
                .find(|provenance| provenance.file == file)?;
            provenance.superseded = true;
            Some((file.clone(), describe(provenance)))
        });
        self.update_state(cx, move |state| {
            for provenance in &mut state.artifacts {
                if provenance.file == file {
                    provenance.superseded = true;
                }
            }
        });
        if let Some(entry) = described {
            self.write_descriptions(vec![entry], cx);
        }
        self.refresh_strip(cx);
    }

    /// Writes descriptions into the task's manifest through the work store's writer. Does nothing
    /// without a work store.
    fn write_descriptions(&self, entries: Vec<(String, String)>, cx: &mut Context<Self>) {
        let Some(work) = bongos_work::WorkStore::global(cx) else {
            return;
        };
        let id = self.task_id.clone();
        let write = work.update(cx, |work, cx| {
            work.write(
                WorkContext::new(SNAPSHOT_AUTHOR, bongos_work_model::now()),
                move |tree, ctx| describe_artifacts(tree, ctx, &id, &entries),
                cx,
            )
        });
        cx.spawn(async move |_, _| {
            if let Err(error) = write.await {
                log::warn!("could not describe the review artifacts: {error}");
            }
        })
        .detach();
    }

    /// `review: toggle artifacts strip`: shows or hides the strip and saves the choice.
    pub fn toggle_artifacts_strip(&mut self, cx: &mut Context<Self>) {
        let shown = !self.review.read(cx).state.show_artifacts_strip;
        self.update_state(cx, move |state| state.show_artifacts_strip = shown);
        cx.notify();
    }

    /// `review: show artifacts`: shows the strip when hidden and selects its newest artifact.
    pub fn show_artifacts(&mut self, cx: &mut Context<Self>) {
        if !self.review.read(cx).state.show_artifacts_strip {
            self.update_state(cx, |state| state.show_artifacts_strip = true);
        }
        self.refresh_strip(cx);
    }

    /// Selects the chip at `index`.
    pub fn select_chip(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.strip.chips.len() {
            self.strip.selected = Some(index);
            cx.notify();
        }
    }

    /// What `review: regenerate artifact` regenerates: the selected chip's artifact when it was
    /// made by a workflow, otherwise the newest one.
    pub fn regenerate_target(&self, cx: &App) -> Option<ArtifactProvenance> {
        let review = self.review.read(cx);
        let key = Self::key_for_strip(review);
        let by_file = |file: &str| {
            review
                .state
                .artifacts
                .iter()
                .find(|provenance| provenance.file == file && provenance.pr == key)
        };
        self.strip
            .selected
            .and_then(|index| self.strip.chips.get(index))
            .and_then(|chip| by_file(&chip.file))
            .or_else(|| {
                review
                    .state
                    .artifacts
                    .iter()
                    .rev()
                    .find(|provenance| provenance.pr == key)
            })
            .cloned()
    }

    fn key_for_strip(review: &crate::session::ReviewSession) -> PrKey {
        review
            .state
            .open_pr
            .clone()
            .expect("a tab always has its pull request")
    }

    /// The strip under the top bar, `None` while it is hidden.
    pub(crate) fn render_strip(&self, cx: &mut Context<Self>) -> Option<gpui::Div> {
        if !self.review.read(cx).state.show_artifacts_strip {
            return None;
        }
        let colors = cx.theme().colors().clone();
        let warning = cx.theme().status().warning;
        let mut strip = h_flex()
            .h(px(36.))
            .flex_none()
            .px_3()
            .gap_2()
            .items_center()
            .bg(colors.panel_background)
            .border_b_1()
            .border_color(colors.border_variant)
            .child(
                Label::new("Artifacts")
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            );
        for (index, chip) in self.strip.chips.iter().enumerate() {
            let selected = self.strip.selected == Some(index);
            let mut body = h_flex()
                .id(SharedString::from(format!("artifact-{}", chip.file)))
                .h(px(24.))
                .px_2()
                .gap_1p5()
                .items_center()
                .rounded(px(12.))
                .border_1()
                .border_color(if selected {
                    colors.border_focused
                } else {
                    colors.border
                })
                .bg(colors.elevated_surface_background)
                .hover(|style| style.border_color(colors.border_focused))
                .cursor_pointer()
                .tooltip(Tooltip::text(chip.description.clone()))
                .on_click(cx.listener(move |this, _, _, cx| this.select_chip(index, cx)))
                .child(
                    Icon::new(chip.icon)
                        .size(IconSize::XSmall)
                        .color(Color::Muted),
                )
                .child(Label::new(chip.title.clone()).size(LabelSize::Small));
            if chip.stale {
                body = body
                    .border_dashed()
                    .child(div().text_xs().text_color(warning).child("stale"));
            }
            if chip.locked {
                body = body.child(
                    Icon::new(IconName::LockOutlined)
                        .size(IconSize::XSmall)
                        .color(Color::Muted),
                );
            }
            strip = strip.child(body);
        }
        Some(strip)
    }
}

/// Starts hearing the runs of the workflow engine: a succeeded run of a task with a Review tab
/// has its outputs recorded. Does nothing the second time.
pub fn init(cx: &mut App) {
    struct Installed;
    impl Global for Installed {}
    if cx.has_global::<Installed>() {
        return;
    }
    cx.set_global(Installed);
    WorkflowEngine::observe(cx, |event, cx| {
        let WorkflowEvent::Changed {
            run,
            task_id,
            state,
        } = event;
        if *state != RunStatus::Succeeded {
            return;
        }
        let Some(view) = crate::surface::ReviewSurface::for_task(task_id, cx) else {
            return;
        };
        let workflow = cx
            .try_global::<WorkflowEngine>()
            .and_then(|engine| {
                engine
                    .lifecycle()
                    .record(run)
                    .map(|record| record.workflow.clone())
            })
            .unwrap_or_default();
        view.update(cx, |view, cx| view.on_workflow_event(event, &workflow, cx));
    });
}

/// `review: regenerate artifact`: reopens `prepare` and starts the workflow that made the chosen
/// artifact, the way the start dialog starts one. The old file stays and is marked stale once the
/// run started. The error is what the user is told.
pub fn regenerate(
    view: &gpui::Entity<ReviewView>,
    engine: Option<WorkflowEngine>,
    writes: Arc<dyn TaskWrites>,
    window: &mut Window,
    cx: &mut App,
) -> Task<Result<Started, String>> {
    let Some(target) = view.read(cx).regenerate_target(cx) else {
        return Task::ready(Err("There is no artifact to regenerate yet".to_string()));
    };
    let (task_id, data) = {
        let view = view.read(cx);
        (view.task_id().to_string(), view.session.read(cx).data())
    };
    let input = StartInput {
        task_id,
        data,
        configured: ReviewSettings::get_global(cx).workflows.clone(),
        engine,
        writes,
    };
    let dialog = cx.new(|cx| StartDialog::new(input, cx));
    let started = dialog.update(cx, |dialog, cx| {
        dialog.regenerate(target.workflow.clone(), window, cx)
    });
    let view = view.downgrade();
    cx.spawn(async move |cx| match started.await {
        Some(started) => {
            view.update(cx, |view, cx| view.supersede_artifact(&target.file, cx))
                .ok();
            Ok(started)
        }
        None => Err(dialog
            .read_with(cx, |dialog, _| dialog.error().map(str::to_string))
            .unwrap_or_else(|| "The workflow did not start".to_string())),
    })
}
