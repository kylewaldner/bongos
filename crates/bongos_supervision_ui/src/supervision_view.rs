//! The Supervision view: the supervision of a project as a workspace item (key context
//! `SupervisionView`), one per project.
//!
//! A header says what the lanes are doing, the wake mode and whether healing is on, with a link
//! to `ledger: show`. Below it come the sections Watchers, Alerts, Heal log, Healers (the heals in
//! progress and the queued triggers with them), Rolling changes, Kept working copies and the asks
//! to stop every lane first. `enter` opens the row at point, `g` reads again, `tab` and `backtab`
//! move between sections, and `y` on an ask runs "Stop and restart".
//!
//! The lines are built from [`SupervisionSections`], which is built from the project's rows
//! ([`SupervisionSource`]), so a window that is a client of an engine host shows them before any
//! event arrives. The keys write nothing here: they send commands to the writer of the project.

use std::rc::Rc;

use bongos_supervision_model::router_delivery::format_time;
use bongos_supervision_model::snapshot::Timestamp;
use bongos_supervision_model::stuck::{self, StuckAction};
use bongos_supervision_model::watchers::Target as AlertTarget;
use bongos_unattended_ui::decision_command::keyboard_context;
use futures::StreamExt as _;
use gpui::{
    App, Context, EventEmitter, FocusHandle, Focusable, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Task, WeakEntity, Window, div,
};
use ui::{Color, Icon, IconName, Label, LabelCommon as _, LabelSize, prelude::*, v_flex};
use workspace::Workspace;
use workspace::item::{Item, ItemEvent};

use crate::heal_command::OFF_MESSAGE;
use crate::supervision_commands::{heal_log_text, shipped_declaration_text};
use bongos_supervision::declaration_edit::{FileEdit, compatibility_template_if_missing};
use bongos_supervision::sections::{
    AlertOutcome, AskAction, HealerContext, OpenTarget, SectionsInput, SupervisionSections,
    WatcherState,
};
use bongos_supervision::supervision_participant::system_clock;
use bongos_supervision::supervision_source::{
    DefinitionsRead, SupervisionSource, compatibility_missing,
};
use bongos_supervision_model::compat::DECLARATION_FILE;

/// The actions of the Supervision view. The keys are bound to them separately (in the key context
/// `SupervisionView`): `enter` to [`Open`], `g` to [`Refresh`], `tab` and `shift-tab` to
/// [`NextSection`] and [`PreviousSection`], `y` to [`StopAndRestart`].
pub mod supervision_view {
    use gpui::actions;

    actions!(
        supervision_view,
        [
            /// Opens the row at point.
            Open,
            /// Reads the supervision rows again.
            Refresh,
            /// Moves the point to the next section.
            NextSection,
            /// Moves the point to the previous section.
            PreviousSection,
            /// Stops every lane at its job boundary and restarts them, for the ask at point.
            StopAndRestart,
        ]
    );
}

/// The line of a change that is still rolling: its kind and mark, why, who set the mark, the
/// commit of each lane's job, which lanes run it, which wait for a job boundary and for how long,
/// and the canary state.
pub fn rolling_line(change: &bongos_supervision::sections::RollingRow) -> String {
    let join = |lanes: &[String]| {
        if lanes.is_empty() {
            "none".to_string()
        } else {
            lanes.join(", ")
        }
    };
    let kind = format!("{:?}", change.kind).to_lowercase();
    let mut text = format!(
        "change {} ({}): {kind}, {:?}",
        change.seq, change.subject, change.mark
    );
    if !change.reason.is_empty() {
        text.push_str(&format!(", {}", change.reason));
    }
    if !change.set_by.is_empty() {
        text.push_str(&format!(", set by {}", change.set_by));
    }
    let commits: Vec<String> = change
        .lane_commits
        .iter()
        .map(|(lane, commit)| format!("{lane} at {commit}"))
        .collect();
    text.push_str(&format!("; lane commits: {}", join(&commits)));
    text.push_str(&format!("; running it: {}", join(&change.lanes_running)));
    text.push_str(&format!(
        "; waiting for a job boundary: {}",
        join(&change.lanes_waiting)
    ));
    if let Some(ms) = change.waiting_ms {
        text.push_str(&format!(
            " for {}",
            bongos_supervision_model::estimate::duration_text(ms)
        ));
    }
    if let Some(canary) = &change.canary {
        text.push_str(&format!("; canary: {canary}"));
    }
    text
}

/// What the person sees when supervision is off.
pub const NOTHING_AT_POINT: &str = "put the point on a row first";
/// What the compatibility row says.
pub const ADD_COMPATIBILITY: &str = "Add a compatibility declaration";

/// A section of the view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    Watchers,
    Alerts,
    HealLog,
    Healers,
    Rolling,
    Kept,
    Asks,
}

impl Section {
    pub const ALL: [Section; 7] = [
        Section::Watchers,
        Section::Alerts,
        Section::HealLog,
        Section::Healers,
        Section::Rolling,
        Section::Kept,
        Section::Asks,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Self::Watchers => "Watchers",
            Self::Alerts => "Alerts",
            Self::HealLog => "Heal log",
            Self::Healers => "Healers",
            Self::Rolling => "Rolling changes",
            Self::Kept => "Kept working copies",
            Self::Asks => "Asks to stop every lane first",
        }
    }
}

/// What a row of the view stands for.
#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    Open(OpenTarget),
    /// The row that offers a compatibility declaration.
    AddCompatibility,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Plain,
    Muted,
    Warning,
    Error,
}

/// One line of the view: a heading, a plain line, or a row a key can act on.
#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    pub text: String,
    pub section: Option<Section>,
    pub target: Option<Target>,
    pub tone: Tone,
}

/// What the view asks of the workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SupervisionViewCommand {
    /// Shows the run `.0`.
    OpenRun(String),
    /// Shows `text` in a read-only buffer titled `title`.
    ShowText { title: String, text: String },
    /// Opens the file at `.0`.
    OpenFile(std::path::PathBuf),
    /// Opens the Ledger view.
    ShowLedger,
    /// Offers the actions of a `stuck-holder` line in a minibuffer choice; the one chosen goes
    /// back to [`SupervisionView::choose`].
    Offer {
        title: String,
        choices: Vec<StuckAction>,
    },
    /// Runs the existing command `action` (`task::Drop`); `run` is the run it is about, shown
    /// first.
    Dispatch {
        action: &'static str,
        run: Option<String>,
    },
}

/// The lane table, in the definitions folder.
const LANE_TABLE: &str = "lanes/lanes.toml";

/// The `stuck-holder` watcher's name, whose rows `RET` offers actions on.
const STUCK_WATCHER: &str = "stuck-holder";

fn minutes(ms: i64) -> String {
    let minutes = ms / 60_000;
    if minutes >= 60 {
        format!("{}h {}m", minutes / 60, minutes % 60)
    } else {
        format!("{minutes}m")
    }
}

fn row(text: String, section: Section, target: OpenTarget, tone: Tone) -> Line {
    Line {
        text,
        section: Some(section),
        target: Some(Target::Open(target)),
        tone,
    }
}

fn plain(text: impl Into<String>, section: Option<Section>, tone: Tone) -> Line {
    Line {
        text: text.into(),
        section,
        target: None,
        tone,
    }
}

/// The lines of the view for `sections`; `compatibility_missing` adds the row that offers a
/// declaration to Rolling changes.
pub fn lines_of(sections: &SupervisionSections, compatibility_missing: bool) -> Vec<Line> {
    let mut lines = vec![
        plain(sections.header.text(), None, Tone::Plain),
        Line {
            text: "ledger: show".to_string(),
            section: None,
            target: Some(Target::Open(sections.header.ledger.clone())),
            tone: Tone::Muted,
        },
    ];
    for section in Section::ALL {
        lines.push(plain(section.title(), Some(section), Tone::Muted));
        let start = lines.len();
        match section {
            Section::Watchers => {
                for estimate in &sections.estimates {
                    lines.push(row(
                        estimate.text(),
                        section,
                        estimate.open.clone(),
                        Tone::Muted,
                    ));
                }
                let texts = sections.watcher_lines();
                for (watcher, text) in sections.watchers.iter().zip(texts) {
                    let tone = match watcher.state {
                        WatcherState::Failed(_) | WatcherState::Silent => Tone::Error,
                        WatcherState::MutedByHeal => Tone::Muted,
                        WatcherState::Running => Tone::Plain,
                    };
                    let text = if watcher.enabled {
                        text
                    } else {
                        format!("{text} [off]")
                    };
                    lines.push(row(text, section, watcher.open.clone(), tone));
                }
            }
            Section::Alerts => {
                for alert in &sections.alerts {
                    let tone = if alert.outcome == AlertOutcome::Woke {
                        Tone::Warning
                    } else {
                        Tone::Plain
                    };
                    lines.push(row(
                        format!(
                            "{} {}: {} [{}]",
                            format_time(alert.at),
                            alert.watcher,
                            alert.text.replace('\n', " "),
                            alert.outcome.label()
                        ),
                        section,
                        alert.open.clone(),
                        tone,
                    ));
                }
            }
            Section::HealLog => {
                for entry in &sections.heal_log {
                    lines.push(row(
                        format!(
                            "{} {} [{}]",
                            format_time(entry.at),
                            entry.text,
                            entry.action
                        ),
                        section,
                        entry.open.clone(),
                        Tone::Plain,
                    ));
                }
            }
            Section::Healers => {
                for healer in &sections.healers {
                    let context = match healer.context {
                        HealerContext::Idle => "idle".to_string(),
                        HealerContext::Tokens(tokens) => format!("context {tokens} tokens"),
                    };
                    lines.push(row(
                        format!(
                            "{}  generation {}  {context}",
                            healer.workflow, healer.generation
                        ),
                        section,
                        healer.open.clone(),
                        Tone::Plain,
                    ));
                    for note in &healer.notes {
                        lines.push(plain(format!("    {note}"), Some(section), Tone::Muted));
                    }
                }
                for heal in &sections.heals_in_progress {
                    lines.push(row(
                        format!(
                            "heal {}: run {}, key {}, {}, running {}",
                            heal.heal_id,
                            heal.run,
                            heal.key,
                            heal.step,
                            minutes(heal.age_ms)
                        ),
                        section,
                        heal.open.clone(),
                        Tone::Warning,
                    ));
                }
                for queued in &sections.queued {
                    lines.push(row(
                        format!(
                            "queued: {} run {}, key {}",
                            queued.workflow, queued.run, queued.key
                        ),
                        section,
                        queued.open.clone(),
                        Tone::Muted,
                    ));
                }
            }
            Section::Rolling => {
                if compatibility_missing {
                    lines.push(Line {
                        text: ADD_COMPATIBILITY.to_string(),
                        section: Some(section),
                        target: Some(Target::AddCompatibility),
                        tone: Tone::Warning,
                    });
                }
                for change in &sections.rolling {
                    lines.push(row(
                        rolling_line(change),
                        section,
                        change.open.clone(),
                        Tone::Plain,
                    ));
                }
            }
            Section::Kept => {
                for kept in &sections.kept {
                    lines.push(row(
                        format!(
                            "{} (heal {}, workflow {}): {}",
                            kept.working_copy, kept.heal_id, kept.workflow, kept.why
                        ),
                        section,
                        kept.open.clone(),
                        Tone::Plain,
                    ));
                }
            }
            Section::Asks => {
                for ask in &sections.asks {
                    let actions: Vec<String> = ask
                        .actions
                        .iter()
                        .map(|action| match action {
                            AskAction::StopAndRestart => format!("y: {}", action.label()),
                            AskAction::NotNow => action.label().to_string(),
                        })
                        .collect();
                    lines.push(row(
                        format!(
                            "change {}: {}  [{}]",
                            ask.seq,
                            ask.reason,
                            actions.join(", ")
                        ),
                        section,
                        ask.open.clone(),
                        Tone::Warning,
                    ));
                }
            }
        }
        if lines.len() == start {
            lines.push(plain("  none", Some(section), Tone::Muted));
        }
    }
    lines
}

/// The Supervision view.
pub struct SupervisionView {
    source: Rc<dyn SupervisionSource>,
    clock: Rc<dyn Fn() -> Timestamp>,
    input: Option<SectionsInput>,
    sections: Option<SupervisionSections>,
    lines: Vec<Line>,
    /// The index in `lines` of the row at point.
    point: usize,
    error: Option<String>,
    /// What the last key said.
    message: Option<String>,
    focus_handle: FocusHandle,
    _changes_task: Option<Task<()>>,
    /// Reads the rows again once definitions read off the main thread are in.
    _definitions_read: Subscription,
}

impl EventEmitter<()> for SupervisionView {}
impl EventEmitter<SupervisionViewCommand> for SupervisionView {}

impl SupervisionView {
    pub fn new(source: Rc<dyn SupervisionSource>, cx: &mut Context<Self>) -> Self {
        let clock = system_clock();
        Self::with_clock(source, Rc::new(move || clock()), cx)
    }

    /// A view whose ages are measured to the time `clock` gives.
    pub fn with_clock(
        source: Rc<dyn SupervisionSource>,
        clock: Rc<dyn Fn() -> Timestamp>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut view = Self {
            source,
            clock,
            input: None,
            sections: None,
            lines: Vec::new(),
            point: 0,
            error: None,
            message: None,
            focus_handle: cx.focus_handle(),
            _changes_task: None,
            _definitions_read: cx
                .observe_global::<DefinitionsRead>(|this: &mut Self, cx| this.refresh(cx)),
        };
        view.refresh(cx);
        view._changes_task = view.source.changes().map(|mut changes| {
            cx.spawn(async move |this: WeakEntity<Self>, cx| {
                while changes.next().await.is_some() {
                    // Changes that came meanwhile are read by the same refresh.
                    while changes.try_recv().is_ok() {}
                    if this.update(cx, |this, cx| this.refresh(cx)).is_err() {
                        break;
                    }
                }
            })
        });
        view
    }

    pub fn lines(&self) -> &[Line] {
        &self.lines
    }

    /// The text of every line.
    pub fn line_texts(&self) -> Vec<String> {
        self.lines.iter().map(|line| line.text.clone()).collect()
    }

    pub fn sections(&self) -> Option<&SupervisionSections> {
        self.sections.as_ref()
    }

    /// What the last key said.
    pub fn message(&self) -> Option<&str> {
        self.message.as_deref()
    }

    /// The error that kept the rows from being read, if any.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// The line at point.
    pub fn point_line(&self) -> Option<&Line> {
        self.lines.get(self.point)
    }

    /// The watcher the point is on.
    pub fn watcher_at_point(&self) -> Option<String> {
        match self.point_line()?.target.as_ref()? {
            Target::Open(OpenTarget::Watcher { name }) => Some(name.clone()),
            _ => None,
        }
    }

    /// The sequence number of the rolling change the point is on.
    pub fn change_at_point(&self) -> Option<u64> {
        match self.point_line()?.target.as_ref()? {
            Target::Open(OpenTarget::Change { seq }) => Some(*seq),
            _ => None,
        }
    }

    /// The wake mode the rows say now.
    pub fn wake(&self) -> Option<bongos_supervision_model::router::WakeMode> {
        self.sections.as_ref().map(|sections| sections.header.wake)
    }

    /// Whether `run` has a mute row.
    pub fn is_muted(&self, run: &str) -> bool {
        self.input
            .as_ref()
            .is_some_and(|input| input.rows.mutes.contains(run))
    }

    fn selectable(&self, index: usize) -> bool {
        self.lines
            .get(index)
            .is_some_and(|line| line.target.is_some())
    }

    fn first_selectable(&self) -> usize {
        (0..self.lines.len())
            .find(|index| self.selectable(*index))
            .unwrap_or(0)
    }

    /// Moves the point to the first line whose text contains `text`.
    pub fn point_at_text(&mut self, text: &str, cx: &mut Context<Self>) -> bool {
        match self
            .lines
            .iter()
            .position(|line| line.target.is_some() && line.text.contains(text))
        {
            Some(index) => {
                self.point = index;
                cx.notify();
                true
            }
            None => false,
        }
    }

    /// Moves the point to the first row of `section`.
    pub fn show_section(&mut self, section: Section, cx: &mut Context<Self>) {
        if let Some(index) = self
            .lines
            .iter()
            .position(|line| line.section == Some(section) && line.target.is_some())
        {
            self.point = index;
        }
        cx.notify();
    }

    fn section_at_point(&self) -> Option<Section> {
        self.point_line().and_then(|line| line.section)
    }

    fn shift_section(&mut self, by: isize, cx: &mut Context<Self>) {
        let current = self
            .section_at_point()
            .and_then(|section| Section::ALL.iter().position(|s| *s == section))
            .map_or(if by > 0 { -1 } else { 0 }, |index| index as isize);
        let count = Section::ALL.len() as isize;
        // The next section that has a row to put the point on.
        for step in 1..=count {
            let section = Section::ALL[(current + by * step).rem_euclid(count) as usize];
            if self
                .lines
                .iter()
                .any(|line| line.section == Some(section) && line.target.is_some())
            {
                self.show_section(section, cx);
                return;
            }
        }
    }

    pub fn next_section(&mut self, cx: &mut Context<Self>) {
        self.shift_section(1, cx);
    }

    pub fn previous_section(&mut self, cx: &mut Context<Self>) {
        self.shift_section(-1, cx);
    }

    #[cfg(test)]
    pub(crate) fn move_point_for_test(&mut self, by: isize, cx: &mut Context<Self>) {
        self.move_point(by, cx);
    }

    fn move_point(&mut self, by: isize, cx: &mut Context<Self>) {
        let mut index = self.point as isize;
        loop {
            index += by;
            if index < 0 || index as usize >= self.lines.len() {
                return;
            }
            if self.selectable(index as usize) {
                self.point = index as usize;
                cx.notify();
                return;
            }
        }
    }

    /// Reads the rows again (`g`), keeping the point on the same row where it still is.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let now = (self.clock)();
        let kept = self.point_line().and_then(|line| line.target.clone());
        match self.source.input(now, cx) {
            Ok(input) => {
                let sections = SupervisionSections::build(&input);
                let missing = compatibility_missing(self.source.as_ref());
                self.lines = lines_of(&sections, missing);
                self.sections = Some(sections);
                self.input = Some(input);
                self.error = None;
            }
            Err(error) => {
                self.error = Some(format!("{error:#}"));
            }
        }
        self.point = kept
            .and_then(|kept| {
                self.lines
                    .iter()
                    .position(|line| line.target.as_ref() == Some(&kept))
            })
            .unwrap_or_else(|| self.point.min(self.lines.len().saturating_sub(1)));
        if !self.selectable(self.point) {
            self.point = self.first_selectable();
        }
        cx.notify();
    }

    fn say(&mut self, message: impl Into<String>, cx: &mut Context<Self>) {
        self.message = Some(message.into());
        cx.notify();
    }

    /// What `enter` opens for `target`.
    pub fn command_for(&self, target: &OpenTarget) -> Option<SupervisionViewCommand> {
        let input = self.input.as_ref()?;
        let text = |title: String, text: String| SupervisionViewCommand::ShowText { title, text };
        Some(match target {
            OpenTarget::Ledger => SupervisionViewCommand::ShowLedger,
            OpenTarget::Run { run } => SupervisionViewCommand::OpenRun(run.clone()),
            OpenTarget::Alert { key } => {
                let (_, alert) = input.rows.alerts.iter().find(|(k, _)| k == key)?;
                match &alert.line.target {
                    AlertTarget::Run(run) => SupervisionViewCommand::OpenRun(run.clone()),
                    _ => text(
                        format!("Alert {}", alert.line.key),
                        format!(
                            "{} {}: {}\n",
                            format_time(alert.line.at),
                            alert.line.watcher,
                            alert.line.text
                        ),
                    ),
                }
            }
            OpenTarget::Watcher { name } => {
                let path = format!("watchers/{name}.toml");
                let body = self
                    .source
                    .definition_text(&path)
                    .or_else(|| shipped_declaration_text(name))
                    .unwrap_or_else(|| format!("{name} has no declaration file"));
                text(format!("Watcher {name}"), body)
            }
            OpenTarget::Notes { workflow } => text(
                format!("Healing notes of {workflow}"),
                self.source
                    .definition_text(&format!("healing/{workflow}.md"))
                    .unwrap_or_else(|| format!("{workflow} has no healing notes yet\n")),
            ),
            OpenTarget::HealLog { n } => {
                let rows: Vec<_> = input
                    .rows
                    .log
                    .iter()
                    .filter(|(row_n, _)| row_n == n)
                    .cloned()
                    .collect();
                text(
                    format!("Heal log {n}"),
                    heal_log_text(&rows, &|row| self.source.heal_diff(row)),
                )
            }
            OpenTarget::Change { seq } => {
                let change = input
                    .rows
                    .changes
                    .iter()
                    .find(|change| change.seq == *seq)?;
                text(
                    format!("Change {seq}"),
                    self.source
                        .change_text(&change.commit)
                        .unwrap_or_else(|error| format!("{error:#}")),
                )
            }
            OpenTarget::KeptCopy { heal_id } => {
                let kept = input
                    .rows
                    .kept
                    .iter()
                    .find(|kept| &kept.heal_id == heal_id)?;
                text(
                    format!("Kept working copy {}", kept.working_copy),
                    format!(
                        "Working copy: {}\nHeal: {}\nWorkflow: {}\nRun: {}\nWhy it was kept: {}\n",
                        kept.working_copy, kept.heal_id, kept.workflow, kept.run, kept.why
                    ),
                )
            }
            OpenTarget::Ask { seq } => {
                let ask = input.rows.stops.iter().find(|stop| stop.seq == *seq)?;
                text(
                    format!("Ask to stop every lane for change {seq}"),
                    format!(
                        "Commit: {}\nWhy: {}\n\ny: Stop and restart\n",
                        ask.commit, ask.reason
                    ),
                )
            }
        })
    }

    /// The actions the `stuck-holder` row at point offers, with the title of the choice; `None`
    /// when the point is on no such row. The line is looked up in the snapshot the writer last
    /// wrote; a line that holds nothing now offers nothing (an empty list).
    pub fn stuck_offer_at_point(&self) -> Option<(String, Vec<StuckAction>)> {
        let Some(Target::Open(OpenTarget::Alert { key })) = self.point_line()?.target.as_ref()
        else {
            return None;
        };
        let (_, alert) = self
            .input
            .as_ref()?
            .rows
            .alerts
            .iter()
            .find(|(k, _)| k == key)?;
        if alert.line.watcher != STUCK_WATCHER {
            return None;
        }
        let title = format!("Stuck holder {}", alert.line.key);
        let (task, name) = stuck::parse_key(&alert.line.key)?;
        let offered = self
            .source
            .watch_snapshot()
            .and_then(|snapshot| stuck::locate(&snapshot, task, name))
            .map(|entry| stuck::offer(&entry))
            .unwrap_or_default();
        Some((title, offered))
    }

    /// The action `choice` of a `stuck-holder` offer: the existing command runs with its own
    /// confirmation, author rule and writer path; the lane-table change is written into a working
    /// copy for the person to land. The view changes no state itself.
    pub fn choose(&mut self, choice: StuckAction, window: &mut Window, cx: &mut Context<Self>) {
        let dispatch = |action: &'static str, run: Option<String>| {
            SupervisionViewCommand::Dispatch { action, run }
        };
        match choice {
            StuckAction::TaskDrop { .. } => cx.emit(dispatch("task::Drop", None)),
            StuckAction::LanesAdopt { .. } => cx.emit(dispatch("lanes::Adopt", None)),
            StuckAction::PoolRelease { .. } => cx.emit(dispatch("pool::Release", None)),
            StuckAction::WorkflowCancel { run } => cx.emit(dispatch("workflow::Cancel", Some(run))),
            StuckAction::Exempt { tasks, .. } => {
                if !self.enabled(cx) {
                    return;
                }
                let Some(table) = self.source.definition_text(LANE_TABLE) else {
                    self.say("the project has no lane table to add an exemption to", cx);
                    return;
                };
                let edit = FileEdit {
                    path: LANE_TABLE.to_string(),
                    text: stuck::exempt_entry(&table, &tasks),
                };
                self.write_edit_and_open(edit, "lane-table-exemption", window, cx);
            }
        }
    }

    /// `enter`: opens the row at point; on a `stuck-holder` row, offers its actions.
    pub fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((title, choices)) = self.stuck_offer_at_point() {
            if choices.is_empty() {
                self.say("this line no longer holds anything someone waits for", cx);
            } else {
                cx.emit(SupervisionViewCommand::Offer { title, choices });
            }
            return;
        }
        match self.point_line().and_then(|line| line.target.clone()) {
            Some(Target::Open(target)) => match self.command_for(&target) {
                Some(command) => cx.emit(command),
                None => self.say("this row has nothing to open", cx),
            },
            Some(Target::AddCompatibility) => self.add_compatibility(window, cx),
            None => self.say(NOTHING_AT_POINT, cx),
        }
    }

    fn enabled(&mut self, cx: &mut Context<Self>) -> bool {
        if crate::supervision_commands::enabled(cx) {
            return true;
        }
        self.say(OFF_MESSAGE, cx);
        false
    }

    /// Shows the answer of `task` once it comes, then reads the rows again.
    fn finish(&mut self, task: Task<anyhow::Result<String>>, cx: &mut Context<Self>) {
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let message = match task.await {
                Ok(message) => message,
                Err(error) => format!("{error:#}"),
            };
            this.update(cx, |this, cx| {
                this.say(message, cx);
                this.refresh(cx);
            })
            .ok();
        })
        .detach();
    }

    /// `y` on an ask: stops every lane at its job boundary and restarts them, as the person at
    /// this keyboard. The roll coordinator's `apply` agrees to every pending ask.
    pub fn stop_and_restart(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.enabled(cx) {
            return;
        }
        let on_ask = matches!(
            self.point_line().and_then(|line| line.target.as_ref()),
            Some(Target::Open(OpenTarget::Ask { .. }))
        );
        if !on_ask {
            self.say("put the point on an ask to stop and restart", cx);
            return;
        }
        let ctx = keyboard_context(window, cx);
        let task = self.source.agree(ctx, cx);
        self.finish(task, cx);
    }

    /// "Add a compatibility declaration": writes the template into a new working copy, for the
    /// person to edit and land, and opens it.
    pub fn add_compatibility(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.enabled(cx) {
            return;
        }
        let existing = self.source.definition_text(DECLARATION_FILE);
        let Some(edit) = compatibility_template_if_missing(existing.as_deref()) else {
            self.say("the project has a compatibility declaration already", cx);
            return;
        };
        self.write_edit_and_open(edit, "compatibility-declaration", window, cx);
    }

    /// Writes `edit` into a new working copy called `name` as the person at this keyboard, and
    /// opens the file for them to edit and land.
    fn write_edit_and_open(
        &mut self,
        edit: FileEdit,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let author = keyboard_context(window, cx).author;
        let writing = self.source.write_edit(edit, name.to_string(), author, cx);
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let outcome = writing.await;
            this.update(cx, |this, cx| {
                match outcome {
                    Ok(path) => {
                        this.say(
                            format!("Written to {}; edit it and land it", path.display()),
                            cx,
                        );
                        cx.emit(SupervisionViewCommand::OpenFile(path));
                    }
                    Err(error) => this.say(format!("{error:#}"), cx),
                }
                this.refresh(cx);
            })
            .ok();
        })
        .detach();
    }
}

impl Focusable for SupervisionView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for SupervisionView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        let lines = self.lines.iter().enumerate().map(|(index, line)| {
            let selected = index == self.point && line.target.is_some();
            let color = match line.tone {
                Tone::Plain => Color::Default,
                Tone::Muted => Color::Muted,
                Tone::Warning => Color::Warning,
                Tone::Error => Color::Error,
            };
            let mut label = Label::new(line.text.clone()).color(color);
            if index == 0 {
                label = label.size(LabelSize::Large);
            }
            div()
                .id(("supervision-view-line", index))
                .px_2()
                .when(
                    line.section.is_some() && line.target.is_none() && !line.text.starts_with(' '),
                    |element| element.pt_2(),
                )
                .when(selected, |element| element.bg(colors.element_selected))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if this.selectable(index) {
                        this.point = index;
                        cx.notify();
                    }
                }))
                .child(label)
        });
        v_flex()
            .id("supervision-view")
            .key_context("SupervisionView")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &menu::SelectNext, _, cx| this.move_point(1, cx)))
            .on_action(cx.listener(|this, _: &menu::SelectPrevious, _, cx| this.move_point(-1, cx)))
            .on_action(
                cx.listener(|this, _: &supervision_view::Open, window, cx| this.open(window, cx)),
            )
            .on_action(cx.listener(|this, _: &supervision_view::Refresh, _, cx| this.refresh(cx)))
            .on_action(
                cx.listener(|this, _: &supervision_view::NextSection, _, cx| this.next_section(cx)),
            )
            .on_action(
                cx.listener(|this, _: &supervision_view::PreviousSection, _, cx| {
                    this.previous_section(cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &supervision_view::StopAndRestart, window, cx| {
                    this.stop_and_restart(window, cx)
                }),
            )
            .size_full()
            .overflow_y_scroll()
            .children(
                self.error
                    .clone()
                    .map(|error| div().p_2().child(Label::new(error).color(Color::Error))),
            )
            .children(lines)
            .children(self.message.clone().map(|message| {
                div()
                    .p_2()
                    .border_t_1()
                    .border_color(colors.border)
                    .child(Label::new(message).color(Color::Muted))
            }))
    }
}

impl Item for SupervisionView {
    type Event = ();

    fn major_mode(&self, _: &gpui::App) -> Option<bongos_buffers_model::ModeName> {
        Some(bongos_buffers_model::ModeName::new("supervision-mode"))
    }

    fn tab_content_text(&self, _detail: usize, _cx: &App) -> SharedString {
        "Supervision".into()
    }

    fn tab_icon(&self, _window: &Window, _cx: &App) -> Option<Icon> {
        Some(Icon::new(IconName::ListTree))
    }

    fn to_item_events(_event: &(), _f: &mut dyn FnMut(ItemEvent)) {}
}

/// Shows the Supervision view of `source` in the workspace: its open view, read again, or a new
/// item in the active pane. The view emits [`SupervisionViewCommand`]s, which the workspace
/// carries out.
pub fn show_supervision_view(
    source: Rc<dyn SupervisionSource>,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> gpui::Entity<SupervisionView> {
    let existing = workspace.items_of_type::<SupervisionView>(cx).next();
    if let Some(view) = existing {
        view.update(cx, |view, cx| view.refresh(cx));
        workspace.activate_item(&view, true, true, window, cx);
        return view;
    }
    let view = cx.new(|cx| SupervisionView::new(source, cx));
    cx.subscribe_in(&view, window, carry_out_command).detach();
    workspace.add_item_to_active_pane(Box::new(view.clone()), None, true, window, cx);
    view
}

fn carry_out_command(
    workspace: &mut Workspace,
    view: &gpui::Entity<SupervisionView>,
    command: &SupervisionViewCommand,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    match command {
        SupervisionViewCommand::OpenRun(run) => {
            bongos_workflow_ui::run_view::focus_run(run, workspace, window, cx)
        }
        SupervisionViewCommand::ShowText { title, text } => crate::supervision_commands::show_text(
            title.clone(),
            text.clone(),
            workspace,
            window,
            cx,
        ),
        SupervisionViewCommand::OpenFile(path) => {
            workspace
                .open_abs_path(path.clone(), workspace::OpenOptions::default(), window, cx)
                .detach();
        }
        SupervisionViewCommand::Offer { title, choices } => {
            let labels = choices.iter().map(StuckAction::label).collect();
            let choices = choices.clone();
            let view = view.clone();
            bongos_work::pick(
                workspace,
                title.clone(),
                labels,
                0,
                Box::new(move |index, _, window, cx| {
                    if let Some(choice) = choices.get(index) {
                        let choice = choice.clone();
                        view.update(cx, |view, cx| view.choose(choice, window, cx));
                    }
                }),
                window,
                cx,
            );
        }
        SupervisionViewCommand::Dispatch { action, run } => {
            if let Some(run) = run {
                bongos_workflow_ui::run_view::focus_run(run, workspace, window, cx);
            }
            match cx.build_action(action, None) {
                Ok(action) => window.dispatch_action(action, cx),
                Err(error) => log::error!("supervision: no command {action}: {error:#}"),
            }
        }
        SupervisionViewCommand::ShowLedger => {
            window.dispatch_action(
                Box::new(bongos_unattended_ui::ledger_view::ledger_view::Show),
                cx,
            );
        }
    }
}
