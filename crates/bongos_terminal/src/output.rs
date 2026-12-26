//! The output commands: the last command's captured output, as plain text, to the kill ring or a
//! new scratch buffer, and `terminal: clear captured output`.
//!
//! The actions work on the focused terminal, else the first terminal of the active pane, else the
//! first terminal of any pane. They are bound under `C-c t` in the Emacs keymaps.
//!
//! Privacy: captured output is memory-only. The kill ring entry is pushed with
//! [`editor::kill_ring::push_unpersisted_text`], so it never reaches the kill ring's saved JSON
//! (the session database) and no persisting consumer yanks it. The scratch buffer is discardable,
//! so the session stores no text. File buffers are never offered. Nothing here logs output, and a
//! message names sizes and buffers, never text.
//!
//! The store's lock is held only to copy the records out ([`snapshot_last`]); delivery works on the
//! copy, so a command that finishes meanwhile is not in it and no lock is held while the text is
//! stripped or pushed.

use bongos_buffers::api::{self, OpenOptions};
use bongos_terminal_capture::{
    CaptureHandle, CommandRecord, Delivery, Note, StreamChoice, deliver,
};
use bongos_work::show_toast;
use gpui::{App, Context, Window, actions};
use terminal_view::TerminalView;
use workspace::Workspace;

actions!(
    terminal,
    [
        /// Pushes the last command's standard output onto the kill ring. The entry is never saved.
        OutputToKillRingStdout,
        /// Pushes the last command's error output onto the kill ring. The entry is never saved.
        OutputToKillRingStderr,
        /// Pushes the last command's output (both streams) onto the kill ring. The entry is never
        /// saved.
        OutputToKillRingBoth,
        /// Puts the last command's standard output in a new scratch buffer.
        OutputToScratchStdout,
        /// Puts the last command's error output in a new scratch buffer.
        OutputToScratchStderr,
        /// Puts the last command's output (both streams) in a new scratch buffer.
        OutputToScratchBoth,
        /// Forgets every captured command and its output in the focused terminal.
        ClearCapturedOutput,
    ]
);

/// The base name of the scratch buffers output goes to.
pub const SCRATCH_BASE_NAME: &str = "*terminal output*";

pub const NO_TERMINAL: &str = "no terminal";
/// A terminal exists but has no capture store (shell integration off or an unsupported shell).
pub const NO_BOUNDARIES: &str = "no command boundaries in this shell";
pub const NO_COMMANDS: &str = "no commands yet";
pub const NO_MARKS: &str = "no commands recorded: shell integration is not active in this terminal";
pub const NO_OUTPUT: &str = "the command produced no output";
pub const RUNNING_EMPTY: &str = "command still running, no output yet";
pub const FULL_SCREEN: &str = "full-screen program, no output";
pub const NOT_SEPARABLE: &str = "this command's streams cannot be told apart, use both";
pub const RUNNING_SUFFIX: &str = "command still running, output so far";

/// Where a delivery goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Destination {
    /// The kill ring, as an entry that is never saved.
    KillRing,
    /// A new scratch buffer named `*terminal output*`, `*terminal output<2>*`, ...
    ScratchNew,
    /// Appends to the open scratch buffer of this name (never a file buffer). The hand-off for
    /// the history modal's append-to-buffer picker: it offers the scratch buffers and passes the
    /// picked name. A name that is not an open scratch buffer is refused with a toast, and the
    /// kill ring is never touched.
    ScratchAppend(String),
}

/// What a snapshot of a terminal's store held.
#[derive(Clone)]
pub struct Snapshot {
    pub records: Vec<CommandRecord>,
    pub integration_active: bool,
}

// By hand: the derived `Debug` would print the captured output.
impl std::fmt::Debug for Snapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Snapshot")
            .field("records", &self.records.len())
            .field("integration_active", &self.integration_active)
            .finish()
    }
}

/// Copies the last record out of the store and releases the lock before returning.
pub fn snapshot_last(handle: &CaptureHandle) -> Snapshot {
    let store = handle.lock();
    Snapshot {
        records: store.last().cloned().into_iter().collect(),
        integration_active: store.integration_active(),
    }
}

/// Copies every record out of the store, oldest first, and releases the lock before returning.
pub fn snapshot_all(handle: &CaptureHandle) -> Snapshot {
    let store = handle.lock();
    Snapshot {
        records: store.records().cloned().collect(),
        integration_active: store.integration_active(),
    }
}

/// The text to deliver and what to say about it.
#[derive(Clone, PartialEq, Eq)]
pub struct Plan {
    pub text: String,
    /// Notes to add after the destination message (a running command).
    pub notes: Vec<&'static str>,
}

// By hand: the derived `Debug` would print the captured output.
impl std::fmt::Debug for Plan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Plan")
            .field("text_bytes", &self.text.len())
            .field("notes", &self.notes)
            .finish()
    }
}

fn note_text(note: Note) -> &'static str {
    match note {
        Note::Running => RUNNING_SUFFIX,
        Note::FullScreen => FULL_SCREEN,
        Note::NotSeparable => NOT_SEPARABLE,
    }
}

/// Plain text of `records` for `choice`, or the message that says why there is none.
/// `integration_active` tells an empty store apart from a terminal that sends no marks.
pub fn plan(
    records: &[CommandRecord],
    integration_active: bool,
    choice: StreamChoice,
) -> Result<Plan, String> {
    if records.is_empty() {
        return Err(if integration_active {
            NO_COMMANDS
        } else {
            NO_MARKS
        }
        .to_string());
    }
    let Delivery { text, notes } = deliver(records, choice);
    let single = records.len() == 1;
    if single {
        for note in &notes {
            match note {
                Note::FullScreen => return Err(FULL_SCREEN.to_string()),
                Note::NotSeparable => return Err(NOT_SEPARABLE.to_string()),
                Note::Running => {}
            }
        }
        if text.is_empty() {
            return Err(if notes.contains(&Note::Running) {
                RUNNING_EMPTY
            } else {
                NO_OUTPUT
            }
            .to_string());
        }
    }
    Ok(Plan {
        text,
        notes: notes.into_iter().map(note_text).collect(),
    })
}

fn size(text: &str) -> String {
    let lines = text.lines().count();
    format!(
        "{} bytes, {lines} {}",
        text.len(),
        if lines == 1 { "line" } else { "lines" }
    )
}

fn with_notes(mut message: String, notes: &[&'static str]) -> String {
    for note in notes {
        message.push_str("; ");
        message.push_str(note);
    }
    message
}

/// The first name of `*terminal output*`, `*terminal output<2>*`, ... for which `exists` is false.
pub fn unique_scratch_name(exists: impl Fn(&str) -> bool) -> String {
    let mut name = SCRATCH_BASE_NAME.to_string();
    let mut n = 2;
    while exists(&name) {
        name = format!("*terminal output<{n}>*");
        n += 1;
    }
    name
}

/// Pushes the plan's text on the kill ring, never saved. Returns the message.
pub fn push_to_kill_ring(plan: &Plan, cx: &mut App) -> String {
    editor::kill_ring::push_unpersisted_text(plan.text.clone(), cx);
    with_notes(
        format!(
            "Pushed terminal output to the kill ring ({})",
            size(&plan.text)
        ),
        &plan.notes,
    )
}

/// Delivers `records` in `choice` to `destination`, then tells the user the outcome in a toast.
/// Step 13's history modal calls this with the records it picked.
pub fn deliver_to(
    workspace: &mut Workspace,
    records: &[CommandRecord],
    integration_active: bool,
    choice: StreamChoice,
    destination: Destination,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let plan = match plan(records, integration_active, choice) {
        Ok(plan) => plan,
        Err(message) => return toast(workspace, message, cx),
    };
    match destination {
        Destination::KillRing => {
            let message = push_to_kill_ring(&plan, cx);
            toast(workspace, message, cx);
        }
        Destination::ScratchNew => {
            let name = unique_scratch_name(|name| api::exists(name, cx));
            if api::open(workspace, &name, OpenOptions::default(), window, cx).is_none() {
                return toast(
                    workspace,
                    "could not open a scratch buffer for the output".to_string(),
                    cx,
                );
            }
            append_to_scratch(name, plan, window, cx);
        }
        Destination::ScratchAppend(name) => {
            if !is_open_scratch(&name, cx) {
                return toast(
                    workspace,
                    format!("{name} is not an open scratch buffer; the kill ring is unchanged"),
                    cx,
                );
            }
            append_to_scratch(name, plan, window, cx);
        }
    }
}

/// Whether `name` is an open scratch buffer: in the scratch registry and listed on the live
/// registry as a scratch kind, so never a file buffer that happens to share the name.
fn is_open_scratch(name: &str, cx: &App) -> bool {
    api::exists(name, cx)
        && bongos_buffers_core::live::list(cx)
            .iter()
            .any(|row| row.kind == "scratch" && row.name.as_ref() == name)
}

/// Shows `message`; under test it is also kept for [`LastToast`].
pub(crate) fn toast(workspace: &mut Workspace, message: String, cx: &mut Context<Workspace>) {
    #[cfg(test)]
    cx.set_global(LastToast(message.clone()));
    show_toast(workspace, message, cx);
}

/// The last message [`toast`] showed, for tests.
#[cfg(test)]
pub(crate) struct LastToast(pub(crate) String);

#[cfg(test)]
impl gpui::Global for LastToast {}

fn append_to_scratch(name: String, plan: Plan, window: &mut Window, cx: &mut Context<Workspace>) {
    let appended = api::append(&cx.entity(), &name, plan.text.clone(), cx);
    cx.spawn_in(window, async move |this, cx| {
        let result = appended.await;
        this.update_in(cx, |workspace, window, cx| match result {
            Ok(()) => {
                api::reveal(workspace, &name, window, cx);
                let message = with_notes(
                    format!("Put terminal output in {name} ({})", size(&plan.text)),
                    &plan.notes,
                );
                toast(workspace, message, cx);
            }
            Err(_) => toast(
                workspace,
                format!("could not put the output in {name}; the kill ring is unchanged"),
                cx,
            ),
        })
        .ok();
    })
    .detach();
}

/// The capture handle of the focused terminal: the active item of the active pane when it is a
/// terminal, else the terminal focused most recently (when it is still alive, even without a
/// pane), else the first terminal of the active pane, else the first of any pane. The error is
/// the message to show: [`NO_TERMINAL`] when there is no terminal, [`NO_BOUNDARIES`] when the
/// terminal has no capture store.
pub(crate) fn focused_capture(
    workspace: &Workspace,
    cx: &App,
) -> Result<CaptureHandle, &'static str> {
    let active = workspace.active_pane().read(cx);
    let from_view = |view: gpui::Entity<TerminalView>| {
        view.read(cx)
            .terminal()
            .read(cx)
            .capture()
            .ok_or(NO_BOUNDARIES)
    };
    if let Some(view) = active
        .active_item()
        .and_then(|item| item.downcast::<TerminalView>())
    {
        return from_view(view);
    }
    if let Some(view) = terminal_view::terminals::last_focused_terminal_view(workspace, cx) {
        return from_view(view);
    }
    let in_pane = |pane: &gpui::Entity<workspace::Pane>| {
        pane.read(cx)
            .items()
            .find_map(|item| item.downcast::<TerminalView>())
    };
    in_pane(workspace.active_pane())
        .or_else(|| workspace.panes().iter().find_map(in_pane))
        .map_or(Err(NO_TERMINAL), from_view)
}

fn output_command(
    workspace: &mut Workspace,
    choice: StreamChoice,
    destination: Destination,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let handle = match focused_capture(workspace, cx) {
        Ok(handle) => handle,
        Err(message) => return toast(workspace, message.to_string(), cx),
    };
    let snapshot = snapshot_last(&handle);
    deliver_to(
        workspace,
        &snapshot.records,
        snapshot.integration_active,
        choice,
        destination,
        window,
        cx,
    );
}

pub(crate) fn register(workspace: &mut Workspace) {
    macro_rules! output_action {
        ($workspace:expr, $action:ty, $choice:expr, $destination:expr) => {
            $workspace.register_action(|workspace, _: &$action, window, cx| {
                output_command(workspace, $choice, $destination, window, cx)
            });
        };
    }
    use Destination::{KillRing, ScratchNew};
    use StreamChoice::{Both, Stderr, Stdout};
    output_action!(workspace, OutputToKillRingStdout, Stdout, KillRing);
    output_action!(workspace, OutputToKillRingStderr, Stderr, KillRing);
    output_action!(workspace, OutputToKillRingBoth, Both, KillRing);
    output_action!(workspace, OutputToScratchStdout, Stdout, ScratchNew);
    output_action!(workspace, OutputToScratchStderr, Stderr, ScratchNew);
    output_action!(workspace, OutputToScratchBoth, Both, ScratchNew);
    workspace.register_action(|workspace, _: &ClearCapturedOutput, _, cx| {
        let message = match focused_capture(workspace, cx) {
            Ok(handle) => {
                handle.lock().clear();
                "Cleared the captured terminal output".to_string()
            }
            Err(message) => message.to_string(),
        };
        toast(workspace, message, cx);
    });
}

#[cfg(test)]
#[path = "output_tests.rs"]
mod output_tests;
