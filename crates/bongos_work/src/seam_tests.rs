//! The seams of new-format projects: project sources, definition writers, the write outcome,
//! the attestation hand-over and the old-format lock.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bongos_project_repo::{
    AuthoritySettings, Git, Identity, LandOptions, LoadedProject, Location, MAIN_BRANCH,
    ProjectRepo, ProjectRepositorySettings, StateApplyHooks, StateHandle, StateStore,
};
use bongos_work_model::commands::{self, Change, Context};
use bongos_work_model::layout;
use bongos_work_model::store::{Project, Task as WorkTask, WorkTree};
use bongos_work_model::{Kind, PersonAtKeyboard, Status, TaskFile};
use fs::RealFs;
use gpui::{AppContext as _, Entity, TestAppContext, UpdateGlobal as _};
use parking_lot::Mutex;
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;

use crate::store::NO_DEFINITION_WRITER;
use crate::store_tests::{canonical, project_toml, set_enabled, task_toml, write};
use crate::{
    DefinitionWriter, DefinitionWriters, GlobalWorkStore, ProjectSource, ProjectSources, WorkDirs,
    WorkSettings, WorkStore, WriteError, WriteOutcome,
};

pub(crate) fn new_store(cx: &mut TestAppContext, root: &Path) -> Entity<WorkStore> {
    cx.executor().allow_parking();
    cx.update(|cx| {
        let settings = SettingsStore::test(cx);
        cx.set_global(settings);
        WorkSettings::register(cx);
        ProjectRepositorySettings::register(cx);
    });
    set_enabled(cx, true);
    let fs = Arc::new(RealFs::new(None, cx.executor()));
    let dirs = WorkDirs::for_test(root.to_path_buf());
    let store = cx.new(|cx| WorkStore::new(fs, dirs, cx));
    cx.update(|cx| cx.set_global(GlobalWorkStore(store.clone())));
    store
}

pub(crate) async fn wait_until(
    cx: &mut TestAppContext,
    store: &Entity<WorkStore>,
    what: &str,
    check: impl Fn(&WorkTree) -> bool,
) {
    for _ in 0..200 {
        if store.read_with(cx, |store, _| {
            store.snapshot().is_some_and(|tree| check(&tree))
        }) {
            return;
        }
        cx.executor().timer(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for {what}");
}

/// An old-format project `invoicing` with the leaf `l1`.
fn seed(root: &Path) -> PathBuf {
    let project = layout::project_dir(root, "invoicing");
    write(&layout::project_file(&project), &project_toml("Invoicing"));
    write(&layout::task_file(&project), &task_toml("g1", "Invoicing"));
    let backfill = layout::child_dir(&project, "backfill");
    write(&layout::task_file(&backfill), &task_toml("l1", "Backfill"));
    backfill
}

fn close(id: &'static str) -> impl Fn(&WorkTree, &Context) -> commands::Outcome + Send + 'static {
    move |tree, ctx| commands::close(tree, ctx, id)
}

fn ctx() -> Context {
    Context::new("tester", "2026-11-13T10:00:00Z".parse().unwrap())
}

/// A new-format project held in memory: its tasks' directories are under `files`.
fn memory_project(files: &Path) -> Project {
    let mut file = TaskFile::new("Memory", Kind::Other);
    file.id = "m1".to_string();
    let mut leaf = TaskFile::new("Remembered", Kind::Other);
    leaf.id = "m2".to_string();
    let task = |slug: &str, file: TaskFile, definition: &str| WorkTask {
        slug: slug.to_string(),
        dir: files.join(&file.id),
        definition: Some(PathBuf::from(definition)),
        pending: None,
        needs_conversion: false,
        done_hold: None,
        file: Some(file),
        artifacts: None,
        errors: Vec::new(),
        broken_edges: Vec::new(),
        files: Default::default(),
        hashes: Default::default(),
        children: Vec::new(),
    };
    let mut top = task("memory", file, "");
    top.children
        .push(task("remembered", leaf, "tasks/remembered"));
    Project {
        slug: "memory".to_string(),
        file: None,
        task: top,
    }
}

struct FakeSource {
    projects: Mutex<Vec<Project>>,
}

impl ProjectSource for FakeSource {
    fn name(&self) -> &str {
        "fake"
    }

    fn projects(&self) -> Vec<Project> {
        self.projects.lock().clone()
    }
}

/// Owns changes to new-format tasks; records what it got.
struct FakeWriter {
    landing: bool,
    calls: AtomicUsize,
    attested: Mutex<Vec<bool>>,
}

impl DefinitionWriter for FakeWriter {
    fn name(&self) -> &str {
        "fake"
    }

    fn owns(&self, tree: &WorkTree, change: &Change) -> bool {
        tree.task_by_dir(&change.dir)
            .is_some_and(|task| task.definition.is_some())
    }

    fn write(
        &self,
        _tree: &WorkTree,
        _ctx: &Context,
        attestation: Option<PersonAtKeyboard>,
        change: Change,
    ) -> Result<WriteOutcome, WriteError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.attested.lock().push(attestation.is_some());
        if self.landing {
            Ok(WriteOutcome::Landing {
                change,
                change_id: "c1".to_string(),
            })
        } else {
            Ok(WriteOutcome::Applied(change))
        }
    }
}

#[gpui::test]
async fn seams_do_nothing_while_unregistered(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let root = canonical(&temp).join("work");
    let backfill = seed(&root);
    let store = new_store(cx, &root);
    wait_until(cx, &store, "the first load", |_| true).await;

    let outcome = store
        .update(cx, |store, cx| store.write_outcome(ctx(), close("l1"), cx))
        .await
        .unwrap();
    assert!(matches!(outcome, WriteOutcome::Applied(_)));
    let text = std::fs::read_to_string(layout::task_file(&backfill)).unwrap();
    assert!(text.contains("status = \"done\""));
    let tree = store.read_with(cx, |store, _| store.snapshot().unwrap());
    assert_eq!(tree.projects.len(), 1);
    assert!(tree.tasks().iter().all(|task| !task.needs_conversion));
}

#[gpui::test]
async fn a_source_is_merged_and_an_owning_writer_gets_the_change(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let root = canonical(&temp).join("work");
    seed(&root);
    let files = canonical(&temp).join("files");
    let store = new_store(cx, &root);
    wait_until(cx, &store, "the first load", |_| true).await;

    let source = Arc::new(FakeSource {
        projects: Mutex::new(vec![memory_project(&files)]),
    });
    cx.update(|cx| ProjectSources::register(source.clone(), cx));
    wait_until(cx, &store, "the source's project", |tree| {
        tree.task_by_id("m2").is_some()
    })
    .await;

    let writer = Arc::new(FakeWriter {
        landing: true,
        calls: AtomicUsize::new(0),
        attested: Mutex::new(Vec::new()),
    });
    cx.update(|cx| DefinitionWriters::register(writer.clone(), cx));

    // The command sees no attestation; the writer gets it.
    let seen_attestation = Arc::new(Mutex::new(Vec::new()));
    let context = Context::at_keyboard(PersonAtKeyboard::for_test());
    let outcome = store
        .update(cx, |store, cx| {
            let seen = seen_attestation.clone();
            store.write_outcome(
                context,
                move |tree, ctx| {
                    seen.lock().push(ctx.has_attestation());
                    commands::close(tree, ctx, "m2")
                },
                cx,
            )
        })
        .await
        .unwrap();
    let WriteOutcome::Landing { change_id, change } = outcome else {
        panic!("the fake writer lands");
    };
    assert_eq!(change_id, "c1");
    assert_eq!(change.entry.event, "closed");
    assert_eq!(*seen_attestation.lock(), [false]);
    assert_eq!(*writer.attested.lock(), [true]);
    // Nothing was written to disk for the new-format task.
    assert!(!files.exists());

    // `write` keeps its signature and answers with the change.
    let change = store
        .update(cx, |store, cx| store.write(ctx(), close("m2"), cx))
        .await
        .unwrap();
    assert_eq!(change.entry.event, "closed");
    assert_eq!(writer.calls.load(Ordering::SeqCst), 2);

    // An old-format task still goes to the disk.
    store
        .update(cx, |store, cx| store.write(ctx(), close("l1"), cx))
        .await
        .unwrap();
    assert_eq!(writer.calls.load(Ordering::SeqCst), 2);

    // A source that changed shows after a refresh.
    source.projects.lock().clear();
    store.update(cx, |store, cx| store.refresh_sources(cx));
    wait_until(cx, &store, "the source's project to go", |tree| {
        tree.task_by_id("m2").is_none()
    })
    .await;
}

/// Serves the memory project and counts how often the store reads it.
struct ProbeSource {
    files: PathBuf,
    reads: AtomicUsize,
}

impl ProjectSource for ProbeSource {
    fn name(&self) -> &str {
        "probe"
    }

    fn projects(&self) -> Vec<Project> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        vec![memory_project(&self.files)]
    }
}

/// Serves nothing.
struct EmptySource;

impl ProjectSource for EmptySource {
    fn name(&self) -> &str {
        "empty"
    }

    fn projects(&self) -> Vec<Project> {
        Vec::new()
    }
}

/// Owns every new-format task and writes nothing.
struct NamedWriter(&'static str);

impl DefinitionWriter for NamedWriter {
    fn name(&self) -> &str {
        self.0
    }

    fn owns(&self, tree: &WorkTree, change: &Change) -> bool {
        tree.task_by_dir(&change.dir)
            .is_some_and(|task| task.definition.is_some())
    }

    fn write(
        &self,
        _tree: &WorkTree,
        _ctx: &Context,
        _attestation: Option<PersonAtKeyboard>,
        change: Change,
    ) -> Result<WriteOutcome, WriteError> {
        Ok(WriteOutcome::Applied(change))
    }
}

#[gpui::test]
async fn removing_a_source_refreshes_the_store_and_removing_a_writer_does_not(
    cx: &mut TestAppContext,
) {
    let temp = TempDir::new().unwrap();
    let root = canonical(&temp).join("work");
    seed(&root);
    let store = new_store(cx, &root);
    wait_until(cx, &store, "the first load", |_| true).await;
    let probe = Arc::new(ProbeSource {
        files: canonical(&temp).join("files"),
        reads: AtomicUsize::new(0),
    });
    cx.update(|cx| ProjectSources::register(probe.clone(), cx));
    wait_until(cx, &store, "the probe's project", |tree| {
        tree.task_by_id("m2").is_some()
    })
    .await;
    cx.update(|cx| {
        DefinitionWriters::register(Arc::new(NamedWriter("first")), cx);
        DefinitionWriters::register(Arc::new(NamedWriter("second")), cx);
    });

    // A write is a barrier: the store's session handles its requests in order, so every refresh
    // asked for before it is done when it answers.
    async fn barrier(
        cx: &mut TestAppContext,
        store: &Entity<WorkStore>,
        probe: &ProbeSource,
    ) -> usize {
        store
            .update(cx, |store, cx| store.write(ctx(), close("m2"), cx))
            .await
            .unwrap();
        probe.reads.load(Ordering::SeqCst)
    }
    let before = barrier(cx, &store, &probe).await;
    let after = barrier(cx, &store, &probe).await;
    let per_write = after - before;

    cx.update(|cx| DefinitionWriters::remove("first", cx));
    let removed_writer = barrier(cx, &store, &probe).await;
    assert_eq!(removed_writer - after, per_write, "no refresh for a writer");

    cx.update(|cx| ProjectSources::register(Arc::new(EmptySource), cx));
    let added = barrier(cx, &store, &probe).await;
    cx.update(|cx| ProjectSources::remove("empty", cx));
    let removed_source = barrier(cx, &store, &probe).await;
    assert_eq!(
        removed_source - added,
        per_write + 1,
        "one refresh for a source"
    );
}

#[gpui::test]
async fn a_new_format_change_no_writer_owns_is_refused(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let root = canonical(&temp).join("work");
    seed(&root);
    let files = canonical(&temp).join("files");
    let store = new_store(cx, &root);
    wait_until(cx, &store, "the first load", |_| true).await;
    let source = Arc::new(FakeSource {
        projects: Mutex::new(vec![memory_project(&files)]),
    });
    cx.update(|cx| ProjectSources::register(source, cx));
    wait_until(cx, &store, "the source's project", |tree| {
        tree.task_by_id("m2").is_some()
    })
    .await;

    // No writer at all.
    let error = store
        .update(cx, |store, cx| store.write(ctx(), close("m2"), cx))
        .await
        .unwrap_err();
    assert_eq!(error, WriteError::Refused(NO_DEFINITION_WRITER.to_string()));
    assert!(!files.exists());

    // A writer that owns nothing.
    struct OwnsNothing;
    impl DefinitionWriter for OwnsNothing {
        fn name(&self) -> &str {
            "owns-nothing"
        }
        fn owns(&self, _tree: &WorkTree, _change: &Change) -> bool {
            false
        }
        fn write(
            &self,
            _tree: &WorkTree,
            _ctx: &Context,
            _attestation: Option<PersonAtKeyboard>,
            _change: Change,
        ) -> Result<WriteOutcome, WriteError> {
            panic!("owns nothing")
        }
    }
    cx.update(|cx| DefinitionWriters::register(Arc::new(OwnsNothing), cx));
    let error = store
        .update(cx, |store, cx| store.write(ctx(), close("m2"), cx))
        .await
        .unwrap_err();
    assert_eq!(error, WriteError::Refused(NO_DEFINITION_WRITER.to_string()));
    assert!(!files.exists());

    // An old-format task is still written to the disk.
    store
        .update(cx, |store, cx| store.write(ctx(), close("l1"), cx))
        .await
        .unwrap();
}

#[gpui::test]
async fn old_format_projects_refuse_writes_once_project_repositories_are_enabled(
    cx: &mut TestAppContext,
) {
    let temp = TempDir::new().unwrap();
    let root = canonical(&temp).join("work");
    seed(&root);
    let store = new_store(cx, &root);
    wait_until(cx, &store, "the first load", |_| true).await;
    cx.update(|cx| {
        SettingsStore::update_global(cx, |settings, cx| {
            settings.update_user_settings(cx, |content| {
                content.project_repository.get_or_insert_default().enabled = Some(true);
            });
        });
    });
    assert!(cx.update(|cx| ProjectRepositorySettings::get_global(cx).enabled));
    wait_until(cx, &store, "the conversion lock", |tree| {
        tree.task_by_id("l1")
            .is_some_and(|task| task.needs_conversion)
    })
    .await;
    let error = store
        .update(cx, |store, cx| store.write(ctx(), close("l1"), cx))
        .await
        .unwrap_err();
    assert!(
        error
            .to_string()
            .ends_with("old format, needs conversion: run project: convert"),
        "{error}"
    );
}

/// A project repository with the top group `g1` and the leaf `l1`, its state store open.
pub(crate) fn project_repo(folder: &Path) -> ProjectRepo {
    let location = Location {
        id: "project-1".to_string(),
        folder: folder.to_path_buf(),
        repository: folder.join("repository"),
        working_copies: folder.join("working-copies"),
        state: folder.join("state"),
        files: folder.join("files"),
        remote: None,
        converted_from: None,
    };
    let definitions = location.repository.join("definitions");
    let definition = |id: &str, goal: &str| {
        format!(
            "schema = 1\nid = \"{id}\"\ngoal = \"{goal}\"\nkind = \"other\"\n\
             created = 2026-01-01T10:00:00Z\n\n[[todos]]\nid = \"{id}-t\"\nname = \"do it\"\n"
        )
    };
    write(
        &definitions.join("project.toml"),
        "schema = 1\nid = \"project-1\"\ntitle = \"Repo project\"\n",
    );
    write(
        &definitions.join("task.toml"),
        &definition("g1", "Repo project"),
    );
    write(
        &definitions.join("tasks/leaf/task.toml"),
        &definition("r1", "Repo leaf"),
    );
    std::fs::create_dir_all(&location.state).unwrap();
    std::fs::create_dir_all(&location.files).unwrap();
    let git = Git::locate().expect("git is installed").isolated();
    futures::executor::block_on(async {
        git.init_repo(&location.repository, MAIN_BRANCH)
            .await
            .unwrap();
        git.commit_all(&location.repository, "create", &Identity::default())
            .await
            .unwrap();
    });
    let writer =
        Arc::new(StateStore::open_writer_with_hooks(&location, &StateApplyHooks::new()).unwrap());
    let repo = ProjectRepo::new(location, git).with_state(StateHandle::Writer(writer));
    crate::approval_wiring_tests::configure(&repo);
    repo
}

#[gpui::test]
async fn a_project_repository_serves_its_tasks_and_applies_state_only_writes(
    cx: &mut TestAppContext,
) {
    let temp = TempDir::new().unwrap();
    let root = canonical(&temp).join("work");
    let store = new_store(cx, &root);
    let repo = project_repo(&canonical(&temp).join("project"));
    let refs = || {
        futures::executor::block_on(
            repo.git()
                .run(&repo.location().repository, &["for-each-ref"]),
        )
        .unwrap()
    };
    let refs_before = refs();
    let loaded = LoadedProject::new(repo.clone());
    let _registration = cx.update(|cx| crate::register_project_repo(loaded, cx));
    wait_until(cx, &store, "the repository's project", |tree| {
        tree.task_by_id("r1").is_some()
    })
    .await;

    store
        .update(cx, |store, cx| {
            store.write(
                ctx(),
                |tree, ctx| commands::advance(tree, ctx, "r1", false),
                cx,
            )
        })
        .await
        .unwrap();
    let tree = store.read_with(cx, |store, _| store.snapshot().unwrap());
    let leaf = tree.task_by_id("r1").unwrap().file.clone().unwrap();
    assert_eq!(leaf.todos[0].state, bongos_work_model::TodoState::Done);
    let state = repo
        .state()
        .unwrap()
        .read(|read| read.task("r1"))
        .unwrap()
        .unwrap();
    assert_eq!(state.todos[0].state, bongos_work_model::TodoState::Done);
    store
        .update(cx, |store, cx| store.write(ctx(), close("r1"), cx))
        .await
        .unwrap();
    let tree = store.read_with(cx, |store, _| store.snapshot().unwrap());
    assert_eq!(
        tree.task_by_id("r1").unwrap().file.as_ref().unwrap().status,
        Status::Done
    );
    assert_eq!(refs(), refs_before);

    // A change to definitions is a quick edit: a branch and a landing, the task shown pending,
    // master untouched until it lands. Unattributed, it waits for project: approve.
    let outcome = store
        .update(cx, |store, cx| {
            store.write_outcome(
                ctx(),
                |tree, ctx| {
                    commands::edit(
                        tree,
                        ctx,
                        "r1",
                        commands::TaskEdit {
                            goal: Some("Renamed leaf".to_string()),
                            kind: None,
                            repository: None,
                            work_kind: None,
                        },
                    )
                },
                cx,
            )
        })
        .await
        .unwrap();
    let WriteOutcome::Landing { change_id, .. } = outcome else {
        panic!("expected a landing, got {outcome:?}");
    };
    let tree = store.read_with(cx, |store, _| store.snapshot().unwrap());
    let leaf = tree.task_by_id("r1").unwrap();
    assert_eq!(leaf.goal(), "Repo leaf");
    let pending = leaf.pending.clone().expect("the leaf is pending");
    assert_eq!(pending.change_id, change_id);
    assert_eq!(pending.label, bongos_project_repo::LANDING_MARK);
    // The row shows the mark as a chip.
    let chips = cx.update(|cx| crate::RowChipsRegistry::chips("r1", cx));
    assert_eq!(chips, [gpui::SharedString::from("landing")]);
    let main = || {
        futures::executor::block_on(
            repo.git()
                .rev_parse(&repo.location().repository, "refs/heads/main"),
        )
        .unwrap()
    };
    assert!(refs_before.contains(&main()));
    let row = repo.change(&change_id).unwrap().unwrap();
    assert!(refs().contains(&format!("refs/heads/{}", row.branch)));
}

#[gpui::test]
async fn a_master_changed_outside_landing_shows_a_warning_on_its_project_row(
    cx: &mut TestAppContext,
) {
    let temp = TempDir::new().unwrap();
    let root = canonical(&temp).join("work");
    let store = new_store(cx, &root);
    let repo = project_repo(&canonical(&temp).join("project"));
    // A commit straight on master: an outside commit waiting for approval.
    write(
        &repo.location().repository.join("notes.txt"),
        "written outside\n",
    );
    futures::executor::block_on(repo.git().commit_all(
        &repo.location().repository,
        "outside",
        &Identity::default(),
    ))
    .unwrap();
    let loaded = LoadedProject::new(repo.clone());
    let _registration = cx.update(|cx| crate::register_project_repo(loaded, cx));
    wait_until(cx, &store, "the repository's project", |tree| {
        tree.task_by_id("g1").is_some()
    })
    .await;
    let is_warning = |chip: &gpui::SharedString| chip.contains("master was changed outside");
    let mut chips = Vec::new();
    for _ in 0..200 {
        chips = cx.update(|cx| crate::RowChipsRegistry::chips("g1", cx));
        if chips.iter().any(is_warning) {
            break;
        }
        cx.executor().timer(Duration::from_millis(50)).await;
    }
    assert!(chips.iter().any(is_warning), "{chips:?}");
    // Only the project's own row carries it.
    let leaf = cx.update(|cx| crate::RowChipsRegistry::chips("r1", cx));
    assert!(!leaf.iter().any(is_warning), "{leaf:?}");

    // Once master is clean again the chip goes.
    cx.update(|cx| crate::project_repos::note_master_warning("project-1", None, cx));
    let chips = cx.update(|cx| crate::RowChipsRegistry::chips("g1", cx));
    assert!(!chips.iter().any(is_warning), "{chips:?}");
}

fn set_authority(cx: &mut TestAppContext, enabled: bool) {
    cx.update(|cx| {
        SettingsStore::update_global(cx, |settings, cx| {
            settings.update_user_settings(cx, |content| {
                content.project_authority.get_or_insert_default().enabled = Some(enabled);
            });
        });
    });
}

#[test]
fn applying_authority_sets_only_the_flag_of_the_land_options() {
    let temp = TempDir::new().unwrap();
    let repo = project_repo(&canonical(&temp).join("project"));
    let mut options = repo.land_options();
    options.keep_landed = true;
    repo.set_land_options(options.clone());
    assert!(!repo.land_options().authority_enabled);

    crate::project_repos::apply_authority(&repo, true);
    assert_eq!(
        repo.land_options(),
        LandOptions {
            authority_enabled: true,
            ..options.clone()
        }
    );
    crate::project_repos::apply_authority(&repo, false);
    assert_eq!(repo.land_options(), options);
}

#[gpui::test]
async fn a_job_landing_reads_project_authority_without_a_person_landing_first(
    cx: &mut TestAppContext,
) {
    let temp = TempDir::new().unwrap();
    let root = canonical(&temp).join("work");
    let _store = new_store(cx, &root);
    cx.update(|cx| {
        AuthoritySettings::register(cx);
        crate::project_repos::follow_authority(cx);
    });
    set_authority(cx, true);
    let repo = project_repo(&canonical(&temp).join("project"));
    assert!(!repo.land_options().authority_enabled);

    // Opening the repository pushes the setting into the options every landing reads.
    let loaded = LoadedProject::new(repo.clone());
    let _registration = cx.update(|cx| crate::register_project_repo(loaded, cx));
    assert!(repo.land_options().authority_enabled);

    // A change of the setting reaches the open repository at once.
    set_authority(cx, false);
    assert!(!repo.land_options().authority_enabled);
    set_authority(cx, true);
    assert!(repo.land_options().authority_enabled);
}
