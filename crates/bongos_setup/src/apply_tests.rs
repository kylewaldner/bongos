use std::path::{Path, PathBuf};
use std::sync::Arc;

use bongos_project_repo::{Git, GitError, Location, RepositoryLocations};
use bongos_setup_model::{
    KeymapChoice, Marker, MarkerRead, MarkerState, PickedRepository, PromptStyleChoice,
    SetupAnswers, read_marker, write_marker,
};
use bongos_work_model::{ProjectFile, read_project, serialize_project};
use fs::{FakeFs, Fs};
use gpui::{BorrowAppContext as _, TestAppContext};
use settings::SettingsStore;
use tempfile::TempDir;

use crate::apply::{ApplyEnv, ApplyReport, FailedStep, Skipped, Written, apply_with, resume_with};

/// Git is never run by these tests: a project repository is only asked for where its folder
/// already exists, which is refused before git runs.
fn git_never_run() -> Result<Git, GitError> {
    Ok(Git::at(PathBuf::from("/git-is-never-run-by-these-tests")))
}

struct Harness {
    dir: TempDir,
    fs: Arc<FakeFs>,
    env: ApplyEnv,
}

impl Harness {
    fn path(&self) -> &Path {
        self.dir.path()
    }

    /// A git repository folder `name` under `code/`, as its canonical path.
    fn repository(&self, name: &str) -> PathBuf {
        let path = self.path().join("code").join(name);
        std::fs::create_dir_all(path.join(".git")).unwrap();
        std::fs::canonicalize(path).unwrap()
    }

    async fn settings_text(&self) -> Option<String> {
        self.fs.load(paths::settings_file()).await.ok()
    }

    fn marker_state(&self) -> Option<MarkerState> {
        match read_marker(&self.env.state_dir) {
            MarkerRead::Valid(marker) => Some(marker.state()),
            _ => None,
        }
    }

    /// The titles of the old-format projects that name `repository`.
    fn projects_naming(&self, repository: &str) -> Vec<String> {
        let Ok(entries) = std::fs::read_dir(self.env.work_root.join("projects")) else {
            return Vec::new();
        };
        let mut titles: Vec<String> = entries
            .flatten()
            .filter_map(|entry| read_project(&entry.path().join("project.toml")).ok())
            .filter(|file| file.repositories.iter().any(|name| name == repository))
            .map(|file| file.title)
            .collect();
        titles.sort();
        titles
    }

    fn project_count(&self) -> usize {
        std::fs::read_dir(self.env.work_root.join("projects"))
            .map(|entries| entries.count())
            .unwrap_or(0)
    }
}

/// A settings store on the defaults, a fake file system for the settings file and a unique
/// temporary directory for the marker, the work root, the locations record and the repositories.
fn harness(cx: &mut TestAppContext) -> Harness {
    cx.update(|cx| {
        let mut store = SettingsStore::new(cx, &settings::default_settings());
        // Old-format projects, which need no git process; a test turns project repositories
        // on in its settings file.
        store.update_default_settings(cx, |content| {
            content.project_repository.get_or_insert_default().enabled = Some(false);
        });
        cx.set_global(store);
    });
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let fs = FakeFs::new(cx.executor());
    let env = ApplyEnv {
        fs: fs.clone(),
        state_dir: root.join("state"),
        work_root: root.join("work"),
        locations_path: root.join("locations.toml"),
        home: root.join("home"),
        find_git: git_never_run,
    };
    Harness { dir, fs, env }
}

/// Puts `text` in the settings file and in the store, as a start that read the file would.
async fn set_settings_file(harness: &Harness, text: &str, cx: &mut TestAppContext) {
    harness
        .fs
        .save(paths::settings_file(), &text.into(), Default::default())
        .await
        .unwrap();
    cx.update(|cx| {
        cx.update_global(|store: &mut SettingsStore, cx| {
            store.set_user_settings(text, cx).result().unwrap();
        })
    });
}

fn answers(keymap: KeymapChoice, style: PromptStyleChoice, picks: &[&Path]) -> SetupAnswers {
    SetupAnswers {
        keymap,
        prompt_style: style,
        repositories: picks
            .iter()
            .map(|path| PickedRepository {
                path: path.to_path_buf(),
            })
            .collect(),
    }
}

fn defaults_with(picks: &[&Path]) -> SetupAnswers {
    answers(KeymapChoice::Emacs, PromptStyleChoice::Modal, picks)
}

async fn run(harness: &Harness, answers: SetupAnswers, cx: &mut TestAppContext) -> ApplyReport {
    let env = harness.env.clone();
    let task = cx.update(|cx| apply_with(env, answers, cx));
    cx.run_until_parked();
    task.await
}

/// The `name` and `path` of every `work.repositories` entry in the settings file.
async fn entries(harness: &Harness) -> Vec<(String, String)> {
    let Some(text) = harness.settings_text().await else {
        return Vec::new();
    };
    let content: settings::UserSettingsContent = settings::parse_json_with_comments(&text).unwrap();
    content
        .content
        .work
        .and_then(|work| work.repositories)
        .unwrap_or_default()
        .into_iter()
        .map(|entry| {
            assert!(entry.setup_command.is_none() && entry.worktree_root.is_none());
            (entry.name, entry.path)
        })
        .collect()
}

fn text_of(path: &Path) -> String {
    path.to_str().unwrap().to_string()
}

#[gpui::test]
async fn skip_all_writes_no_settings_key_and_marks_done(cx: &mut TestAppContext) {
    let harness = harness(cx);
    let report = run(&harness, SetupAnswers::defaults(), cx).await;
    assert_eq!(report, ApplyReport::default());
    assert_eq!(
        harness.settings_text().await,
        None,
        "no settings file was made"
    );
    assert_eq!(harness.marker_state(), Some(MarkerState::Done));
    assert_eq!(harness.project_count(), 0);

    let existing = "// mine\n{\n  \"buffer_font_size\": 15\n}\n";
    set_settings_file(&harness, existing, cx).await;
    let report = run(&harness, SetupAnswers::defaults(), cx).await;
    assert_eq!(report, ApplyReport::default());
    assert_eq!(harness.settings_text().await.as_deref(), Some(existing));
}

#[gpui::test]
async fn a_changed_keymap_and_style_write_only_those_keys(cx: &mut TestAppContext) {
    let harness = harness(cx);
    let existing = "// my settings\n{\n  // keep me\n  \"buffer_font_size\": 15,\n  \"minibuffer\": {\n    \"max_rows\": 9\n  }\n}\n";
    set_settings_file(&harness, existing, cx).await;
    let report = run(
        &harness,
        answers(KeymapChoice::Vim, PromptStyleChoice::Minibuffer, &[]),
        cx,
    )
    .await;
    assert_eq!(
        report.written,
        vec![
            Written::Keymap(KeymapChoice::Vim),
            Written::PromptStyle(PromptStyleChoice::Minibuffer)
        ]
    );
    assert!(report.skipped.is_empty() && report.failed.is_empty());
    let text = harness.settings_text().await.unwrap();
    for kept in [
        "// my settings",
        "// keep me",
        "\"buffer_font_size\": 15",
        "\"max_rows\": 9",
    ] {
        assert!(text.contains(kept), "{kept} is kept: {text}");
    }
    let content: settings::UserSettingsContent = settings::parse_json_with_comments(&text).unwrap();
    assert_eq!(
        content.content.base_keymap,
        Some(settings::BaseKeymapContent::Vim)
    );
    let minibuffer = content.content.minibuffer.unwrap();
    assert_eq!(
        minibuffer.style,
        Some(settings::MinibufferStyleContent::Minibuffer)
    );
    assert_eq!(minibuffer.max_rows, Some(9));
    assert!(content.content.work.is_none(), "no other key: {text}");
    assert_eq!(harness.marker_state(), Some(MarkerState::Done));

    // Now equal to the current values, the same answers write nothing.
    let report = run(
        &harness,
        answers(KeymapChoice::Vim, PromptStyleChoice::Minibuffer, &[]),
        cx,
    )
    .await;
    assert_eq!(report, ApplyReport::default());
    assert_eq!(harness.settings_text().await.unwrap(), text);
}

#[gpui::test]
async fn the_first_run_flow_writes_at_once_with_no_save(cx: &mut TestAppContext) {
    let harness = harness(cx);
    let repository = harness.repository("alpha");
    let report = run(
        &harness,
        answers(
            KeymapChoice::Vim,
            PromptStyleChoice::Minibuffer,
            &[repository.as_path()],
        ),
        cx,
    )
    .await;
    assert!(report.failed.is_empty(), "{report:?}");
    // Nothing else runs: the settings file already holds every answer, with no editor open and
    // no Save or Apply dispatched.
    let text = harness.settings_text().await.expect("the file was written");
    let content: settings::UserSettingsContent = settings::parse_json_with_comments(&text).unwrap();
    assert_eq!(
        content.content.base_keymap,
        Some(settings::BaseKeymapContent::Vim)
    );
    assert_eq!(
        content.content.minibuffer.and_then(|m| m.style),
        Some(settings::MinibufferStyleContent::Minibuffer)
    );
    assert_eq!(entries(&harness).await.len(), 1);
    assert_eq!(harness.marker_state(), Some(MarkerState::Done));
}

#[gpui::test]
async fn two_picks_append_two_entries_and_make_two_projects(cx: &mut TestAppContext) {
    let harness = harness(cx);
    let alpha = harness.repository("alpha");
    let beta = harness.repository("beta");
    set_settings_file(
        &harness,
        "{\n  \"work\": {\n    \"repositories\": [\n      { \"name\": \"old\", \"path\": \"~/old\" }\n    ]\n  }\n}\n",
        cx,
    )
    .await;
    let report = run(&harness, defaults_with(&[&alpha, &beta]), cx).await;
    assert!(report.failed.is_empty(), "{report:?}");
    assert_eq!(
        entries(&harness).await,
        vec![
            ("old".to_string(), "~/old".to_string()),
            ("alpha".to_string(), text_of(&alpha)),
            ("beta".to_string(), text_of(&beta)),
        ]
    );
    assert_eq!(harness.projects_naming("alpha"), ["alpha"]);
    assert_eq!(harness.projects_naming("beta"), ["beta"]);
    assert_eq!(harness.project_count(), 2);
    let written: Vec<_> = report
        .written
        .iter()
        .filter(|written| matches!(written, Written::Repository { .. }))
        .collect();
    assert_eq!(written.len(), 2);
    assert_eq!(harness.marker_state(), Some(MarkerState::Done));
}

#[gpui::test]
async fn a_rerun_adds_nothing(cx: &mut TestAppContext) {
    let harness = harness(cx);
    let alpha = harness.repository("alpha");
    let beta = harness.repository("beta");
    let picks = defaults_with(&[&alpha, &beta]);
    run(&harness, picks.clone(), cx).await;
    let text = harness.settings_text().await;

    let report = run(&harness, picks, cx).await;
    assert!(report.written.is_empty(), "{report:?}");
    assert!(report.failed.is_empty(), "{report:?}");
    assert_eq!(
        report.skipped,
        vec![
            Skipped::AlreadyListed {
                name: "alpha".to_string(),
                path: alpha.clone()
            },
            Skipped::AlreadyListed {
                name: "beta".to_string(),
                path: beta.clone()
            },
            Skipped::ProjectNamesRepository {
                name: "alpha".to_string()
            },
            Skipped::ProjectNamesRepository {
                name: "beta".to_string()
            },
        ]
    );
    assert_eq!(harness.settings_text().await, text);
    assert_eq!(harness.project_count(), 2);
    assert_eq!(harness.marker_state(), Some(MarkerState::Done));
}

#[gpui::test]
async fn a_failed_settings_write_leaves_applying_and_makes_no_project(cx: &mut TestAppContext) {
    let harness = harness(cx);
    let alpha = harness.repository("alpha");
    let broken = "{ \"buffer_font_size\": ";
    harness
        .fs
        .save(paths::settings_file(), &broken.into(), Default::default())
        .await
        .unwrap();
    let report = run(
        &harness,
        answers(KeymapChoice::Vim, PromptStyleChoice::Modal, &[&alpha]),
        cx,
    )
    .await;
    assert_eq!(report.failed.len(), 1, "{report:?}");
    assert_eq!(report.failed[0].step, FailedStep::Settings);
    assert!(report.written.is_empty());
    assert_eq!(harness.settings_text().await.as_deref(), Some(broken));
    assert_eq!(harness.marker_state(), Some(MarkerState::Applying));
    assert_eq!(harness.project_count(), 0);
}

#[gpui::test]
async fn resume_after_a_crash_before_the_store_loads_duplicates_nothing(cx: &mut TestAppContext) {
    let harness = harness(cx);
    let alpha = harness.repository("alpha");
    let beta = harness.repository("beta");
    let picks = defaults_with(&[&alpha, &beta]);
    // The crash came after alpha's entry and an old-format project naming it were written, and
    // a project repository naming beta was made by hand meanwhile. No Work store exists.
    write_marker(&harness.env.state_dir, &Marker::applying(picks.clone())).unwrap();
    set_settings_file(
        &harness,
        &format!(
            "{{\n  \"work\": {{\n    \"repositories\": [\n      {{ \"name\": \"alpha\", \"path\": \"{}\" }}\n    ]\n  }}\n}}\n",
            text_of(&alpha)
        ),
        cx,
    )
    .await;
    let old = harness.env.work_root.join("projects").join("first");
    std::fs::create_dir_all(&old).unwrap();
    let mut file = ProjectFile::new("First".to_string());
    file.repositories = vec!["alpha".to_string()];
    std::fs::write(old.join("project.toml"), serialize_project(&file).unwrap()).unwrap();
    let folder = harness.path().join("repos").join("second");
    let definitions = folder.join("repository").join("definitions");
    std::fs::create_dir_all(&definitions).unwrap();
    let mut file = ProjectFile::new("Second".to_string());
    file.repositories = vec!["beta".to_string()];
    std::fs::write(
        definitions.join("project.toml"),
        serialize_project(&file).unwrap(),
    )
    .unwrap();
    RepositoryLocations::load(&harness.env.locations_path)
        .unwrap()
        .record(Location {
            id: "second".to_string(),
            repository: folder.join("repository"),
            working_copies: folder.join("working-copies"),
            state: folder.join("state"),
            files: folder.join("files"),
            folder,
            remote: None,
            converted_from: None,
        })
        .unwrap();

    let env = harness.env.clone();
    let task = cx.update(|cx| resume_with(env, cx));
    cx.run_until_parked();
    let report = task.await.expect("an applying marker resumes");
    assert!(report.failed.is_empty(), "{report:?}");
    assert_eq!(
        entries(&harness).await,
        vec![
            ("alpha".to_string(), text_of(&alpha)),
            ("beta".to_string(), text_of(&beta)),
        ]
    );
    assert_eq!(
        report.written,
        vec![Written::Repository {
            name: "beta".to_string(),
            path: beta.clone()
        }]
    );
    assert_eq!(harness.projects_naming("alpha"), ["First"]);
    assert_eq!(harness.project_count(), 1, "no project was made");
    assert_eq!(harness.marker_state(), Some(MarkerState::Done));
}

#[gpui::test]
async fn an_existing_project_folder_is_skipped_and_reported(cx: &mut TestAppContext) {
    let harness = harness(cx);
    let alpha = harness.repository("alpha");
    let projects = harness.path().join("projects");
    let folder = projects.join("alpha");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("notes.txt"), "mine").unwrap();
    set_settings_file(
        &harness,
        &format!(
            "{{\n  \"project_repository\": {{ \"enabled\": true, \"projects_dir\": \"{}\" }}\n}}\n",
            text_of(&projects)
        ),
        cx,
    )
    .await;
    let report = run(&harness, defaults_with(&[&alpha]), cx).await;
    assert!(report.failed.is_empty(), "{report:?}");
    let skipped = Skipped::FolderExists {
        name: "alpha".to_string(),
        folder: folder.clone(),
    };
    assert_eq!(report.skipped, vec![skipped.clone()]);
    assert_eq!(
        skipped.to_string(),
        "A folder for alpha already exists; nothing was overwritten"
    );
    assert_eq!(
        std::fs::read_dir(&folder).unwrap().count(),
        1,
        "the folder is left alone"
    );
    assert_eq!(
        std::fs::read_to_string(folder.join("notes.txt")).unwrap(),
        "mine"
    );
    assert_eq!(harness.marker_state(), Some(MarkerState::Done));
}

#[gpui::test]
async fn two_applies_started_together_make_one_entry_and_one_project(cx: &mut TestAppContext) {
    let harness = harness(cx);
    let alpha = harness.repository("alpha");
    let picks = defaults_with(&[&alpha]);
    let (first, second) = cx.update(|cx| {
        (
            apply_with(harness.env.clone(), picks.clone(), cx),
            apply_with(harness.env.clone(), picks.clone(), cx),
        )
    });
    cx.run_until_parked();
    let first = first.await;
    let second = second.await;
    assert!(first.failed.is_empty() && second.failed.is_empty());
    assert_eq!(
        entries(&harness).await,
        vec![("alpha".to_string(), text_of(&alpha))]
    );
    assert_eq!(harness.projects_naming("alpha"), ["alpha"]);
    assert_eq!(harness.project_count(), 1);
    let made = |report: &ApplyReport| {
        report
            .written
            .iter()
            .filter(|written| matches!(written, Written::Project { .. }))
            .count()
    };
    assert_eq!(made(&first) + made(&second), 1);
    assert_eq!(harness.marker_state(), Some(MarkerState::Done));
}

#[gpui::test]
async fn without_a_settings_file_the_write_creates_it(cx: &mut TestAppContext) {
    let harness = harness(cx);
    let alpha = harness.repository("alpha");
    assert_eq!(harness.settings_text().await, None);
    let report = run(
        &harness,
        answers(KeymapChoice::VsCode, PromptStyleChoice::Modal, &[&alpha]),
        cx,
    )
    .await;
    assert!(report.failed.is_empty(), "{report:?}");
    let text = harness.settings_text().await.expect("the file was made");
    assert!(
        text.contains("\"buffer_font_size\": 15"),
        "made from the initial content: {text}"
    );
    assert_eq!(
        entries(&harness).await,
        vec![("alpha".to_string(), text_of(&alpha))]
    );
    assert!(
        report
            .written
            .contains(&Written::Keymap(KeymapChoice::VsCode))
    );
}

#[gpui::test]
async fn an_existing_old_format_folder_is_skipped_and_the_others_continue(cx: &mut TestAppContext) {
    let harness = harness(cx);
    let alpha = harness.repository("alpha");
    let beta = harness.repository("beta");
    // A file where alpha's project folder would go.
    let projects = harness.env.work_root.join("projects");
    std::fs::create_dir_all(&projects).unwrap();
    std::fs::write(projects.join("alpha"), "not a project").unwrap();
    let report = run(&harness, defaults_with(&[&alpha, &beta]), cx).await;
    assert!(report.failed.is_empty(), "{report:?}");
    assert_eq!(
        report.skipped,
        vec![Skipped::FolderExists {
            name: "alpha".to_string(),
            folder: projects.join("alpha"),
        }]
    );
    assert_eq!(
        std::fs::read_to_string(projects.join("alpha")).unwrap(),
        "not a project"
    );
    assert_eq!(harness.projects_naming("beta"), ["beta"]);
    assert_eq!(
        harness.marker_state(),
        Some(MarkerState::Done),
        "a folder that exists is not tried again"
    );
}

#[gpui::test]
async fn a_project_write_error_is_reported_and_leaves_applying(cx: &mut TestAppContext) {
    let harness = harness(cx);
    let alpha = harness.repository("alpha");
    // A file where the projects folder would go, so no project can be written under it.
    std::fs::create_dir_all(&harness.env.work_root).unwrap();
    let projects = harness.env.work_root.join("projects");
    std::fs::write(&projects, "not a folder").unwrap();
    let report = run(&harness, defaults_with(&[&alpha]), cx).await;
    let steps: Vec<_> = report.failed.iter().map(|failed| &failed.step).collect();
    assert_eq!(steps, [&FailedStep::Project("alpha".to_string())]);
    assert_eq!(std::fs::read_to_string(&projects).unwrap(), "not a folder");
    assert_eq!(
        entries(&harness).await,
        vec![("alpha".to_string(), text_of(&alpha))]
    );
    assert_eq!(
        harness.marker_state(),
        Some(MarkerState::Applying),
        "the next start resumes"
    );
}

#[gpui::test]
async fn a_marker_write_error_is_reported_and_the_rest_applies(cx: &mut TestAppContext) {
    let mut harness = harness(cx);
    let alpha = harness.repository("alpha");
    let blocked = harness.path().join("blocked");
    std::fs::write(&blocked, "a file, not a folder").unwrap();
    harness.env.state_dir = blocked.join("state");
    let report = run(&harness, defaults_with(&[&alpha]), cx).await;
    let steps: Vec<_> = report.failed.iter().map(|failed| &failed.step).collect();
    assert_eq!(steps, [&FailedStep::Marker, &FailedStep::Marker]);
    assert_eq!(
        entries(&harness).await,
        vec![("alpha".to_string(), text_of(&alpha))]
    );
    assert_eq!(harness.projects_naming("alpha"), ["alpha"]);
}

#[gpui::test]
async fn an_applying_marker_is_resumed_once(cx: &mut TestAppContext) {
    let harness = harness(cx);
    let alpha = harness.repository("alpha");
    write_marker(
        &harness.env.state_dir,
        &Marker::applying(defaults_with(&[&alpha])),
    )
    .unwrap();
    let resume = |cx: &mut TestAppContext| {
        let env = harness.env.clone();
        let task = cx.update(|cx| resume_with(env, cx));
        cx.run_until_parked();
        task
    };
    let report = resume(cx).await.expect("the marker is applying");
    assert!(report.failed.is_empty(), "{report:?}");
    assert_eq!(harness.marker_state(), Some(MarkerState::Done));
    assert_eq!(harness.projects_naming("alpha"), ["alpha"]);
    assert_eq!(resume(cx).await, None, "nothing is left to resume");
    assert_eq!(harness.project_count(), 1);
}

#[gpui::test]
async fn a_blank_relative_or_missing_pick_is_skipped_and_never_written(cx: &mut TestAppContext) {
    let harness = harness(cx);
    let missing = harness.path().join("code").join("gone");
    let report = run(
        &harness,
        defaults_with(&[Path::new(""), Path::new("relative/alpha"), &missing]),
        cx,
    )
    .await;
    assert!(report.failed.is_empty(), "{report:?}");
    let skipped: Vec<_> = report
        .skipped
        .iter()
        .map(|skipped| match skipped {
            Skipped::UnusablePick { path, .. } => path.clone(),
            other => panic!("unexpected {other:?}"),
        })
        .collect();
    assert_eq!(
        skipped,
        [PathBuf::new(), PathBuf::from("relative/alpha"), missing]
    );
    assert_eq!(
        report.skipped[0].to_string(),
        "An empty folder path was not added"
    );
    assert_eq!(harness.settings_text().await, None);
    assert_eq!(harness.project_count(), 0);
    assert_eq!(
        harness.marker_state(),
        Some(MarkerState::Done),
        "a pick that can never be used is not retried"
    );
}

/// Puts `text` in the settings file and in the store, whatever errors its fields have.
async fn set_settings_file_with_errors(harness: &Harness, text: &str, cx: &mut TestAppContext) {
    harness
        .fs
        .save(paths::settings_file(), &text.into(), Default::default())
        .await
        .unwrap();
    cx.update(|cx| {
        cx.update_global(|store: &mut SettingsStore, cx| {
            let _ = store.set_user_settings(text, cx);
        })
    });
}

/// The settings file as a plain JSON value, read leniently.
async fn settings_value(harness: &Harness) -> serde_json::Value {
    let text = harness.settings_text().await.unwrap();
    settings::parse_json_with_comments(&text).unwrap()
}

#[gpui::test]
async fn a_malformed_repository_entry_refuses_the_write_and_keeps_every_byte(
    cx: &mut TestAppContext,
) {
    let alpha_name = "alpha";
    for entry in [
        "{ \"name\": \"no-path\" }",
        "{ \"name\": \"number\", \"path\": 1 }",
        "\"just text\"",
    ] {
        let harness = harness(cx);
        let alpha = harness.repository(alpha_name);
        let existing = format!(
            "{{\n  \"work\": {{\n    \"repositories\": [\n      {{ \"name\": \"old\", \"path\": \"~/old\" }},\n      {entry}\n    ]\n  }}\n}}\n"
        );
        set_settings_file_with_errors(&harness, &existing, cx).await;
        let report = run(
            &harness,
            answers(KeymapChoice::Vim, PromptStyleChoice::Modal, &[&alpha]),
            cx,
        )
        .await;
        let steps: Vec<_> = report.failed.iter().map(|failed| &failed.step).collect();
        assert_eq!(steps, [&FailedStep::Settings], "{entry}: {report:?}");
        assert!(
            report.failed[0].message.contains("nothing was written"),
            "{report:?}"
        );
        assert!(report.written.is_empty(), "{report:?}");
        assert_eq!(
            harness.settings_text().await.as_deref(),
            Some(existing.as_str()),
            "{entry}: every byte is kept"
        );
        assert_eq!(harness.project_count(), 0);
        assert_eq!(harness.marker_state(), Some(MarkerState::Applying));
    }
}

#[gpui::test]
async fn an_append_keeps_comments_and_unknown_fields_in_the_list(cx: &mut TestAppContext) {
    let harness = harness(cx);
    let alpha = harness.repository("alpha");
    let kept_entry = "{ \"name\": \"old\", \"path\": \"~/old\", \"future_field\": { \"x\": 1 }, \"setup_command\": 7 }";
    let existing = format!(
        "{{\n  \"work\": {{\n    \"repositories\": [\n      // my main checkout\n      {kept_entry}\n      /* trailing note */\n    ]\n  }}\n}}\n"
    );
    set_settings_file_with_errors(&harness, &existing, cx).await;
    let report = run(&harness, defaults_with(&[&alpha]), cx).await;
    assert!(report.failed.is_empty(), "{report:?}");
    let text = harness.settings_text().await.unwrap();
    for kept in ["// my main checkout", kept_entry, "/* trailing note */"] {
        assert!(text.contains(kept), "{kept} is kept: {text}");
    }
    let value = settings_value(&harness).await;
    let list = value["work"]["repositories"].as_array().unwrap();
    assert_eq!(list.len(), 2, "{text}");
    assert_eq!(list[0]["future_field"]["x"], 1);
    assert_eq!(list[0]["setup_command"], 7);
    assert_eq!(list[1]["name"], "alpha");
    assert_eq!(list[1]["path"], text_of(&alpha).as_str());
    assert_eq!(harness.marker_state(), Some(MarkerState::Done));
}

#[gpui::test]
async fn an_unrelated_field_error_does_not_fail_the_write(cx: &mut TestAppContext) {
    let harness = harness(cx);
    let alpha = harness.repository("alpha");
    let existing = "{\n  \"tab_size\": \"wide\"\n}\n";
    let (parsed, status) =
        settings::fallible_options::parse_json::<settings::UserSettingsContent>(existing);
    assert!(
        parsed.is_some() && matches!(status, settings::ParseStatus::Failed { .. }),
        "the file parses with a field error"
    );
    set_settings_file_with_errors(&harness, existing, cx).await;
    let report = run(
        &harness,
        answers(KeymapChoice::Vim, PromptStyleChoice::Modal, &[&alpha]),
        cx,
    )
    .await;
    assert!(report.failed.is_empty(), "{report:?}");
    let value = settings_value(&harness).await;
    assert_eq!(value["tab_size"], "wide", "the bad field is kept");
    assert_eq!(value["base_keymap"], "Vim");
    assert_eq!(value["work"]["repositories"][0]["name"], "alpha");
    assert_eq!(harness.projects_naming("alpha"), ["alpha"]);
    assert_eq!(harness.marker_state(), Some(MarkerState::Done));

    let report = run(
        &harness,
        answers(KeymapChoice::Vim, PromptStyleChoice::Modal, &[&alpha]),
        cx,
    )
    .await;
    assert!(report.failed.is_empty(), "{report:?}");
}

#[cfg(unix)]
#[gpui::test]
async fn a_pick_through_a_symlink_or_dots_is_written_canonical(cx: &mut TestAppContext) {
    let harness = harness(cx);
    let alpha = harness.repository("alpha");
    let links = harness.path().join("links");
    std::fs::create_dir_all(&links).unwrap();
    let link = links.join("alpha-link");
    std::os::unix::fs::symlink(&alpha, &link).unwrap();
    let report = run(&harness, defaults_with(&[&link]), cx).await;
    assert!(report.failed.is_empty(), "{report:?}");
    assert_eq!(
        entries(&harness).await,
        vec![("alpha".to_string(), text_of(&alpha))]
    );

    let dotted = harness
        .path()
        .join("code")
        .join("alpha")
        .join("..")
        .join("alpha");
    let report = run(&harness, defaults_with(&[&dotted]), cx).await;
    assert!(report.failed.is_empty(), "{report:?}");
    assert_eq!(
        report.skipped,
        vec![
            Skipped::AlreadyListed {
                name: "alpha".to_string(),
                path: alpha.clone(),
            },
            Skipped::ProjectNamesRepository {
                name: "alpha".to_string()
            },
        ]
    );
    assert_eq!(entries(&harness).await.len(), 1);
}

/// Runs one pick against a settings file holding `existing` and asserts the write was refused for
/// `cause`, with every byte kept and the marker left `applying`.
async fn assert_refused(existing: &str, cause: &str, cx: &mut TestAppContext) {
    let harness = harness(cx);
    let alpha = harness.repository("alpha");
    set_settings_file_with_errors(&harness, existing, cx).await;
    let report = run(&harness, defaults_with(&[&alpha]), cx).await;
    let steps: Vec<_> = report.failed.iter().map(|failed| &failed.step).collect();
    assert_eq!(steps, [&FailedStep::Settings], "{existing}: {report:?}");
    let message = &report.failed[0].message;
    assert!(
        message.contains(cause) && message.contains("nothing was written"),
        "{existing}: {message}"
    );
    assert!(report.written.is_empty(), "{report:?}");
    assert_eq!(
        harness.settings_text().await.as_deref(),
        Some(existing),
        "every byte is kept"
    );
    assert_eq!(harness.project_count(), 0);
    assert_eq!(harness.marker_state(), Some(MarkerState::Applying));
}

#[gpui::test]
async fn a_duplicated_work_or_repositories_key_is_refused_byte_for_byte(cx: &mut TestAppContext) {
    let old = "{ \"name\": \"old\", \"path\": \"~/old\" }";
    for existing in [
        format!(
            "{{\n  \"work\": {{\n    \"repositories\": [\n      {old}\n    ],\n    \"repositories\": null\n  }}\n}}\n"
        ),
        format!(
            "{{\n  \"work\": {{\n    \"repositories\": [\n      {old}\n    ]\n  }},\n  \"work\": {{}}\n}}\n"
        ),
        format!(
            "{{\n  \"work\": {{\n    \"repositories\": [\n      {old}\n    ]\n  }},\n  \"work\": {{\n    \"repositories\": [\n      {old}\n    ]\n  }}\n}}\n"
        ),
    ] {
        assert_refused(&existing, "appears more than once", cx).await;
    }
}

#[gpui::test]
async fn a_list_the_text_cannot_locate_is_refused_byte_for_byte(cx: &mut TestAppContext) {
    // serde reads the escaped key as `work`; the text has no `"work"` key to edit.
    let existing = "{\n  \"w\\u006frk\": {\n    \"repositories\": [\n      { \"name\": \"old\", \"path\": \"~/old\" }\n    ]\n  }\n}\n";
    assert_refused(existing, "could not be located", cx).await;
}

/// Asserts `new` is `old` with text inserted at one place, where at most `replaced` was taken out.
fn assert_only_inserted(old: &str, new: &str, replaced: &str) {
    let prefix = old
        .bytes()
        .zip(new.bytes())
        .take_while(|(a, b)| a == b)
        .count();
    let room = old.len().min(new.len()) - prefix;
    let suffix = old
        .bytes()
        .rev()
        .zip(new.bytes().rev())
        .take(room)
        .take_while(|(a, b)| a == b)
        .count();
    let removed = &old.as_bytes()[prefix..old.len() - suffix];
    assert!(
        removed.is_empty() || removed == replaced.as_bytes(),
        "only {replaced:?} may be replaced, but {:?} was:\nold: {old:?}\nnew: {new:?}",
        String::from_utf8_lossy(removed)
    );
}

#[gpui::test]
async fn an_entry_is_added_to_every_list_shape_keeping_every_old_byte(cx: &mut TestAppContext) {
    let odd = "{ \"name\": \"odd\", \"path\": \"~/a],b,[\" }";
    let odd_list =
        format!("{{\n  \"work\": {{\n    \"repositories\": [\n      {odd}\n    ]\n  }}\n}}\n");
    let cases = [
        (
            "{\n  \"work\": {\n    \"repositories\": []\n  }\n}\n",
            "",
            0,
        ),
        (
            "{\n  \"work\": {\n    \"repositories\": [\n    ]\n  }\n}\n",
            "",
            0,
        ),
        (
            "{\n  \"work\": {\n    \"repositories\": null\n  }\n}\n",
            "null",
            0,
        ),
        ("{\n  \"work\": null\n}\n", "null", 0),
        (
            "{\n  \"work\": {\n    \"repositories\": [\n      { \"name\": \"old\", \"path\": \"~/old\" },\n    ]\n  }\n}\n",
            "",
            1,
        ),
        (odd_list.as_str(), "", 1),
    ];
    for (existing, replaced, kept) in cases {
        let harness = harness(cx);
        let alpha = harness.repository("alpha");
        set_settings_file_with_errors(&harness, existing, cx).await;
        let report = run(&harness, defaults_with(&[&alpha]), cx).await;
        assert!(report.failed.is_empty(), "{existing}: {report:?}");
        let text = harness.settings_text().await.unwrap();
        assert_only_inserted(existing, &text, replaced);
        let value = settings_value(&harness).await;
        let list = value["work"]["repositories"].as_array().unwrap();
        assert_eq!(list.len(), kept + 1, "{text}");
        assert_eq!(list[kept]["name"], "alpha", "{text}");
        assert_eq!(list[kept]["path"], text_of(&alpha).as_str(), "{text}");
        if kept == 1 && existing.contains("odd") {
            assert_eq!(list[0]["path"], "~/a],b,[");
        }
        assert_eq!(harness.marker_state(), Some(MarkerState::Done));
    }
}

#[cfg(unix)]
#[gpui::test]
async fn a_pick_through_a_file_or_a_symlink_loop_is_skipped_for_good(cx: &mut TestAppContext) {
    let harness = harness(cx);
    let file = harness.path().join("file");
    std::fs::write(&file, "x").unwrap();
    let through_file = file.join("child");
    let looped = harness.path().join("loop-a");
    std::os::unix::fs::symlink(harness.path().join("loop-b"), &looped).unwrap();
    std::os::unix::fs::symlink(&looped, harness.path().join("loop-b")).unwrap();
    let report = run(&harness, defaults_with(&[&through_file, &looped]), cx).await;
    assert!(report.failed.is_empty(), "{report:?}");
    let skipped: Vec<_> = report
        .skipped
        .iter()
        .map(|skipped| match skipped {
            Skipped::UnusablePick { path, .. } => path.clone(),
            other => panic!("unexpected {other:?}"),
        })
        .collect();
    assert_eq!(skipped, [through_file, looped]);
    assert_eq!(harness.settings_text().await, None);
    assert_eq!(
        harness.marker_state(),
        Some(MarkerState::Done),
        "a pick that can never be resolved is not retried"
    );
}
