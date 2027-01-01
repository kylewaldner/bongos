//! `project profile: new`, `show` and `validate`: the files they make and read, and the views
//! they open.

use std::path::{Path, PathBuf};

use bongos_lanes_ui::open_text_buffer;
use bongos_project_profile_model::parse_profile;
use editor::Editor;
use gpui::{
    AppContext as _, Empty, IntoElement, Render, TestAppContext, VisualTestContext, WeakEntity,
};
use project::Project;
use workspace::{AppState, MultiWorkspace};

use crate::check_report::{check_report, report_view};
use crate::problems_view::ProblemsView;
use bongos_project_profile::authoring::{
    Checked, Folders, checked_folder, make_profile_folder, master_profile_text, problems_text,
    set_name_and_host, skeleton, validate_definitions,
};
use bongos_project_profile::commits::CommitProfiles;
use bongos_project_profile::definition_files::DefinitionFiles;
use bongos_project_profile::folder::default_rules;
use bongos_project_profile::test_support::LANES;

const ACTIVE: &str = r#"schema = 1
name = "Desk"
description = "the desk machine"

# where this machine keeps things
[expects]
os = "linux"
host = "desk-*"

[[install]]
id = "dirs"
make_directory = ["/data/ws"]
"#;

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// A `definitions/` folder of a working copy holding the active project profile `desk`.
fn definitions_with_desk(dir: &tempfile::TempDir) -> PathBuf {
    let definitions = dir.path().join("working-copy").join("definitions");
    write(&definitions.join("profiles/desk/profile.toml"), ACTIVE);
    write(
        &definitions.join("profiles/desk/scripts/prepare.sh"),
        "echo hi\n",
    );
    write(
        &definitions.join("profiles/desk/templates/t.conf"),
        "a = 1\n",
    );
    definitions
}

#[test]
fn new_makes_a_copy_of_the_active_project_profile_with_this_host_as_hint() {
    let dir = tempfile::tempdir().unwrap();
    let definitions = definitions_with_desk(&dir);

    let file =
        make_profile_folder(&definitions, Some("desk"), "laptop", "Laptop", "laptop-1").unwrap();
    assert_eq!(file, definitions.join("profiles/laptop/profile.toml"));
    for copied in ["scripts/prepare.sh", "templates/t.conf"] {
        assert!(
            definitions.join("profiles/laptop").join(copied).is_file(),
            "{copied} is copied"
        );
    }
    let text = std::fs::read_to_string(&file).unwrap();
    let profile = parse_profile("profile.toml", &text).unwrap();
    assert_eq!(profile.name, "Laptop");
    assert_eq!(profile.expects.host.as_deref(), Some("laptop-1"));
    assert_eq!(profile.expects.os.as_deref(), Some("linux"));
    assert_eq!(profile.install.len(), 1);
    assert!(text.contains("# where this machine keeps things"), "{text}");
    assert_eq!(
        std::fs::read_to_string(definitions.join("profiles/desk/profile.toml")).unwrap(),
        ACTIVE,
        "the active project profile is not touched"
    );

    let taken = make_profile_folder(&definitions, Some("desk"), "laptop", "Laptop", "laptop-1")
        .unwrap_err();
    assert!(
        format!("{taken:#}").contains("already a project profile"),
        "{taken:#}"
    );
    let bad = make_profile_folder(&definitions, None, "Not A Slug", "X", "h").unwrap_err();
    assert!(
        format!("{bad:#}").contains("is not a project profile name"),
        "{bad:#}"
    );
}

#[test]
fn new_makes_a_skeleton_with_the_name_and_this_host() {
    let dir = tempfile::tempdir().unwrap();
    let definitions = dir.path().join("working-copy").join("definitions");
    let file =
        make_profile_folder(&definitions, None, "build-box", "Build \"box\"", "box-7").unwrap();
    let text = std::fs::read_to_string(&file).unwrap();
    assert_eq!(text, skeleton("Build \"box\"", "box-7"));
    let profile = parse_profile("profile.toml", &text).unwrap();
    assert_eq!(profile.name, "Build \"box\"");
    assert_eq!(profile.expects.host.as_deref(), Some("box-7"));
    assert!(profile.install.is_empty());
}

#[test]
fn the_name_and_host_are_set_wherever_the_text_has_them_or_not() {
    let bare = "schema = 1\nname = \"Old\"\n";
    let edited = set_name_and_host(bare, "New", "h-1");
    let profile = parse_profile("p", &edited).unwrap();
    assert_eq!(profile.name, "New");
    assert_eq!(profile.expects.host.as_deref(), Some("h-1"));

    let no_name = "schema = 1\n\n[expects]\nos = \"linux\"\n\n[[install]]\nid = \"a\"\nmake_directory = [\"/x\"]\n";
    let edited = set_name_and_host(no_name, "Named", "h-2");
    let profile = parse_profile("p", &edited).unwrap();
    assert_eq!(profile.name, "Named");
    assert_eq!(profile.expects.host.as_deref(), Some("h-2"));
    assert_eq!(profile.expects.os.as_deref(), Some("linux"));
    assert_eq!(profile.install.len(), 1);
}

fn master_files() -> DefinitionFiles {
    DefinitionFiles::new([
        ("lanes/lanes.toml".to_string(), LANES.to_string()),
        ("profiles/desk/profile.toml".to_string(), ACTIVE.to_string()),
    ])
}

#[gpui::test]
async fn show_opens_the_master_file_read_only(cx: &mut TestAppContext) {
    let at = CommitProfiles::from_files(&master_files());
    let text = master_profile_text(&at, "desk").expect("master has the project profile");
    assert_eq!(text, ACTIVE);
    assert_eq!(master_profile_text(&at, "other"), None);

    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        editor::init(cx);
        app_state
    });
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi, _| multi.workspace().clone())
        .unwrap();
    let cx = VisualTestContext::from_window(window.into(), cx).into_mut();
    let shown = text.clone();
    workspace.update_in(cx, |workspace, window, cx| {
        open_text_buffer(
            "Project profile desk (master)".to_string(),
            shown,
            workspace,
            window,
            cx,
        )
    });
    cx.run_until_parked();
    let editor = workspace.update(cx, |workspace, cx| {
        workspace
            .active_item_as::<Editor>(cx)
            .expect("the file is open")
    });
    editor.read_with(cx, |editor, cx| {
        assert!(editor.read_only(cx), "master's file is read-only");
        assert_eq!(editor.text(cx), text);
    });
}

/// A profile with three problems that no one layer finds alone: a location on a drive that is
/// not declared, an install id used twice, and a lane kind the lane table does not declare.
const BROKEN: &str = r#"schema = 1
name = "Broken"

[locations.work]
path = "/data/work"
drive = "nope"

[lanes.buidl]
count = 1

[[install]]
id = "a"
make_directory = ["/data/a"]

[[install]]
id = "a"
make_directory = ["/data/b"]
"#;

fn line_of(text: &str, needle: &str) -> usize {
    text.lines()
        .position(|line| line.contains(needle))
        .expect(needle)
        + 1
}

fn broken_definitions(root: &Path) -> PathBuf {
    let definitions = root.join("definitions");
    write(&definitions.join("lanes/lanes.toml"), LANES);
    write(&definitions.join("profiles/desk/profile.toml"), BROKEN);
    definitions
}

#[test]
fn validate_lists_each_problem_of_a_broken_working_copy_and_of_master_with_file_and_line() {
    let dir = tempfile::tempdir().unwrap();
    let working_copy = dir.path().join("working-copies").join("fix-desk");
    let master = dir.path().join("repository");
    let working_definitions = broken_definitions(&working_copy);
    let master_definitions = broken_definitions(&master);
    let folders = Folders {
        repository: master.clone(),
        working_copies: vec![("fix-desk".to_string(), working_copy.clone())],
    };

    // The focused editor is in the working copy: it is the one checked.
    let focused = working_copy.join("definitions/profiles/desk/profile.toml");
    let (checked, definitions) = checked_folder(Some(&focused), &folders, "definitions");
    assert_eq!(
        checked,
        Checked::WorkingCopy {
            name: "fix-desk".to_string()
        }
    );
    assert_eq!(definitions, working_definitions);

    // No working copy focused, or a file elsewhere: master is.
    for focused in [None, Some(master.join("definitions/project.toml"))] {
        let (checked, definitions) = checked_folder(focused.as_deref(), &folders, "definitions");
        assert_eq!(checked, Checked::Master);
        assert_eq!(definitions, master_definitions);
    }

    for definitions in [working_definitions, master_definitions] {
        let found = validate_definitions(&definitions, &default_rules());
        let wanted = [
            (
                line_of(BROKEN, "[locations.work]"),
                "drive `nope` is not declared",
            ),
            (
                line_of(BROKEN, "[lanes.buidl]"),
                "lane kind `buidl` is not in lanes/lanes.toml",
            ),
            (BROKEN.lines().count() - 2, "install id `a` is used twice"),
        ];
        assert_eq!(found.len(), 3, "{found:#?}");
        for (line, reason) in wanted {
            assert!(
                found.iter().any(|problem| {
                    problem.file == "profiles/desk/profile.toml"
                        && problem.line == line
                        && problem.reason.contains(reason)
                }),
                "{reason} near line {line} is not in {found:#?}"
            );
        }
        let (text, rows) = problems_text("a test", &definitions, &found);
        assert!(
            text.starts_with("Project profile validation of a test: 3 problems\n"),
            "{text}"
        );
        assert_eq!(rows.len(), 3);
        let lines: Vec<&str> = text.lines().collect();
        for ((row, file, line), problem) in rows.iter().zip(&found) {
            assert_eq!(file, &definitions.join(&problem.file));
            assert_eq!(*line, problem.line);
            assert!(
                lines[*row as usize].starts_with(&format!("{}:{}:", problem.file, problem.line)),
                "row {row} is {:?}",
                lines[*row as usize]
            );
        }
    }
}

#[test]
fn validate_says_no_problems_and_one_problem_in_the_singular() {
    let (text, rows) = problems_text("master", Path::new("/d"), &[]);
    assert!(
        text.starts_with("Project profile validation of master: no problems"),
        "{text}"
    );
    assert!(rows.is_empty());

    let dir = tempfile::tempdir().unwrap();
    let definitions = dir.path().join("definitions");
    write(&definitions.join("lanes/lanes.toml"), LANES);
    write(
        &definitions.join("profiles/desk/profile.toml"),
        "schema = 1\nname = \"Desk\"\n\n[[install]]\nid = \"a\"\nmake_directory = [\"/x\"]\n\n[[install]]\nid = \"a\"\nmake_directory = [\"/y\"]\n",
    );
    let found = validate_definitions(&definitions, &default_rules());
    assert_eq!(found.len(), 1, "{found:#?}");
    let (text, _) = problems_text("master", &definitions, &found);
    assert!(text.contains(": 1 problem\n"), "{text}");
}

struct Root;

impl Render for Root {
    fn render(&mut self, _: &mut gpui::Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
        Empty
    }
}

#[gpui::test]
fn enter_on_a_problem_row_names_the_file_and_line_to_jump_to(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let _ = AppState::test(cx);
        editor::init(cx);
    });
    let dir = tempfile::tempdir().unwrap();
    let definitions = broken_definitions(dir.path());
    let found = validate_definitions(&definitions, &default_rules());
    let (text, rows) = problems_text("master", &definitions, &found);
    let (_root, cx) = cx.add_window_view(|_, _| Root);
    let expected = rows.clone();
    let view = cx.update(|window, cx| {
        cx.new(|cx| {
            ProblemsView::new(
                "Project profile problems of master".to_string(),
                text.clone(),
                rows,
                WeakEntity::new_invalid(),
                window,
                cx,
            )
        })
    });
    assert_eq!(view.read_with(cx, |view, cx| view.text(cx)), text);
    for (row, file, line) in expected {
        assert_eq!(
            view.read_with(cx, |view, _| view.target_on_row(row)),
            Some((file, line))
        );
    }
    // The title and the explanation are not problems.
    assert_eq!(view.read_with(cx, |view, _| view.target_on_row(0)), None);
}

#[gpui::test]
fn the_problems_view_reports_profile_problems_mode(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let _ = AppState::test(cx);
        editor::init(cx);
    });
    let (_root, cx) = cx.add_window_view(|_, _| Root);
    let view = cx.update(|window, cx| {
        cx.new(|cx| {
            ProblemsView::new(
                "Problems".to_string(),
                String::new(),
                Vec::new(),
                WeakEntity::new_invalid(),
                window,
                cx,
            )
        })
    });
    let mode = view.read_with(cx, |view, cx| {
        workspace::item::Item::major_mode(view, cx).map(|mode| mode.as_str().to_string())
    });
    assert_eq!(mode.as_deref(), Some("profile-problems-mode"));
}

#[gpui::test]
fn the_installed_view_reports_profile_installed_mode(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let _ = AppState::test(cx);
        editor::init(cx);
    });
    let harness = bongos_project_profile::test_support::Harness::new(cx);
    let (_root, cx) = cx.add_window_view(|_, _| Root);
    let source = harness.source;
    let view = cx.update(|window, cx| {
        cx.new(|cx| {
            crate::installed_view::ProfileInstalledView::new(
                source,
                Vec::new(),
                WeakEntity::new_invalid(),
                window,
                cx,
            )
        })
    });
    let mode = view.read_with(cx, |view, cx| {
        workspace::item::Item::major_mode(view, cx).map(|mode| mode.as_str().to_string())
    });
    assert_eq!(mode.as_deref(), Some("profile-installed-mode"));
}

/// A window with a workspace over a fake file system, which also holds `files` (absolute paths).
async fn workspace_with_files(
    files: &[(PathBuf, String)],
    cx: &mut TestAppContext,
) -> (
    gpui::Entity<workspace::Workspace>,
    &'static mut VisualTestContext,
) {
    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        editor::init(cx);
        app_state
    });
    let fake = app_state.fs.as_fake();
    for (path, text) in files {
        project::Fs::create_dir(fake.as_ref(), path.parent().unwrap())
            .await
            .unwrap();
        fake.insert_file(path, text.clone().into_bytes()).await;
    }
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi, _| multi.workspace().clone())
        .unwrap();
    let cx = VisualTestContext::from_window(window.into(), cx).into_mut();
    (workspace, cx)
}

/// Opens the check report of `checkout` the way both actions do, and returns the view.
fn open_report(
    workspace: &gpui::Entity<workspace::Workspace>,
    title: &str,
    checkout: &Path,
    cx: &mut VisualTestContext,
) -> gpui::Entity<ProblemsView> {
    let title = title.to_string();
    let checkout = checkout.to_path_buf();
    workspace.update_in(cx, |workspace, window, cx| {
        crate::actions::open_check_report(
            workspace,
            title,
            checkout,
            bongos_definitions_check::MachineFacts::none(),
            window,
            cx,
        )
    });
    cx.run_until_parked();
    workspace.update(cx, |workspace, cx| {
        workspace
            .active_item_as::<ProblemsView>(cx)
            .expect("the problems view is open")
    })
}

#[gpui::test]
async fn the_check_view_lists_the_problems_of_the_command_with_their_rows(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    broken_definitions(dir.path());
    let report = check_report(dir.path(), &bongos_definitions_check::MachineFacts::none())
        .expect("the checkout loads");
    assert!(!report.problems.is_empty());
    let (text, rows) = report_view(&report, dir.path());
    assert_eq!(text, bongos_definitions_check_model::render_text(&report));
    assert_eq!(rows.len(), report.problems.len());
    let lines: Vec<&str> = text.lines().collect();
    for ((row, file, line), (_, problem)) in rows.iter().zip(&report.problems) {
        let problem_file = bongos_definitions_check_model::shown_file(problem);
        assert_eq!(file, &dir.path().join(&problem_file));
        assert_eq!(
            *line,
            bongos_definitions_check_model::shown_line(problem).map_or(1, |line| line as usize)
        );
        let shown = lines[*row as usize];
        assert!(shown.starts_with(&problem_file), "{shown}");
        assert!(shown.ends_with(&problem.message), "{shown}");
    }

    let (workspace, cx) = workspace_with_files(&[], cx).await;
    let view = open_report(&workspace, "Definitions check", dir.path(), cx);
    assert_eq!(view.read_with(cx, |view, cx| view.text(cx)), text);
    for (row, file, line) in rows {
        assert_eq!(
            view.read_with(cx, |view, _| view.target_on_row(row)),
            Some((file, line))
        );
    }
}

#[gpui::test]
async fn enter_on_a_check_problem_opens_its_file_at_its_line(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    broken_definitions(dir.path());
    let report = check_report(dir.path(), &bongos_definitions_check::MachineFacts::none())
        .expect("the checkout loads");
    let (_, rows) = report_view(&report, dir.path());
    let (row, file, line) = rows
        .iter()
        .find(|(_, file, line)| *line > 1 && file.ends_with("profile.toml"))
        .cloned()
        .expect("a problem with a line");
    let (workspace, cx) = workspace_with_files(&[(file.clone(), BROKEN.to_string())], cx).await;
    let view = open_report(&workspace, "Definitions check", dir.path(), cx);
    view.update_in(cx, |view, window, cx| {
        view.put_cursor_on_row(row, window, cx);
        view.jump(window, cx);
    });
    cx.run_until_parked();
    let (opened, cursor_row) = workspace.update(cx, |workspace, cx| {
        let editor = workspace
            .active_item_as::<Editor>(cx)
            .expect("the file is open");
        editor.update(cx, |editor, cx| {
            let snapshot = editor.display_snapshot(cx);
            let head = editor
                .selections
                .newest::<language::Point>(&snapshot)
                .head()
                .row;
            (editor.text(cx), head)
        })
    });
    assert_eq!(opened, BROKEN);
    assert_eq!(cursor_row as usize, line - 1);
}

#[gpui::test]
async fn validate_and_check_definitions_show_the_same_report(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let master = dir.path().join("repository");
    broken_definitions(&master);
    let folders = Folders {
        repository: master.clone(),
        working_copies: Vec::new(),
    };
    // What `validate` checks: the parent of the checked `definitions/` folder.
    let (_, definitions) = checked_folder(None, &folders, "definitions");
    let validated = definitions.parent().unwrap().to_path_buf();
    assert_eq!(validated, master);

    let (workspace, cx) = workspace_with_files(&[], cx).await;
    let validate = open_report(
        &workspace,
        "Project profile problems of master",
        &validated,
        cx,
    );
    let validate_text = validate.read_with(cx, |view, cx| view.text(cx));
    let check = open_report(&workspace, "Definitions check", &master, cx);
    let check_text = check.read_with(cx, |view, cx| view.text(cx));
    assert!(
        validate_text.contains("profiles/desk/profile.toml:"),
        "{validate_text}"
    );
    assert_eq!(validate_text, check_text);
}

#[gpui::test]
async fn a_clean_project_shows_the_clean_line(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let definitions = dir.path().join("definitions");
    write(&definitions.join("lanes/lanes.toml"), LANES);
    write(&definitions.join("profiles/desk/profile.toml"), ACTIVE);
    write(
        &definitions.join("project.toml"),
        "schema = 1\nid = \"project-1\"\ntitle = \"Invoicing\"\n",
    );
    write(
        &definitions.join("task.toml"),
        "schema = 1\nid = \"g1\"\ngoal = \"g1\"\nkind = \"other\"\ncreated = 2026-01-01T10:00:00Z\n",
    );
    let (workspace, cx) = workspace_with_files(&[], cx).await;
    let view = open_report(&workspace, "Definitions check", dir.path(), cx);
    let text = view.read_with(cx, |view, cx| view.text(cx));
    assert!(text.ends_with("definitions are clean\n"), "{text}");
}
