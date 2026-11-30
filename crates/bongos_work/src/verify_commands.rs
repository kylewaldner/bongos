//! `project: verify approvals`, `project: cancel verify approvals` and `project: dump approvals`.
//! All are unbound. The verify walks the project's landings in the background, shows a progress
//! line in a read-only buffer, and replaces it with the result; the text, the kept last result
//! and the dump come from `bongos_approvals::verify_view`.

use std::any::TypeId;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use bongos_approvals::verify_view::{self, progress_line};
use bongos_project_repo::{ApprovalAudit, ProjectRepo};
use gpui::{App, AppContext as _, Context, Global, Window};
use parking_lot::Mutex;
use util::ResultExt as _;
use workspace::Workspace;

use crate::actions::project;
use crate::commands::show_toast;
use crate::text_views::{open_file_at_line, open_following_text};
use crate::working_copy_commands::{now, with_repo};

/// The cancel flag of the verify running in this process, when one is.
struct RunningVerify(Arc<AtomicBool>);

impl Global for RunningVerify {}

pub fn register(workspace: &mut Workspace) {
    workspace
        .register_action(|w, _: &project::VerifyApprovals, window, cx| {
            with_repo(w, window, cx, verify)
        })
        .register_action(|w, _: &project::CancelVerifyApprovals, _, cx| cancel(w, cx))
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

fn cancel(workspace: &mut Workspace, cx: &mut Context<Workspace>) {
    let running = cx.try_global::<RunningVerify>().map(|r| r.0.clone());
    match running {
        Some(flag) => {
            flag.store(true, Ordering::SeqCst);
            show_toast(workspace, "Cancelling the approval check".to_string(), cx);
        }
        None => show_toast(workspace, "No approval check is running".to_string(), cx),
    }
}

fn verify(
    repo: ProjectRepo,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if cx.has_global::<RunningVerify>() {
        return show_toast(
            workspace,
            "An approval check is already running".to_string(),
            cx,
        );
    }
    let cancel = Arc::new(AtomicBool::new(false));
    cx.set_global(RunningVerify(cancel.clone()));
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
    let project_id = repo.location().id.clone();
    let progress = shown.clone();
    let walking = cx.background_spawn(async move {
        repo.verify_approvals(
            move |judged, total| {
                progress.lock().0 = format!("{}\n", progress_line(judged, total));
            },
            &cancel,
        )
        .await
    });
    cx.spawn_in(window, async move |_, cx| {
        let text = match walking.await {
            Ok(audit) => {
                if let Err(error) =
                    verify_view::write_last_verify(paths::data_dir(), &project_id, &audit, now())
                {
                    log::error!("keeping the last approval check: {error}");
                }
                verify_view::render(&audit)
            }
            Err(error) => format!("Cannot verify approvals: {error:#}\n"),
        };
        *shown.lock() = (text, true);
        cx.update(|_, cx| {
            if cx.has_global::<RunningVerify>() {
                cx.remove_global::<RunningVerify>();
            }
        })
        .log_err();
    })
    .detach();
}

fn dump(repo: ProjectRepo, _: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let project_id = repo.location().id.clone();
    let dumping = cx.background_spawn(async move {
        let audit: ApprovalAudit = repo
            .verify_approvals(|_, _| {}, &AtomicBool::new(false))
            .await?;
        anyhow::Ok(verify_view::write_dump(
            paths::data_dir(),
            &project_id,
            &audit,
            now(),
        )?)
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
