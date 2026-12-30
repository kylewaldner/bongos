//! The Confinement text of the settings editor: the promise, the platform statement, the notes for
//! each switch that is off, and the approvals caveat, drawn after the first `confinement.*` row.
//! The rows follow the two switches (`confinement.agent_steps`, `confinement.task_checks`), and
//! `settings editor: dump confinement` writes the same text to the logs directory for the smoke
//! scenarios, with no window needed.

use std::cell::Cell;
use std::io;
use std::path::Path;
use std::rc::Rc;

use bongos_confine::{Platform, Promise, SandboxAvailability};
use bongos_core::fs::{FileMode, WriteOptions, write_atomic_checked_with_options};
use bongos_settings_editor::{ExtraRow, ExtraRows, Placement, register_extra_source};
use gpui::{App, BorrowAppContext as _, actions};
use settings::SettingsStore;
use ui::{Color, Label, LabelCommon as _, LabelSize, prelude::*};

actions!(
    settings_editor,
    [
        /// Writes the Confinement text of the settings editor to the logs directory.
        DumpConfinement
    ]
);

/// The first `confinement.*` row; every row of the text follows it.
pub(crate) const FIRST_ROW: &str = "confinement.agent_steps";

/// The file `settings editor: dump confinement` writes, in the logs directory.
pub(crate) const DUMP_FILE: &str = "settings-confinement.txt";

const PROMISE_ANCHOR: &str = "confinement.promise";
const STATEMENT_ANCHORS: [&str; 3] = [
    "confinement.statement.0",
    "confinement.statement.1",
    "confinement.statement.2",
];
const NOTE_ANCHORS: [&str; 2] = [
    "confinement.note.agent_steps",
    "confinement.note.task_checks",
];
const CAVEAT_ANCHOR: &str = "confinement.caveat";

/// The two confinement switches as the settings now stand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Switches {
    pub agent_steps: bool,
    pub task_checks: bool,
}

impl Switches {
    /// `confinement.agent_steps` and `confinement.task_checks`, each at its default (off and on)
    /// when the settings do not say.
    pub(crate) fn of(cx: &App) -> Self {
        let confinement = cx
            .try_global::<SettingsStore>()
            .and_then(|store| store.merged_settings().confinement.as_ref());
        Self {
            agent_steps: confinement
                .and_then(|confinement| confinement.agent_steps)
                .unwrap_or(false),
            task_checks: confinement
                .and_then(|confinement| confinement.task_checks)
                .unwrap_or(true),
        }
    }
}

/// What the rows say.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Text {
    pub promise: Promise,
    /// The platform statement.
    pub statement: Vec<&'static str>,
    /// One note for each switch that is off.
    pub notes: Vec<&'static str>,
    pub caveat: Option<&'static str>,
}

impl Text {
    pub(crate) fn new(
        switches: Switches,
        platform: Platform,
        availability: SandboxAvailability,
    ) -> Self {
        let sandbox = availability == SandboxAvailability::Available;
        let statement_platform = match platform {
            Platform::Linux => bongos_approvals_model::Platform::Linux,
            Platform::MacOs => bongos_approvals_model::Platform::MacOs,
            Platform::Other => bongos_approvals_model::Platform::Other,
        };
        Self {
            promise: bongos_confine::promise(platform, availability),
            statement: bongos_approvals_model::promise(
                statement_platform,
                sandbox,
                switches.agent_steps,
            ),
            notes: bongos_confine::switch_off_notes(switches.agent_steps, switches.task_checks),
            // Chat agents are never confined, so the caveat holds whatever the switch says.
            caveat: bongos_approvals_model::caveat(switches.agent_steps, false),
        }
    }

    /// The text for this machine and the settings now.
    pub(crate) fn now(cx: &App) -> Self {
        Self::new(Switches::of(cx), Platform::current(), availability(cx))
    }

    /// The titles of the rows, in the order they are drawn: the promise, the statement, the notes,
    /// the caveat.
    #[cfg(test)]
    pub(crate) fn titles(&self) -> Vec<&'static str> {
        let mut titles = vec![self.promise.title];
        titles.extend(&self.statement);
        titles.extend(&self.notes);
        titles.extend(self.caveat);
        titles
    }

    fn rows(&self) -> Vec<ExtraRow> {
        let mut rows = vec![row(
            PROMISE_ANCHOR,
            self.promise.title,
            Some(self.promise.body),
        )];
        rows.extend(
            STATEMENT_ANCHORS
                .into_iter()
                .zip(&self.statement)
                .map(|(anchor, line)| row(anchor, *line, None)),
        );
        rows.extend(
            NOTE_ANCHORS
                .into_iter()
                .zip(&self.notes)
                .map(|(anchor, note)| row(anchor, *note, None)),
        );
        rows.extend(self.caveat.map(|caveat| row(CAVEAT_ANCHOR, caveat, None)));
        rows
    }

    /// The text `settings editor: dump confinement` writes: the lines as the rows hold them, the two
    /// switches where their rows are, and the switches' values.
    pub(crate) fn dump(&self, switches: Switches) -> String {
        let mut text = String::from("confinement section\n");
        text.push_str(&format!("line: {}\n", self.promise.title));
        text.push_str(&format!("body: {}\n", self.promise.body));
        for line in &self.statement {
            text.push_str(&format!("line: {line}\n"));
        }
        text.push_str("switch: Confine Agent Steps\n");
        text.push_str("switch: Confine Task Checks\n");
        for note in &self.notes {
            text.push_str(&format!("line: {note}\n"));
        }
        if let Some(caveat) = self.caveat {
            text.push_str(&format!("line: {caveat}\n"));
            text.push_str(&format!("approval caveat: {caveat}\n"));
        }
        text.push_str(&format!(
            "confinement.agent_steps: {}\n",
            switches.agent_steps
        ));
        text.push_str(&format!(
            "confinement.task_checks: {}\n",
            switches.task_checks
        ));
        text
    }
}

fn row(anchor: &'static str, title: &'static str, body: Option<&'static str>) -> ExtraRow {
    ExtraRow {
        anchor,
        placement: Placement::AfterRow(FIRST_ROW),
        label: title.into(),
        render: Rc::new(move |_, _| {
            v_flex()
                .id(anchor)
                .min_w_0()
                .gap_1()
                .child(Label::new(title))
                .children(
                    body.map(|body| Label::new(body).size(LabelSize::Small).color(Color::Muted)),
                )
                .into_any_element()
        }),
    }
}

/// Whether the sandbox can run here. Tests replace the probe, which runs a program.
fn availability(_cx: &App) -> SandboxAvailability {
    #[cfg(test)]
    if let Some(probe) = _cx.try_global::<TestAvailability>() {
        return probe.0;
    }
    bongos_confine::sandbox_availability()
}

/// The availability a test gives the rows in place of the probe.
#[cfg(test)]
pub(crate) struct TestAvailability(pub SandboxAvailability);

#[cfg(test)]
impl gpui::Global for TestAvailability {}

pub(crate) fn init(cx: &mut App) {
    // The probe runs a program once per process; do it before the first draw needs it.
    #[cfg(not(test))]
    cx.background_spawn(async {
        bongos_confine::sandbox_availability();
    })
    .detach();
    register(cx);
    cx.on_action(|_: &DumpConfinement, cx| dump(cx));
}

/// Adds the rows to the editor and redraws open editors when either switch changes.
pub(crate) fn register(cx: &mut App) {
    register_extra_source(Rc::new(|cx| Text::now(cx).rows()), cx);
    let last = Cell::new(Switches::of(cx));
    cx.observe_global::<SettingsStore>(move |cx| {
        let now = Switches::of(cx);
        if last.replace(now) != now {
            cx.update_default_global::<ExtraRows, _>(|_, _| {});
        }
    })
    .detach();
}

fn dump(cx: &mut App) {
    if let Err(error) = dump_into(paths::logs_dir(), cx) {
        log::error!("settings: cannot write {DUMP_FILE}: {error}");
    }
}

/// Writes the dump into `dir`.
pub(crate) fn dump_into(dir: &Path, cx: &App) -> io::Result<()> {
    let text = Text::now(cx).dump(Switches::of(cx));
    write_dump(dir, &text, || Ok(()))
}

/// Replaces the dump file in `dir` with `text`: a whole file or the old one, never part of a file.
/// `check` runs after the new file is written and before it replaces the old one. A failure leaves
/// the old file as it was and no temporary file behind. Each call writes its own temporary file, so
/// dumps at the same time each rename a whole file.
pub(crate) fn write_dump(
    dir: &Path,
    text: &str,
    check: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    write_atomic_checked_with_options(
        &dir.join(DUMP_FILE),
        text.as_bytes(),
        WriteOptions {
            mode: FileMode::KeepOrUmask,
        },
        check,
    )
}
