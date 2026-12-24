use std::sync::Arc;
use std::time::Duration;

use bongos_settings_model::SettingPath;
use fs::{FakeFs, Fs as _, RemoveOptions};
use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext};
use project::Project;
use serde_json::{Value, json};
use settings::{SettingsStore, default_settings};
use workspace::{AppState, MultiWorkspace, Workspace};

use crate::controls;
use crate::{
    EditorFile, HeaderModel, KEEP_MINE_TEXT, OUTSIDE_NOTICE, RELOAD_TEXT, SAVED_NOT_APPLIED,
    SettingsEditorView, save_will_change,
};

/// The user file the editor starts from; it turns the editor commands on.
const BASE: &str =
    r#"{ "settings_editor": { "enabled": true }, "tabs": { "close_position": "left" } }"#;

fn settings_path() -> std::path::PathBuf {
    paths::settings_file().clone()
}

/// A workspace over a `FakeFs` whose user settings file holds `initial` (no file for `None`)
/// and is watched by the settings store.
async fn harness<'a>(
    initial: Option<&str>,
    cx: &'a mut TestAppContext,
) -> (Arc<FakeFs>, Entity<Workspace>, &'a mut VisualTestContext) {
    let fs = FakeFs::new(cx.executor());
    fs.create_dir(settings_path().parent().unwrap())
        .await
        .unwrap();
    if let Some(text) = initial {
        fs.insert_file(settings_path(), text.as_bytes().to_vec())
            .await;
    }
    cx.run_until_parked();
    cx.update(|cx| {
        command_palette_hooks::init(cx);
        AppState::test(cx);
        let mut store = SettingsStore::new(cx, &default_settings());
        store.watch_settings_files(fs.clone(), cx, |_, _, _| {});
        cx.set_global(store);
        crate::init(cx);
    });
    let project = Project::test(fs.clone(), [], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi, _| multi.workspace().clone())
        .unwrap();
    let cx = VisualTestContext::from_window(window.into(), cx).into_mut();
    workspace.update_in(cx, |workspace, window, cx| {
        crate::actions::register(workspace);
        window.focus(&gpui::Focusable::focus_handle(workspace, cx), cx)
    });
    settle(cx);
    (fs, workspace, cx)
}

/// Lets the watcher deliver pending events, past its 100 ms debounce.
fn settle(cx: &mut VisualTestContext) {
    cx.executor().advance_clock(Duration::from_millis(150));
    cx.run_until_parked();
}

fn dispatch(name: &str, cx: &mut VisualTestContext) {
    let action = cx.update(|_, cx| cx.build_action(name, None).unwrap());
    cx.update(|window, cx| window.dispatch_action(action, cx));
    settle(cx);
}

fn open_editor(
    workspace: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> (Entity<SettingsEditorView>, Entity<EditorFile>) {
    workspace.update_in(cx, |workspace, window, cx| {
        crate::view::open_or_focus(workspace, window, cx)
    });
    settle(cx);
    let view = workspace.read_with(cx, |workspace, cx| {
        workspace.item_of_type::<SettingsEditorView>(cx).unwrap()
    });
    let file = view.read_with(cx, |view, _| view.file().clone());
    (view, file)
}

fn close_editor(
    workspace: &Entity<Workspace>,
    view: Entity<SettingsEditorView>,
    cx: &mut VisualTestContext,
) {
    let pane = workspace.read_with(cx, |workspace, _| workspace.active_pane().clone());
    pane.update_in(cx, |pane, window, cx| {
        pane.remove_item(gpui::Entity::entity_id(&view), false, false, window, cx)
    });
    drop(view);
    settle(cx);
}

fn path(keys: &[&str]) -> SettingPath {
    SettingPath::keys(keys)
}

fn stage(file: &Entity<EditorFile>, keys: &[&str], value: Value, cx: &mut VisualTestContext) {
    cx.update(|_, cx| controls::set_value(file, &path(keys), value, cx));
}

fn staged_count(file: &Entity<EditorFile>, cx: &mut VisualTestContext) -> usize {
    file.read_with(cx, |file, _| file.draft.staged.len())
}

fn base_of(file: &Entity<EditorFile>, cx: &mut VisualTestContext) -> String {
    file.read_with(cx, |file, _| file.draft.base.clone())
}

fn header(file: &Entity<EditorFile>, cx: &mut VisualTestContext) -> HeaderModel {
    cx.update(|_, cx| HeaderModel::of(file.read(cx), cx))
}

fn disk(fs: &FakeFs) -> String {
    String::from_utf8(fs.read_file_sync(settings_path()).unwrap()).unwrap()
}

async fn write_outside(fs: &FakeFs, text: &str, cx: &mut VisualTestContext) {
    fs.insert_file(settings_path(), text.as_bytes().to_vec())
        .await;
    settle(cx);
}

fn close_position(cx: &mut VisualTestContext) -> Option<String> {
    cx.update(|_, cx| {
        cx.global::<SettingsStore>()
            .merged_settings()
            .tabs
            .as_ref()
            .and_then(|tabs| tabs.close_position)
            .map(|position| format!("{position:?}"))
    })
}

fn held(cx: &mut VisualTestContext) -> bool {
    cx.update(|_, cx| cx.global::<SettingsStore>().held_user_text().is_some())
}

fn restart_of(
    view: &Entity<SettingsEditorView>,
    cx: &mut VisualTestContext,
) -> Vec<(SettingPath, String)> {
    view.read_with(cx, |view, _| view.restart_settings())
}

fn stage_right(file: &Entity<EditorFile>, cx: &mut VisualTestContext) {
    stage(file, &["tabs", "close_position"], json!("right"), cx);
}

#[gpui::test]
async fn save_writes_the_file_and_keeps_the_settings_as_they_were(cx: &mut TestAppContext) {
    let (fs, workspace, cx) = harness(Some(BASE), cx).await;
    let (_view, file) = open_editor(&workspace, cx);
    assert_eq!(close_position(cx).as_deref(), Some("Left"));
    stage_right(&file, cx);
    assert_eq!(staged_count(&file, cx), 1);
    assert_eq!(disk(&fs), BASE);

    dispatch("settings::Save", cx);

    let written = disk(&fs);
    assert!(
        written.contains(r#""close_position": "right""#),
        "{written}"
    );
    assert_eq!(close_position(cx).as_deref(), Some("Left"));
    assert_eq!(staged_count(&file, cx), 0);
    assert_eq!(base_of(&file, cx), written);
    assert!(held(cx));
    assert!(
        header(&file, cx)
            .status
            .contains(&SAVED_NOT_APPLIED.to_string())
    );
    assert_eq!(header(&file, cx).outside_notice, None);

    // The file as a buffer shows the change.
    let project = workspace.read_with(cx, |workspace, _| workspace.project().clone());
    let buffer = project
        .update(cx, |project, cx| {
            project.open_local_buffer(settings_path(), cx)
        })
        .await
        .unwrap();
    let text = buffer.read_with(cx, |buffer, _| buffer.text());
    assert_eq!(text, written);
    assert!(text.contains("right"));
}

#[gpui::test]
async fn apply_without_save_writes_and_loads(cx: &mut TestAppContext) {
    let (fs, workspace, cx) = harness(Some(BASE), cx).await;
    let (_view, file) = open_editor(&workspace, cx);
    stage_right(&file, cx);

    dispatch("settings::Apply", cx);

    assert!(disk(&fs).contains(r#""close_position": "right""#));
    assert_eq!(close_position(cx).as_deref(), Some("Right"));
    assert!(!held(cx));
    assert_eq!(staged_count(&file, cx), 0);
    assert_eq!(base_of(&file, cx), disk(&fs));
    assert!(
        !header(&file, cx)
            .status
            .contains(&SAVED_NOT_APPLIED.to_string())
    );
    assert_eq!(header(&file, cx).outside_notice, None);
}

#[gpui::test]
async fn apply_after_save_loads_the_saved_text(cx: &mut TestAppContext) {
    let (fs, workspace, cx) = harness(Some(BASE), cx).await;
    let (_view, file) = open_editor(&workspace, cx);
    stage_right(&file, cx);
    dispatch("settings::Save", cx);
    let saved = disk(&fs);
    assert_eq!(close_position(cx).as_deref(), Some("Left"));
    assert!(held(cx));

    dispatch("settings::Apply", cx);

    assert_eq!(disk(&fs), saved, "Apply writes nothing after a Save");
    assert_eq!(close_position(cx).as_deref(), Some("Right"));
    assert!(!held(cx));
    assert!(
        !header(&file, cx)
            .status
            .contains(&SAVED_NOT_APPLIED.to_string())
    );
    assert_eq!(header(&file, cx).outside_notice, None);
}

#[gpui::test]
async fn apply_names_the_settings_that_need_a_restart(cx: &mut TestAppContext) {
    let (fs, workspace, cx) = harness(Some(BASE), cx).await;
    let (view, file) = open_editor(&workspace, cx);
    let restart = restart_of(&view, cx);
    let (restart_path, label) = restart
        .iter()
        .find(|(path, _)| path == &path_of("window_decorations"))
        .cloned()
        .expect("window_decorations needs a restart");
    stage(&file, &["window_decorations"], json!("server"), cx);
    stage_right(&file, cx);

    dispatch("settings::Apply", cx);

    assert!(disk(&fs).contains("window_decorations"));
    assert_eq!(
        staged_count(&file, cx),
        0,
        "restart settings are written, not staged"
    );
    assert_eq!(restart_path, path_of("window_decorations"));
    let status = header(&file, cx).status;
    let note = status
        .iter()
        .find(|line| line.contains("takes effect after restart"))
        .unwrap_or_else(|| panic!("a restart note in {status:?}"));
    assert!(note.contains(&label), "{note}");
}

fn path_of(key: &str) -> SettingPath {
    path(&[key])
}

#[gpui::test]
async fn revert_clears_the_staged_edits_and_writes_nothing(cx: &mut TestAppContext) {
    let (fs, workspace, cx) = harness(Some(BASE), cx).await;
    let (_view, file) = open_editor(&workspace, cx);
    stage_right(&file, cx);
    assert_eq!(staged_count(&file, cx), 1);
    assert_eq!(header(&file, cx).status, ["1 unsaved change"]);

    dispatch("settings::Revert", cx);

    assert_eq!(staged_count(&file, cx), 0);
    assert_eq!(disk(&fs), BASE);
    assert_eq!(base_of(&file, cx), BASE);
    assert!(header(&file, cx).status.is_empty());
    assert!(!held(cx));
}

const OUTSIDE: &str = r#"{ "settings_editor": { "enabled": true }, "tabs": { "close_position": "left", "git_status": true } }"#;

#[gpui::test]
async fn an_outside_edit_with_staged_changes_shows_the_notice_and_reload_takes_it(
    cx: &mut TestAppContext,
) {
    let (fs, workspace, cx) = harness(Some(BASE), cx).await;
    let (_view, file) = open_editor(&workspace, cx);
    stage_right(&file, cx);

    write_outside(&fs, OUTSIDE, cx).await;

    let shown = header(&file, cx);
    assert_eq!(shown.outside_notice.as_deref(), Some(OUTSIDE_NOTICE));
    assert_eq!(
        staged_count(&file, cx),
        1,
        "nothing is dropped before the choice"
    );
    assert_eq!(base_of(&file, cx), BASE);
    assert_eq!(disk(&fs), OUTSIDE);
    assert_eq!(RELOAD_TEXT, "Reload");

    file.update(cx, |file, cx| file.reload_outside(cx));

    assert_eq!(header(&file, cx).outside_notice, None);
    assert_eq!(staged_count(&file, cx), 0);
    assert_eq!(base_of(&file, cx), OUTSIDE);
    assert_eq!(disk(&fs), OUTSIDE);
}

#[gpui::test]
async fn keep_mine_rebases_and_save_changes_only_the_staged_keys(cx: &mut TestAppContext) {
    let (fs, workspace, cx) = harness(Some(BASE), cx).await;
    let (_view, file) = open_editor(&workspace, cx);
    stage_right(&file, cx);
    write_outside(&fs, OUTSIDE, cx).await;
    assert_eq!(KEEP_MINE_TEXT, "Keep mine");

    let count = file.update(cx, |file, cx| file.keep_mine(cx));

    assert_eq!(count, 1);
    let shown = header(&file, cx);
    assert_eq!(shown.outside_notice, None);
    assert!(shown.status.contains(&save_will_change(1)));
    assert_eq!(save_will_change(1), "Save will change 1 setting");
    assert_eq!(base_of(&file, cx), OUTSIDE);

    dispatch("settings::Save", cx);

    let written: Value = serde_json_lenient::from_str(&disk(&fs)).unwrap();
    assert_eq!(written["tabs"]["close_position"], json!("right"));
    assert_eq!(
        written["tabs"]["git_status"],
        json!(true),
        "the outside edit survives"
    );
    assert_eq!(staged_count(&file, cx), 0);
    assert!(held(cx));
    assert!(
        !header(&file, cx)
            .status
            .iter()
            .any(|line| line.starts_with("Save will"))
    );
}

#[gpui::test]
async fn an_outside_edit_with_nothing_staged_refreshes_silently(cx: &mut TestAppContext) {
    let (fs, workspace, cx) = harness(Some(BASE), cx).await;
    let (_view, file) = open_editor(&workspace, cx);

    write_outside(&fs, OUTSIDE, cx).await;

    assert_eq!(base_of(&file, cx), OUTSIDE);
    assert_eq!(header(&file, cx), HeaderModel::default());
}

#[gpui::test]
async fn an_edit_equal_to_the_base_or_the_last_written_text_is_ignored(cx: &mut TestAppContext) {
    let (fs, workspace, cx) = harness(Some(BASE), cx).await;
    let (_view, file) = open_editor(&workspace, cx);

    // Equal to the base: the text again, with a staged edit waiting.
    stage_right(&file, cx);
    write_outside(&fs, BASE, cx).await;
    assert_eq!(header(&file, cx).outside_notice, None);
    assert_eq!(staged_count(&file, cx), 1);
    assert_eq!(base_of(&file, cx), BASE);

    // The echo of our own write changes nothing.
    dispatch("settings::Save", cx);
    let saved = disk(&fs);
    assert_eq!(base_of(&file, cx), saved);
    assert_eq!(header(&file, cx).outside_notice, None);
    assert_eq!(staged_count(&file, cx), 0);
}

#[gpui::test]
async fn a_later_edit_back_to_the_saved_text_is_an_outside_edit(cx: &mut TestAppContext) {
    let (fs, workspace, cx) = harness(Some(BASE), cx).await;
    let (_view, file) = open_editor(&workspace, cx);
    stage_right(&file, cx);
    dispatch("settings::Save", cx);
    let saved = disk(&fs);

    write_outside(&fs, OUTSIDE, cx).await;
    assert_eq!(base_of(&file, cx), OUTSIDE);
    write_outside(&fs, &saved, cx).await;
    assert_eq!(base_of(&file, cx), saved);

    // With an edit staged it asks instead.
    stage(&file, &["tabs", "git_status"], json!(false), cx);
    write_outside(&fs, OUTSIDE, cx).await;
    assert_eq!(
        header(&file, cx).outside_notice.as_deref(),
        Some(OUTSIDE_NOTICE)
    );
    // The file going back to the base makes the pending choice moot.
    write_outside(&fs, &saved, cx).await;
    assert_eq!(header(&file, cx).outside_notice, None);
    file.update(cx, |file, cx| file.reload_outside(cx));
    assert_eq!(base_of(&file, cx), saved);
    assert_eq!(staged_count(&file, cx), 1);
}

#[gpui::test]
async fn edits_staged_while_a_write_is_in_flight_are_kept(cx: &mut TestAppContext) {
    let (fs, workspace, cx) = harness(Some(BASE), cx).await;
    let (_view, file) = open_editor(&workspace, cx);
    stage_right(&file, cx);
    cx.update(|_, cx| crate::header::save(&file, fs.clone(), Vec::new(), cx));
    assert!(file.read_with(cx, |file, _| file.is_busy()));
    stage(&file, &["tabs", "git_status"], json!(true), cx);
    // A second Save while busy does nothing.
    cx.update(|_, cx| crate::header::save(&file, fs.clone(), Vec::new(), cx));
    settle(cx);

    assert!(!file.read_with(cx, |file, _| file.is_busy()));
    assert_eq!(staged_count(&file, cx), 1);
    assert!(disk(&fs).contains(r#""close_position": "right""#));
    assert!(!disk(&fs).contains("git_status"));
    assert_eq!(base_of(&file, cx), disk(&fs));
    assert_eq!(header(&file, cx).status[0], "1 unsaved change");

    dispatch("settings::Save", cx);
    let written: Value = serde_json_lenient::from_str(&disk(&fs)).unwrap();
    assert_eq!(written["tabs"]["git_status"], json!(true));
    assert_eq!(staged_count(&file, cx), 0);
}

/// Starts a Save and, before it reports back, notes an outside edit to `text`.
fn save_with_outside(
    file: &Entity<EditorFile>,
    fs: &Arc<FakeFs>,
    text: &str,
    cx: &mut VisualTestContext,
) {
    let fs: Arc<dyn fs::Fs> = fs.clone();
    file.update(cx, |file, cx| {
        file.save(fs, Vec::new(), cx).detach();
        file.outside = Some(crate::OutsideChange {
            text: text.to_string(),
        });
    });
}

#[gpui::test]
async fn an_outside_edit_seen_during_a_write_is_not_lost(cx: &mut TestAppContext) {
    let (fs, workspace, cx) = harness(Some(BASE), cx).await;
    let (_view, file) = open_editor(&workspace, cx);
    stage_right(&file, cx);
    save_with_outside(&file, &fs, OUTSIDE, cx);
    settle(cx);

    // Nothing staged: the file's text is the base.
    assert_eq!(base_of(&file, cx), OUTSIDE);
    assert_eq!(header(&file, cx).outside_notice, None);

    // With an edit staged during the write the choice stays pending.
    write_outside(&fs, OUTSIDE, cx).await;
    stage(&file, &["tabs", "git_status"], json!(false), cx);
    save_with_outside(&file, &fs, BASE, cx);
    stage(&file, &["ui_font_size"], json!(15), cx);
    settle(cx);
    assert_eq!(
        header(&file, cx).outside_notice.as_deref(),
        Some(OUTSIDE_NOTICE)
    );
    assert_eq!(base_of(&file, cx), disk(&fs));
    assert_eq!(staged_count(&file, cx), 1);
}

#[gpui::test]
async fn apply_after_a_save_still_names_the_restart_settings(cx: &mut TestAppContext) {
    let (fs, workspace, cx) = harness(Some(BASE), cx).await;
    let (view, file) = open_editor(&workspace, cx);
    let restart = restart_of(&view, cx);
    stage(&file, &["window_decorations"], json!("server"), cx);
    cx.update(|_, cx| crate::header::save(&file, fs.clone(), restart.clone(), cx));
    settle(cx);
    assert!(held(cx));
    assert!(
        !header(&file, cx)
            .status
            .iter()
            .any(|line| line.contains("restart"))
    );

    cx.update(|_, cx| crate::header::apply(&file, fs.clone(), restart, cx));
    settle(cx);

    assert!(!held(cx));
    let status = header(&file, cx).status;
    assert!(
        status
            .iter()
            .any(|line| line.contains("Window decorations") && line.contains("restart")),
        "{status:?}"
    );

    // Once named, a later Apply says plain "Applied".
    cx.update(|_, cx| crate::header::apply(&file, fs.clone(), Vec::new(), cx));
    settle(cx);
    assert_eq!(header(&file, cx).status, [crate::editor_file::APPLIED]);
}

#[gpui::test]
async fn apply_with_staged_edits_after_a_save_names_the_held_restart_settings(
    cx: &mut TestAppContext,
) {
    let (_fs, workspace, cx) = harness(Some(BASE), cx).await;
    let (view, file) = open_editor(&workspace, cx);
    stage(&file, &["window_decorations"], json!("server"), cx);
    dispatch("settings::Save", cx);
    assert!(held(cx));
    stage_right(&file, cx);

    dispatch("settings::Apply", cx);

    assert!(!held(cx));
    assert_eq!(staged_count(&file, cx), 0);
    let label = restart_of(&view, cx)
        .into_iter()
        .find(|(path, _)| path == &path_of("window_decorations"))
        .map(|(_, label)| label)
        .unwrap();
    assert_eq!(
        header(&file, cx).status,
        [crate::editor_file::restart_note(&[label])]
    );
}

#[gpui::test]
async fn an_edit_set_back_while_a_write_is_in_flight_stays_staged(cx: &mut TestAppContext) {
    let (fs, workspace, cx) = harness(Some(BASE), cx).await;
    let (_view, file) = open_editor(&workspace, cx);
    stage_right(&file, cx);
    cx.update(|_, cx| crate::header::save(&file, fs.clone(), Vec::new(), cx));
    assert!(file.read_with(cx, |file, _| file.is_busy()));
    stage(&file, &["tabs", "close_position"], json!("left"), cx);
    // Revert waits for the write.
    file.update(cx, |file, cx| file.revert(cx));
    settle(cx);

    assert!(!file.read_with(cx, |file, _| file.is_busy()));
    assert!(disk(&fs).contains(r#""close_position": "right""#));
    assert_eq!(base_of(&file, cx), disk(&fs));
    let staged = file.read_with(cx, |file, _| file.draft.staged.clone());
    assert_eq!(
        staged.into_iter().collect::<Vec<_>>(),
        [(
            path(&["tabs", "close_position"]),
            bongos_settings_model::Staged::Set(json!("left"))
        )]
    );

    // Set back and then forward to the written value during the write: no change is left.
    cx.update(|_, cx| crate::header::save(&file, fs.clone(), Vec::new(), cx));
    stage(&file, &["tabs", "close_position"], json!("right"), cx);
    assert_eq!(staged_count(&file, cx), 0);
    stage(&file, &["tabs", "close_position"], json!("left"), cx);
    settle(cx);
    assert!(disk(&fs).contains(r#""close_position": "left""#));
    assert_eq!(staged_count(&file, cx), 0);
    assert_eq!(header(&file, cx).status, [SAVED_NOT_APPLIED]);
}

#[gpui::test]
async fn a_write_error_keeps_the_staged_edits_and_the_base(cx: &mut TestAppContext) {
    let (fs, workspace, cx) = harness(None, cx).await;
    let (_view, file) = open_editor(&workspace, cx);
    stage_right(&file, cx);
    // A file where the settings directory was: the settings file reads as missing and cannot
    // be written.
    let config_dir = settings_path().parent().unwrap().to_path_buf();
    fs.remove_dir(
        &config_dir,
        RemoveOptions {
            recursive: true,
            ignore_if_not_exists: false,
        },
    )
    .await
    .unwrap();
    fs.insert_file(&config_dir, b"blocker".to_vec()).await;

    cx.update(|_, cx| crate::header::save(&file, fs.clone(), Vec::new(), cx));
    settle(cx);

    let shown = header(&file, cx);
    assert!(shown.error.is_some(), "the header shows the error");
    assert_eq!(staged_count(&file, cx), 1);
    assert_eq!(base_of(&file, cx), "");
    assert_eq!(fs.read_file_sync(&config_dir).unwrap(), b"blocker".to_vec());
    assert!(!held(cx));
    assert!(!shown.status.contains(&SAVED_NOT_APPLIED.to_string()));
}

#[gpui::test]
async fn a_file_that_does_not_parse_is_read_only_and_never_written(cx: &mut TestAppContext) {
    let (fs, workspace, cx) = harness(Some(BASE), cx).await;
    let (_view, file) = open_editor(&workspace, cx);
    assert_eq!(header(&file, cx).read_only, None);

    let broken = r#"{ "tabs": { "close_position": "#;
    write_outside(&fs, broken, cx).await;

    assert_eq!(base_of(&file, cx), broken);
    assert!(header(&file, cx).read_only.is_some());
    stage_right(&file, cx);
    cx.update(|_, cx| crate::header::save(&file, fs.clone(), Vec::new(), cx));
    settle(cx);
    cx.update(|_, cx| crate::header::apply(&file, fs.clone(), Vec::new(), cx));
    settle(cx);
    assert_eq!(disk(&fs), broken, "neither Save nor Apply wrote the file");
    assert_eq!(staged_count(&file, cx), 1);
    assert!(!held(cx));
    file.update(cx, |file, cx| file.revert(cx));
    cx.update(|_, cx| crate::header::apply(&file, fs.clone(), Vec::new(), cx));
    settle(cx);
    assert!(
        !header(&file, cx)
            .status
            .contains(&crate::editor_file::APPLIED.to_string()),
        "Apply on an unreadable file says nothing"
    );
    stage_right(&file, cx);
    assert_eq!(crate::OPEN_FILE_TEXT, "Open settings file");

    // Fixing the file by hand with edits staged asks what to do with them.
    write_outside(&fs, BASE, cx).await;
    assert_eq!(
        header(&file, cx).outside_notice.as_deref(),
        Some(OUTSIDE_NOTICE)
    );
}

#[gpui::test]
async fn save_with_no_file_creates_it_with_only_the_staged_keys(cx: &mut TestAppContext) {
    let (fs, workspace, cx) = harness(None, cx).await;
    let (_view, file) = open_editor(&workspace, cx);
    assert!(fs.read_file_sync(settings_path()).is_err());
    stage_right(&file, cx);

    cx.update(|_, cx| crate::header::save(&file, fs.clone(), Vec::new(), cx));
    settle(cx);

    let written: Value = serde_json_lenient::from_str(&disk(&fs)).unwrap();
    assert_eq!(written, json!({ "tabs": { "close_position": "right" } }));
    assert_eq!(staged_count(&file, cx), 0);
    assert_eq!(base_of(&file, cx), disk(&fs));
    assert!(held(cx));
}

#[gpui::test]
async fn save_meeting_a_conflict_writes_nothing_and_shows_the_notice(cx: &mut TestAppContext) {
    let (fs, workspace, cx) = harness(Some(BASE), cx).await;
    let (_view, file) = open_editor(&workspace, cx);
    stage_right(&file, cx);
    // The file changes and the watcher has not told the editor yet.
    fs.pause_events();
    fs.insert_file(settings_path(), OUTSIDE.as_bytes().to_vec())
        .await;

    dispatch("settings::Save", cx);

    assert_eq!(disk(&fs), OUTSIDE, "nothing was written");
    assert_eq!(
        header(&file, cx).outside_notice.as_deref(),
        Some(OUTSIDE_NOTICE)
    );
    assert_eq!(staged_count(&file, cx), 1);
    assert_eq!(base_of(&file, cx), BASE);
    assert!(!held(cx));

    fs.unpause_events_and_flush();
    settle(cx);
    assert_eq!(
        header(&file, cx).outside_notice.as_deref(),
        Some(OUTSIDE_NOTICE)
    );
    assert_eq!(disk(&fs), OUTSIDE);
}

#[gpui::test]
async fn a_hold_is_kept_when_the_editor_closes_and_any_load_ends_it(cx: &mut TestAppContext) {
    let (fs, workspace, cx) = harness(Some(BASE), cx).await;
    let (view, file) = open_editor(&workspace, cx);
    stage_right(&file, cx);
    dispatch("settings::Save", cx);
    assert!(held(cx));

    close_editor(&workspace, view, cx);
    assert!(workspace.read_with(cx, |workspace, cx| {
        workspace.item_of_type::<SettingsEditorView>(cx).is_none()
    }));
    let (view, reopened) = open_editor(&workspace, cx);
    assert_eq!(reopened.entity_id(), file.entity_id());
    assert!(
        header(&reopened, cx)
            .status
            .contains(&SAVED_NOT_APPLIED.to_string())
    );

    // With no editor open, `settings: apply` loads the file and ends the hold.
    close_editor(&workspace, view, cx);
    dispatch("settings::Apply", cx);
    assert!(!held(cx));
    assert_eq!(close_position(cx).as_deref(), Some("Right"));
    assert_eq!(disk(&fs).matches("right").count(), 1);
    let (_view, reopened) = open_editor(&workspace, cx);
    assert!(
        !header(&reopened, cx)
            .status
            .contains(&SAVED_NOT_APPLIED.to_string())
    );
}

#[gpui::test]
async fn editors_of_one_file_share_one_editor_file(cx: &mut TestAppContext) {
    let (_fs, workspace, cx) = harness(Some(BASE), cx).await;
    let (first, file) = open_editor(&workspace, cx);
    let second = workspace.update_in(cx, |workspace, _, cx| {
        let file = EditorFile::shared(paths::settings_file(), cx);
        cx.new(|cx| SettingsEditorView::new(file, workspace, cx))
    });

    let other = second.read_with(cx, |view, _| view.file().clone());
    assert_eq!(other.entity_id(), file.entity_id());
    assert_eq!(
        cx.update(|_, cx| EditorFile::shared(paths::settings_file(), cx))
            .entity_id(),
        file.entity_id()
    );

    stage_right(&file, cx);
    assert_eq!(staged_count(&other, cx), 1);
    assert_eq!(
        second.read_with(cx, |view, cx| view.header(cx)),
        first.read_with(cx, |view, cx| view.header(cx))
    );
}

/// A hand-written file with comments, trailing commas, an unknown key and a value of the wrong
/// type for a known setting.
const HAND_WRITTEN: &str = r#"// my settings
{
  // the editor
  "settings_editor": { "enabled": true, },
  "zeta_unknown_key": [1, 2,],
  "ui_font_size": "very big", // wrong type
  "tabs": { "close_position": "left", /* keep */ },
}
"#;

#[gpui::test]
async fn save_replaces_only_the_changed_key_of_a_hand_written_file(cx: &mut TestAppContext) {
    let (fs, workspace, cx) = harness(Some(HAND_WRITTEN), cx).await;
    let (_view, file) = open_editor(&workspace, cx);
    stage_right(&file, cx);

    cx.update(|_, cx| crate::header::save(&file, fs.clone(), Vec::new(), cx));
    settle(cx);

    assert_eq!(
        disk(&fs),
        HAND_WRITTEN.replace(
            r#""close_position": "left""#,
            r#""close_position": "right""#
        )
    );
    assert_eq!(staged_count(&file, cx), 0);
}

#[gpui::test]
async fn save_with_nothing_staged_writes_nothing(cx: &mut TestAppContext) {
    let (fs, workspace, cx) = harness(Some(HAND_WRITTEN), cx).await;
    let (_view, file) = open_editor(&workspace, cx);
    assert_eq!(staged_count(&file, cx), 0);

    dispatch("settings::Save", cx);
    cx.update(|_, cx| crate::header::save(&file, fs.clone(), Vec::new(), cx));
    settle(cx);

    assert_eq!(disk(&fs), HAND_WRITTEN);
    assert_eq!(
        file.read_with(cx, |file, _| file.last_written.clone()),
        None
    );
    assert_eq!(base_of(&file, cx), HAND_WRITTEN);
    assert!(!held(cx));
    assert!(!file.read_with(cx, |file, _| file.is_busy()));
}

fn applied(cx: &mut VisualTestContext) -> u64 {
    cx.update(|_, cx| settings::SettingsApplied::get(cx))
}

#[gpui::test]
async fn apply_with_staged_changes_bumps_the_applied_count_once(cx: &mut TestAppContext) {
    let (_fs, workspace, cx) = harness(Some(BASE), cx).await;
    let (_view, file) = open_editor(&workspace, cx);
    stage_right(&file, cx);
    assert_eq!(applied(cx), 0);

    dispatch("settings::Apply", cx);

    assert_eq!(close_position(cx).as_deref(), Some("Right"));
    assert_eq!(applied(cx), 1);
}

#[gpui::test]
async fn apply_with_nothing_staged_bumps_the_applied_count(cx: &mut TestAppContext) {
    let (_fs, workspace, cx) = harness(Some(BASE), cx).await;
    let (_view, file) = open_editor(&workspace, cx);
    assert_eq!(staged_count(&file, cx), 0);

    dispatch("settings::Apply", cx);

    assert_eq!(applied(cx), 1);
}

#[gpui::test]
async fn apply_with_no_editor_open_bumps_the_applied_count(cx: &mut TestAppContext) {
    let (fs, workspace, cx) = harness(Some(BASE), cx).await;
    assert!(workspace.read_with(cx, |workspace, cx| {
        workspace.item_of_type::<SettingsEditorView>(cx).is_none()
    }));
    write_outside(&fs, BASE, cx).await;
    let before = applied(cx);

    dispatch("settings::Apply", cx);

    assert_eq!(applied(cx), before + 1);
}

#[gpui::test]
async fn save_does_not_bump_the_applied_count(cx: &mut TestAppContext) {
    let (_fs, workspace, cx) = harness(Some(BASE), cx).await;
    let (_view, file) = open_editor(&workspace, cx);
    stage_right(&file, cx);

    dispatch("settings::Save", cx);

    assert!(held(cx));
    assert_eq!(applied(cx), 0);
}

#[gpui::test]
async fn a_failed_apply_write_does_not_bump_the_applied_count(cx: &mut TestAppContext) {
    let (fs, workspace, cx) = harness(None, cx).await;
    let (_view, file) = open_editor(&workspace, cx);
    stage_right(&file, cx);
    let config_dir = settings_path().parent().unwrap().to_path_buf();
    fs.remove_dir(
        &config_dir,
        RemoveOptions {
            recursive: true,
            ignore_if_not_exists: false,
        },
    )
    .await
    .unwrap();
    fs.insert_file(&config_dir, b"blocker".to_vec()).await;

    cx.update(|_, cx| crate::header::apply(&file, fs.clone(), Vec::new(), cx));
    settle(cx);

    assert!(header(&file, cx).error.is_some());
    assert_eq!(applied(cx), 0);
}
