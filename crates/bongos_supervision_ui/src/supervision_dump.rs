//! `supervision: dump` and `supervision: dump view`: supervision as text, for tests and the smoke
//! scenario, written to the logs directory.
//!
//! - `supervision: dump` writes `supervision.txt`: whether supervision, healing and the overrun
//!   cancel are on, the writer participant and each project it started (whether its snapshot
//!   timer and alert router run, and whether its watch snapshot and watcher host record exist),
//!   then the rows of the Supervision section of the settings page.
//! - `supervision: dump view` writes `supervision-view.txt`: the lines of the Supervision view
//!   (the open one, its row at point marked `>`; else the lines a new view would show for the only
//!   open project), then the same settings rows.
//!
//! Both run whatever `supervision.enabled` says, so a scenario can see that it is off.

use std::path::{Path, PathBuf};

use gpui::{App, Context, Global, Window, actions};
use settings::Settings as _;
use workspace::Workspace;

use crate::supervision_commands::show_toast;
use crate::supervision_view::{SupervisionView, lines_of};
use bongos_supervision::SupervisionSettings;
use bongos_supervision::sections::SupervisionSections;
use bongos_supervision::settings_rows::settings_rows;
use bongos_supervision::supervision_participant::system_clock;
use bongos_supervision::supervision_source::{
    SupervisionSource, compatibility_missing, only_source,
};
use bongos_supervision::watcher_host::HostPaths;
use bongos_supervision::writer_wiring::SupervisionWriter;

actions!(
    supervision,
    [
        /// Writes where supervision stands (settings, the snapshot writer, each project's
        /// watcher host) to `supervision.txt` in the logs folder, for debugging.
        Dump,
        /// Writes the rows of the Supervision view and of the supervision settings page to
        /// `supervision-view.txt` in the logs folder, for debugging.
        DumpView,
    ]
);

/// The file `supervision: dump` writes in the logs directory.
pub const DUMP_FILE: &str = "supervision.txt";
/// The file `supervision: dump view` writes in the logs directory.
pub const DUMP_VIEW_FILE: &str = "supervision-view.txt";

/// Where the dumps go instead of the logs directory, when set (tests).
pub struct DumpDir(pub PathBuf);

impl Global for DumpDir {}

fn on_off(on: bool) -> &'static str {
    if on { "on" } else { "off" }
}

/// The settings page's Supervision rows as text, a heading line first.
pub fn settings_text(cx: &App) -> String {
    let rows = settings_rows(cx);
    let mut out = match &rows.project {
        Some(project) => format!("settings (project {project}):\n"),
        None => "settings (no project):\n".to_string(),
    };
    for row in &rows.rows {
        out.push_str(&format!("  {}\n", row.line()));
    }
    out
}

/// The text of `supervision: dump`.
pub fn dump_text(cx: &App) -> String {
    let mut out = String::new();
    match SupervisionSettings::try_get(cx) {
        Some(settings) => {
            out.push_str(&format!("supervision: {}\n", on_off(settings.enabled)));
            out.push_str(&format!("heal: {}\n", on_off(settings.heal.enabled)));
            out.push_str(&format!(
                "overrun_cancel: {}\n",
                on_off(settings.heal.overrun_cancel)
            ));
        }
        None => out.push_str("supervision: not registered\n"),
    }
    match SupervisionWriter::get(cx) {
        None => out.push_str("writer: not registered\n"),
        Some(participant) => {
            out.push_str("writer: registered\n");
            let projects = participant.projects();
            if projects.is_empty() {
                out.push_str("  no project\n");
            }
            for status in projects {
                let paths = bongos_supervision::writer_wiring::state_dir_of(&status.project, cx)
                    .map(|state| HostPaths::new(&state));
                let exists = |path: Option<PathBuf>| {
                    if path.is_some_and(|path| path.exists()) {
                        "present"
                    } else {
                        "absent"
                    }
                };
                out.push_str(&format!(
                    "  project {}: snapshot timer {}, router {}, router timer {}, drained {}, \
                     snapshot {}, watcher host {}\n",
                    status.project,
                    on_off(status.writing),
                    on_off(status.router),
                    on_off(status.routing),
                    if status.drained { "yes" } else { "no" },
                    exists(paths.as_ref().map(HostPaths::snapshot)),
                    exists(paths.as_ref().map(HostPaths::host_json)),
                ));
            }
        }
    }
    out.push_str(&settings_text(cx));
    out
}

/// The lines of `view`, the row at point marked `>`.
pub fn view_text(view: &SupervisionView) -> String {
    let point = view.point_line().map(|line| line as *const _);
    let mut out = String::new();
    if let Some(error) = view.error() {
        out.push_str(&format!("error: {error}\n"));
    }
    for line in view.lines() {
        let mark = if Some(line as *const _) == point {
            ">"
        } else {
            " "
        };
        out.push_str(&format!("{mark} {}\n", line.text));
    }
    out
}

/// The lines a new Supervision view of `source` shows, none at point.
pub fn source_text(source: &dyn SupervisionSource, cx: &App) -> String {
    match source.input(system_clock()(), cx) {
        Ok(input) => {
            let sections = SupervisionSections::build(&input);
            lines_of(&sections, compatibility_missing(source))
                .iter()
                .map(|line| format!("  {}\n", line.text))
                .collect()
        }
        Err(error) => format!("error: {error:#}\n"),
    }
}

/// The text of `supervision: dump view` for `workspace`.
pub fn dump_view_text(workspace: &Workspace, cx: &App) -> String {
    let mut out = String::from("view:\n");
    match workspace.items_of_type::<SupervisionView>(cx).next() {
        Some(view) => out.push_str(&view_text(view.read(cx))),
        None => match only_source(cx) {
            Some(source) => out.push_str(&source_text(&source, cx)),
            None => out.push_str("  no project\n"),
        },
    }
    out.push_str(&settings_text(cx));
    out
}

fn write(text: &str, dir: &Path, file: &str) -> anyhow::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join(file);
    std::fs::write(&path, text)?;
    Ok(path)
}

fn dump_dir(cx: &App) -> PathBuf {
    cx.try_global::<DumpDir>()
        .map_or_else(|| paths::logs_dir().clone(), |dir| dir.0.clone())
}

/// Writes `text` to `file` in the dump folder (the logs folder unless a test set [`DumpDir`]).
pub fn write_dump(text: &str, file: &str, cx: &App) -> anyhow::Result<PathBuf> {
    write(text, &dump_dir(cx), file)
}

fn write_and_say(text: &str, file: &str, workspace: &mut Workspace, cx: &mut Context<Workspace>) {
    let message = match write(text, &dump_dir(cx), file) {
        Ok(path) => format!("Wrote {}", path.display()),
        Err(error) => format!("Could not write {file}: {error}"),
    };
    show_toast(workspace, &message, cx);
}

/// Writes the text `text_of` makes once the only open project's definitions are read (off the
/// main thread).
fn dump_when_read(
    file: &'static str,
    text_of: fn(&Workspace, &App) -> String,
    cx: &mut Context<Workspace>,
) {
    let reading = only_source(cx).map(|source| source.read_definitions(cx));
    cx.spawn(async move |workspace, cx| {
        if let Some(reading) = reading {
            reading.await;
        }
        workspace
            .update(cx, |workspace, cx| {
                let text = text_of(workspace, cx);
                write_and_say(&text, file, workspace, cx);
            })
            .ok();
    })
    .detach();
}

fn dump_action(_: &mut Workspace, _: &Dump, _: &mut Window, cx: &mut Context<Workspace>) {
    dump_when_read(DUMP_FILE, |_, cx| dump_text(cx), cx);
}

fn dump_view_action(
    _: &mut Workspace,
    _: &DumpView,
    _: &mut Window,
    cx: &mut Context<Workspace>,
) {
    dump_when_read(DUMP_VIEW_FILE, dump_view_text, cx);
}

/// Registers the dump actions on a workspace.
pub fn register(workspace: &mut Workspace) {
    workspace.register_action(dump_action);
    workspace.register_action(dump_view_action);
}
