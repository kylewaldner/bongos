use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bongos_project_profile_model::manifest::EntryState;
use bongos_project_profile_model::scheduler::shipped;
use bongos_work_model::PersonAtKeyboard;
use gpui::{
    Empty, Entity, IntoElement as _, Render, TestAppContext, VisualTestContext, WeakEntity, point,
    px, size,
};
use zeroize::Zeroizing;

use super::*;
use bongos_project_profile::confirmation::CONFIRMED_FILE;
use bongos_project_profile::definition_files::{DefinitionFiles, LEFT_OUT_LARGE, LEFT_OUT_LINK};
use bongos_project_profile::exporter::{ACTIVE_KEY, INSTALLED_KEY, KV_NAMESPACE};
use bongos_project_profile::install::Choices;
use bongos_project_profile::install::Outcome;
use bongos_project_profile::machine_facts::Job as FactsJob;
use bongos_project_profile::machine_facts::MachineFacts;
use bongos_project_profile::store::INSTALL_LOCK_FILE;
use bongos_project_profile::store::Store;
use bongos_project_profile::test_support::{FakeScheduler, fake_adapter};
use bongos_project_profile::test_support::{Harness, PROJECT};
use bongos_project_profile::timers::TimerSetup;
use bongos_project_profile::timers::{Exec, SchedulerRunner};
use bongos_project_profile::verify::RequirementResult;
use bongos_project_profile::verify::{Status, VerifyReport, VerifyScope};

const SLUG: &str = "desk";
const SECRET_VALUE: &str = "s3cr3t-value-never-shown";
const TEMPLATE: &str = "home = @\n";

/// Three actions over the test's folder (`@`): a directory, a file from a template and the
/// environment file, with a variable backed by a secret read from a file.
const PROFILE: &str = r#"schema = 1
name = "Desk"
description = "the desk machine"

[secrets.API_TOKEN]
from = ["file:@/secret"]

[[variable]]
scope = "all"
name = "FLAG"
value = "on"

[[variable]]
scope = "all"
name = "TOKEN"
secret = "API_TOKEN"

[[install]]
id = "dirs"
make_directory = ["@/ws"]

[[install]]
id = "conf"
write_file = { template = "templates/tool.conf", path = "@/tool.conf" }

[[install]]
id = "env"
set_variable = "all"
"#;

/// [`PROFILE`] with a command that declares no undo and a timer that runs at night.
const PROFILE_WITH_COMMAND_AND_TIMER: &str = r#"
[expects]
scheduler = "launchd-agent"

[timers.nightly]
at = ["02:30"]
logged_out = true

[[install]]
id = "prepare"
run_command = { script = "scripts/prepare.sh", args = ["--fast", "two words"] }

[[install]]
id = "nightly"
install_timer = "nightly"
"#;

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

/// The window's root; the view is drawn only when a test draws it.
struct Root;

impl Render for Root {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

/// A machine whose drive `fast` is mounted at `@/fast`, and which notes whether the
/// confirmation record existed the first time the install asked for the mount table.
struct WatchingFacts {
    mount: PathBuf,
    record: PathBuf,
    seen: Mutex<Option<bool>>,
}

impl MachineFacts for WatchingFacts {
    fn run(&self, _about: &Path, job: FactsJob) {
        job();
    }

    fn mount_points(&self) -> std::io::Result<Vec<PathBuf>> {
        let mut seen = self.seen.lock().unwrap();
        if seen.is_none() {
            *seen = Some(self.record.exists());
        }
        Ok(vec![self.mount.clone()])
    }

    fn device(&self, path: &Path) -> std::io::Result<u64> {
        if !path.exists() {
            return Err(std::io::Error::from(std::io::ErrorKind::NotFound));
        }
        Ok(if path.starts_with(&self.mount) { 2 } else { 1 })
    }

    fn free_bytes(&self, _path: &Path) -> std::io::Result<Option<u64>> {
        Ok(None)
    }

    fn label_of(&self, _mount: &Path) -> std::io::Result<Option<String>> {
        Ok(None)
    }

    fn labels(&self) -> Vec<String> {
        Vec::new()
    }

    fn host_name(&self) -> String {
        "desk-1".to_string()
    }

    fn os(&self) -> String {
        "linux".to_string()
    }

    fn which(&self, _tool: &str) -> bool {
        false
    }

    fn env_var(&self, _name: &str) -> Option<Zeroizing<Vec<u8>>> {
        None
    }
}

struct Setup {
    harness: Harness,
    root: PathBuf,
    _dir: tempfile::TempDir,
}

fn options(confirm_unchanged: bool) -> Options {
    Options {
        confirm_unchanged,
        command_timeout: Duration::from_secs(60),
        output_tail_bytes: 1024,
    }
}

impl Setup {
    fn new(cx: &mut TestAppContext) -> Self {
        cx.update(|cx| {
            let _ = workspace::AppState::test(cx);
            editor::init(cx);
        });
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::write(root.join("secret"), SECRET_VALUE).unwrap();
        let harness = Harness::new(cx);
        Self {
            harness,
            root,
            _dir: dir,
        }
    }

    fn here(&self, text: &str) -> String {
        text.replace('@', &self.root.to_string_lossy())
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.root.join(relative)
    }

    fn files(&self, profile: &str) -> DefinitionFiles {
        DefinitionFiles::new([
            (format!("profiles/{SLUG}/profile.toml"), self.here(profile)),
            (
                format!("profiles/{SLUG}/templates/tool.conf"),
                self.here(TEMPLATE),
            ),
            (
                format!("profiles/{SLUG}/scripts/prepare.sh"),
                "#!/bin/sh\necho prepared\n".to_string(),
            ),
        ])
    }

    /// `files` is master at `commit`.
    fn master(&self, commit: &str, files: DefinitionFiles) {
        self.harness.repos.commit(commit, files);
        self.harness.repos.verify(commit);
    }

    fn store(&self) -> &Store {
        self.harness.profiles.store()
    }

    fn record(&self) -> PathBuf {
        self.store()
            .profile_dir(PROJECT, SLUG)
            .unwrap()
            .join(CONFIRMED_FILE)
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

    fn target(&self, commit: &str, show_only: bool, cx: &mut TestAppContext) -> Target {
        let loading = cx.update(|cx| self.harness.source.load_commit(PROJECT, commit, cx));
        cx.run_until_parked();
        let at = ready(loading).unwrap();
        Target {
            source: self.harness.source.clone(),
            project: PROJECT.to_string(),
            project_name: "Project".to_string(),
            repository: None,
            slug: SLUG.to_string(),
            commit: commit.to_string(),
            at,
            timers: self.timers(),
            show_only,
        }
    }

    fn start(&self, target: Target, options: Options, cx: &mut TestAppContext) -> Started {
        let task = cx.update(|cx| start(target, options, cx));
        cx.run_until_parked();
        ready(task)
    }

    /// The review of master at `commit`, which must need the view.
    fn review(&self, commit: &str, show_only: bool, cx: &mut TestAppContext) -> (Target, Review) {
        let target = self.target(commit, show_only, cx);
        match self.start(target, options(true), cx) {
            Started::View(prepared) => *prepared,
            Started::Installed(result) => panic!("installed without the view: {result}"),
            Started::Failed(message) => panic!("failed: {message}"),
        }
    }

    /// Confirms master's folder at `commit` as a person did before.
    fn confirm_before(&self, commit: &str, files: &DefinitionFiles) {
        self.store()
            .write_confirmation(
                PROJECT,
                SLUG,
                commit,
                chrono::DateTime::<chrono::Utc>::UNIX_EPOCH,
                "earlier",
                &files.profile_folder(SLUG),
                PersonAtKeyboard::for_test(),
            )
            .unwrap();
    }
}

/// The output of `task`, which must have finished once the executor parked: never blocks.
fn ready<R: 'static>(task: Task<R>) -> R {
    futures::FutureExt::now_or_never(task).expect("the task finished once parked")
}

/// A window and the view of `prepared` in it, not drawn yet.
fn open_view(
    prepared: (Target, Review),
    cx: &mut TestAppContext,
) -> (Entity<ProfileInstallView>, &mut VisualTestContext) {
    let (_root, cx) = cx.add_window_view(|_, _| Root);
    let (target, review) = prepared;
    let view = cx.update(|window, cx| {
        cx.new(|cx| {
            ProfileInstallView::new(
                target,
                review,
                options(true),
                WeakEntity::new_invalid(),
                window,
                cx,
            )
        })
    });
    (view, cx)
}

/// Draws the view, as the window shows it to the person.
fn draw(view: &Entity<ProfileInstallView>, cx: &mut VisualTestContext) {
    let view = view.clone();
    cx.draw(
        point(px(0.), px(0.)),
        size(px(900.), px(700.)),
        move |_, _| view.into_any_element(),
    );
}

fn text(view: &Entity<ProfileInstallView>, cx: &mut VisualTestContext) -> String {
    view.update(cx, |view, cx| view.text(cx))
}

fn press_y(view: &Entity<ProfileInstallView>, cx: &mut VisualTestContext) {
    view.update(cx, |view, cx| {
        view.confirm(false, PersonAtKeyboard::for_test(), cx)
    });
    cx.run_until_parked();
}

fn press_anyway(view: &Entity<ProfileInstallView>, cx: &mut VisualTestContext) {
    view.update(cx, |view, cx| {
        view.confirm(true, PersonAtKeyboard::for_test(), cx)
    });
    cx.run_until_parked();
}

#[gpui::test]
fn the_view_lists_every_action_exactly_and_no_secret_value(cx: &mut TestAppContext) {
    let setup = Setup::new(cx);
    std::fs::write(setup.path("tool.conf"), "mine\n").unwrap();
    let profile = format!("{PROFILE}{PROFILE_WITH_COMMAND_AND_TIMER}");
    setup.master("c1", setup.files(&profile));
    let (target, review) = setup.review("c1", false, cx);
    let file_rows = review.file_rows.clone();
    let (view, cx) = open_view((target, review), cx);
    let text = text(&view, cx);
    let root = setup.root.to_string_lossy().into_owned();
    for expected in [
        format!("  1. make directory {root}/ws"),
        format!(
            "  2. write file {root}/tool.conf from templates/tool.conf [replaces {root}/tool.conf]"
        ),
        "     template: templates/tool.conf (enter opens it)".to_string(),
        "set variables of scope all in ".to_string(),
        "FLAG, TOKEN (from secret API_TOKEN)".to_string(),
        "     secrets (names only): API_TOKEN".to_string(),
        "run scripts/prepare.sh --fast 'two words'".to_string(),
        "[no undo declared]".to_string(),
        "     script: scripts/prepare.sh (enter opens it)".to_string(),
        "  5. install timer nightly".to_string(),
        "     schedule: at 02:30 every day".to_string(),
        format!(
            "     runs: {root}/bongos-cli trigger fire nightly --scheduled --project {PROJECT}"
        ),
        "     logged out: runs while you are logged out".to_string(),
        "Machine check: ok".to_string(),
        "y: confirm and install".to_string(),
    ] {
        assert!(text.contains(&expected), "{expected:?} is not in:\n{text}");
    }
    assert!(text.contains(NEVER_HEADER), "{text}");
    assert!(!text.contains(SECRET_VALUE), "{text}");
    let script_row = text
        .lines()
        .position(|line| line.starts_with("     script: scripts/prepare.sh"))
        .unwrap() as u32;
    assert_eq!(
        file_rows.get(&script_row).map(String::as_str),
        Some("scripts/prepare.sh")
    );
}

#[gpui::test]
fn a_timer_that_cannot_be_installed_here_is_shown_and_refuses_y(cx: &mut TestAppContext) {
    let setup = Setup::new(cx);
    let profile = r#"schema = 1
name = "Desk"

[expects]
scheduler = "launchd-agent"

[timers.poll]
every = "30m"

[[install]]
id = "timer"
install_timer = "poll"
"#;
    setup.master("c1", setup.files(profile));
    let prepared = setup.review("c1", false, cx);
    let (view, cx) = open_view(prepared, cx);
    draw(&view, cx);
    let shown = text(&view, cx);
    assert!(shown.contains("Cannot install here:"), "{shown}");
    assert!(
        shown.contains("launchd-agent") && shown.contains("every"),
        "{shown}"
    );
    press_y(&view, cx);
    assert!(text(&view, cx).contains("Not installed: cannot install: step 1 (timer)"));
    assert!(!setup.record().exists());
}

#[gpui::test]
fn a_never_installed_profile_always_shows_the_view(cx: &mut TestAppContext) {
    let setup = Setup::new(cx);
    setup.master("c1", setup.files(PROFILE));
    let target = setup.target("c1", false, cx);
    let Started::View(prepared) = setup.start(target, options(false), cx) else {
        panic!("a never installed profile must show the view");
    };
    let (_, review) = *prepared;
    assert_eq!(review.comparison, Comparison::Never);
    assert!(
        review.text.contains(&format!("\n\n{NEVER_HEADER}\n")),
        "{}",
        review.text
    );
}

#[gpui::test]
fn a_changed_profile_shows_the_diff_first_and_takes_y_only_once_shown(cx: &mut TestAppContext) {
    let setup = Setup::new(cx);
    let old = setup.files(&PROFILE.replace("value = \"on\"", "value = \"old\""));
    setup.confirm_before("c0", &old);
    let new = setup.files(PROFILE);
    setup.master("c1", new.clone());
    let target = setup.target("c1", false, cx);
    let Started::View(prepared) = setup.start(target, options(false), cx) else {
        panic!("a changed profile must show the view");
    };
    let (view, cx) = open_view(*prepared, cx);
    let shown = text(&view, cx);
    let diff = shown.find("-value = \"old\"").expect(&shown);
    assert!(shown.contains("+value = \"on\""), "{shown}");
    assert!(diff < shown.find("Plan:").unwrap(), "{shown}");
    assert!(shown.contains("Changed since you confirmed it: profile.toml"));

    press_y(&view, cx);
    assert!(text(&view, cx).contains(DIFF_FIRST));
    let record = std::fs::read_to_string(setup.record()).unwrap();
    assert!(
        record.contains("c0"),
        "the earlier confirmation stays: {record}"
    );

    draw(&view, cx);
    press_y(&view, cx);
    let shown = text(&view, cx);
    assert!(shown.contains("Installed 3 of 3."), "{shown}");
    let copy = setup
        .store()
        .read_confirmation(PROJECT, SLUG)
        .unwrap()
        .unwrap();
    assert_eq!(copy.record.commit, "c1");
    assert_eq!(copy.files, new.profile_folder(SLUG));
}

#[gpui::test]
fn an_unchanged_profile_skips_the_view_only_when_confirm_unchanged_is_off(cx: &mut TestAppContext) {
    let setup = Setup::new(cx);
    let files = setup.files(PROFILE);
    setup.confirm_before("c0", &files);
    setup.master("c1", files);

    let target = setup.target("c1", false, cx);
    let Started::View(prepared) = setup.start(target, options(true), cx) else {
        panic!("confirm_unchanged on shows the view");
    };
    assert!(
        prepared
            .1
            .text
            .contains("Unchanged since you confirmed it.")
    );
    assert!(!setup.path("ws").exists());

    let target = setup.target("c1", false, cx);
    match setup.start(target, options(false), cx) {
        Started::Installed(result) => assert!(result.starts_with("Installed 3 of 3."), "{result}"),
        Started::View(_) => panic!("an unchanged profile installs without the view"),
        Started::Failed(message) => panic!("{message}"),
    }
    assert!(setup.path("ws").is_dir());
    let stored = setup
        .store()
        .read_last_install(PROJECT, SLUG)
        .unwrap()
        .expect("the result is stored");
    assert!(stored.starts_with("Installed 3 of 3. Verify: "), "{stored}");
    let copy = setup
        .store()
        .read_confirmation(PROJECT, SLUG)
        .unwrap()
        .unwrap();
    assert_eq!(
        copy.record.by, "earlier",
        "no confirmation is written without the view"
    );
}

#[gpui::test]
fn a_failed_machine_check_refuses_y_and_takes_install_anyway(cx: &mut TestAppContext) {
    let setup = Setup::new(cx);
    let profile = PROFILE.replace(
        "description = \"the desk machine\"",
        "description = \"the desk machine\"\n\n[expects]\nhost = \"other-*\"",
    );
    setup.master("c1", setup.files(&profile));
    let prepared = setup.review("c1", false, cx);
    let (view, cx) = open_view(prepared, cx);
    draw(&view, cx);
    let shown = text(&view, cx);
    assert!(shown.contains("Machine check failed:"), "{shown}");
    assert!(shown.contains("A: install anyway") && !shown.contains("y: confirm"));

    press_y(&view, cx);
    assert!(text(&view, cx).contains(NEEDS_ANYWAY));
    assert!(!setup.record().exists() && !setup.path("ws").exists());

    press_anyway(&view, cx);
    assert!(
        text(&view, cx).contains("Installed 3 of 3."),
        "{}",
        text(&view, cx)
    );
    assert!(setup.record().exists() && setup.path("ws").is_dir());
    let manifest = setup.store().read_manifest(PROJECT, SLUG).unwrap().unwrap();
    assert!(manifest.machine_check_overridden);
}

#[gpui::test]
fn install_anyway_is_refused_when_the_machine_check_passed(cx: &mut TestAppContext) {
    let setup = Setup::new(cx);
    setup.master("c1", setup.files(PROFILE));
    let prepared = setup.review("c1", false, cx);
    let (view, cx) = open_view(prepared, cx);
    draw(&view, cx);
    press_anyway(&view, cx);
    assert!(text(&view, cx).contains(ANYWAY_NOT_OFFERED));
    assert!(!setup.record().exists());
}

#[gpui::test]
fn q_runs_nothing(cx: &mut TestAppContext) {
    let setup = Setup::new(cx);
    setup.master("c1", setup.files(PROFILE));
    let prepared = setup.review("c1", false, cx);
    let (view, cx) = open_view(prepared, cx);
    draw(&view, cx);
    view.update(cx, |view, cx| view.cancel(cx));
    cx.run_until_parked();
    assert!(view.update(cx, |view, _| view.is_closed()));
    let project_dir = setup.store().project_dir(PROJECT).unwrap();
    assert!(!project_dir.join(INSTALL_LOCK_FILE).exists());
    assert!(!setup.record().exists());
    assert!(
        setup
            .store()
            .read_manifest(PROJECT, SLUG)
            .unwrap()
            .is_none()
    );
    assert!(!setup.path("ws").exists() && !setup.path("tool.conf").exists());
}

/// A `y` or `A` whose marker was built while agent input ran installs nothing: the view says
/// why, and neither the lock, the confirmation nor any action is written. A marker that is not
/// refused then installs as before.
#[gpui::test]
fn a_refused_marker_installs_nothing(cx: &mut TestAppContext) {
    let setup = Setup::new(cx);
    setup.master("c1", setup.files(PROFILE));
    let prepared = setup.review("c1", false, cx);
    let (view, cx) = open_view(prepared, cx);
    draw(&view, cx);
    for anyway in [false, true] {
        view.update(cx, |view, cx| {
            view.confirm(anyway, PersonAtKeyboard::for_test_refused(), cx)
        });
        cx.run_until_parked();
        let shown = text(&view, cx);
        assert!(
            shown.contains(&format!("Not installed: {NOT_A_PERSON}.")),
            "{shown}"
        );
    }
    let project_dir = setup.store().project_dir(PROJECT).unwrap();
    assert!(!project_dir.join(INSTALL_LOCK_FILE).exists());
    assert!(!setup.record().exists());
    assert!(
        setup
            .store()
            .read_manifest(PROJECT, SLUG)
            .unwrap()
            .is_none()
    );
    assert!(!setup.path("ws").exists() && !setup.path("tool.conf").exists());

    press_y(&view, cx);
    assert!(text(&view, cx).contains("Installed 3 of 3."));
    assert!(setup.record().exists() && setup.path("ws").is_dir());
}

/// The install itself refuses a refused marker before it takes the lock or writes anything.
#[gpui::test]
fn the_install_refuses_a_refused_marker_before_the_lock(cx: &mut TestAppContext) {
    let setup = Setup::new(cx);
    setup.master("c1", setup.files(PROFILE));
    let (target, review) = setup.review("c1", false, cx);
    let job = Job::new(&target, &review, options(true), false);
    let refused = futures::executor::block_on(install(
        job,
        Confirming::Person {
            by: "someone".to_string(),
            person: PersonAtKeyboard::for_test_refused(),
        },
    ))
    .err()
    .expect("a refused marker installs nothing");
    assert_eq!(refused, NOT_A_PERSON);
    let project_dir = setup.store().project_dir(PROJECT).unwrap();
    assert!(!project_dir.join(INSTALL_LOCK_FILE).exists());
    assert!(!setup.record().exists());
    assert!(
        setup
            .store()
            .read_manifest(PROJECT, SLUG)
            .unwrap()
            .is_none()
    );
    assert!(!setup.path("ws").exists());
}

#[gpui::test]
fn master_moving_while_the_view_is_open_refuses_y(cx: &mut TestAppContext) {
    let setup = Setup::new(cx);
    setup.master("c1", setup.files(PROFILE));
    let prepared = setup.review("c1", false, cx);
    let (view, cx) = open_view(prepared, cx);
    draw(&view, cx);
    // Master moves with no event seen yet: the install itself finds it under the lock.
    setup
        .harness
        .repos
        .commit("c2", setup.files(&PROFILE.replace("\"on\"", "\"off\"")));
    setup.harness.repos.verify("c2");
    press_y(&view, cx);
    assert!(
        text(&view, cx).contains(&format!("Not installed: {MASTER_MOVED}.")),
        "{}",
        text(&view, cx)
    );
    assert!(!setup.record().exists() && !setup.path("ws").exists());
    press_y(&view, cx);
    assert!(text(&view, cx).contains(MASTER_MOVED));
    assert!(!setup.record().exists());
}

#[gpui::test]
fn a_landing_to_master_marks_the_open_view_stale(cx: &mut TestAppContext) {
    let setup = Setup::new(cx);
    setup.master("c1", setup.files(PROFILE));
    let prepared = setup.review("c1", false, cx);
    let (view, cx) = open_view(prepared, cx);
    draw(&view, cx);
    setup.harness.repos.commit("c2", setup.files(PROFILE));
    setup.harness.repos.land("c2");
    cx.run_until_parked();
    assert!(text(&view, cx).contains("master moved; review again (master is at c2)"));
    press_y(&view, cx);
    assert!(text(&view, cx).contains(&format!("Not installed: {MASTER_MOVED}.")));
    assert!(!setup.record().exists());
}

#[gpui::test]
fn a_running_install_refuses_y_naming_its_pid(cx: &mut TestAppContext) {
    let setup = Setup::new(cx);
    setup.master("c1", setup.files(PROFILE));
    let prepared = setup.review("c1", false, cx);
    let (view, cx) = open_view(prepared, cx);
    draw(&view, cx);
    let held = setup.store().lock_install(PROJECT).unwrap();
    press_y(&view, cx);
    let expected = format!(
        "another install of this project is running (pid {})",
        std::process::id()
    );
    assert!(text(&view, cx).contains(&expected), "{}", text(&view, cx));
    assert!(!setup.record().exists() && !setup.path("ws").exists());
    drop(held);
    press_y(&view, cx);
    assert!(text(&view, cx).contains("Installed 3 of 3."));
}

#[gpui::test]
fn the_show_only_form_has_no_y(cx: &mut TestAppContext) {
    let setup = Setup::new(cx);
    setup.master("c1", setup.files(PROFILE));
    let prepared = setup.review("c1", true, cx);
    let (view, cx) = open_view(prepared, cx);
    draw(&view, cx);
    let shown = text(&view, cx);
    assert!(
        shown.contains("Show only: nothing is installed from this view."),
        "{shown}"
    );
    assert!(!shown.contains("y: confirm") && !shown.contains("A: install"));
    press_y(&view, cx);
    press_anyway(&view, cx);
    assert!(text(&view, cx).contains(SHOW_ONLY));
    assert!(!setup.record().exists() && !setup.path("ws").exists());
}

#[gpui::test]
fn entries_left_out_of_the_folder_are_listed_and_keep_the_view(cx: &mut TestAppContext) {
    let setup = Setup::new(cx);
    let files = setup
        .files(PROFILE)
        .with_left_out("profiles/desk/data/big.bin", LEFT_OUT_LARGE)
        .with_left_out("profiles/desk/scripts/linked.sh", LEFT_OUT_LINK);
    setup.confirm_before("c0", &files);
    setup.master("c1", files);
    let target = setup.target("c1", false, cx);
    let Started::View(prepared) = setup.start(target, options(false), cx) else {
        panic!("a folder with entries left out shows the view");
    };
    let text = &prepared.1.text;
    assert!(
        text.contains("profiles/desk/data/big.bin: larger than 4 MB"),
        "{text}"
    );
    assert!(
        text.contains("profiles/desk/scripts/linked.sh: a symbolic link"),
        "{text}"
    );
}

#[test]
fn loading_a_folder_notes_links_and_large_files() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("definitions/profiles/desk");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("profile.toml"), "schema = 1\nname = \"Desk\"\n").unwrap();
    std::fs::write(folder.join("big.bin"), vec![0u8; 4 * 1024 * 1024 + 1]).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(folder.join("profile.toml"), folder.join("linked.toml")).unwrap();
    let files = DefinitionFiles::load(&dir.path().join("definitions"));
    let left_out = files.left_out("desk");
    assert!(left_out.contains(&("big.bin".to_string(), LEFT_OUT_LARGE.to_string())));
    #[cfg(unix)]
    assert!(left_out.contains(&("linked.toml".to_string(), LEFT_OUT_LINK.to_string())));
    assert!(!files.profile_folder("desk").contains_key("big.bin"));
}

#[gpui::test]
fn y_writes_the_confirmation_before_the_plan_runs_and_shows_a_partial_report(
    cx: &mut TestAppContext,
) {
    let setup = Setup::new(cx);
    std::fs::create_dir_all(setup.path("fast")).unwrap();
    std::fs::write(setup.path("blocked"), "a file").unwrap();
    let facts = Arc::new(WatchingFacts {
        mount: setup.path("fast"),
        record: setup.record(),
        seen: Mutex::new(None),
    });
    setup.harness.source.set_machine(facts.clone(), None);
    let profile = r#"schema = 1
name = "Desk"

[drives.fast]
mount = "@/fast"

[locations]
ws = { path = "{drive.fast}/ws", drive = "fast" }

[[install]]
id = "ws"
make_directory = ["ws"]

[[install]]
id = "blocked"
make_directory = ["@/blocked/sub"]
"#;
    let files = setup.files(profile);
    setup.master("c1", files.clone());
    let prepared = setup.review("c1", false, cx);
    let (view, cx) = open_view(prepared, cx);
    draw(&view, cx);
    press_y(&view, cx);
    assert_eq!(
        *facts.seen.lock().unwrap(),
        Some(true),
        "the confirmation record exists when the first action runs"
    );
    let shown = text(&view, cx);
    assert!(
        shown.contains("Installed 1 of 2; step 2 failed: could not create"),
        "{shown}"
    );
    assert!(
        shown.contains("  step 2 (blocked) failed: could not create"),
        "{shown}"
    );
    assert!(shown.contains("Verify: "), "{shown}");
    assert!(setup.path("fast/ws").is_dir());
    let stored = setup
        .store()
        .read_last_install(PROJECT, SLUG)
        .unwrap()
        .expect("the result is stored");
    let result = shown
        .lines()
        .find(|line| line.starts_with("Installed 1 of 2"))
        .unwrap();
    assert!(stored.starts_with(&format!("{result}\n")), "{stored}");
    assert!(
        stored.contains("  step 2 (blocked) failed: could not create"),
        "{stored}"
    );
    let copy = setup
        .store()
        .read_confirmation(PROJECT, SLUG)
        .unwrap()
        .unwrap();
    assert_eq!(
        copy.files,
        files.profile_folder(SLUG),
        "the bytes shown are confirmed"
    );
}

#[gpui::test]
fn closing_the_view_mid_install_does_not_cancel_the_install(cx: &mut TestAppContext) {
    let setup = Setup::new(cx);
    setup.master("c1", setup.files(PROFILE));
    let prepared = setup.review("c1", false, cx);
    let (view, cx) = open_view(prepared, cx);
    // `y`, then the tab closes before the install got to run.
    view.update(cx, |view, cx| {
        view.confirm(false, PersonAtKeyboard::for_test(), cx)
    });
    let weak = view.downgrade();
    drop(view);
    cx.run_until_parked();
    assert!(weak.upgrade().is_none(), "the view is gone");
    assert!(setup.record().exists() && setup.path("ws").is_dir());
    let manifest = setup.store().read_manifest(PROJECT, SLUG).unwrap().unwrap();
    assert!(
        manifest
            .entries
            .iter()
            .all(|entry| entry.state != EntryState::Started),
        "{manifest:?}"
    );
    assert!(
        setup.store().lock_install(PROJECT).is_ok(),
        "the lock is released once the install ends"
    );
    let stored = setup
        .store()
        .read_last_install(PROJECT, SLUG)
        .unwrap()
        .expect("the install and its verify finished");
    assert!(stored.starts_with("Installed 3 of 3. Verify: "), "{stored}");
}

#[gpui::test]
fn a_timer_refused_under_the_lock_writes_no_confirmation(cx: &mut TestAppContext) {
    let setup = Setup::new(cx);
    let profile = r#"schema = 1
name = "Desk"

[expects]
scheduler = "launchd-agent"

[timers.nightly]
at = ["02:30"]

[[install]]
id = "nightly"
install_timer = "nightly"
"#;
    setup.master("c1", setup.files(profile));
    let (mut target, review) = setup.review("c1", false, cx);
    assert!(review.refusals.is_empty(), "{:?}", review.refusals);
    // The bongos command is gone after the view opened.
    target.timers.cli = Arc::new(|| Err("is gone".to_string()));
    let (view, cx) = open_view((target, review), cx);
    press_y(&view, cx);
    let shown = text(&view, cx);
    assert!(
        shown.contains("Not installed: cannot install: step 1 (nightly): is gone."),
        "{shown}"
    );
    assert!(!setup.record().exists());
    assert!(
        setup
            .store()
            .read_manifest(PROJECT, SLUG)
            .unwrap()
            .is_none()
    );
}

#[test]
fn the_result_line_counts_actions_and_requirements() {
    let outcome = Outcome {
        total: 5,
        done: 5,
        failed: Vec::new(),
    };
    let report = VerifyReport {
        scope: VerifyScope::Fast,
        profile: Some(SLUG.to_string()),
        results: (0..23)
            .map(|index| RequirementResult {
                id: format!("r{index}"),
                advisory: false,
                status: Status::Ok { note: None },
            })
            .collect(),
        note: None,
        at: None,
    };
    assert_eq!(
        result_text(&outcome, &report),
        "Installed 5 of 5. Verify: all 23 requirements ok."
    );
}

#[gpui::test]
fn the_uninstall_view_always_asks_then_removes_and_reports(cx: &mut TestAppContext) {
    let setup = Setup::new(cx);
    setup.master("c1", setup.files(PROFILE));
    let prepared = setup.review("c1", false, cx);
    let (view, cx) = open_view(prepared, cx);
    draw(&view, cx);
    press_y(&view, cx);
    assert!(text(&view, cx).contains("Installed 3 of 3."));
    let pointer = setup.store().read_pointer(PROJECT).unwrap();
    let mut events = setup.harness.profiles.events();

    let context = cx.update(|_, cx| {
        bongos_project_profile::uninstall_review::uninstall_context(
            &setup.harness.source,
            PROJECT,
            "Project",
            SLUG,
            None,
            cx,
        )
    });
    let target = bongos_project_profile::uninstall_review::prepare_uninstall(
        context,
        BTreeSet::new(),
        setup.harness.profiles.clone(),
    );
    let ws = setup.path("ws").to_string_lossy().into_owned();
    assert!(
        target.text.contains(&format!("remove directory {ws}")),
        "{}",
        target.text
    );
    assert!(target.text.contains("Removed 3, kept 0, not reversed 0."));
    let uninstall = cx.update(|window, cx| {
        cx.new(|cx| {
            ProfileInstallView::new_uninstall(target, WeakEntity::new_invalid(), window, cx)
        })
    });
    draw(&uninstall, cx);
    cx.run_until_parked();
    assert!(
        setup.path("ws").is_dir(),
        "nothing is removed before the person confirms"
    );
    press_anyway(&uninstall, cx);
    assert!(setup.path("ws").is_dir());
    // A `y` whose marker was built while agent input ran removes nothing.
    uninstall.update(cx, |view, cx| {
        view.confirm(false, PersonAtKeyboard::for_test_refused(), cx)
    });
    cx.run_until_parked();
    assert!(
        text(&uninstall, cx).contains(&format!("Not removed: {NOT_A_PERSON}.")),
        "{}",
        text(&uninstall, cx)
    );
    assert!(setup.path("ws").is_dir());
    assert!(
        setup
            .store()
            .read_manifest(PROJECT, SLUG)
            .unwrap()
            .is_some()
    );

    press_y(&uninstall, cx);
    let shown = text(&uninstall, cx);
    assert!(
        shown.contains("Removed 3, kept 0, not reversed 0"),
        "{shown}"
    );
    assert!(!setup.path("ws").exists() && !setup.path("tool.conf").exists());
    assert!(
        setup
            .store()
            .read_manifest(PROJECT, SLUG)
            .unwrap()
            .is_none()
    );
    assert!(setup.record().exists(), "the confirmation record stays");
    assert_eq!(setup.store().read_pointer(PROJECT).unwrap(), pointer);
    let mut uninstalled = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let bongos_project_profile::profiles::ProfileEvent::Uninstalled {
            slug,
            report,
            removed,
            ..
        } = event
        {
            uninstalled.push((slug, report, removed));
        }
    }
    assert_eq!(
        uninstalled,
        [(
            SLUG.to_string(),
            "Removed 3, kept 0, not reversed 0".to_string(),
            true
        )]
    );

    // A second y does nothing more; the view says the uninstall ran.
    press_y(&uninstall, cx);
    assert!(text(&uninstall, cx).contains("This uninstall has run"));
}

/// The profile a replacement replaces: a directory the desk profile makes too, and a timer.
const LAB: &str = r#"schema = 1
name = "Lab"

[timers.nightly]
at = ["02:30"]

[[install]]
id = "ws"
make_directory = ["@/ws"]

[[install]]
id = "nightly"
install_timer = "nightly"
"#;

/// [`PROFILE`] with a timer that runs while logged out.
const LOGGED_OUT: &str = r#"
[timers.nightly]
at = ["02:30"]
logged_out = true

[[install]]
id = "nightly"
install_timer = "nightly"
"#;

impl Setup {
    /// Timers through the fake adapter and `scheduler`, which uninstalls and verify use too.
    fn fake_timers(&self, scheduler: &Arc<FakeScheduler>) -> TimerSetup {
        let cli = self.path("bongos-cli");
        std::fs::write(&cli, "#!/bin/sh\n").unwrap();
        self.harness.source.set_scheduler(scheduler.clone());
        let home = self.root.to_string_lossy().into_owned();
        TimerSetup {
            runner: scheduler.clone(),
            shipped: vec![fake_adapter()],
            cli: Arc::new(move || Ok(cli.clone())),
            xdg_config_home: format!("{home}/.config"),
            home,
            user: "tester".to_string(),
            uid: 1000,
        }
    }

    /// Master's files with profile `desk` ([`Setup::files`]) and profile `lab`.
    fn with_lab(&self, desk: &str) -> DefinitionFiles {
        DefinitionFiles::new([
            (format!("profiles/{SLUG}/profile.toml"), self.here(desk)),
            (
                format!("profiles/{SLUG}/templates/tool.conf"),
                self.here(TEMPLATE),
            ),
            ("profiles/lab/profile.toml".to_string(), self.here(LAB)),
        ])
    }

    /// The review of profile `slug` at `commit` with `timers`; `None` when it installs without
    /// the view.
    fn review_of(
        &self,
        slug: &str,
        commit: &str,
        timers: TimerSetup,
        options: Options,
        cx: &mut TestAppContext,
    ) -> Option<(Target, Review)> {
        let mut target = self.target(commit, false, cx);
        target.slug = slug.to_string();
        target.timers = timers;
        match self.start(target, options, cx) {
            Started::View(prepared) => Some(*prepared),
            Started::Installed(_) => None,
            Started::Failed(message) => panic!("failed: {message}"),
        }
    }

    fn active(&self) -> Option<String> {
        self.store()
            .read_pointer(PROJECT)
            .unwrap()
            .map(|pointer| pointer.active)
    }
}

/// The first row of the view whose text starts with `start`.
fn row_of(view: &Entity<ProfileInstallView>, start: &str, cx: &mut VisualTestContext) -> u32 {
    let shown = text(view, cx);
    shown
        .lines()
        .position(|line| line.starts_with(start))
        .unwrap_or_else(|| panic!("no line starts with {start:?} in:\n{shown}")) as u32
}

fn press(
    view: &Entity<ProfileInstallView>,
    choice: LineChoice,
    row: u32,
    cx: &mut VisualTestContext,
) {
    view.update(cx, |view, cx| view.choose(choice, row, cx));
    cx.run_until_parked();
}

fn choices(view: &Entity<ProfileInstallView>, cx: &mut VisualTestContext) -> Choices {
    view.update(cx, |view, _| match &view.kind {
        Kind::Install(installing) => installing.review.choices.clone(),
        Kind::Uninstall(_) => Choices::default(),
    })
}

/// Installs profile `lab` through its view, with `scheduler`.
fn install_lab(setup: &Setup, scheduler: &Arc<FakeScheduler>, cx: &mut TestAppContext) {
    let prepared = setup
        .review_of("lab", "c1", setup.fake_timers(scheduler), options(true), cx)
        .unwrap();
    let (view, cx) = open_view(prepared, cx);
    draw(&view, cx);
    press_y(&view, cx);
    assert!(
        text(&view, cx).contains("Installed 2 of 2."),
        "{}",
        text(&view, cx)
    );
}

#[gpui::test]
fn r_on_a_replaces_line_replaces_the_file_and_keeps_its_original(cx: &mut TestAppContext) {
    let setup = Setup::new(cx);
    std::fs::write(setup.path("tool.conf"), "mine\n").unwrap();
    setup.master("c1", setup.files(PROFILE));
    let prepared = setup.review("c1", false, cx);
    let (view, cx) = open_view(prepared, cx);
    draw(&view, cx);

    // `r` on a line that replaces nothing changes nothing.
    let before = text(&view, cx);
    press(
        &view,
        LineChoice::Replace,
        row_of(&view, "  1. make directory", cx),
        cx,
    );
    assert!(text(&view, cx).contains("No replace choice on this line"));
    assert_eq!(choices(&view, cx), Choices::default());

    let row = row_of(&view, "  2. write file", cx);
    press(&view, LineChoice::Replace, row, cx);
    let shown = text(&view, cx);
    assert!(
        shown.contains("replace chosen: the original is kept in originals/conf/ first"),
        "{shown}"
    );
    assert_ne!(shown, before);
    // The line stays where it was.
    assert_eq!(row_of(&view, "  2. write file", cx), row);

    press_y(&view, cx);
    assert!(
        text(&view, cx).contains("Installed 3 of 3."),
        "{}",
        text(&view, cx)
    );
    let root = setup.root.to_string_lossy().into_owned();
    assert_eq!(
        std::fs::read_to_string(setup.path("tool.conf")).unwrap(),
        format!("home = {root}\n")
    );
    let manifest = setup.store().read_manifest(PROJECT, SLUG).unwrap().unwrap();
    let original = manifest
        .entry("conf")
        .and_then(|entry| entry.file.clone())
        .and_then(|file| file.original)
        .expect("the original is recorded");
    let originals = setup
        .store()
        .profile_dir(PROJECT, SLUG)
        .unwrap()
        .join("originals/conf");
    assert!(Path::new(&original).starts_with(&originals), "{original}");
    assert_eq!(std::fs::read_to_string(&original).unwrap(), "mine\n");
}

#[gpui::test]
fn b_on_an_exists_line_records_it_as_created(cx: &mut TestAppContext) {
    let setup = Setup::new(cx);
    std::fs::create_dir_all(setup.path("ws")).unwrap();
    setup.master("c1", setup.files(PROFILE));
    let prepared = setup.review("c1", false, cx);
    let (view, cx) = open_view(prepared, cx);
    draw(&view, cx);
    assert!(text(&view, cx).contains("[exists, not created by bongos]"));

    press(
        &view,
        LineChoice::Created,
        row_of(&view, "  2. write file", cx),
        cx,
    );
    assert!(text(&view, cx).contains("No \"bongos created this\" choice"));
    assert_eq!(choices(&view, cx), Choices::default());

    press(
        &view,
        LineChoice::Created,
        row_of(&view, "  1. make directory", cx),
        cx,
    );
    assert!(
        text(&view, cx).contains("[exists, marked: bongos created this]"),
        "{}",
        text(&view, cx)
    );
    press_y(&view, cx);
    assert!(text(&view, cx).contains("Installed 3 of 3."));
    let manifest = setup.store().read_manifest(PROJECT, SLUG).unwrap().unwrap();
    let entry = manifest.entry("dirs").unwrap();
    assert_eq!(entry.state, EntryState::Done);
    assert_eq!(
        entry.created,
        [setup.path("ws").to_string_lossy().into_owned()]
    );
}

#[gpui::test]
fn l_unticks_the_logged_out_line_so_no_enable_command_runs(cx: &mut TestAppContext) {
    let setup = Setup::new(cx);
    let scheduler = Arc::new(FakeScheduler::default());
    scheduler.answer("query", true, "Linger=no\n");
    setup.master("c1", setup.files(&format!("{PROFILE}{LOGGED_OUT}")));
    let prepared = setup
        .review_of(SLUG, "c1", setup.fake_timers(&scheduler), options(true), cx)
        .unwrap();
    let (view, cx) = open_view(prepared, cx);
    draw(&view, cx);
    assert!(text(&view, cx).contains("l: untick (or tick) the logged-out line"));

    press(
        &view,
        LineChoice::LoggedOut,
        row_of(&view, "  1. make directory", cx),
        cx,
    );
    assert!(text(&view, cx).contains("No logged-out line here"));
    assert_eq!(choices(&view, cx), Choices::default());

    press(
        &view,
        LineChoice::LoggedOut,
        row_of(&view, "     logged out:", cx),
        cx,
    );
    assert!(
        text(&view, cx).contains("     logged out: unticked;"),
        "{}",
        text(&view, cx)
    );
    press_y(&view, cx);
    assert!(
        text(&view, cx).contains("Installed 4 of 4."),
        "{}",
        text(&view, cx)
    );
    let calls = scheduler.calls();
    assert!(
        calls
            .iter()
            .all(|call| !call.starts_with("enable") && !call.starts_with("query")),
        "{calls:?}"
    );
    assert!(
        calls.iter().any(|call| call.starts_with("activate")),
        "{calls:?}"
    );
    let manifest = setup.store().read_manifest(PROJECT, SLUG).unwrap().unwrap();
    let timer = manifest.entry("nightly").unwrap().timer.clone().unwrap();
    assert!(!timer.logged_out_enabled_by_us);
}

#[gpui::test]
fn with_no_replaces_exists_or_timer_line_the_keys_change_nothing(cx: &mut TestAppContext) {
    let setup = Setup::new(cx);
    setup.master("c1", setup.files(PROFILE));
    let prepared = setup.review("c1", false, cx);
    let (view, cx) = open_view(prepared, cx);
    draw(&view, cx);
    let body = text(&view, cx);
    assert!(
        !body.contains("r: replace") && !body.contains("b: bongos") && !body.contains("l: untick")
    );
    let rows = body.lines().count() as u32;
    for row in 0..rows {
        for choice in [
            LineChoice::Replace,
            LineChoice::Created,
            LineChoice::LoggedOut,
        ] {
            press(&view, choice, row, cx);
        }
    }
    assert_eq!(choices(&view, cx), Choices::default());
    assert!(text(&view, cx).starts_with(&body));
    press_y(&view, cx);
    assert!(text(&view, cx).contains("Installed 3 of 3."));
    // Once the install ran, nothing can be chosen.
    press(&view, LineChoice::Replace, 0, cx);
    assert!(text(&view, cx).contains(NO_CHOICES));
}

#[gpui::test]
fn installing_b_while_a_is_installed_shows_both_lists_asks_once_and_points_at_b(
    cx: &mut TestAppContext,
) {
    let setup = Setup::new(cx);
    let state = bongos_project_profile::test_support::writer(&setup.root);
    *setup.harness.repos.writer.lock().unwrap() = Some(state.clone());
    let scheduler = Arc::new(FakeScheduler::default());
    let files = setup.with_lab(PROFILE);
    setup.master("c1", files.clone());
    install_lab(&setup, &scheduler, cx);
    assert_eq!(setup.active().as_deref(), Some("lab"));
    let unit = setup.path("units/fake-nightly.timer");
    assert!(unit.is_file() && setup.path("ws").is_dir());
    let mut events = setup.harness.profiles.events();

    // Even an unchanged confirmed profile with confirm_unchanged off shows the view.
    setup.confirm_before("c1", &files);
    let prepared = setup
        .review_of(
            SLUG,
            "c1",
            setup.fake_timers(&scheduler),
            options(false),
            cx,
        )
        .expect("a replacement always shows the view");
    let (view, cx) = open_view(prepared, cx);
    draw(&view, cx);
    let shown = text(&view, cx);
    let root = setup.root.to_string_lossy().into_owned();
    let first = shown
        .find("First, uninstall project profile lab:")
        .expect(&shown);
    let removal = shown
        .find(&format!("remove directory {root}/ws"))
        .expect(&shown);
    let then = shown
        .find("Then install project profile desk:")
        .expect(&shown);
    let plan = shown
        .find(&format!("  1. make directory {root}/ws"))
        .expect(&shown);
    assert!(first < removal && removal < then && then < plan, "{shown}");
    // The directory lab made is planned as gone by then: desk makes it, not adopts it.
    assert!(!shown.contains("exists, not created by bongos"), "{shown}");

    press_y(&view, cx);
    let shown = text(&view, cx);
    assert!(shown.contains("Installed 3 of 3."), "{shown}");
    assert!(shown.contains("  replaced lab: Removed "), "{shown}");
    assert_eq!(setup.active().as_deref(), Some(SLUG));
    assert!(!unit.exists());
    assert!(
        setup
            .store()
            .read_manifest(PROJECT, "lab")
            .unwrap()
            .is_none()
    );
    let manifest = setup.store().read_manifest(PROJECT, SLUG).unwrap().unwrap();
    let dirs = manifest.entry("dirs").unwrap();
    assert_eq!(dirs.state, EntryState::Done);
    assert_eq!(dirs.created, [format!("{root}/ws")]);
    assert!(setup.path("ws").is_dir());
    assert!(
        scheduler
            .calls()
            .iter()
            .any(|call| call.starts_with("deactivate fake-nightly"))
    );
    let mut uninstalled = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let bongos_project_profile::profiles::ProfileEvent::Uninstalled {
            slug, removed, ..
        } = event
        {
            uninstalled.push((slug, removed));
        }
    }
    assert_eq!(uninstalled, [("lab".to_string(), true)]);
    let (active, installed) = state
        .read(|read| {
            let kv = read.kv(KV_NAMESPACE);
            Ok((kv.get(ACTIVE_KEY)?, kv.get(INSTALLED_KEY)?))
        })
        .unwrap();
    assert_eq!(
        active
            .and_then(|v| v.as_str().map(str::to_string))
            .as_deref(),
        Some(SLUG)
    );
    assert_eq!(
        installed
            .and_then(|v| v.as_str().map(str::to_string))
            .as_deref(),
        Some(SLUG)
    );
}

#[gpui::test]
fn a_failing_line_of_a_replacement_stops_it_and_a_second_install_replans(cx: &mut TestAppContext) {
    let setup = Setup::new(cx);
    let scheduler = Arc::new(FakeScheduler::default());
    setup.master("c1", setup.with_lab(PROFILE));
    install_lab(&setup, &scheduler, cx);
    scheduler.answer("deactivate", false, "unit is busy");

    let prepared = setup
        .review_of(SLUG, "c1", setup.fake_timers(&scheduler), options(true), cx)
        .unwrap();
    let (view, cx) = open_view(prepared, cx);
    draw(&view, cx);
    press_y(&view, cx);
    let shown = text(&view, cx);
    assert!(
        shown.contains(
            "Not replaced: the uninstall of lab stopped: step 1 failed: deactivate fake-nightly \
             failed: unit is busy. Nothing was rolled back and nothing of desk was installed"
        ),
        "{shown}"
    );
    assert!(!shown.contains("Installed"), "{shown}");
    assert_eq!(setup.active().as_deref(), Some("lab"));
    assert!(
        setup
            .store()
            .read_manifest(PROJECT, "lab")
            .unwrap()
            .is_some()
    );
    assert!(
        setup
            .store()
            .read_manifest(PROJECT, SLUG)
            .unwrap()
            .is_none()
    );
    assert!(!setup.path("tool.conf").exists());
    let stored = setup
        .store()
        .read_last_install(PROJECT, SLUG)
        .unwrap()
        .expect("the result is stored");
    assert!(stored.starts_with("Not replaced: "), "{stored}");

    // The scheduler lets the timer go: a second install plans again and replaces lab.
    scheduler.answer("deactivate", true, "");
    let prepared = setup
        .review_of(SLUG, "c1", setup.fake_timers(&scheduler), options(true), cx)
        .unwrap();
    let (view, cx) = open_view(prepared, cx);
    draw(&view, cx);
    assert!(text(&view, cx).contains("First, uninstall project profile lab:"));
    press_y(&view, cx);
    assert!(
        text(&view, cx).contains("Installed 3 of 3."),
        "{}",
        text(&view, cx)
    );
    assert_eq!(setup.active().as_deref(), Some(SLUG));
    assert!(
        setup
            .store()
            .read_manifest(PROJECT, "lab")
            .unwrap()
            .is_none()
    );
    assert!(!setup.path("units/fake-nightly.timer").exists());
}

#[gpui::test]
fn a_replacement_is_refused_while_a_lane_of_the_project_runs(cx: &mut TestAppContext) {
    let setup = Setup::new(cx);
    let state = bongos_project_profile::test_support::writer(&setup.root);
    *setup.harness.repos.writer.lock().unwrap() = Some(state.clone());
    let scheduler = Arc::new(FakeScheduler::default());
    setup.master("c1", setup.with_lab(PROFILE));
    install_lab(&setup, &scheduler, cx);
    let lane = bongos_lanes_model::LaneId::parse("build-1").unwrap();
    state
        .transact(|tx| {
            bongos_lanes::put_lane(
                tx,
                &bongos_lanes_model::LaneRecord::new(&lane, bongos_lanes_model::LaneState::Running),
            )
        })
        .unwrap();
    let prepared = setup
        .review_of(SLUG, "c1", setup.fake_timers(&scheduler), options(true), cx)
        .unwrap();
    let (view, cx) = open_view(prepared, cx);
    draw(&view, cx);
    press_y(&view, cx);
    let shown = text(&view, cx);
    assert!(
        shown.contains("Not installed: 1 lane of Project is running; stop it first."),
        "{shown}"
    );
    assert!(!setup.record().exists(), "nothing is confirmed");
    assert_eq!(setup.active().as_deref(), Some("lab"));
    assert!(setup.path("units/fake-nightly.timer").is_file());
}

#[gpui::test]
fn the_install_view_reports_profile_install_mode(cx: &mut TestAppContext) {
    let setup = Setup::new(cx);
    setup.master("c1", setup.files(PROFILE));
    let prepared = setup.review("c1", false, cx);
    let (view, cx) = open_view(prepared, cx);
    let mode = view.read_with(cx, |view, cx| {
        workspace::item::Item::major_mode(view, cx).map(|mode| mode.as_str().to_string())
    });
    assert_eq!(mode.as_deref(), Some("profile-install-mode"));
}
