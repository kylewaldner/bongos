//! The actions that open and drive the supervision view: `supervision: show`,
//! `supervision: hand off`, `heal: show log`, `watch: add`, `watch: list`, `watch: stop`,
//! `watch: wake mode` and `watch: toggle mute`.
//!
//! None of them writes state here: the wake mode and the mutes go to the writer as host commands
//! (run in this process when this window is the writer), and `watch: add` and `watch: stop` write
//! a declaration into a working copy the person edits and lands. They are hidden from the command
//! palette while `supervision.enabled` is false ([`crate::heal_command::init_palette`] hides
//! [`action_types`] with the heal actions) and say so in a toast when run anyway.

use std::any::TypeId;
use std::rc::Rc;

use bongos_supervision_model::heal::HealLogRow;
use bongos_supervision_model::router;
use bongos_supervision_model::router_delivery::format_time;
use bongos_unattended_ui::decision_command::{ONE_PROJECT_MESSAGE, keyboard_context};
use gpui::{App, Context, Window, actions};
use serde_json::Value;
use settings::Settings as _;
use workspace::notifications::NotificationId;
use workspace::{OpenOptions, Toast, Workspace};

use crate::heal_command::{HealCommand, OFF_MESSAGE};
use crate::supervision_view::{Section, show_supervision_view};
use bongos_supervision::SupervisionSettings;
use bongos_supervision::declaration_edit::{FileEdit, WatcherSource, watch_add, watch_stop};
use bongos_supervision::supervision_source::{StoreSupervision, SupervisionSource, only_source};
use bongos_supervision::watch::supervision_participant::system_clock;
use bongos_supervision::watch::watcher_folder::{SHIPPED_DECLARATIONS, WATCHERS_FOLDER};

actions!(
    supervision,
    [
        /// Opens the Supervision view of the project.
        Show,
        /// Writes the hand-off note of where supervision stands and opens it.
        HandOff,
    ]
);

actions!(
    heal,
    [
        /// Shows every heal of the project, newest first, with the change each made.
        ShowLog,
        /// Copies the definition the heal in front healed into your user-level workflows, or
        /// writes a patch for the shipped default.
        Promote,
    ]
);

actions!(
    watch,
    [
        /// Adds a watcher: a declaration, turned off, in a working copy to edit and land.
        Add,
        /// Lists the watchers and when each last reported.
        List,
        /// Turns a watcher off: its declaration is written into a working copy to land.
        Stop,
        /// Switches the wake mode between alerts and jobs.
        WakeMode,
        /// Mutes the alerts of the run in front, or unmutes them.
        ToggleMute,
    ]
);

/// What `watch: toggle mute` says when it finds no run.
pub const NO_RUN_MESSAGE: &str = "Open the run view of a run to mute or unmute its alerts";

/// Whether `supervision.enabled` is on.
pub fn enabled(cx: &App) -> bool {
    SupervisionSettings::try_get(cx).is_some_and(|settings| settings.enabled)
}

/// The actions of this module, for hiding them from the command palette.
pub fn action_types() -> Vec<TypeId> {
    vec![
        TypeId::of::<Show>(),
        TypeId::of::<HandOff>(),
        TypeId::of::<ShowLog>(),
        TypeId::of::<Promote>(),
        TypeId::of::<Add>(),
        TypeId::of::<List>(),
        TypeId::of::<Stop>(),
        TypeId::of::<WakeMode>(),
        TypeId::of::<ToggleMute>(),
    ]
}

/// The text of the shipped declaration of the watcher `name`.
pub fn shipped_declaration_text(name: &str) -> Option<String> {
    let path = format!("{WATCHERS_FOLDER}/{name}.toml");
    SHIPPED_DECLARATIONS
        .iter()
        .find(|file| file.path == path)
        .map(|file| file.contents.to_string())
}

/// The text of `heal: show log`: a block per row of `log`, newest first, with the time, run,
/// workflow, key, class, cause, action, cost and outcome of the heal and `diff_of` its change.
pub fn heal_log_text(log: &[(u64, HealLogRow)], diff_of: &dyn Fn(&HealLogRow) -> String) -> String {
    if log.is_empty() {
        return "No heals yet\n".to_string();
    }
    let mut rows: Vec<&(u64, HealLogRow)> = log.iter().collect();
    rows.sort_by_key(|(n, _)| std::cmp::Reverse(*n));
    let mut out = String::new();
    for (n, row) in rows {
        let or_none = |text: &str| {
            if text.is_empty() {
                "none".to_string()
            } else {
                text.to_string()
            }
        };
        out.push_str(&format!(
            "## Heal {n}\n\ntime: {}\nrun: {}\nworkflow: {}\nclass: {}\nkey: {}\ncause: {}\n\
             action: {}\ncost: ${:.2}\noutcome: {}\n\ndiff:\n{}\n\n",
            format_time(row.at),
            row.run,
            row.workflow,
            or_none(&row.class),
            row.key,
            or_none(&row.cause),
            row.action,
            row.cost_usd,
            or_none(&row.outcome),
            diff_of(row).trim_end(),
        ));
    }
    out
}

/// Opens `text` in a read-only buffer titled `title`.
pub fn show_text(
    title: String,
    text: String,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let body = text.clone();
    bongos_work::open_following_text(
        workspace,
        title,
        text,
        move |_| (body.clone(), true),
        window,
        cx,
    );
}

pub(crate) fn show_toast(workspace: &mut Workspace, message: &str, cx: &mut Context<Workspace>) {
    struct SupervisionToast;
    workspace.show_toast(
        Toast::new(
            NotificationId::unique::<SupervisionToast>(),
            message.to_string(),
        ),
        cx,
    );
}

/// The source of the only project repository open, or a toast that says why there is none.
pub(crate) fn source_or_toast(
    workspace: &mut Workspace,
    cx: &mut Context<Workspace>,
) -> Option<Rc<StoreSupervision>> {
    if !enabled(cx) {
        show_toast(workspace, OFF_MESSAGE, cx);
        return None;
    }
    let source = only_source(cx);
    if source.is_none() {
        show_toast(workspace, ONE_PROJECT_MESSAGE, cx);
    }
    source.map(Rc::new)
}

/// Sends `command` and toasts what the writer answered; `then` gets the answer.
pub(crate) fn send_and_say(
    source: &dyn SupervisionSource,
    command: HealCommand,
    then: impl FnOnce(&mut Workspace, &Value, &mut Window, &mut Context<Workspace>) + 'static,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sending = source.send(&command, cx);
    cx.spawn_in(window, async move |workspace, cx| {
        let answer = sending.await;
        workspace
            .update_in(cx, |workspace, window, cx| match answer {
                Ok(answer) => {
                    show_toast(
                        workspace,
                        &bongos_supervision::supervision_source::message_of(&answer),
                        cx,
                    );
                    then(workspace, &answer, window, cx);
                }
                Err(error) => show_toast(workspace, &format!("{error:#}"), cx),
            })
            .ok();
    })
    .detach();
}

fn show_action(
    workspace: &mut Workspace,
    _: &Show,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if let Some(source) = source_or_toast(workspace, cx) {
        show_supervision_view(source, workspace, window, cx);
    }
}

fn hand_off_action(
    workspace: &mut Workspace,
    _: &HandOff,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(source) = source_or_toast(workspace, cx) else {
        return;
    };
    send_and_say(
        source.as_ref(),
        HealCommand::HandOff,
        |workspace, answer, window, cx| {
            if let Some(path) = answer.get("path").and_then(Value::as_str) {
                workspace
                    .open_abs_path(path.into(), OpenOptions::default(), window, cx)
                    .detach();
            }
        },
        window,
        cx,
    );
}

fn show_log_action(
    workspace: &mut Workspace,
    _: &ShowLog,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(source) = source_or_toast(workspace, cx) else {
        return;
    };
    match source.input(system_clock()(), cx) {
        Ok(input) => {
            let text = heal_log_text(&input.rows.log, &|row| source.heal_diff(row));
            show_text("Heal log".to_string(), text, workspace, window, cx);
        }
        Err(error) => show_toast(workspace, &format!("{error:#}"), cx),
    }
}

/// Writes `edit` into a new working copy called `name` and opens the file.
fn write_edit_and_open(
    source: Rc<StoreSupervision>,
    edit: FileEdit,
    name: String,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let author = keyboard_context(window, cx).author;
    let writing = source.write_edit(edit, name, author, cx);
    cx.spawn_in(window, async move |workspace, cx| {
        let outcome = writing.await;
        workspace
            .update_in(cx, |workspace, window, cx| match outcome {
                Ok(path) => {
                    show_toast(
                        workspace,
                        &format!("Written to {}; edit it and land it", path.display()),
                        cx,
                    );
                    workspace
                        .open_abs_path(path, OpenOptions::default(), window, cx)
                        .detach();
                }
                Err(error) => show_toast(workspace, &format!("{error:#}"), cx),
            })
            .ok();
    })
    .detach();
}

/// What `watch: add` makes of the text the person typed: a built-in's name, or a name and the
/// script (`watchers/<file>`) it runs.
pub fn parse_watch_add(text: &str) -> Result<(String, WatcherSource), String> {
    let mut words = text.split_whitespace();
    match (words.next(), words.next(), words.next()) {
        (Some(builtin), None, None) => Ok((
            builtin.to_string(),
            WatcherSource::Builtin(builtin.to_string()),
        )),
        (Some(name), Some(script), None) => {
            Ok((name.to_string(), WatcherSource::Script(script.to_string())))
        }
        _ => Err("say a built-in's name, or a name and a script under watchers/".to_string()),
    }
}

fn add_action(
    workspace: &mut Workspace,
    _: &Add,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(source) = source_or_toast(workspace, cx) else {
        return;
    };
    bongos_work::ask(
        workspace,
        "Add watcher (a built-in, or <name> <script>)",
        "",
        false,
        Box::new(move |text, workspace, window, cx| {
            let edit = parse_watch_add(&text)
                .and_then(|(name, from)| Ok((watch_add(&name, &from)?, name)));
            match edit {
                Ok((edit, name)) => {
                    write_edit_and_open(source, edit, format!("watch-add-{name}"), window, cx)
                }
                Err(error) => show_toast(workspace, &error, cx),
            }
        }),
        window,
        cx,
    );
}

fn list_action(
    workspace: &mut Workspace,
    _: &List,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if let Some(source) = source_or_toast(workspace, cx) {
        let view = show_supervision_view(source, workspace, window, cx);
        view.update(cx, |view, cx| view.show_section(Section::Watchers, cx));
    }
}

fn stop_action(
    workspace: &mut Workspace,
    _: &Stop,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(source) = source_or_toast(workspace, cx) else {
        return;
    };
    let at_point = workspace
        .items_of_type::<crate::supervision_view::SupervisionView>(cx)
        .next()
        .and_then(|view| view.read(cx).watcher_at_point())
        .unwrap_or_default();
    bongos_work::ask(
        workspace,
        "Stop watcher",
        &at_point,
        false,
        Box::new(move |name, workspace, window, cx| {
            let name = name.trim().to_string();
            let own = source.definition_text(&format!("{WATCHERS_FOLDER}/{name}.toml"));
            match watch_stop(&name, own.as_deref()) {
                Ok(edit) => {
                    write_edit_and_open(source, edit, format!("watch-stop-{name}"), window, cx)
                }
                Err(error) => show_toast(workspace, &error, cx),
            }
        }),
        window,
        cx,
    );
}

/// The wake mode `watch: wake mode` switches to from `current`: alerts and jobs trade places, and
/// never goes back to alerts.
pub fn toggled_wake(current: router::WakeMode) -> router::WakeMode {
    match current {
        router::WakeMode::Alerts => router::WakeMode::Jobs,
        router::WakeMode::Jobs | router::WakeMode::Never => router::WakeMode::Alerts,
    }
}

fn wake_mode_action(
    workspace: &mut Workspace,
    _: &WakeMode,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(source) = source_or_toast(workspace, cx) else {
        return;
    };
    let current = match source.input(system_clock()(), cx) {
        Ok(input) => input.rows.wake.unwrap_or(router::WakeMode::Alerts),
        Err(error) => {
            show_toast(workspace, &format!("{error:#}"), cx);
            return;
        }
    };
    let mode = toggled_wake(current);
    send_and_say(
        source.as_ref(),
        HealCommand::WakeMode { mode },
        |_, _, _, _| {},
        window,
        cx,
    );
}

fn toggle_mute_action(
    workspace: &mut Workspace,
    _: &ToggleMute,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(source) = source_or_toast(workspace, cx) else {
        return;
    };
    let Some(run) = bongos_workflow_ui::run_view::active_run(workspace, cx) else {
        show_toast(workspace, NO_RUN_MESSAGE, cx);
        return;
    };
    let muted = source
        .input(system_clock()(), cx)
        .is_ok_and(|input| input.rows.mutes.contains(&run));
    let command = if muted {
        HealCommand::Unmute { run }
    } else {
        HealCommand::Mute { run }
    };
    send_and_say(source.as_ref(), command, |_, _, _, _| {}, window, cx);
}

/// Registers the actions on a workspace.
pub fn register(workspace: &mut Workspace) {
    workspace.register_action(show_action);
    workspace.register_action(hand_off_action);
    workspace.register_action(show_log_action);
    workspace.register_action(crate::heal_promote_command::promote_action);
    workspace.register_action(add_action);
    workspace.register_action(list_action);
    workspace.register_action(stop_action);
    workspace.register_action(wake_mode_action);
    workspace.register_action(toggle_mute_action);
    crate::overrun_command::register(workspace);
    crate::roll_command::register(workspace);
    crate::supervision_dump::register(workspace);
}
