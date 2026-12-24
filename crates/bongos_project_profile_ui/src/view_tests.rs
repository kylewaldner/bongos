//! The changes after install, the status view and the Lanes view section.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use bongos_project_profile_model::confirmation::Comparison;
use bongos_project_profile_model::scheduler::shipped;
use bongos_work_model::PersonAtKeyboard;
use gpui::{
    AppContext as _, Empty, Entity, IntoElement, Render, TestAppContext, VisualTestContext,
};

use crate::view::{self, ProjectProfileView};
use bongos_project_profile::definition_files::DefinitionFiles;
use bongos_project_profile::install_review::{Options, Started, Target, start};
use bongos_project_profile::store::Store;
use bongos_project_profile::test_support::{Harness, PROJECT, desk};
use bongos_project_profile::timers::{Exec, SchedulerRunner, TimerSetup};

const SLUG: &str = "desk";

/// A scheduler that starts nothing.
struct NoScheduler;

impl SchedulerRunner for NoScheduler {
    fn run(&self, _argv: &[String]) -> Exec {
        Exec {
            success: true,
            output: String::new(),
        }
    }
}

/// The window's root.
struct Root;

impl Render for Root {
    fn render(&mut self, _: &mut gpui::Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
        Empty
    }
}

/// A profile with two actions over the test's folder (`@`): a directory and a file from a
/// template. No action runs a command, so no test starts a process.
const ACTIONS: &str = r#"
[[install]]
id = "dirs"
make_directory = ["@/ws"]

[[install]]
id = "conf"
write_file = { template = "templates/tool.conf", path = "@/tool.conf" }
"#;

const TEMPLATE: &str = "mode = a\n";

struct Setup {
    harness: Harness,
    root: PathBuf,
    _dir: tempfile::TempDir,
}

impl Setup {
    fn new(cx: &mut TestAppContext) -> Self {
        cx.update(|cx| {
            let _ = workspace::AppState::test(cx);
            editor::init(cx);
        });
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        Self {
            harness: Harness::new(cx),
            root,
            _dir: dir,
        }
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.root.join(relative)
    }

    /// The files of master: `profile` (with `@` the test's folder) and the template.
    fn files(&self, profile: &str, template: &str) -> DefinitionFiles {
        let profile = profile.replace('@', &self.root.to_string_lossy());
        DefinitionFiles::new([
            (
                "lanes/lanes.toml".to_string(),
                bongos_project_profile::test_support::LANES.to_string(),
            ),
            (format!("profiles/{SLUG}/profile.toml"), profile),
            (
                format!("profiles/{SLUG}/templates/tool.conf"),
                template.to_string(),
            ),
        ])
    }

    fn store(&self) -> &Store {
        self.harness.profiles.store()
    }

    fn master(&self, commit: &str, files: DefinitionFiles) {
        self.harness.repos.commit(commit, files);
        self.harness.repos.verify(commit);
    }

    /// Reads master's verified commit into the lane source, as a window does.
    fn read_master(&self, cx: &mut TestAppContext) {
        let reading = cx.update(|cx| self.harness.source.read_master(PROJECT, cx));
        cx.run_until_parked();
        futures::FutureExt::now_or_never(reading).expect("master was read");
    }

    fn timers(&self) -> TimerSetup {
        let cli = self.path("bongos-cli");
        let home = self.root.to_string_lossy().into_owned();
        TimerSetup {
            runner: Arc::new(NoScheduler),
            shipped: shipped(),
            cli: Arc::new(move || Ok(cli.clone())),
            xdg_config_home: format!("{home}/.config"),
            home,
            user: "tester".to_string(),
            uid: 1000,
        }
    }

    /// Confirms `files` as a person did before, then installs master at `commit`.
    fn install(&self, commit: &str, files: &DefinitionFiles, cx: &mut TestAppContext) {
        self.store()
            .write_confirmation(
                PROJECT,
                SLUG,
                "c0",
                chrono::DateTime::<chrono::Utc>::UNIX_EPOCH,
                "earlier",
                &files.profile_folder(SLUG),
                PersonAtKeyboard::for_test(),
            )
            .unwrap();
        self.master(commit, files.clone());
        let loading = cx.update(|cx| self.harness.source.load_commit(PROJECT, commit, cx));
        cx.run_until_parked();
        let at = futures::FutureExt::now_or_never(loading)
            .expect("the commit was read")
            .unwrap();
        let target = Target {
            source: self.harness.source.clone(),
            project: PROJECT.to_string(),
            project_name: "Project".to_string(),
            repository: None,
            slug: SLUG.to_string(),
            commit: commit.to_string(),
            at,
            timers: self.timers(),
            show_only: false,
        };
        let options = Options {
            confirm_unchanged: false,
            command_timeout: Duration::from_secs(60),
            output_tail_bytes: 1024,
        };
        let started = cx.update(|cx| start(target, options, cx));
        cx.run_until_parked();
        match futures::FutureExt::now_or_never(started).expect("the install finished") {
            Started::Installed(result) => {
                assert!(result.starts_with("Installed 2 of 2."), "{result}")
            }
            Started::View(_) => panic!("an unchanged confirmed profile installs without the view"),
            Started::Failed(message) => panic!("{message}"),
        }
        self.harness.point_at(SLUG);
    }

    fn open<'a>(
        &self,
        cx: &'a mut TestAppContext,
    ) -> (Entity<ProjectProfileView>, &'a mut VisualTestContext) {
        let (_root, window) = cx.add_window_view(|_, _| Root);
        let source = self.harness.source.clone();
        let view = window.update(|window, cx| {
            cx.new(|cx| ProjectProfileView::new(source, PROJECT.to_string(), window, cx))
        });
        window.run_until_parked();
        (view, window)
    }
}

fn tree(root: &Path) -> Vec<(String, Vec<u8>)> {
    fn walk(dir: &Path, root: &Path, out: &mut Vec<(String, Vec<u8>)>) {
        let mut entries: Vec<_> = std::fs::read_dir(dir).unwrap().flatten().collect();
        entries.sort_by_key(|entry| entry.path());
        for entry in entries {
            let path = entry.path();
            let name = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .into_owned();
            if path.is_dir() {
                out.push((name, Vec::new()));
                walk(&path, root, out);
            } else {
                out.push((name, std::fs::read(&path).unwrap()));
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out
}

#[gpui::test]
fn a_landed_change_to_an_installed_action_shows_one_action_differs_and_the_machine_is_unchanged(
    cx: &mut TestAppContext,
) {
    let setup = Setup::new(cx);
    let installed = setup.files(&format!("schema = 1\nname = \"Desk\"\n{ACTIONS}"), TEMPLATE);
    setup.install("c1", &installed, cx);
    assert!(setup.path("ws").is_dir());
    let machine_before = tree(&setup.root);

    // A change lands: the directory moves. Nothing is installed by it.
    let landed = setup.files(
        &format!(
            "schema = 1\nname = \"Desk\"\n{}",
            ACTIONS.replace("@/ws\"", "@/ws2\"")
        ),
        TEMPLATE,
    );
    setup.master("c2", landed);
    setup.read_master(cx);

    let inputs = bongos_project_profile::changes::PlanInputs::of(&setup.harness.source, PROJECT)
        .expect("the active project profile is read");
    let changes = inputs.changes();
    assert!(changes.installed);
    assert_eq!(
        changes.summary().as_deref(),
        Some("changed since install: 1 action differs")
    );
    assert_eq!(changes.differing.len(), 1);
    assert_eq!(changes.differing[0].action_id, "dirs");
    assert_eq!(
        tree(&setup.root),
        machine_before,
        "the machine is unchanged"
    );
    assert!(!setup.path("ws2").exists());

    let (view, window) = setup.open(cx);
    let text = view.update(window, |view, cx| view.text(cx));
    assert!(
        text.contains("changed since install: 1 action differs"),
        "{text}"
    );
    assert_eq!(
        tree(&setup.root),
        machine_before,
        "the view changed nothing"
    );
}

#[gpui::test]
fn show_changes_lists_the_diff_and_the_differing_actions(cx: &mut TestAppContext) {
    let setup = Setup::new(cx);
    let installed = setup.files(&format!("schema = 1\nname = \"Desk\"\n{ACTIONS}"), TEMPLATE);
    setup.install("c1", &installed, cx);

    let landed = setup.files(
        &format!("schema = 1\nname = \"Desk\"\n{ACTIONS}"),
        "mode = b\n",
    );
    setup.master("c2", landed);
    setup.read_master(cx);

    let changes = bongos_project_profile::changes::PlanInputs::of(&setup.harness.source, PROJECT)
        .unwrap()
        .changes();
    assert!(matches!(changes.comparison, Comparison::Differs { .. }));
    let text = changes.text();
    assert!(
        text.contains("changed since install: 1 action differs"),
        "{text}"
    );
    assert!(text.contains("conf: write file "), "{text}");
    assert!(text.contains("from templates/tool.conf"), "{text}");
    assert!(!text.contains("dirs:"), "{text}");
    assert!(text.contains("-mode = a"), "{text}");
    assert!(text.contains("+mode = b"), "{text}");
    assert!(text.contains("Run project profile: install"), "{text}");
}

#[test]
fn nothing_to_apply_does_not_suggest_installing() {
    let changes = bongos_project_profile::changes::Changes {
        slug: "desk".to_string(),
        name: "Desk".to_string(),
        commit: "c1".to_string(),
        installed: true,
        differing: Vec::new(),
        comparison: Comparison::Same,
        diff: String::new(),
    };
    let text = changes.text();
    assert!(text.contains("Every action matches"), "{text}");
    assert!(!text.contains("Run project profile: install"), "{text}");
}

#[test]
fn drift_counts_are_said_in_the_singular_and_the_plural() {
    assert_eq!(
        bongos_project_profile::install::drift_text(1),
        "changed since install: 1 action differs"
    );
    assert_eq!(
        bongos_project_profile::install::drift_text(3),
        "changed since install: 3 actions differ"
    );
}

#[gpui::test]
fn the_view_shows_each_effective_value_with_its_layer(cx: &mut TestAppContext) {
    let setup = Setup::new(cx);
    let profile = format!(
        "{}\n[pools.build]\nsize = 3\n\n[settings]\n\"repository.snapshot_interval_minutes\" = 15\n\
         \"approval.timeout\" = 1\n",
        desk(2, "on", 5)
    );
    setup.master("c1", bongos_project_profile::test_support::files(&profile));
    setup.harness.point_at(SLUG);
    setup.read_master(cx);

    let (view, window) = setup.open(cx);
    let text = view.update(window, |view, cx| view.text(cx));
    for expected in [
        "Active project profile: Desk (desk)",
        "lane count build: 2 (from project profile Desk)",
        "pool size build: 3 (from project profile Desk)",
        "setting repository.snapshot_interval_minutes: 15 (from project profile Desk)",
        "project profile tries to override a protected key: approval.timeout",
        "Not installed on this machine.",
        "v: verify now",
    ] {
        assert!(text.contains(expected), "{expected:?} is not in:\n{text}");
    }
}

#[gpui::test]
fn the_view_with_no_active_project_profile_says_so(cx: &mut TestAppContext) {
    let setup = Setup::new(cx);
    let (view, window) = setup.open(cx);
    let text = view.update(window, |view, cx| view.text(cx));
    assert!(text.contains(view::NO_ACTIVE), "{text}");
}

#[gpui::test]
fn the_lanes_view_section_names_the_project_profile_and_the_last_refusal(cx: &mut TestAppContext) {
    let setup = Setup::new(cx);
    setup.master(
        "c1",
        bongos_project_profile::test_support::files(&desk(1, "on", 5)),
    );
    setup.harness.point_at(SLUG);
    setup.read_master(cx);
    let rows = view::section_rows(&setup.harness.source, &[PROJECT.to_string()]);
    assert_eq!(
        rows.first().map(String::as_str),
        Some("project profile Desk")
    );

    let refusal: toml::Value = toml::from_str(
        "scope = \"dispatcher\"\nat = \"2030-01-02T04:30:00+00:00\"\nrequirements = [\"drive:fast\"]\n\
         messages = [\"drive 'fast' not mounted\"]\n",
    )
    .unwrap();
    assert_eq!(
        view::refusal_line(&refusal).as_deref(),
        Some("last start refused: drive 'fast' not mounted (04:30)")
    );
}

#[gpui::test]
fn the_view_reports_project_profile_mode(cx: &mut TestAppContext) {
    let setup = Setup::new(cx);
    let (view, window) = setup.open(cx);
    let mode = view.read_with(window, |view, cx| {
        workspace::item::Item::major_mode(view, cx).map(|mode| mode.as_str().to_string())
    });
    assert_eq!(mode.as_deref(), Some("project-profile-mode"));
}
