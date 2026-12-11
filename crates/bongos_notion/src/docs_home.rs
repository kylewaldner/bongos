//! `project: set docs home` and what the rest of the sync asks about it: the probe that tells
//! the notes list whether a project keeps its documents in git, and [`require_notion_home`], which
//! every `notion:` command calls first.
//!
//! The parsing and the defaults are plain functions; the prompts are minibuffer sessions opened
//! by [`set_docs_home`], and the choice is written through the Work store's writer by the
//! `project: set docs home` command of the work model.

use std::path::Path;
use std::sync::Arc;

use bongos_minibuffer::{Candidate, Outcome, Session, Source};
use bongos_notes::Scope;
use bongos_work::WorkStore;
use bongos_work_model::commands::{self as model, Context as WorkContext};
use bongos_work_model::store::WorkTree;
use bongos_work_model::{DocsHome, DocsHomeKind, PersonAtKeyboard, effective_docs_home};
use gpui::{App, Context, SharedString, Window};
use workspace::Workspace;

use crate::actions::show_toast;
use crate::settings::notion_enabled;

/// The toast of a `notion:` command in a project that keeps its docs in git.
pub const GIT_HOME_MESSAGE: &str =
    "This project keeps its docs in git; run project: set docs home to use Notion.";

/// The minibuffer hosts of the prompts, listed in `minibuffer.enabled_for`.
pub const KIND_HOST: &str = "docs_home_kind";
pub const PATH_HOST: &str = "docs_home_path";
pub const ROOT_HOST: &str = "docs_home_root";

/// The folder `git` defaults to when the project has no git docs path yet.
pub const DEFAULT_GIT_PATH: &str = "docs";

/// The choices of the first prompt.
pub const CHOICES: [&str; 2] = ["git", "notion"];

/// Whether `text` is the address of a Notion page: `https` on `notion.so`, `www.notion.so` or a
/// `notion.site` site, with something after the host. Returns it trimmed.
pub fn parse_notion_url(text: &str) -> Option<String> {
    let text = text.trim();
    let rest = text.strip_prefix("https://")?;
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host = host.to_ascii_lowercase();
    let notion_host = host == "notion.so"
        || host.ends_with(".notion.so")
        || host == "notion.site"
        || host.ends_with(".notion.site");
    let has_page = path.chars().any(|c| !matches!(c, '/' | '?' | '#'));
    (notion_host && has_page && !text.contains(char::is_whitespace)).then(|| text.to_string())
}

/// The first input of the root prompt: the clipboard when it is a Notion URL, otherwise empty.
pub fn initial_root_input(clipboard: Option<&str>) -> String {
    clipboard.and_then(parse_notion_url).unwrap_or_default()
}

/// The default of the `Docs path: ` prompt: the project's current git path, or `docs`.
pub fn default_git_path(current: Option<&DocsHome>) -> String {
    match current {
        Some(DocsHome::Git { path, .. }) if !path.trim().is_empty() => path.clone(),
        _ => DEFAULT_GIT_PATH.to_string(),
    }
}

/// The answer to the path prompt: the input, or the default when it is empty.
pub fn git_home(input: &str, current: Option<&DocsHome>) -> DocsHome {
    let input = input.trim();
    let path = if input.is_empty() {
        default_git_path(current)
    } else {
        input.to_string()
    };
    DocsHome::Git {
        path,
        extra: Default::default(),
    }
}

/// The answer to the root prompt: empty means no root page; anything else must be a Notion URL.
pub fn notion_home(input: &str) -> Result<DocsHome, &'static str> {
    let input = input.trim();
    let page = if input.is_empty() {
        String::new()
    } else {
        parse_notion_url(input).ok_or("Not a Notion page URL")?
    };
    Ok(DocsHome::Notion {
        page,
        extra: Default::default(),
    })
}

/// What a project's docs home is, by the directory of one of its tasks or notes. Outside every
/// project it reads as git.
pub fn home_for_dir(tree: &WorkTree, dir: &Path) -> DocsHomeKind {
    tree.projects
        .iter()
        .find(|project| dir.starts_with(&project.task.dir))
        .map_or(DocsHomeKind::Git, |project| {
            effective_docs_home(project.file.as_ref())
        })
}

fn snapshot(cx: &App) -> Option<Arc<WorkTree>> {
    WorkStore::global(cx).and_then(|store| store.read(cx).snapshot())
}

/// What the docs home is for the notes folder of `scope`.
fn home_for_scope(scope: &Scope, cx: &App) -> DocsHomeKind {
    let dir = scope.directory.parent().unwrap_or(&scope.directory);
    snapshot(cx).map_or(DocsHomeKind::Git, |tree| home_for_dir(&tree, dir))
}

/// What the docs home is for the focused task. No store, no focus and no project read as git.
fn focused_home(cx: &App) -> DocsHomeKind {
    let Some(tree) = snapshot(cx) else {
        return DocsHomeKind::Git;
    };
    let Some(task) = bongos_work::focused(&tree, cx).and_then(|id| tree.task_by_id(&id).cloned())
    else {
        return DocsHomeKind::Git;
    };
    home_for_dir(&tree, &task.dir)
}

/// The probe's answer for `kind`: while `notion.enabled` is off, every project is git.
pub fn is_git(enabled: bool, kind: &DocsHomeKind) -> bool {
    !enabled || matches!(kind, DocsHomeKind::Git)
}

/// Installs the probe that tells the notes list whether the project of a scope keeps its docs in
/// git. It reads `notion.enabled` at each call, so toggling the setting takes effect at once.
pub fn install_probe(cx: &mut App) {
    install_probe_with(home_for_scope, cx);
}

/// [`install_probe`] with `lookup` in place of the Work store, for tests.
pub(crate) fn install_probe_with(
    lookup: impl Fn(&Scope, &App) -> DocsHomeKind + 'static,
    cx: &mut App,
) {
    bongos_notes::set_docs_home_probe(
        Arc::new(move |scope, cx| is_git(notion_enabled(cx), &lookup(scope, cx))),
        cx,
    );
}

/// Whether a `notion:` command may go on: true in a Notion home. In a git home it toasts
/// [`GIT_HOME_MESSAGE`], sends nothing and returns false.
pub fn require_notion_home(workspace: &mut Workspace, cx: &mut Context<Workspace>) -> bool {
    require_home(&focused_home(cx), workspace, cx)
}

pub(crate) fn require_home(
    kind: &DocsHomeKind,
    workspace: &mut Workspace,
    cx: &mut Context<Workspace>,
) -> bool {
    if matches!(kind, DocsHomeKind::Git) {
        show_toast(workspace, GIT_HOME_MESSAGE.to_string(), cx);
        return false;
    }
    true
}

fn open_session(session: Session, window: &mut Window, cx: &mut App) {
    if let Some(workspace) = Workspace::for_window(window, cx) {
        workspace.update(cx, |workspace, cx| {
            bongos_minibuffer::open(workspace, session, window, cx);
        });
    }
}

/// `project: set docs home`: asks `git` or `notion`, then the path or the root page, and writes
/// the choice to the focused project.
pub(crate) fn set_docs_home(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(tree) = bongos_work::ready(workspace, cx) else {
        return;
    };
    let focused = bongos_work::focused(&tree, cx)
        .and_then(|id| tree.task_by_id(&id).map(|task| task.dir.clone()));
    let project = focused.and_then(|dir| {
        tree.projects
            .iter()
            .find(|project| dir.starts_with(&project.task.dir))
    });
    let Some(project) = project else {
        bongos_minibuffer::message(window, cx, "Focus a project to set its docs home");
        return;
    };
    let slug = project.slug.clone();
    let current = project
        .file
        .as_ref()
        .and_then(|file| file.docs_home.clone());
    let candidates = CHOICES
        .iter()
        .map(|choice| Candidate::new(*choice, choice.to_string()))
        .collect();
    let session = Session::completing_read(KIND_HOST, "Docs home: ")
        .source(Source::Fixed(candidates))
        .on_confirm(move |outcome, window, cx| {
            let Outcome::Candidate(value) = outcome else {
                return;
            };
            let Some(choice) = value.downcast_ref::<String>().cloned() else {
                return;
            };
            window.defer(cx, move |window, cx| match choice.as_str() {
                "git" => ask_path(slug, current, window, cx),
                _ => ask_root(slug, window, cx),
            });
        });
    bongos_minibuffer::open(workspace, session, window, cx);
}

fn ask_path(slug: String, current: Option<DocsHome>, window: &mut Window, cx: &mut App) {
    let default = default_git_path(current.as_ref());
    let session = Session::completing_read(PATH_HOST, "Docs path: ")
        .inline()
        .free_input(true)
        .default(default)
        .on_confirm(move |outcome, window, cx| {
            if let Outcome::Input(input) = outcome {
                write_home(slug, git_home(&input, current.as_ref()), window, cx);
            }
        });
    open_session(session, window, cx);
}

fn ask_root(slug: String, window: &mut Window, cx: &mut App) {
    let clipboard = cx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .unwrap_or_default();
    let session = Session::completing_read(ROOT_HOST, "Root page URL (optional): ")
        .inline()
        .free_input(true)
        .initial_input(initial_root_input(Some(&clipboard)))
        .check(|text| {
            notion_home(text)
                .map(|_| ())
                .map_err(|reason| SharedString::from(reason))
        })
        .on_confirm(move |outcome, window, cx| {
            if let Outcome::Input(input) = outcome
                && let Ok(home) = notion_home(&input)
            {
                write_home(slug, home, window, cx);
            }
        });
    open_session(session, window, cx);
}

fn write_home(slug: String, home: DocsHome, window: &mut Window, cx: &mut App) {
    let Some(store) = WorkStore::global(cx) else {
        bongos_minibuffer::error(window, cx, "The Work store is off");
        return;
    };
    let ctx = WorkContext::at_keyboard(PersonAtKeyboard::from_action(window, cx));
    let task = store.update(cx, |store, cx| {
        store.write(
            ctx,
            move |tree, ctx| model::set_docs_home(tree, ctx, &slug, home.clone()),
            cx,
        )
    });
    window
        .spawn(cx, async move |cx| {
            let result = task.await;
            cx.update(|window, cx| match result {
                Ok(change) => bongos_minibuffer::message(window, cx, change.entry.event),
                Err(error) => bongos_minibuffer::error(window, cx, error.to_string()),
            })
            .ok();
        })
        .detach();
}
