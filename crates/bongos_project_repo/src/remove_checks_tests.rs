use std::path::{Path, PathBuf};
use std::sync::Arc;

use bongos_project_repo_model::Author;
use bongos_project_repo_model::layout::{HOST_LOCK_FILE, STATE_DB_FILE};
use tempfile::TempDir;

use crate::remove_checks::tombstone_of;
use crate::state::{LockWait, take_host_lock};
use crate::test_support;
use crate::{
    ActivitySource, ChangeRow, ChangeState, Git, LOCATIONS_FILE, Location, LostKind, PartAction,
    PartKind, Refusal, RemoveFacts, RemovePlan, RemoveRequest, RepositoryLocations,
    StateApplyHooks, StateStore, fingerprint, plan_removal, render_listing,
};

/// A project on disk with a real repository, recorded in a record of its own, planned through a
/// git that logs every command it runs.
struct World {
    _dir: TempDir,
    root: PathBuf,
    location: Location,
    record: PathBuf,
    log: PathBuf,
    git: Git,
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
    let real = test_support::git();
    futures::executor::block_on(async {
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
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexec '{}' \"$@\"\n",
            log.display(),
            real.binary().display()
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
    World {
        _dir: dir,
        root,
        location,
        record,
        log,
        git: Git::at(wrapper).isolated(),
    }
}

impl World {
    fn facts(&self) -> RemoveFacts {
        RemoveFacts {
            locations: RepositoryLocations::load(&self.record).unwrap(),
            git: self.git.clone(),
            writer: None,
            activity: Vec::new(),
            records: Vec::new(),
            protected: vec![self.root.join("home")],
            oneoffs: false,
            unsaved: Vec::new(),
            hooks: Arc::new(crate::ProjectHooks::new()),
        }
    }

    fn plan_with(&self, request: RemoveRequest, facts: RemoveFacts) -> RemovePlan {
        let plan = futures::executor::block_on(plan_removal(&request, &facts)).unwrap();
        self.assert_nothing_sent();
        plan
    }

    fn plan(&self, request: RemoveRequest) -> RemovePlan {
        self.plan_with(request, self.facts())
    }

    fn request(&self) -> RemoveRequest {
        RemoveRequest {
            project_id: self.location.id.clone(),
            ..RemoveRequest::default()
        }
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
        futures::executor::block_on(test_support::git().run(directory, &all)).unwrap()
    }

    fn commit(&self, directory: &Path, file: &str) {
        std::fs::write(directory.join(file), file).unwrap();
        self.git(directory, &["add", "-A"]);
        self.git(directory, &["commit", "-q", "-m", file]);
    }

    fn repository(&self) -> &Path {
        &self.location.repository
    }

    /// A working copy `name` on the branch `work/<name>` from main.
    fn copy(&self, name: &str) -> PathBuf {
        let path = self.location.working_copies.join(name);
        let branch = format!("work/{name}");
        self.git(
            self.repository(),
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

    fn rerecord(&mut self, change: impl FnOnce(&mut Location)) {
        change(&mut self.location);
        RepositoryLocations::load(&self.record)
            .unwrap()
            .record(self.location.clone())
            .unwrap();
    }

    /// Nothing the plan ran talks to a remote.
    fn assert_nothing_sent(&self) {
        let log = std::fs::read_to_string(&self.log).unwrap_or_default();
        for line in log.lines() {
            for word in line.split_whitespace() {
                assert!(
                    !matches!(word, "push" | "fetch" | "pull" | "ls-remote" | "clone"),
                    "the plan ran git {line}"
                );
            }
        }
    }
}

fn kinds(plan: &RemovePlan) -> Vec<(PartKind, PartAction, bool)> {
    plan.parts
        .iter()
        .map(|part| (part.kind.clone(), part.action, part.present))
        .collect()
}

#[test]
fn a_clean_project_plans_the_default_parts_with_no_refusal() {
    let world = world();
    let plan = world.plan(world.request());
    assert_eq!(plan.refusals, Vec::new());
    assert_eq!(plan.skipped_checks, Vec::<String>::new());
    assert_eq!(plan.title, "Invoicing");
    assert_eq!(
        kinds(&plan),
        vec![
            (PartKind::State, PartAction::Delete, true),
            (PartKind::WorkingCopies, PartAction::Delete, true),
            (PartKind::Repository, PartAction::Keep, true),
            (PartKind::Files, PartAction::Keep, true),
        ]
    );
    assert_eq!(plan.fingerprint, fingerprint(&plan.parts, &[], &[]));
    assert_eq!(plan.authority_note, None);

    let unknown = RemoveRequest {
        project_id: "nope".to_string(),
        ..RemoveRequest::default()
    };
    let error = futures::executor::block_on(plan_removal(&unknown, &world.facts())).unwrap_err();
    assert!(error.to_string().contains("project: add"), "{error}");
}

#[test]
fn an_uncommitted_copy_and_a_branch_ahead_of_main_are_named() {
    let world = world();
    let dirty = world.copy("fix");
    std::fs::write(dirty.join("notes.txt"), "draft").unwrap();
    let ahead = world.copy("feat");
    world.commit(&ahead, "feature.txt");
    let landed = world.copy("done");
    world.commit(&landed, "done.txt");

    let hooks = StateApplyHooks::new();
    let writer = StateStore::open_writer_with_hooks(&world.location, &hooks).unwrap();
    let mut author = Author::agent("bot");
    author.proposal = Some(("l1".to_string(), 1));
    let row = |name: &str, state, author: &Author| ChangeRow {
        change_id: format!("c-{name}"),
        name: name.to_string(),
        branch: format!("work/{name}"),
        author: author.clone(),
        created: test_support::start(),
        updated: test_support::start(),
        state,
        commit: None,
        amend_commits: Vec::new(),
    };
    writer
        .transact(|tx| {
            tx.set_change(&row("feat", ChangeState::Open, &author))?;
            tx.set_change(&row("done", ChangeState::Landed, &Author::agent("bot")))
        })
        .unwrap();
    drop(writer);

    let plan = world.plan(world.request());
    assert_eq!(
        plan.refusals,
        vec![
            Refusal::UnlandedCopy {
                name: "feat".to_string(),
                task: Some("l1".to_string()),
                path: ahead,
            },
            Refusal::UnlandedCopy {
                name: "fix".to_string(),
                task: None,
                path: dirty,
            },
        ]
    );
    assert!(plan.refusals.iter().all(Refusal::overridable));
    assert!(plan.lost.is_empty());

    let discard = world.plan(RemoveRequest {
        discard: true,
        ..world.request()
    });
    let lost: Vec<(LostKind, String, usize)> = discard
        .lost
        .iter()
        .map(|item| (item.kind, item.name.clone(), item.commits))
        .collect();
    assert_eq!(
        lost,
        vec![
            (LostKind::WorkingCopy, "feat".to_string(), 1),
            (LostKind::WorkingCopy, "fix".to_string(), 0),
        ]
    );
}

#[test]
fn unpushed_commits_are_counted_per_branch_only_when_the_repository_goes() {
    let mut world = world();
    let repository = world.repository().to_path_buf();
    world.git(
        &repository,
        &[
            "remote",
            "add",
            "origin",
            "https://example.com/me/notes.git",
        ],
    );
    world.git(
        &repository,
        &["update-ref", "refs/remotes/origin/main", "main"],
    );
    world.git(&repository, &["branch", "side"]);
    world.commit(&repository, "one.txt");
    world.commit(&repository, "two.txt");
    world.git(&repository, &["checkout", "-q", "side"]);
    world.commit(&repository, "three.txt");
    world.git(&repository, &["checkout", "-q", "main"]);
    world.rerecord(|location| location.remote = Some("origin".to_string()));

    let kept = world.plan(world.request());
    assert_eq!(kept.refusals, Vec::new());

    let plan = world.plan(RemoveRequest {
        delete_repository: true,
        ..world.request()
    });
    assert_eq!(
        plan.refusals,
        vec![
            Refusal::Unpushed {
                branch: "main".to_string(),
                count: 2,
            },
            Refusal::Unpushed {
                branch: "side".to_string(),
                count: 1,
            },
        ]
    );
    let repository_part = plan
        .parts
        .iter()
        .find(|part| part.kind == PartKind::Repository)
        .unwrap();
    assert_eq!(repository_part.action, PartAction::Delete);
}

#[test]
fn with_no_remote_every_branch_is_listed_with_its_commits() {
    let world = world();
    let repository = world.repository().to_path_buf();
    world.git(&repository, &["checkout", "-q", "-b", "side"]);
    world.commit(&repository, "side.txt");
    world.git(&repository, &["checkout", "-q", "main"]);

    let plan = world.plan(RemoveRequest {
        delete_repository: true,
        discard: true,
        ..world.request()
    });
    assert_eq!(
        plan.refusals,
        vec![
            Refusal::Unpushed {
                branch: "main".to_string(),
                count: 1,
            },
            Refusal::Unpushed {
                branch: "side".to_string(),
                count: 2,
            },
        ]
    );
    let lost: Vec<(LostKind, &str, usize)> = plan
        .lost
        .iter()
        .map(|item| (item.kind, item.name.as_str(), item.commits))
        .collect();
    assert_eq!(
        lost,
        vec![(LostKind::Branch, "main", 1), (LostKind::Branch, "side", 2)]
    );
}

struct Busy;

impl ActivitySource for Busy {
    fn name(&self) -> &str {
        "runs"
    }

    fn activity(&self, project_id: &str) -> Vec<String> {
        if project_id == "project-1" {
            vec!["run r1 at step 2".to_string()]
        } else {
            Vec::new()
        }
    }

    fn hold_new_work(&self, _project_id: &str) {}

    fn release_new_work(&self, _project_id: &str) {}
}

#[test]
fn running_work_refuses_and_discard_does_not_override_it() {
    let world = world();
    let mut facts = world.facts();
    facts.activity = vec![Arc::new(Busy)];
    let plan = world.plan_with(
        RemoveRequest {
            discard: true,
            ..world.request()
        },
        facts,
    );
    assert_eq!(
        plan.refusals,
        vec![Refusal::Running(vec!["run r1 at step 2".to_string()])]
    );
    assert!(!plan.refusals[0].overridable());
}

#[test]
fn an_unsaved_buffer_refuses_and_discard_may_override_it() {
    let world = world();
    let mut facts = world.facts();
    let path = world.repository().join("notes.md");
    facts.unsaved = vec![path.clone()];
    let plan = world.plan_with(world.request(), facts);
    assert_eq!(plan.refusals, vec![Refusal::UnsavedBuffer(path)]);
    assert!(plan.refusals[0].overridable());
    assert_ne!(plan.fingerprint, world.plan(world.request()).fingerprint);
}

#[test]
fn a_held_host_lock_refuses_with_its_pid_and_the_probe_lets_go() {
    let world = world();
    let lock = world.location.state.join(HOST_LOCK_FILE);
    let held = take_host_lock(&lock, LockWait::No).unwrap();
    let plan = world.plan(world.request());
    let pid = std::process::id();
    assert_eq!(
        plan.refusals,
        vec![Refusal::LiveHost { pid, window: false }]
    );
    assert!(!plan.refusals[0].overridable());
    assert!(
        render_listing(&plan).contains(&format!("Process {pid} holds the project.")),
        "{}",
        render_listing(&plan)
    );
    drop(held);

    // The probe of a free lock writes nothing into it.
    std::fs::write(&lock, "4242\n").unwrap();
    let plan = world.plan(world.request());
    assert_eq!(plan.refusals, Vec::new());
    assert_eq!(std::fs::read_to_string(&lock).unwrap(), "4242\n");
    // The probe released the lock it took.
    drop(take_host_lock(&lock, LockWait::No).unwrap());

    // Nor does it make one that is not there.
    std::fs::remove_file(&lock).unwrap();
    let plan = world.plan(world.request());
    assert_eq!(plan.refusals, Vec::new());
    assert!(!lock.exists());
}

#[test]
fn a_remote_given_as_an_address_is_read_through_the_remote_configured_with_it() {
    let mut world = world();
    let repository = world.repository().to_path_buf();
    let address = "https://example.com/me/notes.git";
    world.git(&repository, &["remote", "add", "upstream", address]);
    world.git(
        &repository,
        &["update-ref", "refs/remotes/upstream/main", "main"],
    );
    world.commit(&repository, "one.txt");
    world.rerecord(|location| location.remote = Some(address.to_string()));

    let plan = world.plan(RemoveRequest {
        delete_repository: true,
        ..world.request()
    });
    assert_eq!(
        plan.refusals,
        vec![Refusal::Unpushed {
            branch: "main".to_string(),
            count: 1,
        }]
    );
    assert_eq!(plan.skipped_checks, Vec::<String>::new());
}

#[test]
fn an_address_no_remote_is_configured_with_skips_the_unpushed_check() {
    let mut world = world();
    let repository = world.repository().to_path_buf();
    let address = world.root.join("bare.git").display().to_string();
    world.git(
        &repository,
        &[
            "remote",
            "add",
            "origin",
            "https://example.com/me/other.git",
        ],
    );
    world.rerecord(|location| location.remote = Some(address.clone()));

    let plan = world.plan(RemoveRequest {
        delete_repository: true,
        ..world.request()
    });
    assert_eq!(plan.refusals, Vec::new());
    assert_eq!(
        plan.skipped_checks,
        vec![format!(
            "no configured remote has the address {address}: unpushed commits not checked"
        )]
    );
}

#[test]
fn a_git_error_reading_a_change_branch_refuses_as_a_failed_check() {
    let world = world();
    let hooks = StateApplyHooks::new();
    let writer = StateStore::open_writer_with_hooks(&world.location, &hooks).unwrap();
    writer
        .transact(|tx| {
            tx.set_change(&ChangeRow {
                change_id: "c-gone".to_string(),
                name: "gone".to_string(),
                branch: "work/gone".to_string(),
                author: Author::agent("bot"),
                created: test_support::start(),
                updated: test_support::start(),
                state: ChangeState::Open,
                commit: None,
                amend_commits: Vec::new(),
            })
        })
        .unwrap();
    drop(writer);
    // A corrupt repository: git no longer reads it as one.
    std::fs::write(world.repository().join(".git/HEAD"), "garbage\n").unwrap();

    let plan = world.plan(world.request());
    assert_eq!(plan.refusals.len(), 1, "{:?}", plan.refusals);
    match &plan.refusals[0] {
        Refusal::CheckFailed { check, error } => {
            assert_eq!(check, "the working copy gone");
            assert!(error.contains("show-ref"), "{error}");
        }
        other => panic!("expected a failed check, got {other:?}"),
    }
}

#[test]
fn a_project_with_no_state_store_and_no_working_copies_plans_the_default_parts() {
    let world = world();
    std::fs::remove_dir_all(&world.location.working_copies).unwrap();
    assert!(!world.location.state.join(STATE_DB_FILE).exists());
    let plan = world.plan(world.request());
    assert_eq!(plan.refusals, Vec::new());
    assert_eq!(plan.skipped_checks, Vec::<String>::new());
    assert_eq!(
        kinds(&plan),
        vec![
            (PartKind::State, PartAction::Delete, true),
            (PartKind::WorkingCopies, PartAction::Delete, false),
            (PartKind::Repository, PartAction::Keep, true),
            (PartKind::Files, PartAction::Keep, true),
        ]
    );
}

#[test]
fn a_missing_repository_skips_the_unpushed_check_and_says_so() {
    let world = world();
    std::fs::remove_dir_all(world.repository()).unwrap();
    let tombstone = tombstone_of(&world.location.state);
    std::fs::create_dir_all(&tombstone).unwrap();
    let plan = world.plan(RemoveRequest {
        delete_repository: true,
        ..world.request()
    });
    assert_eq!(plan.refusals, Vec::new());
    assert!(
        plan.skipped_checks
            .contains(&"no repository: unpushed commits not checked".to_string()),
        "{:?}",
        plan.skipped_checks
    );
    assert_eq!(
        kinds(&plan),
        vec![
            (PartKind::State, PartAction::Delete, true),
            (PartKind::WorkingCopies, PartAction::Delete, true),
            (PartKind::Repository, PartAction::Delete, false),
            (PartKind::Files, PartAction::Keep, true),
            (PartKind::State, PartAction::Delete, true),
        ]
    );
    assert_eq!(plan.parts[4].path, tombstone);
    assert!(
        render_listing(&plan)
            .contains("Skipped check: no repository: unpushed commits not checked")
    );
}

#[test]
fn a_github_authority_shows_its_repository() {
    let world = world();
    let repository = world.repository().to_path_buf();
    std::fs::write(
        repository.join("definitions/project.toml"),
        format!(
            "{}\n[authority]\nsystem = \"github\"\nremote = \"origin\"\n",
            test_support::PROJECT_TOML
        ),
    )
    .unwrap();
    world.git(&repository, &["commit", "-q", "-am", "github"]);
    world.git(
        &repository,
        &["remote", "add", "origin", "git@github.com:me/notes.git"],
    );
    let plan = world.plan(world.request());
    assert_eq!(plan.authority_note.as_deref(), Some("me/notes"));
    assert!(!plan.hosted_lanes);
    assert!(!render_listing(&plan).contains("Hosted jobs"));
    std::fs::create_dir_all(repository.join("definitions/lanes")).unwrap();
    std::fs::write(
        repository.join("definitions/lanes/lanes.toml"),
        "schema = 1\n[[kind]]\nname = \"implement\"\nrunner = \"ubuntu-24.04\"\n",
    )
    .unwrap();
    let plan = world.plan(world.request());
    assert!(plan.hosted_lanes);
    let listing = render_listing(&plan);
    assert!(
        listing.contains(
            "The project on GitHub (`me/notes`) and its state refs are not touched; this \
             machine's copy and registration are.\n"
        ),
        "{listing}"
    );
    assert!(
        listing.contains("Hosted jobs keep running on GitHub.\n"),
        "{listing}"
    );
}
