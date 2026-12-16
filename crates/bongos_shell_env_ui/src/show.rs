//! `shell environment: show`: a read-only report of the shell environment in use.

use std::fmt::Write as _;

use bongos_shell_env::{EnvStatus, ShellEnvSettings, ShellEnvState, ShellEnvironment};
use bongos_work::open_read_only_text;
use gpui::{Context, Window};
use settings::Settings as _;
use workspace::Workspace;
use zed_actions::shell_environment::Show;

const TITLE: &str = "*Shell Environment*";

pub(crate) fn register(workspace: &mut Workspace) {
    workspace.register_action(|workspace, _: &Show, window, cx| show(workspace, window, cx));
}

fn show(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let text = match ShellEnvironment::global(cx) {
        Some(environment) => report(environment.read(cx).state(), ShellEnvSettings::get_global(cx)),
        None => "The shell environment is not managed here; bongos uses the environment it was started with.\n"
            .to_string(),
    };
    log::info!("shell environment: report shown:\n{text}");
    open_read_only_text(workspace, TITLE.to_string(), text, |_, _, _| {}, window, cx);
}

/// The report: the shell, the settings, the status, the extra folders (a folder that is not on
/// PATH is marked missing) and the folders of PATH, one per line.
pub fn report(state: &ShellEnvState, settings: &ShellEnvSettings) -> String {
    let shell = state
        .shell
        .as_ref()
        .map_or_else(|| "none".to_string(), |shell| shell.display().to_string());
    let status = match &state.status {
        EnvStatus::Waiting => "waiting".to_string(),
        EnvStatus::Ready => "ready".to_string(),
        EnvStatus::Off => "off".to_string(),
        EnvStatus::Failed(failure) => format!("failed: {}", failure.reason()),
    };
    let mut text = String::new();
    writeln!(text, "Shell: {shell}").ok();
    writeln!(
        text,
        "Inherit: {}",
        if settings.inherit { "on" } else { "off" }
    )
    .ok();
    writeln!(text, "Status: {status}").ok();
    writeln!(text, "Extra folders:").ok();
    for folder in &settings.extra_paths {
        let missing = if state.path.contains(folder) {
            ""
        } else {
            " (missing)"
        };
        writeln!(text, "  {}{missing}", folder.display()).ok();
    }
    writeln!(text, "PATH:").ok();
    for folder in &state.path {
        writeln!(text, "  {}", folder.display()).ok();
    }
    text
}
