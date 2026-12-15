//! Importing settings, keymap or theme files: the check made on each source file before it is
//! copied (the loaders the app uses decide whether the text is acceptable), and the command
//! flow of picking a source, confirming and applying.

use std::cell::Cell;
use std::path::PathBuf;

use bongos_settings_import::{
    BackupStamp, ImportKind, SourceValidator, apply, confirm_detail, discover,
    nothing_found_message, plan_import, refusal_message, success_message,
};
use gpui::{App, AsyncWindowContext, Context, PathPromptOptions, PromptLevel, Task, Window};
use project::DirectoryLister;
use settings::{KeymapFile, KeymapFileLoadResult};
use workspace::notifications::NotificationId;
use workspace::{Toast, Workspace};

thread_local! {
    /// Set while an import runs, so a second one cannot start beside it. Import work runs on
    /// the foreground thread, so the flag is per thread, which also keeps parallel tests apart.
    static IMPORT_RUNNING: Cell<bool> = const { Cell::new(false) };
}

/// Holds the right to run an import; the right returns on every exit path.
struct ImportGuard;

impl ImportGuard {
    fn acquire() -> Option<Self> {
        IMPORT_RUNNING.with(|running| {
            if running.get() {
                None
            } else {
                running.set(true);
                Some(Self)
            }
        })
    }
}

impl Drop for ImportGuard {
    fn drop(&mut self) {
        IMPORT_RUNNING.with(|running| running.set(false));
    }
}

fn show_message(workspace: &mut Workspace, message: String, cx: &mut Context<Workspace>) {
    struct ImportToast;
    workspace.show_toast(
        Toast::new(NotificationId::unique::<ImportToast>(), message),
        cx,
    );
}

fn toast_later(
    workspace: &gpui::WeakEntity<Workspace>,
    message: String,
    cx: &mut AsyncWindowContext,
) {
    workspace
        .update(cx, |workspace, cx| show_message(workspace, message, cx))
        .ok();
}

/// The action entry: asks for a folder or file, then runs the import on it.
pub(crate) fn import_bongos_settings(
    workspace: &mut Workspace,
    _: &bongos_app::ImportBongosSettings,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let picked = workspace.prompt_for_open_path(
        PathPromptOptions {
            files: true,
            directories: true,
            multiple: false,
            prompt: Some("Import".into()),
        },
        DirectoryLister::Local(
            workspace.project().clone(),
            workspace.app_state().fs.clone(),
        ),
        window,
        cx,
    );
    cx.spawn_in(window, async move |workspace, cx| {
        let source = picked
            .await
            .ok()
            .flatten()
            .and_then(|paths| paths.into_iter().next());
        workspace
            .update_in(cx, |workspace, window, cx| {
                let stamp = BackupStamp::new(time::OffsetDateTime::now_utc());
                run_import(
                    workspace,
                    source,
                    paths::config_dir().clone(),
                    stamp,
                    window,
                    cx,
                )
                .detach();
            })
            .ok();
    })
    .detach();
}

/// Imports from `source` into `config_dir`; `None` means the picker was cancelled. Only one
/// import runs at a time.
pub(crate) fn run_import(
    workspace: &mut Workspace,
    source: Option<PathBuf>,
    config_dir: PathBuf,
    stamp: BackupStamp,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Task<()> {
    let Some(guard) = ImportGuard::acquire() else {
        show_message(workspace, "An import is already running".to_string(), cx);
        return Task::ready(());
    };
    cx.spawn_in(window, async move |workspace, cx| {
        let _guard = guard;
        let Some(source) = source else {
            return;
        };

        let listed = cx
            .background_executor()
            .spawn({
                let source = source.clone();
                async move { discover(&source) }
            })
            .await;
        let files = match listed {
            Ok(files) => files,
            Err(problem) => {
                toast_later(&workspace, refusal_message(&problem), cx);
                return;
            }
        };
        if files.is_empty() {
            toast_later(&workspace, nothing_found_message(&source), cx);
            return;
        }

        let planned = cx.update(|_, cx| plan_import(&files, &config_dir, &AppValidator::new(cx)));
        let Ok(planned) = planned else {
            return;
        };
        let plan = match planned {
            Ok(plan) => plan,
            Err(problem) => {
                toast_later(&workspace, refusal_message(&problem), cx);
                return;
            }
        };

        let detail = confirm_detail(&plan);
        let answer = cx.prompt(
            PromptLevel::Warning,
            "Import bongos settings?",
            Some(&detail),
            &["Import", "Cancel"],
        );
        if !matches!(answer.await, Ok(0)) {
            return;
        }

        let applied = cx
            .background_executor()
            .spawn(async move { apply(&plan, &stamp) })
            .await;
        let message = match applied {
            Ok(outcome) => success_message(&outcome),
            Err(error) => error.to_string(),
        };
        toast_later(&workspace, message, cx);
    })
}

/// Validates source files with the loaders of the running app.
pub(crate) struct AppValidator<'a> {
    cx: &'a App,
}

impl<'a> AppValidator<'a> {
    pub(crate) fn new(cx: &'a App) -> Self {
        Self { cx }
    }
}

impl SourceValidator for AppValidator<'_> {
    fn check(&self, kind: ImportKind, text: &str) -> Result<(), String> {
        match kind {
            ImportKind::Settings => {
                settings::validate_user_settings_text(text).map_err(|problem| match problem.line {
                    Some(line) => format!("line {line}: {}", problem.message),
                    None => problem.message,
                })
            }
            ImportKind::Keymap => match KeymapFile::load(text, self.cx) {
                KeymapFileLoadResult::Success { .. } => Ok(()),
                KeymapFileLoadResult::SomeFailedToLoad { error_message, .. } => {
                    Err(error_message.to_string())
                }
                KeymapFileLoadResult::JsonParseFailure { error } => Err(error.to_string()),
            },
            ImportKind::Theme => theme_settings::deserialize_user_theme(text.as_bytes())
                .map(|_| ())
                .map_err(|error| error.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::zed::tests::init_keymap_test;
    use gpui::{Entity, TestAppContext, WindowHandle};
    use project::Project;
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::Arc;
    use time::{Date, Month, PrimitiveDateTime, Time};
    use workspace::{AppState, MultiWorkspace};

    const GOOD_SETTINGS: &str = "{\n  \"ui_font_size\": 18\n}\n";
    const OLD_SETTINGS: &str = "{\n  \"ui_font_size\": 12\n}\n";
    const STAMP: &str = "20261214-103005";

    fn stamp() -> BackupStamp {
        let date = Date::from_calendar_date(2026, Month::December, 14).unwrap();
        let time = Time::from_hms(10, 30, 5).unwrap();
        let stamp = BackupStamp::new(PrimitiveDateTime::new(date, time).assume_utc());
        assert_eq!(stamp.as_str(), STAMP);
        stamp
    }

    struct Harness {
        window: WindowHandle<MultiWorkspace>,
        workspace: Entity<Workspace>,
        toasts: Rc<RefCell<Vec<String>>>,
        source: tempfile::TempDir,
        config: tempfile::TempDir,
    }

    impl Harness {
        async fn new(cx: &mut TestAppContext) -> Self {
            assert!(
                !IMPORT_RUNNING.with(|f| f.get()),
                "the import guard is free at the start of a test"
            );
            let app_state: Arc<AppState> = init_keymap_test(cx);
            let project = Project::test(app_state.fs.clone(), [], cx).await;
            let window =
                cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
            let workspace = window
                .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
                .unwrap();
            let toasts = Rc::new(RefCell::new(Vec::<String>::new()));
            cx.update(|cx| {
                let toasts = toasts.clone();
                cx.default_global::<workspace::MinibufferRouting>()
                    .set_toast_hook(Some(Rc::new(move |toast, _, _| {
                        toasts.borrow_mut().push(toast.message().to_string());
                        false
                    })));
            });
            Self {
                window,
                workspace,
                toasts,
                source: tempfile::tempdir().unwrap(),
                config: tempfile::tempdir().unwrap(),
            }
        }

        fn start(&self, source: Option<PathBuf>, cx: &mut TestAppContext) -> Task<()> {
            let config = self.config.path().to_path_buf();
            self.window
                .update(cx, |_, window, cx| {
                    self.workspace.update(cx, |workspace, cx| {
                        run_import(workspace, source, config, stamp(), window, cx)
                    })
                })
                .unwrap()
        }

        fn write_source(&self, name: &str, text: &str) {
            let path = self.source.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }

        fn config_file(&self, name: &str) -> PathBuf {
            self.config.path().join(name)
        }

        fn toasts(&self) -> Vec<String> {
            self.toasts.borrow().clone()
        }

        fn config_names(&self) -> Vec<String> {
            let mut names: Vec<String> = std::fs::read_dir(self.config.path())
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        }
    }

    #[gpui::test]
    async fn accepting_replaces_the_files_and_toasts_the_backup_folder(cx: &mut TestAppContext) {
        let harness = Harness::new(cx).await;
        harness.write_source("settings.json", GOOD_SETTINGS);
        std::fs::write(harness.config_file("settings.json"), OLD_SETTINGS).unwrap();
        let task = harness.start(Some(harness.source.path().to_path_buf()), cx);
        cx.run_until_parked();
        assert!(cx.has_pending_prompt());
        cx.simulate_prompt_answer("Import");
        cx.run_until_parked();
        task.await;
        assert_eq!(
            std::fs::read_to_string(harness.config_file("settings.json")).unwrap(),
            GOOD_SETTINGS
        );
        assert_eq!(
            std::fs::read_to_string(harness.config_file(&format!("settings.json.{STAMP}.bak")))
                .unwrap(),
            OLD_SETTINGS
        );
        let toasts = harness.toasts();
        assert_eq!(toasts.len(), 1, "{toasts:?}");
        assert!(toasts[0].starts_with("Imported 1 file."), "{toasts:?}");
        let folder = harness.config.path().display().to_string();
        assert!(toasts[0].contains(&folder), "{toasts:?}");
    }

    #[gpui::test]
    async fn cancelling_changes_nothing_and_makes_no_backup(cx: &mut TestAppContext) {
        let harness = Harness::new(cx).await;
        harness.write_source("settings.json", GOOD_SETTINGS);
        std::fs::write(harness.config_file("settings.json"), OLD_SETTINGS).unwrap();
        let task = harness.start(Some(harness.source.path().to_path_buf()), cx);
        cx.run_until_parked();
        assert!(cx.has_pending_prompt());
        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();
        task.await;
        assert_eq!(
            std::fs::read_to_string(harness.config_file("settings.json")).unwrap(),
            OLD_SETTINGS
        );
        assert_eq!(harness.config_names(), vec!["settings.json".to_string()]);
        assert!(harness.toasts().is_empty());
    }

    #[gpui::test]
    async fn a_cancelled_picker_changes_nothing(cx: &mut TestAppContext) {
        let harness = Harness::new(cx).await;
        std::fs::write(harness.config_file("settings.json"), OLD_SETTINGS).unwrap();
        let task = harness.start(None, cx);
        cx.run_until_parked();
        task.await;
        assert!(!cx.has_pending_prompt());
        assert_eq!(harness.config_names(), vec!["settings.json".to_string()]);
        assert!(harness.toasts().is_empty());
    }

    #[gpui::test]
    async fn an_invalid_source_toasts_the_problem_without_a_prompt(cx: &mut TestAppContext) {
        let harness = Harness::new(cx).await;
        harness.write_source("settings.json", "{\n  \"ui_font_sise\": 16\n}\n");
        let task = harness.start(Some(harness.source.path().to_path_buf()), cx);
        cx.run_until_parked();
        task.await;
        assert!(!cx.has_pending_prompt());
        let toasts = harness.toasts();
        assert_eq!(toasts.len(), 1, "{toasts:?}");
        assert!(toasts[0].starts_with("Nothing was imported."), "{toasts:?}");
        assert!(toasts[0].contains("ui_font_sise"), "{toasts:?}");
        assert!(harness.config_names().is_empty());
    }

    #[gpui::test]
    async fn a_source_with_nothing_to_import_toasts(cx: &mut TestAppContext) {
        let harness = Harness::new(cx).await;
        harness.write_source("notes.txt", "hello");
        let task = harness.start(Some(harness.source.path().to_path_buf()), cx);
        cx.run_until_parked();
        task.await;
        assert!(!cx.has_pending_prompt());
        let toasts = harness.toasts();
        assert_eq!(toasts.len(), 1, "{toasts:?}");
        assert!(toasts[0].starts_with("No bongos settings"), "{toasts:?}");
        assert!(harness.config_names().is_empty());
    }

    #[gpui::test]
    async fn a_second_import_is_refused_while_one_is_open(cx: &mut TestAppContext) {
        let harness = Harness::new(cx).await;
        harness.write_source("settings.json", GOOD_SETTINGS);
        let first = harness.start(Some(harness.source.path().to_path_buf()), cx);
        cx.run_until_parked();
        assert!(cx.has_pending_prompt());
        assert!(IMPORT_RUNNING.with(|f| f.get()));

        let second = harness.start(Some(harness.source.path().to_path_buf()), cx);
        cx.run_until_parked();
        second.await;
        assert_eq!(
            harness.toasts(),
            vec!["An import is already running".to_string()]
        );
        assert!(IMPORT_RUNNING.with(|f| f.get()));

        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();
        first.await;
        assert!(!IMPORT_RUNNING.with(|f| f.get()));
        // The empty config folder takes the file as an addition.
        let third = harness.start(Some(harness.source.path().to_path_buf()), cx);
        cx.run_until_parked();
        assert!(cx.has_pending_prompt());
        cx.simulate_prompt_answer("Import");
        cx.run_until_parked();
        third.await;
        assert_eq!(
            std::fs::read_to_string(harness.config_file("settings.json")).unwrap(),
            GOOD_SETTINGS
        );
        assert!(!IMPORT_RUNNING.with(|f| f.get()));
        assert_eq!(harness.config_names(), vec!["settings.json".to_string()]);
    }

    #[gpui::test]
    async fn the_import_action_is_available_once_registered(cx: &mut TestAppContext) {
        let app_state = crate::zed::tests::init_test(cx);
        let project = Project::test(app_state.fs.clone(), [], cx).await;
        let window =
            cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        cx.run_until_parked();
        let available = window
            .update(cx, |_, window, cx| {
                let action = cx
                    .build_action("bongos::ImportBongosSettings", None)
                    .unwrap();
                window.is_action_available(action.as_ref(), cx)
            })
            .unwrap();
        assert!(available);
    }

    #[gpui::test]
    async fn the_palette_finds_the_import_command(cx: &mut TestAppContext) {
        use picker::PickerDelegate as _;
        let app_state = crate::zed::tests::init_test(cx);
        let project = Project::test(app_state.fs.clone(), [], cx).await;
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        let workspace = multi_workspace.read_with(cx, |mw, _| mw.workspace().clone());
        cx.run_until_parked();
        workspace.update_in(cx, |workspace, window, cx| {
            command_palette::CommandPalette::toggle(workspace, "import bongos", window, cx);
        });
        cx.run_until_parked();
        let picker = workspace.update(cx, |workspace, cx| {
            workspace
                .active_modal::<command_palette::CommandPalette>(cx)
                .expect("the palette is open")
                .read(cx)
                .picker()
                .clone()
        });
        let count = picker.read_with(cx, |picker, _| picker.delegate.match_count());
        assert!(count >= 1, "the palette found {count} commands");
    }

    #[gpui::test]
    fn no_keymap_profile_binds_the_import_action(cx: &mut TestAppContext) {
        use settings::BaseKeymap;
        cx.update(|cx| {
            for (_, base) in BaseKeymap::OPTIONS {
                for vim in [false, true] {
                    for macos in [false, true] {
                        for meta in [settings::MetaModifier::Alt, settings::MetaModifier::Command] {
                            let bindings =
                                crate::zed::profile_key_bindings(base, vim, macos, meta, cx);
                            assert!(
                                bindings.iter().all(|binding| binding.action().name()
                                    != "bongos::ImportBongosSettings"),
                                "{base:?} vim={vim} macos={macos} binds the import action"
                            );
                        }
                    }
                }
            }
        });
    }

    fn check(kind: ImportKind, text: &str, cx: &mut TestAppContext) -> Result<(), String> {
        cx.update(|cx| AppValidator::new(cx).check(kind, text))
    }

    #[gpui::test]
    async fn a_good_keymap_passes(cx: &mut TestAppContext) {
        init_keymap_test(cx);
        let text = r#"[{"context": "Workspace", "bindings": {"ctrl-c z z": "menu::Cancel"}}]"#;
        assert_eq!(check(ImportKind::Keymap, text, cx), Ok(()));
    }

    #[gpui::test]
    async fn a_keymap_with_an_unknown_action_is_refused_by_name(cx: &mut TestAppContext) {
        init_keymap_test(cx);
        let text = r#"[{"bindings": {"ctrl-c z z": "nonexistent::NoSuchAction"}}]"#;
        let message = check(ImportKind::Keymap, text, cx).unwrap_err();
        assert!(message.contains("nonexistent::NoSuchAction"), "{message}");
    }

    #[gpui::test]
    async fn a_keymap_with_a_syntax_error_is_refused(cx: &mut TestAppContext) {
        init_keymap_test(cx);
        let text = r#"[{"bindings": {"ctrl-c z z": "menu::Cancel""#;
        let message = check(ImportKind::Keymap, text, cx).unwrap_err();
        assert!(!message.is_empty());
    }

    #[gpui::test]
    async fn a_theme_family_passes(cx: &mut TestAppContext) {
        let text = r##"{
            "name": "Imported",
            "author": "Someone",
            "themes": [
                {
                    "name": "Imported Dark",
                    "appearance": "dark",
                    "style": {"background": "#101010ff"}
                }
            ]
        }"##;
        assert_eq!(check(ImportKind::Theme, text, cx), Ok(()));
    }

    #[gpui::test]
    async fn a_misspelled_settings_key_is_refused_with_its_line(cx: &mut TestAppContext) {
        let text = "{\n  \"ui_font_sise\": 16\n}\n";
        let message = check(ImportKind::Settings, text, cx).unwrap_err();
        assert!(message.starts_with("line 2: "), "{message}");
        assert!(message.contains("ui_font_sise"), "{message}");
    }
}
