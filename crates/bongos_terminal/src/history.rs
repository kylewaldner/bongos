//! `terminal: history`: the focused terminal's captured commands in a modal. Pick one or more
//! (alt-m marks), then which stream, then where the text goes.
//!
//! Three sessions run in sequence (a fourth lists the open scratch buffers for "append"):
//!
//! 1. the records, newest first, with the command line, directory, exit status and start time;
//! 2. the stream (both, standard output or standard error; the last two only when every picked
//!    record has separable streams);
//! 3. the destination (a new scratch buffer, an open scratch buffer, the kill ring).
//!
//! The picked records go to [`output::deliver_to`], in run order. Privacy: the sessions keep no
//! history, the records are copied out of the store before the first session opens (the lock is
//! never held while a session is open), and nothing here logs a command line or output.

use std::path::Path;
use std::rc::Rc;

use bongos_minibuffer::{Candidate, CandidateCell, Column, Outcome, Session, Source, Value};
use bongos_terminal_capture::{CommandRecord, StreamChoice};
use gpui::{App, Context, WeakEntity, Window, actions};
use workspace::Workspace;

use crate::MINIBUFFER_NAME;
use crate::output::{self, Destination, focused_capture, snapshot_all, toast};

actions!(
    terminal,
    [
        /// Lists the focused terminal's commands. Pick some, then a stream, then a destination
        /// (a new scratch buffer, an open scratch buffer or the kill ring) for their output.
        History,
    ]
);

/// The destinations the third session offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DestinationOption {
    ScratchNew,
    ScratchAppend,
    KillRing,
}

/// The label of the exit column: the status, `running`, or `-` when none was reported.
pub fn exit_label(record: &CommandRecord) -> String {
    if record.is_running() {
        "running".to_string()
    } else {
        record
            .exit()
            .map_or_else(|| "-".to_string(), |exit| exit.to_string())
    }
}

/// The start time as `HH:MM:SS`, in the offset the record's clock gave (never the system's).
pub fn time_label(record: &CommandRecord) -> String {
    record.started().format("%H:%M:%S").to_string()
}

/// The directory with `home` shortened to `~`.
pub fn directory_label(directory: &Path, home: Option<&Path>) -> String {
    if let Some(home) = home
        && let Ok(rest) = directory.strip_prefix(home)
    {
        return if rest.as_os_str().is_empty() {
            "~".to_string()
        } else {
            format!("~/{}", rest.display())
        };
    }
    directory.display().to_string()
}

/// The columns after the command line: directory, exit status, start time.
pub fn columns() -> Vec<Column> {
    vec![Column::new(), Column::new().right_aligned(), Column::new()]
}

/// One row per record, newest first (`records` are oldest first, as the store keeps them). The
/// value of a row is the record's id, a `u64`. The command and the directory are narrowed.
pub fn rows(records: &[CommandRecord], home: Option<&Path>) -> Vec<Candidate> {
    records
        .iter()
        .rev()
        .map(|record| {
            Candidate::new(record.command().to_string(), record.id()).with_cells(vec![
                CandidateCell::filtered(directory_label(record.directory(), home)),
                CandidateCell::new(exit_label(record)),
                CandidateCell::new(time_label(record)),
            ])
        })
        .collect()
}

/// The streams to offer: both always, the single streams only when every record is separable.
pub fn stream_options(records: &[CommandRecord]) -> Vec<(&'static str, StreamChoice)> {
    let mut options = vec![("both streams", StreamChoice::Both)];
    if records.iter().all(CommandRecord::separable) {
        options.push(("standard output", StreamChoice::Stdout));
        options.push(("standard error", StreamChoice::Stderr));
    }
    options
}

/// The destinations to offer; appending only when a scratch buffer is open.
pub fn destination_options(has_open_scratch: bool) -> Vec<(&'static str, DestinationOption)> {
    let mut options = vec![("new scratch buffer", DestinationOption::ScratchNew)];
    if has_open_scratch {
        options.push((
            "append to a scratch buffer",
            DestinationOption::ScratchAppend,
        ));
    }
    options.push(("kill ring", DestinationOption::KillRing));
    options
}

/// The names of the open scratch buffers (never a file buffer).
pub fn open_scratch_names(cx: &App) -> Vec<String> {
    bongos_buffers_core::live::list(cx)
        .iter()
        .filter(|row| row.kind == "scratch")
        .map(|row| row.name.to_string())
        .collect()
}

/// The picked records from `snapshot`, by id, in run order (ascending id).
pub fn picked_records(records: &[CommandRecord], values: &[Value]) -> Vec<CommandRecord> {
    let ids: Vec<u64> = values
        .iter()
        .filter_map(|value| value.downcast_ref::<u64>().copied())
        .collect();
    let mut picked: Vec<CommandRecord> = records
        .iter()
        .filter(|record| ids.contains(&record.id()))
        .cloned()
        .collect();
    picked.sort_by_key(CommandRecord::id);
    picked
}

fn records_session(
    records: Rc<Vec<CommandRecord>>,
    integration_active: bool,
    workspace: WeakEntity<Workspace>,
) -> Session {
    let home = Some(util::paths::home_dir().clone());
    let candidates = rows(&records, home.as_deref());
    Session::completing_read(MINIBUFFER_NAME, "Terminal history: ")
        .source(Source::Fixed(candidates))
        .columns(columns())
        .no_history()
        .multi_pick(move |values, window, cx| {
            let picked = picked_records(&records, &values);
            if picked.is_empty() {
                return;
            }
            later(workspace.clone(), window, cx, move |ws, window, cx| {
                open_stream(ws, picked, integration_active, window, cx)
            });
        })
}

/// Runs `step` on the workspace once the current session has closed.
fn later(
    workspace: WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
    step: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
) {
    window
        .spawn(cx, async move |cx| {
            workspace.update_in(cx, step).ok();
        })
        .detach();
}

fn choice_session<T: Copy + Send + Sync + 'static>(
    prompt: &str,
    options: Vec<(&'static str, T)>,
    on_pick: impl FnOnce(T, &mut Window, &mut App) + 'static,
) -> Session {
    let candidates = options
        .into_iter()
        .map(|(label, value)| Candidate::new(label, value))
        .collect();
    Session::completing_read(MINIBUFFER_NAME, prompt.to_string())
        .source(Source::Fixed(candidates))
        .no_history()
        .on_confirm(move |outcome, window, cx| {
            if let Outcome::Candidate(value) = outcome
                && let Some(value) = value.downcast_ref::<T>().copied()
            {
                on_pick(value, window, cx);
            }
        })
}

fn open_stream(
    workspace: &mut Workspace,
    picked: Vec<CommandRecord>,
    integration_active: bool,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let weak = cx.entity().downgrade();
    let options = stream_options(&picked);
    let session = choice_session("Stream: ", options, move |choice, window, cx| {
        later(weak.clone(), window, cx, move |ws, window, cx| {
            open_destination(ws, picked, integration_active, choice, window, cx)
        });
    });
    bongos_minibuffer::open(workspace, session, window, cx);
}

fn open_destination(
    workspace: &mut Workspace,
    picked: Vec<CommandRecord>,
    integration_active: bool,
    choice: StreamChoice,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let weak = cx.entity().downgrade();
    let scratch = open_scratch_names(cx);
    let options = destination_options(!scratch.is_empty());
    let session = choice_session("Put the output in: ", options, move |option, window, cx| {
        let picked = picked.clone();
        let deliver = move |destination: Destination| {
            let picked = picked.clone();
            move |ws: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>| {
                output::deliver_to(
                    ws,
                    &picked,
                    integration_active,
                    choice,
                    destination,
                    window,
                    cx,
                )
            }
        };
        match option {
            DestinationOption::ScratchNew => {
                later(weak, window, cx, deliver(Destination::ScratchNew))
            }
            DestinationOption::KillRing => later(weak, window, cx, deliver(Destination::KillRing)),
            DestinationOption::ScratchAppend => {
                later(weak.clone(), window, cx, move |ws, window, cx| {
                    open_append(ws, scratch, deliver, window, cx)
                })
            }
        }
    });
    bongos_minibuffer::open(workspace, session, window, cx);
}

fn open_append<D>(
    workspace: &mut Workspace,
    names: Vec<String>,
    deliver: impl Fn(Destination) -> D + 'static,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) where
    D: FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
{
    let weak = cx.entity().downgrade();
    let candidates = names.into_iter().map(Candidate::text).collect();
    let session = Session::completing_read(MINIBUFFER_NAME, "Append to scratch buffer: ")
        .source(Source::Fixed(candidates))
        .no_history()
        .on_confirm(move |outcome, window, cx| {
            if let Outcome::Candidate(value) = outcome
                && let Some(name) = value.downcast_ref::<String>().cloned()
            {
                later(weak, window, cx, deliver(Destination::ScratchAppend(name)));
            }
        });
    bongos_minibuffer::open(workspace, session, window, cx);
}

/// Starts the history modal for the focused terminal.
pub fn history(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let handle = match focused_capture(workspace, cx) {
        Ok(handle) => handle,
        Err(message) => return toast(workspace, message.to_string(), cx),
    };
    let snapshot = snapshot_all(&handle);
    if snapshot.records.is_empty() {
        let message = output::plan(&[], snapshot.integration_active, StreamChoice::Both)
            .err()
            .unwrap_or_else(|| output::NO_COMMANDS.to_string());
        return toast(workspace, message, cx);
    }
    let session = records_session(
        Rc::new(snapshot.records),
        snapshot.integration_active,
        cx.entity().downgrade(),
    );
    bongos_minibuffer::open(workspace, session, window, cx);
}

pub(crate) fn register(workspace: &mut Workspace) {
    workspace.register_action(|workspace, _: &History, window, cx| history(workspace, window, cx));
}

#[cfg(test)]
#[path = "history_tests.rs"]
mod history_tests;
