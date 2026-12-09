//! `project: verify approvals`, `project: cancel verify approvals` and `project: dump approvals`.
//! The verify is bound to `C-c w g V` in the emacs keymap; the others are unbound. The verify
//! walks the project's landings in the background, shows a progress line in a read-only buffer,
//! and replaces it with the result; the text, the kept last result and the dump come from
//! `bongos_approvals::verify_view`.

use std::any::TypeId;
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};

use bongos_approvals::verify_view::{self, progress_line};
use bongos_project_repo::{ApprovalAudit, HistoryFilter, ProjectRepo, ProjectRepositorySettings};
use gpui::{App, AppContext as _, Context, Window};
use parking_lot::Mutex;
use settings::Settings as _;
use util::ResultExt as _;
use workspace::Workspace;

use crate::actions::project;
use crate::approval_rows::read_approvals;
use crate::commands::show_toast;
use crate::landing_commands::history_labels_with_caveat;
use crate::landing_view::LandingView;
use crate::text_views::{open_file_at_line, open_following_text};
use crate::working_copy_commands::{now, with_repo};

/// The cancel flags of the verifies running in this process, by project id.
type Running = Mutex<HashMap<String, Arc<AtomicBool>>>;

static RUNNING: LazyLock<Running> = LazyLock::new(Default::default);

/// A running verify's entry in `running`; dropping it removes the entry, whatever ended the walk.
struct RunningVerify<'a> {
    running: &'a Running,
    project_id: String,
}

impl<'a> RunningVerify<'a> {
    /// Registers `cancel` for `project_id`; `None` when that project already has a verify running.
    fn start(running: &'a Running, project_id: &str, cancel: Arc<AtomicBool>) -> Option<Self> {
        match running.lock().entry(project_id.to_string()) {
            Entry::Occupied(_) => None,
            Entry::Vacant(slot) => {
                slot.insert(cancel);
                Some(Self {
                    running,
                    project_id: project_id.to_string(),
                })
            }
        }
    }

    /// Asks the project's running verify to stop; whether there was one.
    fn cancel(running: &Running, project_id: &str) -> bool {
        match running.lock().get(project_id) {
            Some(flag) => {
                flag.store(true, Ordering::SeqCst);
                true
            }
            None => false,
        }
    }
}

impl Drop for RunningVerify<'_> {
    fn drop(&mut self) {
        self.running.lock().remove(&self.project_id);
    }
}

pub fn register(workspace: &mut Workspace) {
    workspace
        .register_action(|w, _: &project::VerifyApprovals, window, cx| {
            with_repo(w, window, cx, verify)
        })
        .register_action(|w, _: &project::CancelVerifyApprovals, window, cx| {
            with_repo(w, window, cx, cancel)
        })
        .register_action(|w, _: &project::DumpApprovals, window, cx| {
            with_repo(w, window, cx, dump)
        });
}

/// The actions of this module, shown in the palette only while project repositories are.
pub fn action_types() -> Vec<TypeId> {
    vec![
        TypeId::of::<project::VerifyApprovals>(),
        TypeId::of::<project::CancelVerifyApprovals>(),
        TypeId::of::<project::DumpApprovals>(),
    ]
}

fn cancel(
    repo: ProjectRepo,
    workspace: &mut Workspace,
    _: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if RunningVerify::cancel(&RUNNING, &repo.location().id) {
        show_toast(workspace, "Cancelling the approval check".to_string(), cx);
    } else {
        show_toast(workspace, "No approval check is running".to_string(), cx);
    }
}

fn verify(
    repo: ProjectRepo,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let project_id = repo.location().id.clone();
    let cancel = Arc::new(AtomicBool::new(false));
    let Some(running) = RunningVerify::start(&RUNNING, &project_id, cancel.clone()) else {
        return show_toast(
            workspace,
            "An approval check is already running".to_string(),
            cx,
        );
    };
    // The buffer follows this text: the progress line, then the result.
    let shown = Arc::new(Mutex::new((
        "Verifying approvals: starting (run project: cancel verify approvals to stop)\n"
            .to_string(),
        false,
    )));
    let follow = shown.clone();
    open_following_text(
        workspace,
        "Verify approvals".to_string(),
        shown.lock().0.clone(),
        move |_: &App| follow.lock().clone(),
        window,
        cx,
    );
    let caveat =
        crate::approval_rows::approval_caveat(crate::approval_rows::agent_steps_confined(cx));
    let progress = shown.clone();
    let walking = cx.background_spawn(async move {
        // Dropped when the walk ends, even if the window that started it is gone.
        let _running = running;
        repo.verify_approvals(
            move |judged, total| {
                progress.lock().0 = format!("{}\n", progress_line(judged, total));
            },
            &cancel,
        )
        .await
    });
    cx.spawn_in(window, async move |_, _| {
        let text = match walking.await {
            Ok(audit) => {
                if let Err(error) =
                    verify_view::write_last_verify(paths::data_dir(), &project_id, &audit, now())
                {
                    log::error!("keeping the last approval check: {error}");
                }
                verify_view::render_with_caveat(&audit, caveat)
            }
            Err(error) => format!("Cannot verify approvals: {error:#}\n"),
        };
        *shown.lock() = (text, true);
    })
    .detach();
}

/// The file in the logs directory where `project: dump approvals` also writes what the views
/// show: the verify buffer, the landing view and the history, each with its approvers.
pub(crate) const VIEWS_DUMP_FILE: &str = "approvals.txt";

/// The text of [`VIEWS_DUMP_FILE`]: the verify buffer for `audit`, then the landing view's lines
/// and the history's entries, made by the same functions the views use.
pub(crate) fn views_text(verify: &str, landing_view: &[String], history: &[String]) -> String {
    let mut text = format!("# Verify approvals\n{verify}");
    if !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str("\n# Landing view\n");
    for line in landing_view {
        text.push_str(line);
        text.push('\n');
    }
    text.push_str("\n# History\n");
    for line in history {
        text.push_str(line);
        text.push('\n');
    }
    text
}

/// Writes `text` to [`VIEWS_DUMP_FILE`] in `logs_dir` whole: a reader never sees part of it.
fn write_views(logs_dir: &std::path::Path, text: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(logs_dir)?;
    let partial = logs_dir.join(format!("{VIEWS_DUMP_FILE}.partial"));
    std::fs::write(&partial, text)?;
    std::fs::rename(&partial, logs_dir.join(VIEWS_DUMP_FILE))
}

/// Reads the landing view and the history of `repo` as their lines, with `caveat`.
async fn view_lines(
    repo: &ProjectRepo,
    caveat: Option<&'static str>,
    stale_days: u32,
) -> anyhow::Result<(Vec<String>, Vec<String>)> {
    let at = now();
    let listing = repo.change_listing().await?;
    let ids = listing
        .changes
        .iter()
        .map(|listed| listed.row.change_id.clone())
        .collect::<Vec<_>>();
    let approvals = read_approvals(repo, ids, at).await;
    let warning = verify_view::landing_warning(paths::data_dir(), &repo.location().id);
    let landing = LandingView::build(&listing, at, stale_days)
        .with_approvals_and_caveat(&approvals, caveat)
        .with_verify_warning(warning)
        .lines();
    let entries = repo.change_history(&HistoryFilter::default(), at).await?;
    let ids = entries
        .iter()
        .map(|entry| entry.change_id.clone())
        .collect::<Vec<_>>();
    let approvals = read_approvals(repo, ids, at).await;
    let history = history_labels_with_caveat(&entries, &approvals, caveat);
    Ok((landing, history))
}

fn dump(repo: ProjectRepo, _: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let project_id = repo.location().id.clone();
    let caveat =
        crate::approval_rows::approval_caveat(crate::approval_rows::agent_steps_confined(cx));
    let stale_days = ProjectRepositorySettings::get_global(cx).stale_after_days;
    let dumping = cx.background_spawn(async move {
        let audit: ApprovalAudit = repo
            .verify_approvals(|_, _| {}, &AtomicBool::new(false))
            .await?;
        let path = verify_view::write_dump(paths::data_dir(), &project_id, &audit, now())?;
        // The views' words beside the dump, for reading without a screen; a failure here does
        // not fail the dump.
        let verify = verify_view::render_with_caveat(&audit, caveat);
        let views = match view_lines(&repo, caveat, stale_days).await {
            Ok((landing, history)) => views_text(&verify, &landing, &history),
            Err(error) => {
                log::error!("reading the views for the approvals dump: {error:#}");
                views_text(&verify, &[], &[])
            }
        };
        if let Err(error) = write_views(paths::logs_dir(), &views) {
            log::error!("writing {VIEWS_DUMP_FILE}: {error}");
        }
        anyhow::Ok(path)
    });
    cx.spawn_in(window, async move |workspace, cx| match dumping.await {
        Ok(path) => {
            workspace
                .update_in(cx, |workspace, window, cx| {
                    open_file_at_line(path, 0, workspace, window, cx)
                })
                .log_err();
        }
        Err(error) => {
            workspace
                .update(cx, |workspace, cx| {
                    show_toast(workspace, format!("Cannot dump approvals: {error:#}"), cx)
                })
                .log_err();
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::{Running, RunningVerify, views_text};

    #[test]
    fn the_views_dump_holds_the_verify_buffer_then_the_landing_view_then_the_history() {
        let text = views_text(
            "checked 1 approval\n",
            &["Landed (1)".to_string(), "  c1 landed".to_string()],
            &["2030-01-01 Task (ana, landed) [approved by ana]".to_string()],
        );
        assert_eq!(
            text,
            "# Verify approvals\nchecked 1 approval\n\n# Landing view\nLanded (1)\n  c1 landed\n\n\
             # History\n2030-01-01 Task (ana, landed) [approved by ana]\n"
        );
        assert!(views_text("x", &[], &[]).starts_with("# Verify approvals\nx\n\n# Landing view\n"));
    }

    #[test]
    fn a_running_verify_is_removed_on_drop_and_projects_are_independent() {
        let running = Running::default();
        let flag = Arc::new(AtomicBool::new(false));
        let first = RunningVerify::start(&running, "a", flag.clone()).unwrap();
        assert!(RunningVerify::start(&running, "a", Arc::default()).is_none());
        let other = RunningVerify::start(&running, "b", Arc::default()).unwrap();
        assert!(RunningVerify::cancel(&running, "a"));
        assert!(flag.load(Ordering::SeqCst));
        assert!(!RunningVerify::cancel(&running, "c"));
        drop(first);
        assert!(!RunningVerify::cancel(&running, "a"));
        assert!(RunningVerify::cancel(&running, "b"));
        drop(other);
        assert!(running.lock().is_empty());
        assert!(RunningVerify::start(&running, "a", Arc::default()).is_some());
    }

    use editor::Editor;
    use gpui::TestAppContext;
    use project::Project;
    use workspace::{AppState, MultiWorkspace};

    use crate::text_views::open_following_text;

    #[gpui::test]
    async fn the_verify_buffer_is_read_only(cx: &mut TestAppContext) {
        let app_state = cx.update(|cx| {
            let app_state = AppState::test(cx);
            editor::init(cx);
            app_state
        });
        let project = Project::test(app_state.fs.clone(), [], cx).await;
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
        let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());
        workspace.update_in(cx, |workspace, window, cx| {
            open_following_text(
                workspace,
                "Verify approvals".to_string(),
                "All 2 approvals check out\n".to_string(),
                |_| ("All 2 approvals check out\n".to_string(), true),
                window,
                cx,
            );
        });
        cx.run_until_parked();
        let editor = workspace.read_with(cx, |workspace, cx| {
            workspace
                .active_item_as::<Editor>(cx)
                .expect("the buffer is open")
        });
        editor.read_with(cx, |editor, cx| {
            assert!(editor.read_only(cx));
            assert_eq!(editor.text(cx), "All 2 approvals check out\n");
            let buffer = editor.buffer().read(cx).as_singleton().unwrap();
            assert!(buffer.read(cx).read_only());
        });
    }
}
