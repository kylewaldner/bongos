//! The `terminal: open` commands. Each opens a shell as a terminal buffer in the active center
//! pane, through [`open_shell_terminal`]; they differ in where the shell starts:
//!
//! - `terminal: open`: the primary repository of the focused task's project (the cascade a
//!   project chat uses), else the first project directory of the window.
//! - `terminal: open in worktree`: the focused task's worktree.
//! - `terminal: open in directory`: a directory read in the minibuffer.
//! - `terminal: open at home`: the `terminal.home_directory` setting, else the `HOME` of the main
//!   shell's environment, else the process's `HOME`. Its buffer belongs to no project. The
//!   setting is only the start directory: the shell's own `$HOME` is never set.
//!
//! The actions are bound under `C-c t` in the Emacs keymaps. The buffer is placed by
//! `terminal.default_position`; an open command invoked with a prefix argument asks for the position in the minibuffer instead, once, and
//! leaves the setting alone (see [`position`]).

pub mod history;
mod open;
pub mod output;
pub mod position;
#[cfg(test)]
mod removal_tests;
mod resolve;
#[cfg(test)]
mod terminal_tests;

use std::path::PathBuf;

use ::terminal::terminal_settings::TerminalSettings;
use bongos_minibuffer::{Candidate, Outcome, Session, Source};
use bongos_shell_env::{EnvStatus, ShellEnvironment};
use bongos_work::{RepositorySource, WorkStore, show_toast};
use bongos_work_model::store::WorkTree;
use gpui::{App, Context, Window};
use settings::Settings as _;
use workspace::Workspace;

pub use open::{open_shell_terminal, open_shell_terminal_placed};
pub use position::Placement;
pub use resolve::{
    NO_WORKTREE, resolve_directory_input, resolve_home_directory, resolve_open_directory,
    resolve_worktree,
};

/// The name the directory prompt is routed by (`minibuffer.enabled_for`).
pub const MINIBUFFER_NAME: &str = "terminal";

/// Actions in the `terminal` namespace; `terminal_view` holds the others.
pub mod terminal {
    use gpui::{Action, actions};
    use schemars::JsonSchema;
    use serde::Deserialize;

    /// Opens a shell in the primary repository of the focused project. The three old
    /// open and toggle actions are its deprecated aliases, so an old user keymap still loads and
    /// opens a terminal.
    #[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, JsonSchema, Action)]
    #[action(
        namespace = terminal,
        deprecated_aliases = [
            "workspace::NewTerminal",
            "workspace::NewCenterTerminal",
            "terminal::Toggle"
        ]
    )]
    pub struct Open {
        /// Accepted for old keymaps; every shell starts where the project runs.
        #[serde(default)]
        pub local: bool,
    }

    actions!(
        terminal,
        [
            /// Opens a shell in the focused task's worktree.
            OpenInWorktree,
            /// Reads a directory in the minibuffer and opens a shell there.
            OpenInDirectory,
            /// Opens a shell in the home directory, in a buffer that belongs to no project.
            OpenAtHome,
        ]
    );
}

pub fn init(cx: &mut App) {
    use bongos_emacs::prefix_arg::{self, Meaning};
    use gpui::Action;
    for name in [
        terminal::Open::name_for_type(),
        terminal::OpenInWorktree::name_for_type(),
        terminal::OpenInDirectory::name_for_type(),
        terminal::OpenAtHome::name_for_type(),
    ] {
        prefix_arg::declare(cx, name, Meaning::Reads);
    }
    cx.observe_new(|workspace: &mut Workspace, _, _| register(workspace))
        .detach();
}

fn register(workspace: &mut Workspace) {
    output::register(workspace);
    history::register(workspace);
    workspace
        .register_action(|workspace, _: &terminal::Open, window, cx| open(workspace, window, cx))
        .register_action(|workspace, action: &workspace::OpenTerminal, window, cx| {
            open_terminal_in(workspace, action, window, cx)
        })
        .register_action(|workspace, _: &terminal::OpenInWorktree, window, cx| {
            open_in_worktree(workspace, window, cx)
        })
        .register_action(|workspace, _: &terminal::OpenInDirectory, window, cx| {
            open_in_directory(workspace, window, cx)
        })
        .register_action(|_, _: &terminal::OpenAtHome, window, cx| {
            let placement = Placement::from_prefix(window, cx);
            open_at_home(
                std::env::var_os("HOME").map(PathBuf::from),
                placement,
                window,
                cx,
            )
        });
}

/// `workspace::OpenTerminal`, dispatched by the editor and the panels (their "open in terminal"
/// entries): opens a shell in the directory the action names, placed as the settings say.
fn open_terminal_in(
    workspace: &mut Workspace,
    action: &workspace::OpenTerminal,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let directory = action.working_directory.clone();
    let project = workspace.project().clone();
    window.defer(cx, move |window, cx| {
        open_shell_terminal_placed(directory, Some(project), Placement::Setting, window, cx)
    });
}

/// The Work tree, while the Work store is on and has loaded it.
fn work_tree(cx: &App) -> Option<std::sync::Arc<WorkTree>> {
    let store = WorkStore::global(cx)?.read(cx);
    store.is_enabled().then(|| store.snapshot()).flatten()
}

fn open(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let placement = Placement::from_prefix(window, cx);
    let tree = work_tree(cx);
    let focused = tree
        .as_deref()
        .and_then(|tree| bongos_work::focused(tree, cx));
    let first_directory = terminal_view::first_project_directory(workspace, cx);
    let directory = resolve_open_directory(
        tree.as_deref(),
        focused.as_deref(),
        &RepositorySource::all(cx),
        first_directory,
    );
    // Without any directory the shell starts where the platform default puts it.
    let project = workspace.project().clone();
    window.defer(cx, move |window, cx| {
        open_shell_terminal_placed(
            directory.unwrap_or_else(|| util::paths::home_dir().clone()),
            Some(project),
            placement,
            window,
            cx,
        )
    });
}

fn open_in_worktree(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let placement = Placement::from_prefix(window, cx);
    let resolved = match work_tree(cx) {
        Some(tree) => {
            let focused = bongos_work::focused(&tree, cx);
            resolve_worktree(&tree, focused.as_deref())
        }
        None => Err(NO_WORKTREE.to_string()),
    };
    match resolved {
        Ok(directory) => {
            let project = workspace.project().clone();
            window.defer(cx, move |window, cx| {
                open_shell_terminal_placed(directory, Some(project), placement, window, cx)
            });
        }
        Err(message) => show_toast(workspace, message, cx),
    }
}

fn open_in_directory(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let placement = Placement::from_prefix(window, cx);
    let candidates = workspace
        .worktrees(cx)
        .map(|worktree| worktree.read(cx).abs_path().to_string_lossy().into_owned())
        .map(Candidate::text)
        .collect();
    let weak = cx.entity().downgrade();
    let project = workspace.project().clone();
    let session = Session::completing_read(MINIBUFFER_NAME, "Open a terminal in directory: ")
        .source(Source::Fixed(candidates))
        .free_input(true)
        .history("terminal open in directory")
        .on_confirm(move |outcome, window, cx| {
            let text = match outcome {
                Outcome::Candidate(value) => value.downcast_ref::<String>().cloned(),
                Outcome::Input(text) => Some(text),
            };
            match resolve_directory_input(&text.unwrap_or_default()) {
                Ok(directory) => window.defer(cx, move |window, cx| {
                    open_shell_terminal_placed(directory, Some(project), placement, window, cx)
                }),
                Err(message) => {
                    weak.update(cx, |workspace, cx| show_toast(workspace, message, cx))
                        .ok();
                }
            }
        });
    bongos_minibuffer::open(workspace, session, window, cx);
}

/// `terminal: open at home`, with the process's `HOME` as the caller read it. Waits for the main
/// shell's environment only when its `HOME` is needed and the capture is still running.
pub(crate) fn open_at_home(
    process_home: Option<PathBuf>,
    placement: Placement,
    window: &mut Window,
    cx: &mut App,
) {
    let setting = TerminalSettings::get_global(cx).home_directory.clone();
    let environment = ShellEnvironment::global(cx);
    let waiting = match (&setting, &environment) {
        (None, Some(environment)) => {
            let environment = environment.read(cx);
            (environment.state().status == EnvStatus::Waiting).then(|| environment.settled())
        }
        _ => None,
    };
    window
        .spawn(cx, async move |cx| {
            if let Some(settled) = waiting {
                settled.await;
            }
            let shell_home = cx
                .update(|_, cx| {
                    let environment = ShellEnvironment::global(cx)?;
                    environment.read(cx).state().vars.get("HOME").cloned()
                })
                .ok()
                .flatten();
            let directory = resolve_home_directory(
                setting.as_deref(),
                shell_home.as_deref(),
                process_home.as_deref(),
            );
            cx.update(|window, cx| {
                open_shell_terminal_placed(
                    directory.unwrap_or_else(|| util::paths::home_dir().clone()),
                    None,
                    placement,
                    window,
                    cx,
                )
            })
            .ok();
        })
        .detach();
}
