//! Tests of the review actions: hidden and toasting while `review.enabled` is false, shown while
//! it is true, and what each does with a prefix argument.

use bongos_emacs::meanings::{COUNT_FIELDS, COUNT_ONLY, IGNORED, REDIRECTS};
use bongos_emacs::prefix_arg::{Meaning, meaning};
use command_palette_hooks::CommandPaletteFilter;
use gpui::{BorrowAppContext as _, TestAppContext, VisualTestContext};
use project::Project;
use settings::{Settings as _, SettingsStore};
use workspace::notifications::NotificationId;
use workspace::{AppState, MultiWorkspace, Workspace};

use crate::actions::{LastToast, OFF_MESSAGE};
use crate::{ReviewToast, action_types};
use bongos_review::ReviewSettings;

const NAMES: &[&str] = &[
    "task::NewReview",
    "review::Start",
    "review::Open",
    "review::Exit",
    "review::RunWorkflow",
    "review::RegenerateArtifact",
    "review::ShowArtifacts",
    "review::ToggleArtifactsStrip",
    "review::AskAgent",
    "review::SwitchPr",
    "review::DiffAgainstTrunk",
    "review::ToggleLayout",
    "review::ToggleViewed",
    "review::OpenInEditor",
    "review::ToggleDescription",
    "review::OpenInBrowser",
    "review::ShowThreads",
    "review::Reply",
    "review::ResolveThread",
    "review::UnresolveThread",
    "review::NewThread",
    "review::AddNote",
    "review::AddPrNote",
    "review::EditNote",
    "review::DeleteNote",
    "review::OpenNotesFile",
    "review::PostNote",
    "review::PruneNotes",
    "review::Submit",
    "review::SaveDraftBody",
    "review::CycleVerdict",
    "review::Refresh",
    "review::ToggleFileTree",
    "review::ToggleAllFiles",
    "review::LoadFile",
    "review::DumpState",
    "review::SaveInput",
    "review::CancelInput",
    "review::ExpandContext",
    "review::NextHunk",
    "review::PreviousHunk",
    "review::NextFile",
    "review::PreviousFile",
    "review::NextThread",
    "review::PreviousThread",
    "review::NextNote",
    "review::PreviousNote",
];

const ENTRY_ACTIONS: &[&str] = &[
    "task::NewReview",
    "review::Start",
    "review::Open",
    "review::Exit",
    "review::AskAgent",
    "review::SwitchPr",
    "review::DiffAgainstTrunk",
];

const WRITE_ACTIONS: &[&str] = &[
    "review::Reply",
    "review::ResolveThread",
    "review::UnresolveThread",
    "review::NewThread",
    "review::AddNote",
    "review::AddPrNote",
    "review::EditNote",
    "review::DeleteNote",
    "review::PostNote",
    "review::PruneNotes",
    "review::SaveDraftBody",
    "review::CycleVerdict",
    "review::Submit",
];

fn use_default_settings(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        release_channel::init(semver::Version::new(0, 0, 0), cx);
        crate::init(cx);
    });
}

fn set_enabled(cx: &mut TestAppContext, enabled: bool) {
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.review.get_or_insert_default().enabled = Some(enabled);
            });
        });
    });
}

fn palette_hidden(name: &str, cx: &mut TestAppContext) -> bool {
    cx.update(|cx| {
        let action = cx
            .build_action(name, None)
            .unwrap_or_else(|_| panic!("{name} is registered"));
        CommandPaletteFilter::try_global(cx)
            .expect("the palette filter exists")
            .is_hidden(&*action)
    })
}

#[gpui::test]
fn review_default_settings_are_on_with_the_documented_values(cx: &mut TestAppContext) {
    use settings::{ReviewFileList, ReviewLayout};

    use_default_settings(cx);
    cx.update(|cx| {
        let settings = ReviewSettings::get_global(cx);
        assert!(settings.enabled);
        assert_eq!(settings.gh_command, "gh");
        assert_eq!(settings.gh_timeout_seconds, 30);
        assert_eq!(settings.layout, ReviewLayout::Right);
        assert_eq!(settings.file_list, ReviewFileList::List);
        assert!(settings.show_artifacts_strip);
        assert_eq!(settings.refresh_after_seconds, 60);
        assert_eq!(settings.eager_load_files, 40);
        assert_eq!(settings.collapse_changed_lines, 1500);
        assert_eq!(settings.collapse_file_bytes, 1_048_576);
        assert_eq!(
            settings.generated_patterns,
            ["*.lock", "package-lock.json", "*.min.js", "*.snap"]
        );
        assert_eq!(
            settings.workflows,
            [
                "explain PR",
                "PR risk findings",
                "full PR review",
                "explain and diagram PR"
            ]
        );
        assert_eq!(settings.mirror_dir, None);
    });
}

#[gpui::test]
async fn review_actions_are_hidden_while_off_and_shown_while_on(cx: &mut TestAppContext) {
    cx.update(|cx| command_palette_hooks::init(cx));
    use_default_settings(cx);
    cx.update(crate::init_palette);

    assert_eq!(NAMES.len(), action_types().len(), "every action is listed");
    for name in NAMES {
        assert!(!palette_hidden(name, cx), "{name} shows by default");
    }
    set_enabled(cx, false);
    for name in NAMES {
        assert!(palette_hidden(name, cx), "{name} is hidden while off");
    }
    set_enabled(cx, true);
    for name in NAMES {
        assert!(!palette_hidden(name, cx), "{name} shows again while on");
    }
}

#[gpui::test]
async fn review_actions_are_named_in_their_namespace(cx: &mut TestAppContext) {
    use_default_settings(cx);
    cx.update(|cx| {
        for name in NAMES {
            let action = cx.build_action(name, None).unwrap();
            assert_eq!(action.name(), *name);
        }
    });
}

async fn workspace_with_actions(
    cx: &mut TestAppContext,
) -> (gpui::Entity<Workspace>, &mut VisualTestContext) {
    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        crate::init(cx);
        app_state
    });
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi, _| multi.workspace().clone())
        .unwrap();
    let cx = VisualTestContext::from_window(window.into(), cx).into_mut();
    workspace.update_in(cx, |workspace, window, cx| {
        crate::register(workspace);
        window.focus(&gpui::Focusable::focus_handle(workspace, cx), cx)
    });
    cx.run_until_parked();
    (workspace, cx)
}

fn dispatch(name: &str, cx: &mut VisualTestContext) {
    let action = cx.update(|_, cx| cx.build_action(name, None).unwrap());
    cx.update(|window, cx| window.dispatch_action(action, cx));
    cx.run_until_parked();
}

fn toast_shown(workspace: &gpui::Entity<Workspace>, cx: &mut VisualTestContext) -> bool {
    workspace.read_with(cx, |workspace, _| {
        workspace
            .notification_ids()
            .contains(&NotificationId::unique::<ReviewToast>())
    })
}

#[gpui::test]
async fn review_dispatch_by_name_shows_the_off_toast_while_off(cx: &mut TestAppContext) {
    let (workspace, cx) = workspace_with_actions(cx).await;
    cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.review.get_or_insert_default().enabled = Some(false);
            });
        });
    });
    for name in NAMES {
        workspace.update(cx, |workspace, cx| {
            workspace.dismiss_notification(&NotificationId::unique::<ReviewToast>(), cx)
        });
        assert!(!toast_shown(&workspace, cx));
        dispatch(name, cx);
        assert!(toast_shown(&workspace, cx), "{name} shows the off toast");
        cx.update(|_, cx| {
            assert_eq!(cx.global::<LastToast>().0, OFF_MESSAGE, "{name}");
        });
    }
}

#[gpui::test]
async fn review_dispatch_by_name_shows_no_toast_while_on(cx: &mut TestAppContext) {
    let (workspace, cx) = workspace_with_actions(cx).await;
    cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.review.get_or_insert_default().enabled = Some(true);
            });
        });
    });
    // The entry commands say why they cannot act without a review task or tab.
    for name in NAMES.iter().filter(|name| !ENTRY_ACTIONS.contains(name)) {
        dispatch(name, cx);
        assert!(!toast_shown(&workspace, cx), "{name} says nothing yet");
    }
}

#[gpui::test]
async fn review_write_actions_and_submit_ignore_a_prefix_argument(cx: &mut TestAppContext) {
    cx.update(|cx| {
        bongos_emacs::init(cx);
        for name in WRITE_ACTIONS
            .iter()
            .filter(|name| **name != "review::ResolveThread")
        {
            assert!(
                matches!(meaning(cx, name), Some(Meaning::Ignored)),
                "{name} is ignored"
            );
        }
        for name in IGNORED {
            if name.starts_with("review::") {
                assert!(NAMES.contains(&name), "{name} is an action of this crate");
            }
        }
    });
}

#[gpui::test]
async fn review_resolve_thread_redirects_under_an_argument(cx: &mut TestAppContext) {
    cx.update(|cx| {
        bongos_emacs::init(cx);
        assert!(REDIRECTS.contains(&("review::ResolveThread", "review::UnresolveThread")));
        assert!(matches!(
            meaning(cx, "review::ResolveThread"),
            Some(Meaning::Redirect("review::UnresolveThread"))
        ));
    });
}

#[gpui::test]
async fn review_navigation_reads_the_count_and_pairs_swap(cx: &mut TestAppContext) {
    cx.update(|cx| {
        bongos_emacs::init(cx);
        assert!(matches!(
            meaning(cx, "review::NextHunk"),
            Some(Meaning::CountFieldSwap("review::PreviousHunk"))
        ));
        for (a, b) in [
            ("Hunk", "Hunk"),
            ("File", "File"),
            ("Thread", "Thread"),
            ("Note", "Note"),
        ] {
            let next = format!("review::Next{a}");
            let previous = format!("review::Previous{b}");
            assert!(COUNT_FIELDS.contains(&(next.as_str(), previous.as_str())));
            assert!(COUNT_FIELDS.contains(&(previous.as_str(), next.as_str())));
            assert!(matches!(
                meaning(cx, &next),
                Some(Meaning::CountFieldSwap(o)) if o == previous
            ));
        }
        for name in COUNT_ONLY {
            assert!(
                matches!(meaning(cx, name), Some(Meaning::CountField)),
                "{name}"
            );
            assert!(NAMES.contains(&name));
        }
    });
}
