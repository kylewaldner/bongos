//! The on-completion conditions: the `trigger-conditions` hooks run by the state store on a
//! registry of the test's own (never the global one), the pending rows they write, and the
//! writer's firing of those rows through the book, over a real state store in a temporary
//! directory and the fake run engine of the trigger tests. Nothing sleeps.

use std::rc::Rc;
use std::sync::Arc;

use bongos_checks::{DONE_NAMESPACE, DoneRecord, OWED_NAMESPACE, put_done};
use bongos_project_repo::{StateApplyHooks, StateEvent, StateStore, StateWriter};
use bongos_project_repo_model::{DefinitionTree, RelPath, TaskStateRecord, TodoStateRecord};
use bongos_work_model::{Status, TodoState};
use gpui::TestAppContext;
use tempfile::TempDir;

use crate::trigger_conditions::{
    ConditionDecls, PENDING_PREFIX, TRIGGER_CONDITIONS_BEFORE_HOOK, TRIGGER_CONDITIONS_HOOK,
    register_hooks, register_hooks_on,
};
use crate::trigger_settle_tests::start_writer;
use crate::triggers::TRIGGERS_NAMESPACE;
use crate::triggers_tests::{RunEngine, TestTriggerHost, base, entry, file, utc_zone};
use crate::{
    FireOutcome, Firing, FiringResult, InFlightStarts, TriggerEvents, TriggerLimits, Triggers,
    TriggersParts, read_trigger,
};

const PROJECT: &str = "project-1";

fn task_toml(id: &str, work_kind: &str) -> String {
    format!(
        "schema = 1\nid = \"{id}\"\ngoal = \"{id}\"\nkind = \"other\"\nwork_kind = \"{work_kind}\"\n\
         created = 2026-01-01T10:00:00Z\n\n[[todos]]\nid = \"a\"\nname = \"a\"\n\n\
         [[todos]]\nid = \"b\"\nname = \"b\"\n"
    )
}

/// The top group `g1` with the features `a` and `b`.
fn tree() -> DefinitionTree {
    let files = [
        (
            "project.toml",
            format!("schema = 1\nid = \"{PROJECT}\"\ntitle = \"Invoicing\"\n"),
        ),
        (
            "task.toml",
            "schema = 1\nid = \"g1\"\ngoal = \"g1\"\nkind = \"other\"\ncreated = 2026-01-01T10:00:00Z\n"
                .to_string(),
        ),
        ("tasks/a/task.toml", task_toml("a", "feature")),
        ("tasks/b/task.toml", task_toml("b", "feature")),
    ];
    DefinitionTree::parse_files(
        files
            .into_iter()
            .map(|(path, text)| (RelPath::new(path).unwrap(), text.into_bytes())),
    )
    .unwrap()
}

fn record(todos: [TodoState; 2]) -> TaskStateRecord {
    TaskStateRecord {
        status: Status::Open,
        todos: ["a", "b"]
            .into_iter()
            .zip(todos)
            .map(|(id, state)| TodoStateRecord {
                id: Some(id.to_string()),
                state,
                started: None,
            })
            .collect(),
        ..TaskStateRecord::default()
    }
}

fn open() -> TaskStateRecord {
    record([TodoState::Done, TodoState::Open])
}

fn finished() -> TaskStateRecord {
    record([TodoState::Done, TodoState::Done])
}

fn text() -> String {
    file(&[
        entry(
            "done-a",
            "{ task_done = \"a\" }",
            "{ workflow = \"check\" }",
            "",
        ),
        entry(
            "features",
            "{ all_done = { work_kind = \"feature\" } }",
            "{ workflow = \"release\" }",
            "",
        ),
    ])
}

/// A project's store whose writer runs the conditions hooks, and its triggers.
struct Fixture {
    _root: TempDir,
    writer: Arc<StateWriter>,
    engine: Rc<RunEngine>,
    triggers: Triggers,
    decls: ConditionDecls,
}

impl Fixture {
    fn new(cx: &mut TestAppContext) -> Fixture {
        let root = TempDir::new().unwrap();
        let decls = ConditionDecls::new();
        let hooks = StateApplyHooks::new();
        register_hooks_on(&hooks, decls.clone());
        let location = crate::broker_tests::location(root.path(), PROJECT);
        let writer = Arc::new(StateStore::open_writer_with_hooks(&location, &hooks).unwrap());
        writer.set_definitions(Arc::new(tree()));
        let engine = Rc::new(RunEngine::default());
        let triggers = cx.update(|cx| {
            Triggers::new(TriggersParts {
                project: PROJECT.to_string(),
                writer: Arc::downgrade(&writer),
                engine: engine.clone(),
                host: Rc::new(TestTriggerHost::new(root.path().join("app"))),
                profile: None,
                clock: Rc::new(base),
                zone: utc_zone(),
                limits: TriggerLimits::default(),
                starts: InFlightStarts::default(),
                events: TriggerEvents::default(),
                foreground: cx.foreground_executor().clone(),
                background: cx.background_executor().clone(),
            })
        });
        Fixture {
            _root: root,
            writer,
            engine,
            triggers,
            decls,
        }
    }

    /// Declares the conditions of [`text`], as a verified commit's triggers file does.
    fn declare(&self) {
        self.triggers.set_conditions(self.decls.clone());
        self.triggers.set_text(&text());
    }

    fn set(&self, id: &str, state: TaskStateRecord) {
        self.writer.transact(|tx| tx.set_task(id, state)).unwrap();
    }

    fn stored(&self, name: &str) -> Option<bool> {
        read_trigger(&self.writer, name)
            .unwrap()
            .and_then(|record| record.condition)
    }

    fn pending(&self) -> Vec<String> {
        self.writer
            .read(|read| read.kv(TRIGGERS_NAMESPACE).scan(PENDING_PREFIX))
            .unwrap()
            .into_iter()
            .map(|(key, _)| key)
            .collect()
    }

    /// The workflows started, in order.
    fn started(&self) -> Vec<String> {
        self.engine
            .requests()
            .iter()
            .filter_map(|request| request.workflow.clone())
            .collect()
    }
}

// The hook, run by the store on a transaction whose before-image is true and after-image false
// while the stored value is false (a done record a kv-only transaction wrote turned it true, and
// the task is reopened before anyone re-evaluated), writes a pending fire in that transaction.
#[gpui::test]
fn a_true_before_image_fires_when_the_stored_value_is_false(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    fixture.declare();
    fixture.set("a", finished());
    assert_eq!(fixture.stored("done-a"), Some(true), "first evaluation");
    assert!(
        fixture.pending().is_empty(),
        "the first evaluation never fires"
    );
    fixture
        .writer
        .transact(|tx| {
            let mut record = crate::triggers::get_record(tx, "done-a")?.unwrap();
            record.condition = Some(false);
            crate::triggers::put_record(tx, "done-a", &record)
        })
        .unwrap();

    let mut events = fixture.writer.subscribe();
    let generation = fixture.writer.generation().unwrap();
    fixture.set("a", open());
    let Ok(StateEvent::Changed { namespaces, .. }) = events.try_recv() else {
        panic!("one transaction, one event");
    };
    assert!(events.try_recv().is_err());
    assert!(
        namespaces
            .iter()
            .any(|namespace| namespace == TRIGGERS_NAMESPACE)
    );
    assert_eq!(
        fixture.pending(),
        [crate::trigger_conditions::pending_key(
            "done-a",
            generation + 1
        )],
        "written in the reopening transaction"
    );
    assert_eq!(fixture.stored("done-a"), Some(false), "the after-image");
}

// A task finished and reopened within one event cycle still fires its `task_done` trigger, once;
// the pending row goes with the firing that started on it.
#[gpui::test]
fn a_task_finished_and_reopened_at_once_fires_once(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    fixture.declare();
    fixture.set("a", open());
    assert_eq!(fixture.stored("done-a"), Some(false));
    let _book = start_writer(&fixture.triggers, cx);
    assert!(fixture.started().is_empty());

    fixture.set("a", finished());
    fixture.set("a", open());
    cx.run_until_parked();
    assert_eq!(fixture.started(), ["check"], "fired once");
    assert!(fixture.pending().is_empty(), "consumed with the firing");
    assert_eq!(fixture.stored("done-a"), Some(false));
    let record = read_trigger(&fixture.writer, "done-a").unwrap().unwrap();
    assert!(matches!(
        record.last_result,
        Some(FiringResult::Started { .. })
    ));

    // It fires again only after it was stored false: finishing it again is a new edge.
    let run = record.last_run.unwrap();
    fixture
        .engine
        .set(&run, bongos_workflow::RunStatus::Succeeded);
    fixture.set("a", finished());
    cx.run_until_parked();
    assert_eq!(fixture.started(), ["check", "check"]);
    fixture.set("b", finished());
    cx.run_until_parked();
    assert_eq!(
        fixture.started(),
        ["check", "check", "release"],
        "every feature is done"
    );
}

// The first evaluation of a newly declared condition stores its value without firing, though it
// is true; a condition stored false and true now (it changed while nothing evaluated) fires once
// at the writer's start.
#[gpui::test]
fn a_new_condition_stores_its_value_and_a_missed_change_fires_at_start(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    fixture.set("a", finished());
    fixture.declare();
    assert!(fixture.triggers.evaluate_conditions().is_empty());
    assert_eq!(fixture.stored("done-a"), Some(true));
    assert_eq!(fixture.stored("features"), Some(false));
    let generation = fixture.writer.generation().unwrap();
    assert!(fixture.triggers.evaluate_conditions().is_empty());
    assert_eq!(
        fixture.writer.generation().unwrap(),
        generation,
        "nothing changed: nothing written"
    );

    // `b` finished while no writer evaluated the conditions (here: with none declared).
    fixture.decls.set(PROJECT, &[]);
    fixture.set("b", finished());
    fixture.decls.set(PROJECT, &fixture.triggers.decls());
    assert_eq!(fixture.stored("features"), Some(false));
    let _book = start_writer(&fixture.triggers, cx);
    assert_eq!(fixture.started(), ["release"]);
    assert_eq!(fixture.stored("features"), Some(true));
}

// A done record written in a transaction of kv rows only runs no hook; the writer's watch
// re-evaluates the conditions on the change of `checks.done`, and the held task's trigger fires.
#[gpui::test]
fn a_done_record_written_alone_fires_the_condition_it_completes(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    fixture.declare();
    fixture
        .writer
        .transact(|tx| {
            tx.kv(OWED_NAMESPACE)
                .put("a", toml::Value::Table(toml::Table::new()))?;
            tx.set_task("a", finished())
        })
        .unwrap();
    assert_eq!(
        fixture.stored("done-a"),
        Some(false),
        "held by its owed checks"
    );
    let _book = start_writer(&fixture.triggers, cx);
    assert!(fixture.started().is_empty());

    fixture
        .writer
        .transact(|tx| {
            put_done(
                tx,
                "a",
                &DoneRecord {
                    tree_key: "tree1".to_string(),
                    generation: 1,
                    at: "2026-01-01T10:00:00Z".to_string(),
                    evidence: Vec::new(),
                },
            )
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(fixture.started(), ["check"]);
    assert_eq!(fixture.stored("done-a"), Some(true));
    let done = fixture
        .writer
        .read(|read| read.kv(DONE_NAMESPACE).get("a"))
        .unwrap();
    assert!(done.is_some(), "the done record stays");
}

// A pending row stays until a firing that started consumes it: a firing handed back (its writer
// died before the start) leaves the row, and the next writer fires the condition again, once.
#[gpui::test]
fn a_handed_back_condition_fires_again_from_its_pending_row(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    fixture.declare();
    fixture.set("a", open());
    fixture.set("a", finished());
    let [key] = fixture.pending().try_into().unwrap();
    let outcome = cx.update(|cx| {
        let generation = key.rsplit('/').next().unwrap().to_string();
        let outcome = fixture.triggers.fire_with(
            "done-a",
            Firing::Event {
                key: format!("condition {generation}"),
            },
            crate::triggers::FireWith {
                pending: Some(key.clone()),
                ..Default::default()
            },
            cx,
        );
        // The writer dies before the start runs.
        drop(fixture.triggers.starts().take_all());
        outcome
    });
    assert!(matches!(outcome, FireOutcome::Claimed { .. }));
    cx.run_until_parked();
    assert_eq!(
        fixture.pending(),
        std::slice::from_ref(&key),
        "the row stays with the claim"
    );

    let settled = cx.update(|cx| fixture.triggers.settle_markers(cx));
    assert_eq!(settled.handed_back, ["done-a"]);
    assert_eq!(
        fixture.pending(),
        [key],
        "a handed-back firing leaves its row"
    );
    assert!(fixture.started().is_empty());
    let _book = start_writer(&fixture.triggers, cx);
    assert_eq!(fixture.started(), ["check"], "fires again, once");
    assert!(fixture.pending().is_empty());
    cx.update(|cx| fixture.triggers.fire_pending(cx));
    cx.run_until_parked();
    assert_eq!(fixture.started(), ["check"]);
}

/// The names of the conditions `decls` keeps for the test's project, in order.
fn declared_names(decls: &ConditionDecls) -> Vec<String> {
    decls
        .get(PROJECT)
        .iter()
        .map(|decl| decl.name.clone())
        .collect()
}

fn declare_in(decls: &ConditionDecls) {
    let parsed = bongos_pools_model::parse_triggers(&text()).unwrap();
    decls.set(PROJECT, &parsed.decls);
}

#[gpui::test]
fn a_fresh_context_registers_the_hooks_over_its_own_declarations(cx: &mut TestAppContext) {
    cx.update(|cx| {
        assert!(declared_names(&ConditionDecls::of(cx)).is_empty());
        register_hooks(cx);
        // Registering again keeps the hooks and the declarations they read.
        register_hooks(cx);
        let hooks = bongos_project_repo::project_hooks(cx).expect("the hooks are installed");
        assert!(
            hooks
                .state_apply_hooks
                .get(TRIGGER_CONDITIONS_BEFORE_HOOK)
                .is_some()
        );
        assert!(
            hooks
                .state_apply_hooks
                .get(TRIGGER_CONDITIONS_HOOK)
                .is_some()
        );
        // The declarations the writers' triggers get are the ones of the context.
        declare_in(&ConditionDecls::of(cx));
        assert_eq!(
            declared_names(&ConditionDecls::of(cx)),
            ["done-a", "features"]
        );
        assert_eq!(
            declared_names(&ConditionDecls::install(cx)),
            ["done-a", "features"]
        );
    });
}

#[gpui::test]
fn two_contexts_do_not_see_each_others_declarations(
    first: &mut TestAppContext,
    second: &mut TestAppContext,
) {
    first.update(register_hooks);
    second.update(register_hooks);
    first.update(|cx| declare_in(&ConditionDecls::of(cx)));
    assert_eq!(
        first.update(|cx| declared_names(&ConditionDecls::of(cx))),
        ["done-a", "features"]
    );
    assert!(second.update(|cx| declared_names(&ConditionDecls::of(cx)).is_empty()));
    second.update(|cx| ConditionDecls::of(cx).set(PROJECT, &[]));
    assert_eq!(
        first.update(|cx| declared_names(&ConditionDecls::of(cx))),
        ["done-a", "features"]
    );
}
