use bongos_lanes::{DispatcherRecord, put_dispatcher, put_lane};
use bongos_lanes_model::{Author, LaneId, LaneRecord, LaneState};
use bongos_project_profile_model::manifest::{ActionKind, Entry, TimerRecord};
use bongos_project_profile_model::uninstall::LOGGED_OUT_NEEDED;
use gpui::TestAppContext;

use super::*;
use crate::store::{MANIFEST_FILE, POINTER_FILE};
use crate::uninstall::{
    LaneCheck, NO_MANIFEST, UninstallContext, UninstallOutcome, installed_rows, installed_text,
    no_manifest_text, read_misses, run as uninstall,
};

/// Every kind of action, each made so an uninstall has something to remove, keep or leave.
const EVERYTHING: &str = r#"schema = 1
name = "Desk"

[timers.nightly]
at = ["02:30"]
logged_out = true

[links.tool]
path = "{home}/tool-link"
target = "@/target-a"

[links.moved]
path = "{home}/moved-link"
target = "@/target-b"

[[variable]]
scope = "all"
name = "FLAG"
value = "on"

[[install]]
id = "made"
make_directory = ["{home}/made/deep"]

[[install]]
id = "data"
make_directory = ["{home}/data/cache"]

[[install]]
id = "tool"
make_link = "tool"

[[install]]
id = "moved"
make_link = "moved"

[[install]]
id = "conf"
write_file = { template = "templates/tool.conf", path = "{home}/tool.conf" }

[[install]]
id = "edited"
write_file = { template = "templates/tool.conf", path = "{home}/edited.conf" }

[[install]]
id = "replaced"
write_file = { template = "templates/tool.conf", path = "{home}/replaced.conf" }

[[install]]
id = "env"
set_variable = "all"

[[install]]
id = "prepare"
run_command = { script = "scripts/prepare.sh" }

[[install]]
id = "reversible"
run_command = { script = "scripts/prepare.sh", undo = "scripts/drop.sh" }

[[install]]
id = "timer"
install_timer = "nightly"
"#;

/// A machine with [`EVERYTHING`] installed (the replaced file chosen to be replaced), its
/// repository's profile folder at `repo/`, logged-out running turned on by the install.
fn installed() -> Machine {
    let mut m = Machine::new(EVERYTHING);
    let undo = format!("#!/bin/sh\necho undone > {}/undone\n", m.text("home"));
    m.set_files(
        EVERYTHING,
        &[
            ("templates/tool.conf", "home = {home}\n"),
            ("scripts/prepare.sh", "#!/bin/sh\nexit 0\n"),
            ("scripts/drop.sh", &undo),
        ],
    );
    let profile_folder = m.path("repo/definitions/profiles/desk");
    std::fs::create_dir_all(&profile_folder).unwrap();
    std::fs::write(profile_folder.join("profile.toml"), EVERYTHING).unwrap();
    std::fs::write(m.path("home/replaced.conf"), "mine\n").unwrap();
    m.scheduler.answer("query", true, "Linger=no\n");
    let outcome = m.install(&replace(&["replaced"]));
    assert!(outcome.succeeded(), "{}", outcome.report());
    m
}

fn no_lanes() -> LaneCheck {
    LaneCheck {
        writer: None,
        location: None,
        host_live: Arc::new(|_| false),
    }
}

fn context(m: &Machine, lanes: LaneCheck) -> UninstallContext {
    UninstallContext {
        store: m.store.clone(),
        project: PROJECT.to_string(),
        project_name: "Project".to_string(),
        slug: SLUG.to_string(),
        runner: m.scheduler.clone(),
        command_timeout: Duration::from_secs(60),
        lanes,
        writer: m.writer.clone(),
        now: Arc::new(|| at(30)),
    }
}

fn run_uninstall(m: &Machine, lanes: LaneCheck) -> std::result::Result<UninstallOutcome, String> {
    futures::executor::block_on(uninstall(&context(m, lanes), None))
}

/// Every file, link and folder under `root`, with what it holds.
fn tree(root: &Path) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap().flatten() {
            let path = entry.path();
            let key = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .into_owned();
            let metadata = std::fs::symlink_metadata(&path).unwrap();
            let value = if metadata.file_type().is_symlink() {
                format!("link {}", std::fs::read_link(&path).unwrap().display())
            } else if metadata.is_dir() {
                stack.push(path);
                "dir".to_string()
            } else {
                format!(
                    "file {}",
                    String::from_utf8_lossy(&std::fs::read(&path).unwrap())
                )
            };
            out.insert(key, value);
        }
    }
    out
}

#[test]
fn uninstall_removes_what_the_install_made_and_keeps_what_changed() {
    let m = installed();
    // What changed after the install: data in a created folder, an edited file, a link that
    // points elsewhere now.
    std::fs::write(m.path("home/data/cache/big.bin"), vec![7u8; 2048]).unwrap();
    std::fs::write(m.path("home/edited.conf"), "changed\n").unwrap();
    std::fs::remove_file(m.path("home/moved-link")).unwrap();
    std::os::unix::fs::symlink("/elsewhere", m.path("home/moved-link")).unwrap();
    let project_dir = m.store.project_dir(PROJECT).unwrap();
    let pointer = std::fs::read(project_dir.join(POINTER_FILE)).unwrap();
    let confirmation = m.store.read_confirmation(PROJECT, SLUG).unwrap().unwrap();
    let repository = tree(&m.path("repo"));
    let calls_before = m.scheduler.calls().len();

    let outcome = run_uninstall(&m, no_lanes()).unwrap();
    assert_eq!(
        outcome.report(),
        "Removed 10, kept 4, not reversed 1",
        "{:#?}",
        outcome.report_lines()
    );
    assert!(outcome.manifest_removed);

    // Timers stop first, and logged-out running goes off last, as this install turned it on.
    let calls = m.scheduler.calls()[calls_before..].to_vec();
    assert_eq!(
        calls,
        [
            "deactivate fake-nightly".to_string(),
            "disable tester".to_string()
        ]
    );
    let home = m.path("home");
    assert!(
        !home.join("units").exists(),
        "the timer file and its folder are gone"
    );
    assert!(
        !home.join("made").exists(),
        "empty created folders are gone"
    );
    assert!(!home.join("tool-link").exists() && !home.join("tool.conf").exists());
    assert_eq!(
        std::fs::read_to_string(home.join("replaced.conf")).unwrap(),
        "mine\n",
        "the replaced original is back"
    );
    assert_eq!(
        std::fs::read_to_string(home.join("undone")).unwrap(),
        "undone\n"
    );
    // Kept: the folder holding other data, the edited file, the link that points elsewhere.
    assert_eq!(
        std::fs::read(home.join("data/cache/big.bin"))
            .unwrap()
            .len(),
        2048
    );
    assert_eq!(
        std::fs::read_to_string(home.join("edited.conf")).unwrap(),
        "changed\n"
    );
    assert_eq!(
        std::fs::read_link(home.join("moved-link")).unwrap(),
        Path::new("/elsewhere")
    );
    let lines = outcome.report_lines();
    let data = home.join("data/cache").to_string_lossy().into_owned();
    for expected in [
        format!(
            "  kept: keep directory {data} (it holds 2.0 KB the project profile did not create)"
        ),
        format!(
            "  kept: keep file {} (it changed since the install)",
            home.join("edited.conf").display()
        ),
        format!(
            "  kept: keep link {} (it points at /elsewhere now, not at {})",
            home.join("moved-link").display(),
            m.text("target-b")
        ),
        "  not reversed: scripts/prepare.sh declared no undo".to_string(),
    ] {
        assert!(
            lines.contains(&expected),
            "{expected:?} is not in {lines:#?}"
        );
    }

    // The env file is gone; the manifest is deleted; the confirmation, the pointer and the
    // repository's profile files stay.
    let env = env_dir(&m.store, PROJECT, SLUG).unwrap();
    assert!(!env.exists(), "{}", env.display());
    assert!(m.manifest().is_none());
    assert_eq!(
        std::fs::read(project_dir.join(POINTER_FILE)).unwrap(),
        pointer
    );
    assert_eq!(
        m.store.read_confirmation(PROJECT, SLUG).unwrap().unwrap(),
        confirmation
    );
    assert_eq!(tree(&m.path("repo")), repository);
}

#[test]
fn uninstall_works_with_the_repository_folder_deleted() {
    let m = installed();
    let location = Location {
        id: PROJECT.to_string(),
        repository: m.path("repo/repository"),
        working_copies: m.path("repo/working-copies"),
        files: m.path("repo/files"),
        state: m.path("repo/state"),
        folder: m.path("repo"),
        remote: None,
        converted_from: None,
    };
    std::fs::remove_dir_all(m.path("repo")).unwrap();
    let lanes = LaneCheck {
        location: Some(location),
        ..no_lanes()
    };
    let outcome = run_uninstall(&m, lanes).unwrap();
    assert!(outcome.manifest_removed, "{:#?}", outcome.report_lines());
    assert_eq!(outcome.counts().3, 0, "{:#?}", outcome.report_lines());
    assert!(!m.path("home/tool-link").exists() && !m.path("home/made").exists());
    assert_eq!(
        std::fs::read_to_string(m.path("home/undone")).unwrap(),
        "undone\n",
        "the undo script ran from the copy kept beside the manifest"
    );
}

#[test]
fn with_the_manifest_deleted_uninstall_refuses_and_removes_nothing() {
    let m = installed();
    std::fs::remove_file(m.store.manifest_path(PROJECT, SLUG).unwrap()).unwrap();
    let before = tree(&m.root);
    let calls_before = m.scheduler.calls().len();
    assert_eq!(run_uninstall(&m, no_lanes()), Err(NO_MANIFEST.to_string()));
    assert_eq!(tree(&m.root), before);
    assert_eq!(m.scheduler.calls().len(), calls_before);

    // The view lists what exists at the install paths and removes nothing.
    let paths: BTreeSet<String> = [
        "home/made/deep",
        "home/tool.conf",
        "home/tool-link",
        "home/gone",
    ]
    .iter()
    .map(|path| m.text(path))
    .collect();
    let text = no_manifest_text("Project", Some(SLUG), &paths);
    assert!(text.contains(&format!("{NO_MANIFEST}.")), "{text}");
    for expected in [
        format!("  - {} (directory)", m.text("home/made/deep")),
        format!("  - {} (file)", m.text("home/tool.conf")),
        format!(
            "  - {} (link to {})",
            m.text("home/tool-link"),
            m.text("target-a")
        ),
    ] {
        assert!(text.contains(&expected), "{expected:?} is not in:\n{text}");
    }
    assert!(!text.contains("home/gone"), "{text}");
    assert_eq!(tree(&m.root), before);
}

fn dispatcher(host: &str) -> DispatcherRecord {
    DispatcherRecord {
        run_id: "run-dispatcher".to_string(),
        host: host.to_string(),
        started: "2030-01-02T03:04:05Z".to_string(),
        by: Author::Person("kim".to_string()),
        bound: None,
        unattended: None,
        definition_commit: None,
        table_commit: None,
        table_wait: None,
        stopped_by: None,
        ended: None,
    }
}

#[test]
fn uninstall_is_refused_while_lanes_or_the_dispatcher_run_or_another_install_holds_the_lock() {
    let m = installed();
    let state = writer(&m.root);
    let build = |index| LaneId::parse(&format!("build-{index}")).unwrap();
    state
        .transact(|tx| {
            put_lane(tx, &LaneRecord::new(&build(1), LaneState::Running))?;
            put_lane(tx, &LaneRecord::new(&build(2), LaneState::Waiting))?;
            put_lane(tx, &LaneRecord::new(&build(3), LaneState::Stopped))?;
            put_dispatcher(tx, &dispatcher("host-1"))
        })
        .unwrap();
    let lanes = |live: bool| LaneCheck {
        writer: Some(state.clone()),
        location: None,
        host_live: Arc::new(move |host| live && host == "host-1"),
    };
    let before = tree(&m.path("home"));
    assert_eq!(
        run_uninstall(&m, lanes(true)),
        Err("2 lanes and the dispatcher of Project are running; stop them first".to_string())
    );
    assert_eq!(
        run_uninstall(&m, lanes(false)),
        Err("2 lanes of Project are running; stop them first".to_string())
    );
    state
        .transact(|tx| {
            put_lane(tx, &LaneRecord::new(&build(1), LaneState::Stopped))?;
            put_lane(tx, &LaneRecord::new(&build(2), LaneState::Stopped))
        })
        .unwrap();
    assert_eq!(
        run_uninstall(&m, lanes(true)),
        Err("the dispatcher of Project is running; stop it first".to_string())
    );

    let held = m.store.lock_install(PROJECT).unwrap();
    assert_eq!(
        run_uninstall(&m, lanes(false)),
        Err(format!(
            "another install of this project is running (pid {})",
            std::process::id()
        ))
    );
    assert_eq!(tree(&m.path("home")), before, "nothing was removed");
    assert!(m.manifest().is_some());
    drop(held);
    assert!(run_uninstall(&m, lanes(false)).unwrap().manifest_removed);
}

#[test]
fn another_manifest_with_a_logged_out_timer_keeps_logged_out_running_on() {
    let m = installed();
    let mut other = Manifest {
        schema: 1,
        project_id: "p2".to_string(),
        project_name: "Other".to_string(),
        profile: "laptop".to_string(),
        commit: "c9".to_string(),
        installed_at: "2030-01-02T03:00:00Z".to_string(),
        ..Manifest::default()
    };
    let mut entry = Entry::new("timer", ActionKind::InstallTimer, EntryState::Done, "x");
    entry.timer = Some(TimerRecord {
        timer: "poll".to_string(),
        logged_out: true,
        ..TimerRecord::default()
    });
    other.put(entry);
    m.store.write_manifest("p2", "laptop", &other).unwrap();
    let calls_before = m.scheduler.calls().len();

    let outcome = run_uninstall(&m, no_lanes()).unwrap();
    let calls = m.scheduler.calls()[calls_before..].to_vec();
    assert_eq!(calls, ["deactivate fake-nightly".to_string()]);
    assert!(
        outcome.report_lines().contains(&format!(
            "  kept: keep running while logged out turned on ({LOGGED_OUT_NEEDED})"
        )),
        "{:#?}",
        outcome.report_lines()
    );
    assert!(m.store.read_manifest("p2", "laptop").unwrap().is_some());
}

#[test]
fn a_started_entry_is_settled_first_and_a_failed_line_keeps_the_manifest() {
    let m = installed();
    // An install stopped while making a directory: it was listed as pending, then made.
    let mut manifest = m.manifest().unwrap();
    let pending = m.text("home/late");
    std::fs::create_dir(&pending).unwrap();
    let mut entry = Entry::new("late", ActionKind::MakeDirectory, EntryState::Started, "x");
    entry.pending = vec![pending.clone()];
    manifest.put(entry);
    m.store.write_manifest(PROJECT, SLUG, &manifest).unwrap();
    // The scheduler refuses to stop the timer.
    m.scheduler.answer("deactivate", false, "no such unit");

    let outcome = run_uninstall(&m, no_lanes()).unwrap();
    assert!(!outcome.manifest_removed);
    assert!(
        outcome.report().contains(
            "1 failed: deactivate fake-nightly failed: no such unit. The install record is kept"
        ),
        "{}",
        outcome.report()
    );
    assert!(
        !Path::new(&pending).exists(),
        "the settled directory was removed"
    );
    let kept = m
        .manifest()
        .expect("the manifest stays for a second uninstall");
    assert_eq!(kept.entry("late").unwrap().state, EntryState::Failed);

    // A second uninstall plans again against the machine and finishes.
    m.scheduler.answer("deactivate", true, "");
    let outcome = run_uninstall(&m, no_lanes()).unwrap();
    assert!(outcome.manifest_removed, "{:#?}", outcome.report_lines());
    assert!(!m.store.manifest_path(PROJECT, SLUG).unwrap().exists());
    assert!(
        !m.store
            .profile_dir(PROJECT, SLUG)
            .unwrap()
            .join(MANIFEST_FILE)
            .exists()
    );
}

#[test]
fn a_timer_that_cannot_be_stopped_keeps_its_files_and_a_retry_finishes_once_they_are_gone() {
    let m = installed();
    let manifest = m.manifest().unwrap();
    let timer = manifest.entry("timer").unwrap().timer.clone().unwrap();
    assert!(!timer.files.is_empty());
    m.scheduler.answer("deactivate", false, "no such unit");
    let calls_before = m.scheduler.calls().len();

    let outcome = run_uninstall(&m, no_lanes()).unwrap();
    assert!(!outcome.manifest_removed);
    for file in &timer.files {
        assert!(Path::new(&file.path).exists(), "{} was kept", file.path);
    }
    let calls = m.scheduler.calls()[calls_before..].to_vec();
    assert!(
        !calls.iter().any(|call| call.starts_with("after_remove")),
        "{calls:?}"
    );
    assert!(
        outcome
            .report_lines()
            .iter()
            .any(|line| line.ends_with("(timer could not be stopped)")),
        "{:#?}",
        outcome.report_lines()
    );
    assert!(m.manifest().is_some());

    // The unit files go, so the scheduler no longer knows the unit and cannot stop it.
    for file in &timer.files {
        std::fs::remove_file(&file.path).unwrap();
    }
    let outcome = run_uninstall(&m, no_lanes()).unwrap();
    assert!(outcome.manifest_removed, "{:#?}", outcome.report_lines());
    assert!(!m.store.manifest_path(PROJECT, SLUG).unwrap().exists());
}

#[test]
fn an_adopted_entry_is_kept_by_the_real_uninstall() {
    let m = installed();
    let mut manifest = m.manifest().unwrap();
    let path = m.text("home/found.conf");
    std::fs::write(&path, "mine\n").unwrap();
    let mut entry = Entry::new("found", ActionKind::WriteFile, EntryState::Adopted, "x");
    entry.created = vec![m.text("home/adopted-dir")];
    entry.file = Some(bongos_project_profile_model::manifest::FileRecord {
        path: path.clone(),
        sha256: "0".repeat(64),
        original: None,
    });
    std::fs::create_dir(m.text("home/adopted-dir")).unwrap();
    manifest.put(entry);
    m.store.write_manifest(PROJECT, SLUG, &manifest).unwrap();

    let outcome = run_uninstall(&m, no_lanes()).unwrap();
    assert!(outcome.manifest_removed, "{:#?}", outcome.report_lines());
    assert!(Path::new(&path).exists());
    assert!(m.path("home/adopted-dir").exists());
}

#[test]
fn the_shown_plan_still_matches_when_a_kept_directory_grows() {
    let m = installed();
    std::fs::write(m.path("home/data/cache/mine"), "x").unwrap();
    let shown =
        crate::uninstall::plan_here(&m.store, PROJECT, SLUG, &crate::install::stamp(at(30)))
            .unwrap()
            .unwrap();
    std::fs::write(m.path("home/data/cache/extra"), vec![0u8; 5000]).unwrap();
    let outcome =
        futures::executor::block_on(uninstall(&context(&m, no_lanes()), Some(shown.as_slice())));
    assert!(outcome.is_ok(), "{:?}", outcome.err());
}

#[test]
fn a_scheduled_miss_gives_one_notice_per_project_and_an_orphan_mark() {
    let m = installed();
    let state_dir = m.path("state");
    let lines = [
        r#"{"at":"2030-01-02T02:30:00Z","project":"p1","trigger":"nightly-check","reason":"no project p1"}"#,
        r#"{"at":"2030-01-03T02:30:00Z","project":"p1","trigger":"nightly-check","reason":"no project p1"}"#,
    ];
    std::fs::write(
        state_dir.join(crate::uninstall::MISSES_FILE),
        format!("{}\n{}\n{{\"partial", lines[0], lines[1]),
    )
    .unwrap();
    assert_eq!(
        read_misses(&state_dir, &m.store),
        ["timer 'nightly-check' for project Project fired and found no repository".to_string()]
    );
    assert!(
        read_misses(&state_dir, &m.store).is_empty(),
        "each line is told once"
    );

    let rows = installed_rows(&m.store.installed(), &|_| None);
    assert_eq!(rows.len(), 1);
    assert!(rows[0].orphaned);
    let (text, at) = installed_text(&rows);
    let row = text
        .lines()
        .position(|line| line.contains("orphaned: repository missing"))
        .expect(&text) as u32;
    assert!(
        text.lines()
            .nth(row as usize)
            .unwrap()
            .contains("Project (p1): profile desk")
    );
    assert_eq!(at.get(&row), Some(&0));
}

#[gpui::test]
async fn a_firing_whose_profile_is_no_longer_active_is_refused(cx: &mut TestAppContext) {
    let h = crate::lane_source_tests::Harness::new(cx);
    h.repos.commit(
        "c1",
        crate::lane_source_tests::files(&crate::lane_source_tests::desk(2, "on", 1)),
    );
    h.repos.verify("c1");
    let mut manifest = Manifest {
        schema: 1,
        project_id: PROJECT.to_string(),
        project_name: "Project".to_string(),
        profile: SLUG.to_string(),
        commit: "c1".to_string(),
        installed_at: "2030-01-02T03:00:00Z".to_string(),
        ..Manifest::default()
    };
    let mut entry = Entry::new("timer", ActionKind::InstallTimer, EntryState::Done, "x");
    entry.timer = Some(TimerRecord {
        timer: "nightly".to_string(),
        ..TimerRecord::default()
    });
    manifest.put(entry);
    h.profiles
        .store()
        .write_manifest(PROJECT, SLUG, &manifest)
        .unwrap();
    let check = crate::preflight::trigger_check(h.source.clone());
    let fire = |trigger: &str, cx: &mut TestAppContext| {
        let task = cx.update(|cx| check(PROJECT, trigger, cx));
        cx.run_until_parked();
        futures::executor::block_on(task)
    };
    let not_active = "project profile 'desk' is not active here".to_string();

    // The pointer names a profile master does not have: desk is not the active one.
    h.point_at("laptop");
    let refused = fire("nightly", cx).unwrap_err();
    assert_eq!(
        refused
            .iter()
            .map(|problem| &problem.message)
            .collect::<Vec<_>>(),
        [&not_active]
    );

    // Desk is active and on master: the firing goes to the checks of the profile.
    h.point_at(SLUG);
    let checked = fire("nightly", cx);
    assert!(
        checked
            .as_ref()
            .err()
            .into_iter()
            .flatten()
            .all(|problem| problem.message != not_active),
        "{checked:?}"
    );
    // A trigger no installed profile put in the scheduler is never refused this way.
    h.point_at("laptop");
    let other = fire("poll", cx);
    assert!(
        other
            .as_ref()
            .err()
            .into_iter()
            .flatten()
            .all(|problem| problem.message != not_active),
        "{other:?}"
    );
}
