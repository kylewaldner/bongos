//! Tests of the build status line: its text per phase, the failure and success lines, and Show
//! log opening the build log read-only. The text is built by pure functions, so most tests need
//! no window.

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use bongos_extensions_model::{ApiVersion, LanguageList, Layout, Probe, SourceUrl, ToolProbe};
use editor::Editor;
use fs::Fs;
use gpui::{AppContext as _, BorrowAppContext as _, TestAppContext, VisualTestContext, WeakEntity};
use project::Project;
use serde_json::json;
use settings::SettingsStore;
use workspace::{AppState, MultiWorkspace, StatusItemView as _, StatusTone};

use super::{ExtensionBuildStatus, StatusLine, open_read_only, status_line, status_tone};
use crate::build_log::FixedClock;
use crate::git::FakeGit;
use crate::host::FakeHost;
use crate::installer::{
    Failure, FixedTools, Installed, Installer, InstallerDeps, Operation, Phase, RequestKey, Trust,
};

const COMMIT: &str = "1111111111111111111111111111111111111111";

fn list() -> LanguageList {
    LanguageList::parse(&format!(
        "[[extension]]\nid = \"swift\"\nname = \"Swift\"\ndescription = \"Swift.\"\nrepository = \"https://example.com/acme/swift-extension\"\ncommit = \"{COMMIT}\"\nfile_types = [\"swift\"]\n"
    ))
    .unwrap()
}

fn key(name: &str) -> RequestKey {
    RequestKey {
        url: SourceUrl::parse(&format!("https://example.com/acme/{name}-extension")).unwrap(),
        path: None,
        rev: None,
    }
}

fn operation(phase: Phase, started_secs: u64) -> Operation {
    Operation {
        key: key("swift"),
        id: Some("swift".into()),
        phase,
        started: UNIX_EPOCH + Duration::from_secs(started_secs),
    }
}

fn failure(message: &str) -> Failure {
    Failure {
        key: key("swift"),
        id: Some("swift".into()),
        message: message.into(),
        log_path: Some(PathBuf::from("/logs/swift.log")),
    }
}

fn working(operations: &[Operation], now_secs: u64) -> String {
    let line = status_line(
        operations,
        None,
        None,
        &list(),
        UNIX_EPOCH + Duration::from_secs(now_secs),
    );
    match line {
        Some(StatusLine::Working(text)) => text,
        other => panic!("expected a working line, got {other:?}"),
    }
}

#[test]
fn text_per_phase_with_elapsed_time() {
    let cases = [
        (Phase::Resolving, "Swift extension: resolving (7s)"),
        (Phase::Cloning, "Swift extension: cloning (7s)"),
        (Phase::Checking, "Swift extension: checking (7s)"),
        (
            Phase::Building {
                downloading_wasi_sdk: false,
            },
            "Swift extension: building (7s)",
        ),
        (Phase::Loading, "Swift extension: loading (7s)"),
    ];
    for (phase, expected) in cases {
        assert_eq!(working(&[operation(phase, 100)], 107), expected);
    }
    let long = working(&[operation(Phase::Cloning, 100)], 100 + 65);
    assert_eq!(long, "Swift extension: cloning (1m 05s)");
}

#[test]
fn the_wasi_sdk_download_is_named() {
    let text = working(
        &[operation(
            Phase::Building {
                downloading_wasi_sdk: true,
            },
            0,
        )],
        12,
    );
    assert_eq!(
        text,
        "Swift extension: building (downloading the WASI SDK from github.com) (12s)"
    );
}

#[test]
fn a_failure_shows_the_first_line_of_the_cause() {
    let failure = failure("the grammar did not compile\nerror: more detail\nand more");
    let line = status_line(&[], Some(&failure), None, &list(), UNIX_EPOCH).unwrap();
    assert_eq!(
        line,
        StatusLine::Failed("Swift extension failed to build: the grammar did not compile".into())
    );
}

#[test]
fn more_than_one_operation_shows_the_first_and_a_count() {
    let operations = [
        operation(
            Phase::Building {
                downloading_wasi_sdk: false,
            },
            0,
        ),
        operation(Phase::WaitingToBuild, 1),
        operation(Phase::Cloning, 2),
    ];
    assert_eq!(
        working(&operations, 10),
        "Swift extension: building (10s) (+2 more)"
    );
}

#[test]
fn success_clears_after_five_seconds() {
    let installed = Installed {
        id: "swift".into(),
        commit: COMMIT.into(),
        log_path: PathBuf::from("/logs/swift.log"),
        already_installed: false,
    };
    let at = UNIX_EPOCH + Duration::from_secs(1_000);
    let line = |after_millis: u64| {
        status_line(
            &[],
            None,
            Some((&installed, at)),
            &list(),
            at + Duration::from_millis(after_millis),
        )
    };
    assert_eq!(
        line(0),
        Some(StatusLine::Installed("Swift installed".into()))
    );
    assert_eq!(
        line(4_999),
        Some(StatusLine::Installed("Swift installed".into()))
    );
    assert_eq!(line(5_000), None);
}

#[gpui::test]
async fn show_log_opens_the_file_read_only(cx: &mut TestAppContext) {
    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        editor::init(cx);
        app_state
    });
    cx.update(|cx| <dyn Fs>::set_global(app_state.fs.clone(), cx));
    app_state
        .fs
        .as_fake()
        .insert_tree("/logs", json!({"swift.log": "cloning\nbuilding\n"}))
        .await;
    let project = Project::test(app_state.fs.clone(), ["/logs".as_ref()], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    let task = workspace.update_in(&mut cx, |workspace, window, cx| {
        open_read_only(workspace, PathBuf::from("/logs/swift.log"), window, cx)
    });
    task.await.unwrap();
    cx.run_until_parked();
    let read_only = workspace.read_with(&cx, |workspace, cx| {
        let editor = workspace
            .active_item(cx)
            .and_then(|item| item.downcast::<Editor>())
            .expect("the log opened in an editor");
        editor.read(cx).read_only(cx)
    });
    assert!(read_only);
}

#[test]
fn the_more_count_appears_only_above_one_build() {
    let now = 10;
    assert_eq!(
        status_line(
            &[],
            None,
            None,
            &list(),
            UNIX_EPOCH + Duration::from_secs(now)
        ),
        None
    );
    let one = [operation(Phase::Cloning, 0)];
    assert_eq!(
        working(&one, now),
        "Swift extension: cloning (10s)",
        "one build has no count"
    );
    let two = [operation(Phase::Cloning, 0), operation(Phase::Cloning, 1)];
    assert_eq!(
        working(&two, now),
        "Swift extension: cloning (10s) (+1 more)"
    );
}

#[test]
fn working_and_installed_are_muted_and_a_failure_is_an_error() {
    assert_eq!(
        status_tone(&StatusLine::Working("Swift extension: cloning (1s)".into())),
        StatusTone::Muted
    );
    assert_eq!(
        status_tone(&StatusLine::Installed("Swift installed".into())),
        StatusTone::Muted
    );
    assert_eq!(
        status_tone(&StatusLine::Failed(
            "Swift extension failed to build: x".into()
        )),
        StatusTone::Error
    );
}

#[gpui::test]
async fn the_item_is_shown_exactly_while_a_line_is_shown(cx: &mut TestAppContext) {
    cx.update(|cx| {
        AppState::test(cx);
        crate::init(cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store
                .set_user_settings(r#"{"language_extensions": {"enabled": true}}"#, cx)
                .result()
                .unwrap();
        })
    });
    let layout = Layout::new("/extensions".into());
    let deps = InstallerDeps {
        layout: layout.clone(),
        git: Arc::new(FakeGit::new()),
        host: Rc::new(FakeHost::new(layout, ApiVersion::new(0, 7, 0))),
        tools: Arc::new(FixedTools(ToolProbe {
            git: Probe::Found,
            cargo: Probe::Found,
            rustc_sysroot: Probe::Found,
            wasm_target: Probe::Found,
            rustup: Probe::Found,
        })),
        clock: Arc::new(FixedClock(UNIX_EPOCH + Duration::from_secs(1_700_000_000))),
        list: Arc::new(list()),
        is_blocked_host: bongos_net::is_blocked_host,
        write_record: bongos_extensions_model::write_atomic,
    };
    let installer = cx.update(|cx| {
        let installer = cx.new(|_| Installer::new(deps));
        Installer::set_global(installer.clone(), cx);
        installer
    });
    let (item, cx) =
        cx.add_window_view(|_, cx| ExtensionBuildStatus::new(WeakEntity::new_invalid(), cx));
    assert!(
        !item.read_with(cx, |item, cx| item.is_shown(cx)),
        "no builds"
    );

    let _task = installer.update(cx, |installer, cx| {
        installer.install(
            "https://example.com/acme/swift-extension",
            None,
            None,
            Trust::Listed,
            cx,
        )
    });
    assert!(
        item.read_with(cx, |item, cx| item.is_shown(cx)),
        "one build"
    );

    cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store
                .set_user_settings(r#"{"language_extensions": {"enabled": false}}"#, cx)
                .result()
                .unwrap();
        })
    });
    assert!(
        !item.read_with(cx, |item, cx| item.is_shown(cx)),
        "the feature is off"
    );
}
