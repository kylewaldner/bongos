use std::path::{Path, PathBuf};
use std::sync::Arc;

use bongos_project_repo_model::layout::HOST_LOCK_FILE;
use futures::executor::block_on;
use parking_lot::Mutex;
use tempfile::TempDir;

use crate::remove_checks::tombstone_of;
use crate::remove_exec::{Phase, Seams, execute_with};
use crate::state::{LockWait, OpenError, take_host_lock};
use crate::test_support;
use crate::{
    ActivitySource, AddExistingRequest, AddExistingSource, CHANGED_SINCE_LISTING, CreateError,
    CreateRequest, Git, LOCATIONS_FILE, LayoutTemplates, Location, MachineRecordSource,
    ProjectRepo, RemovalInProgress, RemoveFacts, RemovePlan, RemoveReport, RemoveRequest,
    RepositoryLocations, StateApplyHooks, StateStore, execute_removal, plan_removal,
};

/// A project on disk with a real repository and a clean working copy, recorded in a record of
/// its own, removed through a git that logs every command it runs and refuses `worktree prune`
/// while the file `fail-prune` exists.
struct World {
    _dir: TempDir,
    root: PathBuf,
    location: Location,
    record: PathBuf,
    log: PathBuf,
    git: Git,
    chats: Arc<Chats>,
}

fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let location = test_support::location(&dir);
    let definitions = location.repository.join("definitions");
    std::fs::create_dir_all(&definitions).unwrap();
    std::fs::write(definitions.join("project.toml"), test_support::PROJECT_TOML).unwrap();
    std::fs::create_dir_all(&location.working_copies).unwrap();
    std::fs::create_dir_all(&location.files).unwrap();
    std::fs::write(location.files.join("notes.md"), "notes").unwrap();
    let real = test_support::git();
    block_on(async {
        real.init_repo(&location.repository, crate::MAIN_BRANCH)
            .await
            .unwrap();
        real.commit_all(&location.repository, "create", &crate::Identity::default())
            .await
            .unwrap();
    });
    let log = root.join("git.log");
    let wrapper = root.join("bin/git");
    std::fs::create_dir_all(wrapper.parent().unwrap()).unwrap();
    std::fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{log}'\n\
             if [ -e '{flag}' ]; then case \" $* \" in *' worktree prune '*) \
             echo 'prune refused' >&2; exit 1;; esac; fi\nexec '{real}' \"$@\"\n",
            log = log.display(),
            flag = root.join("fail-prune").display(),
            real = real.binary().display()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let record = root.join("config").join(LOCATIONS_FILE);
    RepositoryLocations::load(&record)
        .unwrap()
        .record(location.clone())
        .unwrap();
    let chats = Arc::new(Chats {
        folder: root.join("machine/chats"),
        forgotten: Mutex::new(Vec::new()),
    });
    std::fs::create_dir_all(chats.path(&location.id)).unwrap();
    std::fs::write(chats.path(&location.id).join("chat-1.json"), "{}").unwrap();
    let world = World {
        _dir: dir,
        root,
        location,
        record,
        log,
        git: Git::at(wrapper).isolated(),
        chats,
    };
    world.copy("tidy");
    world
}

/// A per-machine record source keeping a folder per project.
struct Chats {
    folder: PathBuf,
    forgotten: Mutex<Vec<String>>,
}

impl Chats {
    fn path(&self, project_id: &str) -> PathBuf {
        self.folder.join(project_id)
    }
}

impl MachineRecordSource for Chats {
    fn name(&self) -> &str {
        "chats"
    }

    fn count(&self, project_id: &str) -> Vec<(String, usize)> {
        let count = std::fs::read_dir(self.path(project_id)).map_or(0, |entries| entries.count());
        vec![("chats".to_string(), count)]
    }

    fn paths(&self, project_id: &str) -> Vec<PathBuf> {
        vec![self.path(project_id)]
    }

    fn forget(&self, project_id: &str) -> anyhow::Result<()> {
        self.forgotten.lock().push(project_id.to_string());
        Ok(())
    }
}

/// An activity source that counts the holds on new work it was given and let go.
#[derive(Default)]
struct Holds {
    held: Mutex<usize>,
    released: Mutex<usize>,
}

impl ActivitySource for Holds {
    fn name(&self) -> &str {
        "lanes"
    }

    fn activity(&self, _project_id: &str) -> Vec<String> {
        Vec::new()
    }

    fn hold_new_work(&self, _project_id: &str) {
        *self.held.lock() += 1;
    }

    fn release_new_work(&self, _project_id: &str) {
        *self.released.lock() += 1;
    }
}

struct Busy;

impl ActivitySource for Busy {
    fn name(&self) -> &str {
        "runs"
    }

    fn activity(&self, _project_id: &str) -> Vec<String> {
        vec!["run r1 at step 2".to_string()]
    }

    fn hold_new_work(&self, _project_id: &str) {}

    fn release_new_work(&self, _project_id: &str) {}
}

impl World {
    fn facts(&self) -> RemoveFacts {
        RemoveFacts {
            locations: RepositoryLocations::load(&self.record).unwrap(),
            git: self.git.clone(),
            writer: None,
            activity: Vec::new(),
            records: vec![self.chats.clone()],
            protected: vec![self.root.join("home")],
            oneoffs: false,
            unsaved: Vec::new(),
            hooks: Arc::new(crate::ProjectHooks::new()),
        }
    }

    fn request(&self) -> RemoveRequest {
        RemoveRequest {
            project_id: self.location.id.clone(),
            ..RemoveRequest::default()
        }
    }

    /// Deletes the repository and the files too, losing the commits no remote has.
    fn everything(&self) -> RemoveRequest {
        RemoveRequest {
            delete_repository: true,
            delete_files: true,
            discard: true,
            ..self.request()
        }
    }

    fn plan(&self, request: &RemoveRequest, facts: &RemoveFacts) -> RemovePlan {
        block_on(plan_removal(request, facts)).unwrap()
    }

    /// Plans `request` and carries it out with `seams`.
    fn remove_with(&self, request: &RemoveRequest, seams: Seams<'_>) -> RemoveReport {
        let mut facts = self.facts();
        let plan = self.plan(request, &facts);
        let report = block_on(execute_with(request, &plan, &mut facts, seams));
        self.assert_nothing_sent();
        report
    }

    fn remove(&self, request: &RemoveRequest) -> RemoveReport {
        self.remove_with(request, Seams::default())
    }

    fn registered(&self) -> bool {
        RepositoryLocations::load(&self.record)
            .unwrap()
            .location(&self.location.id)
            .is_some()
    }

    fn tombstone(&self) -> PathBuf {
        tombstone_of(&self.location.state)
    }

    /// Runs the real git in `directory`, as a person would, outside the logged runner.
    fn git(&self, directory: &Path, args: &[&str]) -> String {
        let mut all = vec![
            "-c",
            "user.name=someone",
            "-c",
            "user.email=someone@example.com",
            "-c",
            "commit.gpgsign=false",
        ];
        all.extend(args);
        block_on(test_support::git().run(directory, &all)).unwrap()
    }

    /// A clean working copy `name` on the branch `work/<name>` from main.
    fn copy(&self, name: &str) -> PathBuf {
        let path = self.location.working_copies.join(name);
        let branch = format!("work/{name}");
        self.git(
            &self.location.repository,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                &branch,
                path.to_str().unwrap(),
                "main",
            ],
        );
        path
    }

    fn worktrees(&self) -> Vec<String> {
        self.git(
            &self.location.repository,
            &["worktree", "list", "--porcelain"],
        )
        .lines()
        .filter_map(|line| line.strip_prefix("worktree ").map(str::to_string))
        .collect()
    }

    /// Nothing the remove ran talks to a remote.
    fn assert_nothing_sent(&self) {
        let log = std::fs::read_to_string(&self.log).unwrap_or_default();
        for line in log.lines() {
            for word in line.split_whitespace() {
                assert!(
                    !matches!(word, "push" | "fetch" | "pull" | "ls-remote" | "clone"),
                    "the remove ran git {line}"
                );
            }
        }
    }
}

fn assert_finished(report: &RemoveReport) {
    assert!(report.removed, "{report:?}");
    assert_eq!(report.error, None, "{report:?}");
    assert_eq!(report.not_deleted, Vec::new(), "{report:?}");
}

#[test]
fn a_default_remove_deletes_the_state_and_copies_keeps_the_rest_and_forgets_last() {
    let world = world();
    let phases = Mutex::new(Vec::new());
    let registered_at_forget = Mutex::new(None);
    let before = |phase: Phase| {
        phases.lock().push(phase);
        if phase == Phase::Forget {
            *registered_at_forget.lock() = Some(world.registered());
        }
    };
    let report = world.remove_with(
        &world.request(),
        Seams {
            fail_at: None,
            before: Some(&before),
        },
    );
    assert_finished(&report);
    assert_eq!(*phases.lock(), Phase::ALL.to_vec());
    assert_eq!(*registered_at_forget.lock(), Some(true));
    assert!(!world.registered());

    let location = &world.location;
    assert!(!location.state.exists());
    assert!(!world.tombstone().exists());
    assert!(!location.working_copies.exists());
    assert!(location.repository.join(".git").is_dir());
    assert_eq!(
        std::fs::read_to_string(location.files.join("notes.md")).unwrap(),
        "notes"
    );
    assert!(!world.chats.path(&location.id).exists());
    assert_eq!(*world.chats.forgotten.lock(), vec![location.id.clone()]);
    assert_eq!(
        report.deleted,
        vec![
            location.working_copies.clone(),
            world.chats.path(&location.id),
            location.state.clone(),
        ]
    );
    assert_eq!(
        report.kept,
        vec![location.repository.clone(), location.files.clone()]
    );
    assert!(crate::render_report("Notes", &report).starts_with("Removed project Notes\n"));
}

#[test]
fn removing_everything_removes_the_emptied_project_folder() {
    let world = world();
    let report = world.remove(&world.everything());
    assert_finished(&report);
    assert!(!world.location.folder.exists());
    assert!(world.root.exists());
    assert!(report.deleted.contains(&world.location.folder));
    assert!(report.kept.is_empty(), "{report:?}");
}

#[test]
fn something_left_in_the_project_folder_keeps_it() {
    let world = world();
    let other = world.location.folder.join("mine.txt");
    std::fs::write(&other, "mine").unwrap();
    let report = world.remove(&world.everything());
    assert_finished(&report);
    assert_eq!(std::fs::read_to_string(&other).unwrap(), "mine");
    assert_eq!(report.kept, [world.location.folder.as_path()]);
}

#[test]
fn a_failure_at_any_phase_keeps_the_registration_and_a_second_remove_finishes() {
    for phase in Phase::ALL {
        let world = world();
        let holds = Arc::new(Holds::default());
        let mut facts = world.facts();
        facts.activity = vec![holds.clone()];
        let request = world.everything();
        let plan = world.plan(&request, &facts);
        let report = block_on(execute_with(
            &request,
            &plan,
            &mut facts,
            Seams {
                fail_at: Some(phase),
                before: None,
            },
        ));
        assert!(!report.removed, "{phase:?}: {report:?}");
        assert!(
            report
                .error
                .as_deref()
                .is_some_and(|error| error.contains(&format!("{phase:?}"))),
            "{phase:?}: {report:?}"
        );
        assert!(world.registered(), "{phase:?}");
        assert!(
            crate::render_report("Notes", &report)
                .contains("The registration was kept.\nRun remove again"),
            "{phase:?}"
        );
        if phase != Phase::HoldNewWork {
            assert_eq!(*holds.held.lock(), 1, "{phase:?}");
        }
        assert_eq!(*holds.released.lock(), *holds.held.lock(), "{phase:?}");
        // The lock was let go: a writer can take it again.
        for folder in [&world.location.state, &world.tombstone()] {
            if folder.is_dir() {
                drop(take_host_lock(&folder.join(HOST_LOCK_FILE), LockWait::No).unwrap());
            }
        }

        let second = world.remove(&request);
        assert_finished(&second);
        assert!(!world.registered(), "{phase:?}");
        assert!(!world.location.folder.exists(), "{phase:?}: {second:?}");
        assert!(!world.tombstone().exists(), "{phase:?}");
    }
}

#[test]
fn a_kept_repository_lists_no_deleted_working_copy_and_keeps_its_branches() {
    let world = world();
    let before = world.worktrees();
    assert_eq!(before.len(), 2, "{before:?}");
    let report = world.remove(&world.request());
    assert_finished(&report);
    let repository = world.location.repository.canonicalize().unwrap();
    assert_eq!(
        world.worktrees(),
        vec![repository.to_string_lossy().into_owned()]
    );
    let branches = world.git(
        &world.location.repository,
        &["branch", "--format=%(refname:short)"],
    );
    assert!(
        branches.lines().any(|line| line == "work/tidy"),
        "{branches}"
    );
}

#[test]
fn a_failed_prune_stops_the_remove_and_keeps_the_registration() {
    let world = world();
    let flag = world.root.join("fail-prune");
    std::fs::write(&flag, "").unwrap();
    let report = world.remove(&world.request());
    assert!(!report.removed);
    assert!(
        report
            .error
            .as_deref()
            .is_some_and(|error| error.contains("pruning")),
        "{report:?}"
    );
    assert!(world.registered());
    assert!(world.tombstone().is_dir());

    std::fs::remove_file(&flag).unwrap();
    let second = world.remove(&world.request());
    assert_finished(&second);
    assert_eq!(world.worktrees().len(), 1);
    assert!(second.missing.contains(&world.location.working_copies));
    assert!(second.missing.contains(&world.location.state));
    assert!(second.deleted.contains(&world.tombstone()));
}

#[test]
fn a_held_lock_refuses_with_nothing_deleted_and_a_second_remove_is_held_off() {
    let world = world();
    let mut facts = world.facts();
    let request = world.request();
    let plan = world.plan(&request, &facts);
    let held = take_host_lock(&world.location.state.join(HOST_LOCK_FILE), LockWait::No).unwrap();
    let report = block_on(execute_removal(&request, &plan, &mut facts));
    let pid = std::process::id();
    assert!(!report.removed);
    assert_eq!(report.deleted, Vec::<PathBuf>::new());
    assert!(
        report
            .error
            .as_deref()
            .is_some_and(|error| error.contains(&format!("Process {pid} holds the project."))),
        "{report:?}"
    );
    assert!(world.location.state.is_dir());
    assert!(world.location.working_copies.is_dir());
    assert!(world.registered());
    drop(held);

    // While a remove runs, another one cannot take the lock it holds.
    let tombstone_lock = world.tombstone().join(HOST_LOCK_FILE);
    let second = Mutex::new(None);
    let before = |phase: Phase| {
        if phase == Phase::WorkingCopies {
            *second.lock() = Some(take_host_lock(&tombstone_lock, LockWait::No).map(drop));
        }
    };
    let report = world.remove_with(
        &request,
        Seams {
            fail_at: None,
            before: Some(&before),
        },
    );
    assert_finished(&report);
    assert!(matches!(
        second.lock().take(),
        Some(Err(OpenError::HeldBy { pid: Some(holder) })) if holder == pid
    ));
}

#[test]
fn a_project_changed_since_the_listing_refuses() {
    let world = world();
    let mut facts = world.facts();
    let request = world.request();
    let plan = world.plan(&request, &facts);
    let copy = world.copy("draft");
    std::fs::write(copy.join("draft.txt"), "draft").unwrap();
    let report = block_on(execute_removal(&request, &plan, &mut facts));
    assert_eq!(report.error.as_deref(), Some(CHANGED_SINCE_LISTING));
    assert_eq!(report.deleted, Vec::<PathBuf>::new());
    assert!(copy.join("draft.txt").exists());
    assert!(world.location.state.is_dir());
    assert!(world.registered());
}

#[test]
fn running_work_refuses_although_the_plan_is_unchanged() {
    let world = world();
    let mut facts = world.facts();
    facts.activity = vec![Arc::new(Busy)];
    let request = RemoveRequest {
        discard: true,
        ..world.request()
    };
    let plan = world.plan(&request, &facts);
    let report = block_on(execute_removal(&request, &plan, &mut facts));
    assert!(
        report
            .error
            .as_deref()
            .is_some_and(|error| error.starts_with("Work is running in the project")),
        "{report:?}"
    );
    assert!(world.location.state.is_dir());
    assert!(world.registered());
}

#[test]
fn an_unfinished_removal_refuses_a_writer_a_create_and_an_add() {
    let world = world();
    let report = world.remove_with(
        &world.request(),
        Seams {
            fail_at: Some(Phase::Tombstone),
            before: None,
        },
    );
    assert!(!report.removed);
    let tombstone = world.tombstone();
    assert!(tombstone.is_dir());
    assert!(!world.location.state.exists());

    assert!(StateStore::open_writer_with_hooks(&world.location, &StateApplyHooks::new()).is_err());
    assert!(!world.location.state.exists());

    let mut locations = RepositoryLocations::load(world.root.join("other.toml")).unwrap();
    let created = block_on(ProjectRepo::create_with(
        CreateRequest {
            title: "Invoicing".to_string(),
            folder: world.location.folder.clone(),
            layout: LayoutTemplates::default(),
            repositories: Vec::new(),
            remote: None,
        },
        &mut locations,
        || Ok(test_support::git()),
    ))
    .unwrap_err();
    assert!(
        matches!(&created, CreateError::RemovalInProgress { tombstone: at } if *at == tombstone),
        "{created:?}"
    );
    assert_eq!(
        created.to_string(),
        "A removal of this project is unfinished; run remove again to finish it."
    );

    let added = block_on(ProjectRepo::add_existing(
        add_request(&world.location.folder),
        &mut locations,
        || Ok(test_support::git()),
    ))
    .unwrap_err();
    let refusal = added
        .downcast_ref::<RemovalInProgress>()
        .expect("the error is the unfinished removal");
    assert_eq!(refusal.tombstone, tombstone);
    assert!(!world.location.state.exists());
    assert!(locations.locations().is_empty());
}

fn add_request(folder: &Path) -> AddExistingRequest {
    AddExistingRequest {
        source: AddExistingSource::Path {
            path: folder.to_path_buf(),
        },
        layout: LayoutTemplates::default(),
        state_branch: crate::backup::DEFAULT_STATE_BRANCH.to_string(),
        remote: None,
        checks: None,
        rules: None,
        timeout: None,
        secret_patterns: Vec::new(),
    }
}

#[test]
fn removing_leaves_the_remote_alone_and_asks_it_nothing() {
    let world = world();
    let bare = world.root.join("remote.git");
    std::fs::create_dir_all(&bare).unwrap();
    world.git(&bare, &["init", "-q", "--bare"]);
    let repository = world.location.repository.clone();
    world.git(
        &repository,
        &["remote", "add", "origin", bare.to_str().unwrap()],
    );
    world.git(&repository, &["push", "-q", "origin", "main", "work/tidy"]);
    let mut location = world.location.clone();
    location.remote = Some("origin".to_string());
    RepositoryLocations::load(&world.record)
        .unwrap()
        .record(location)
        .unwrap();
    let refs = || {
        world.git(
            &bare,
            &["for-each-ref", "--format=%(refname) %(objectname)"],
        )
    };
    let before = refs();
    assert!(before.contains("refs/heads/main"), "{before}");

    let report = world.remove(&RemoveRequest {
        delete_repository: true,
        delete_files: true,
        ..world.request()
    });
    assert_finished(&report);
    assert!(!repository.exists());
    assert_eq!(refs(), before);
    let log = std::fs::read_to_string(&world.log).unwrap();
    assert!(!log.is_empty());
    world.assert_nothing_sent();
}

#[test]
fn a_removed_project_can_be_added_again() {
    let world = world();
    let report = world.remove(&world.request());
    assert_finished(&report);
    let mut locations = RepositoryLocations::load(&world.record).unwrap();
    let added = block_on(ProjectRepo::add_existing(
        add_request(&world.location.folder),
        &mut locations,
        || Ok(test_support::git()),
    ))
    .unwrap();
    assert_eq!(added.repo.location().id, world.location.id);
    assert!(world.location.state.is_dir());
    assert!(world.registered());
}

#[test]
fn a_registration_whose_parts_are_all_gone_is_forgotten() {
    let world = world();
    std::fs::remove_dir_all(&world.location.folder).unwrap();
    std::fs::remove_dir_all(world.chats.path(&world.location.id)).unwrap();
    let report = world.remove(&world.request());
    assert_finished(&report);
    assert!(!world.registered());
    assert_eq!(report.deleted, Vec::<PathBuf>::new());
    for path in [
        &world.location.working_copies,
        &world.location.state,
        &world.chats.path(&world.location.id),
    ] {
        assert!(report.missing.contains(path), "{path:?}: {report:?}");
    }
    assert_eq!(report.kept, Vec::<PathBuf>::new());
}
