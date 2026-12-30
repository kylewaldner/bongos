//! Tests of gates that are not asked: a `[[gates]]` rule of the project's verified definitions
//! that matches a node's gate closes it in the same write it opens, by `project policy`, and the
//! run goes on; anything else asks as before. Runs use the scripted runner and logs in temporary
//! directories; the rules come from a source the test sets, or from a project state store whose
//! verified definitions the test sets.

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use bongos_project_repo::{Git, Location, ProjectRepo, StateApplyHooks, StateHandle, StateStore};
use bongos_project_repo_model::DefinitionTree;
use bongos_work_model::ProjectFile;
use bongos_workflow_model::record::parse_log;
use bongos_workflow_model::{Event, Limits, NodeKey, RunState, parse, replay};
use tempfile::TempDir;

use crate::gate_policy::{
    BY_POLICY, FixedGateRules, GateClose, GateFacts, GateRule, GateRuleSource, GateRules,
    UNATTENDED_REASON, VerifiedGateRules, closing_rule, describe,
};
use crate::lifecycle::BY_PERSON;
use crate::project_sources::RunProjects;
use crate::runtime::fake::FakeRunner;
use crate::runtime::{EVENTS_FILE, RunBinding, RunSetup, RunSpec, Runtime, Settlement};
use crate::worktrees::{RunWorktree, TaskCheckout};

/// `first` waits at a gate before it starts, `second` at one after it ends.
const GATED: &str = r#"
schema = 1
name = "gated"
start = "first"

[nodes.first]
kind = "agent"
prompt = "work.md"
gate = { when = "before", question = "Start first?" }
output = { summary = { type = "text" } }
routes = [{ to = "second" }]

[nodes.second]
kind = "agent"
prompt = "work.md"
gate = { when = "after", question = "Is second good?" }
output = { summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

/// One node and no gate.
const PLAIN: &str = r#"
schema = 1
name = "plain"
start = "work"

[nodes.work]
kind = "agent"
prompt = "work.md"
output = { summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

pub(crate) const RUN: &str = "01890a5d-ac96-774b-bcce-b30200000001";
const HASH: &str = "hash-of-the-attempt";

fn spec(root: &Path, text: &str) -> RunSpec {
    RunSpec {
        id: RUN.to_string(),
        definition: parse(text).unwrap(),
        attempt_dir: root.join("attempt"),
        loop_bound: 5,
    }
}

fn facts(workflow: &str) -> GateFacts {
    GateFacts {
        workflow: workflow.to_string(),
        layer: "project".to_string(),
        definition_hash: HASH.to_string(),
        repository: Some("app".to_string()),
    }
}

fn rule(node: &str) -> GateRule {
    GateRule {
        workflow: "gated".to_string(),
        layer: "project".to_string(),
        hash: HASH.to_string(),
        node: node.to_string(),
        repository: None,
        ask: false,
    }
}

fn binding(root: &Path, gate: Option<GateFacts>) -> RunBinding {
    RunBinding {
        workflow: "gated".to_string(),
        task_id: "task-1".to_string(),
        task_dir: root.to_path_buf(),
        run_dir: root.to_path_buf(),
        attempt_dir: root.join("attempt"),
        worktree: RunWorktree {
            git_dir: root.join(".git"),
            run_dir: root.to_path_buf(),
            path: root.join("run"),
            branch: "run".to_string(),
        },
        checkout: TaskCheckout {
            slug: "task".to_string(),
            worktree: Some(root.to_path_buf()),
            branch: Some("task".to_string()),
        },
        inputs: Vec::new(),
        setup: RunSetup {
            gate,
            ..RunSetup::default()
        },
    }
}

/// A runtime reading its rules from `source`, with run [`RUN`] of `text` added and bound with
/// `gate`. Tries finish at the next poll unless `by_hand`.
fn runtime_with(
    root: &Path,
    text: &str,
    source: Box<dyn GateRuleSource>,
    gate: Option<GateFacts>,
    by_hand: bool,
) -> Runtime<FakeRunner> {
    let mut runner = FakeRunner::new();
    runner.auto_finish = !by_hand;
    let mut runtime = Runtime::new(Limits::default(), runner);
    runtime.set_gate_rules(source);
    runtime.add(spec(root, text)).unwrap();
    runtime.bind(RUN, binding(root, gate));
    runtime
}

fn fixed(rules: GateRules) -> Box<dyn GateRuleSource> {
    Box::new(FixedGateRules::new(rules))
}

/// Runs `GATED` with the rules `rules` until nothing changes.
fn run_gated(root: &Path, rules: GateRules) -> Runtime<FakeRunner> {
    let mut runtime = runtime_with(root, GATED, fixed(rules), Some(facts("gated")), false);
    drive(&mut runtime);
    runtime
}

/// Ticks enough times for every try a tick starts to finish at the next one: a tick polls the
/// finishes first, then starts what follows.
fn drive(runtime: &mut Runtime<FakeRunner>) {
    for _ in 0..4 {
        runtime.tick();
    }
}

fn policy_closes(runtime: &Runtime<FakeRunner>) -> Vec<(String, Option<String>)> {
    runtime
        .events(RUN)
        .unwrap()
        .iter()
        .filter_map(|event| match event {
            Event::GateClosed {
                key, by, comment, ..
            } if by == BY_POLICY => Some((key.node.clone(), comment.clone())),
            _ => None,
        })
        .collect()
}

fn started(runtime: &Runtime<FakeRunner>) -> Vec<String> {
    runtime
        .runner()
        .started
        .iter()
        .map(|(_, key)| key.node.clone())
        .collect()
}

fn open_nodes(state: &RunState) -> Vec<String> {
    state
        .open_gates
        .keys()
        .map(|key| key.node.clone())
        .collect()
}

fn ended(state: &RunState) -> bool {
    state.ended.is_some()
}

fn log_events(root: &Path) -> Vec<Event> {
    parse_log(fs::read(root.join("attempt").join(EVENTS_FILE)).unwrap())
        .unwrap()
        .events
}

#[test]
fn a_matching_rule_closes_the_gate_by_project_policy_and_the_run_goes_on() {
    let temp = TempDir::new().unwrap();
    let runtime = run_gated(temp.path(), GateRules::Read(vec![rule("first")]));

    assert_eq!(
        policy_closes(&runtime),
        [("first".to_string(), Some(describe(&rule("first"))))]
    );
    assert!(describe(&rule("first")).contains("node = first"));
    // The run went on past the gate; `second`'s gate has no rule and asks.
    assert_eq!(started(&runtime), ["first", "second"]);
    let state = runtime.state(RUN).unwrap();
    assert_eq!(open_nodes(&state), ["second"]);
    assert!(!ended(&state));
}

#[test]
fn a_before_and_an_after_gate_both_close_by_policy_and_the_run_ends() {
    let temp = TempDir::new().unwrap();
    let runtime = run_gated(
        temp.path(),
        GateRules::Read(vec![rule("first"), rule("second")]),
    );
    let closed: Vec<String> = policy_closes(&runtime)
        .into_iter()
        .map(|(node, _)| node)
        .collect();
    assert_eq!(closed, ["first", "second"]);
    // The before gate opened ahead of `first`'s start, the after gate after `second` finished.
    let events = runtime.events(RUN).unwrap();
    let position = |wanted: &dyn Fn(&Event) -> bool| events.iter().position(wanted).unwrap();
    let first_gate =
        position(&|event| matches!(event, Event::GateOpened { key, .. } if key.node == "first"));
    let first_start =
        position(&|event| matches!(event, Event::NodeStarted { key, .. } if key.node == "first"));
    let second_finish =
        position(&|event| matches!(event, Event::NodeFinished { key, .. } if key.node == "second"));
    let second_gate =
        position(&|event| matches!(event, Event::GateOpened { key, .. } if key.node == "second"));
    assert!(first_gate < first_start);
    assert!(second_finish < second_gate);
    let state = runtime.state(RUN).unwrap();
    assert!(state.open_gates.is_empty());
    assert!(ended(&state));
    // The rule in the comment is no revision: each node ran once and its prompt is its own.
    assert_eq!(started(&runtime), ["first", "second"]);
    for node in ["first", "second"] {
        assert_eq!(
            crate::lifecycle::prompt_with_revision(&state, &NodeKey::new(node, 1), "base"),
            "base"
        );
    }
}

#[test]
fn with_no_gate_rules_the_gate_asks() {
    let temp = TempDir::new().unwrap();
    let runtime = run_gated(temp.path(), GateRules::Read(Vec::new()));
    assert!(policy_closes(&runtime).is_empty());
    assert!(started(&runtime).is_empty());
    assert_eq!(open_nodes(&runtime.state(RUN).unwrap()), ["first"]);
}

#[test]
fn a_rule_for_another_workflow_node_layer_or_repository_asks() {
    let mut other_workflow = rule("first");
    other_workflow.workflow = "other".to_string();
    let other_node = rule("second");
    let mut other_layer = rule("first");
    other_layer.layer = "profile".to_string();
    let mut other_repository = rule("first");
    other_repository.repository = Some("docs".to_string());
    for rule in [other_workflow, other_node, other_layer, other_repository] {
        let temp = TempDir::new().unwrap();
        let runtime = run_gated(temp.path(), GateRules::Read(vec![rule.clone()]));
        assert!(policy_closes(&runtime).is_empty(), "{rule:?}");
        assert_eq!(
            open_nodes(&runtime.state(RUN).unwrap()),
            ["first"],
            "{rule:?}"
        );
        assert!(started(&runtime).is_empty(), "{rule:?}");
    }
    // The task's own repository matches.
    let mut same_repository = rule("first");
    same_repository.repository = Some("app".to_string());
    let temp = TempDir::new().unwrap();
    let runtime = run_gated(temp.path(), GateRules::Read(vec![same_repository]));
    assert_eq!(policy_closes(&runtime).len(), 1);
}

#[test]
fn a_rule_whose_hash_differs_from_the_runs_asks() {
    let mut stale = rule("first");
    stale.hash = "hash-of-an-older-definition".to_string();
    let temp = TempDir::new().unwrap();
    let runtime = run_gated(temp.path(), GateRules::Read(vec![stale]));
    assert!(policy_closes(&runtime).is_empty());
    assert_eq!(open_nodes(&runtime.state(RUN).unwrap()), ["first"]);
    // A rule that says to ask never closes a gate either.
    let mut asking = rule("first");
    asking.ask = true;
    assert_eq!(
        closing_rule(
            &GateRules::Read(vec![asking]),
            &facts("gated"),
            "first",
            None
        ),
        None
    );
}

#[test]
fn a_failed_read_of_the_definitions_asks_and_never_passes() {
    let temp = TempDir::new().unwrap();
    let runtime = run_gated(
        temp.path(),
        GateRules::Unread("the definitions do not parse".to_string()),
    );
    assert!(policy_closes(&runtime).is_empty());
    assert_eq!(open_nodes(&runtime.state(RUN).unwrap()), ["first"]);
    assert!(started(&runtime).is_empty());

    // A run whose record was not read has nothing to match: it asks too.
    let temp = TempDir::new().unwrap();
    let mut runtime = runtime_with(
        temp.path(),
        GATED,
        fixed(GateRules::Read(vec![rule("first")])),
        None,
        false,
    );
    runtime.tick();
    assert!(policy_closes(&runtime).is_empty());
    assert_eq!(open_nodes(&runtime.state(RUN).unwrap()), ["first"]);
}

#[test]
fn with_the_setting_off_a_matching_rule_still_asks() {
    let temp = TempDir::new().unwrap();
    let runtime = run_gated(temp.path(), GateRules::Off);
    assert!(policy_closes(&runtime).is_empty());
    assert_eq!(open_nodes(&runtime.state(RUN).unwrap()), ["first"]);
    assert_eq!(
        closing_rule(&GateRules::Off, &facts("gated"), "first", None),
        None
    );
}

#[test]
fn a_rule_withdrawn_while_the_run_is_live_asks_at_the_next_gate() {
    let temp = TempDir::new().unwrap();
    let source = FixedGateRules::new(GateRules::Read(vec![rule("first"), rule("second")]));
    let mut runtime = runtime_with(
        temp.path(),
        GATED,
        Box::new(source.clone()),
        Some(facts("gated")),
        true,
    );
    runtime.tick();
    assert_eq!(started(&runtime), ["first"]);
    // The rule for `second` is withdrawn while `first` runs.
    source.set(GateRules::Read(vec![rule("first")]));
    runtime.runner_mut().release_all();
    runtime.tick();
    runtime.runner_mut().release_all();
    runtime.tick();
    assert_eq!(started(&runtime), ["first", "second"]);
    let closed: Vec<String> = policy_closes(&runtime)
        .into_iter()
        .map(|(node, _)| node)
        .collect();
    assert_eq!(closed, ["first"]);
    assert_eq!(open_nodes(&runtime.state(RUN).unwrap()), ["second"]);
}

#[test]
fn replay_of_the_log_gives_the_same_state() {
    let temp = TempDir::new().unwrap();
    let runtime = run_gated(
        temp.path(),
        GateRules::Read(vec![rule("first"), rule("second")]),
    );
    let state = runtime.state(RUN).unwrap();
    let from_log = replay(&log_events(temp.path()));
    assert_eq!(from_log, state);
    let closed: Vec<(String, String)> = from_log
        .closed_gates
        .iter()
        .map(|gate| (gate.key.node.clone(), gate.by.clone()))
        .collect();
    assert_eq!(
        closed,
        [
            ("first".to_string(), BY_POLICY.to_string()),
            ("second".to_string(), BY_POLICY.to_string())
        ]
    );
}

#[test]
fn a_log_ending_after_the_gate_opened_alone_replays_as_an_open_gate_that_asks() {
    let temp = TempDir::new().unwrap();
    let rules = GateRules::Read(vec![rule("first")]);
    {
        let mut runtime = runtime_with(
            temp.path(),
            GATED,
            fixed(rules.clone()),
            Some(facts("gated")),
            true,
        );
        runtime.tick();
        assert_eq!(policy_closes(&runtime).len(), 1);
        runtime.quit();
    }
    // Cut the log inside the close, as a write torn by a crash would leave it.
    let path = temp.path().join("attempt").join(EVENTS_FILE);
    let text = fs::read_to_string(&path).unwrap();
    let close = text
        .rfind("GateClosed")
        .expect("the log holds the policy close");
    let line_start = text[..close].rfind('\n').map_or(0, |at| at + 1);
    let line_len = text[line_start..].find('\n').unwrap();
    fs::write(&path, &text[..line_start + line_len / 2]).unwrap();
    let events = log_events(temp.path());
    assert!(matches!(events.last(), Some(Event::GateOpened { .. })));

    let mut relaunched = Runtime::new(Limits::default(), FakeRunner::new());
    relaunched.set_gate_rules(fixed(rules));
    relaunched.load(spec(temp.path(), GATED)).unwrap();
    relaunched.bind(RUN, binding(temp.path(), Some(facts("gated"))));
    relaunched.tick();
    relaunched.tick();
    assert!(policy_closes(&relaunched).is_empty());
    assert_eq!(open_nodes(&relaunched.state(RUN).unwrap()), ["first"]);
    assert!(started(&relaunched).is_empty());
    // A person still closes it.
    relaunched
        .close_gate(RUN, NodeKey::new("first", 1), BY_PERSON, None, None)
        .unwrap();
}

#[test]
fn a_person_only_start_gate_asks() {
    let temp = TempDir::new().unwrap();
    let post = crate::start_gate_tests::FakePost::asking("Post this?");
    let builtins = crate::builtin_nodes::BuiltinNodes::default();
    builtins.insert("post", post.clone());
    let mut runtime = Runtime::new(Limits::default(), FakeRunner::new());
    runtime.set_builtins(builtins);
    let mut rule = rule("post");
    rule.workflow = "posted".to_string();
    runtime.set_gate_rules(fixed(GateRules::Read(vec![rule])));
    runtime
        .add(RunSpec {
            id: RUN.to_string(),
            definition: parse(crate::start_gate_tests::POSTED).unwrap(),
            attempt_dir: temp.path().join("attempt"),
            loop_bound: 5,
        })
        .unwrap();
    runtime.bind(RUN, binding(temp.path(), Some(facts("posted"))));
    runtime.tick();
    runtime.tick();
    assert!(policy_closes(&runtime).is_empty());
    let state = runtime.state(RUN).unwrap();
    assert!(state.person_only_gates.contains(&NodeKey::new("post", 1)));
    assert_eq!(post.starts(), 0);
}

#[test]
fn an_engine_gate_asks() {
    let temp = TempDir::new().unwrap();
    let mut rule = rule("land");
    rule.workflow = "plain".to_string();
    let mut runtime = runtime_with(
        temp.path(),
        PLAIN,
        fixed(GateRules::Read(vec![rule])),
        Some(facts("plain")),
        false,
    );
    runtime.hold_success(true);
    runtime.tick();
    runtime.tick();
    assert_eq!(runtime.take_settling(), [RUN.to_string()]);
    let key = NodeKey::new("land", 1);
    runtime
        .settle(
            RUN,
            Settlement::Wait {
                key: key.clone(),
                question: "Land it?".to_string(),
            },
        )
        .unwrap();
    runtime.tick();
    assert!(policy_closes(&runtime).is_empty());
    assert!(runtime.state(RUN).unwrap().open_gates.contains_key(&key));
}

/// A project whose state store holds `project` as its verified definitions, for run [`RUN`].
pub(crate) fn verified_project(
    root: &Path,
    project: &str,
) -> (RunProjects, Arc<bongos_project_repo::StateWriter>) {
    let folder = root.join("project");
    let location = Location {
        id: "project-1".to_string(),
        folder: folder.clone(),
        repository: folder.join("repository"),
        working_copies: folder.join("working-copies"),
        state: folder.join("state"),
        files: folder.join("files"),
        remote: None,
        converted_from: None,
    };
    fs::create_dir_all(&location.state).unwrap();
    fs::create_dir_all(&location.files).unwrap();
    let writer =
        Arc::new(StateStore::open_writer_with_hooks(&location, &StateApplyHooks::new()).unwrap());
    set_verified(&writer, project);
    let repo = ProjectRepo::new(location, Git::at("git".into()))
        .with_state(StateHandle::Writer(writer.clone()));
    let projects = RunProjects::default();
    projects.lock().unwrap().insert(RUN.to_string(), repo);
    (projects, writer)
}

pub(crate) fn set_verified(writer: &bongos_project_repo::StateWriter, project: &str) {
    let project: ProjectFile = toml::from_str(project).unwrap();
    writer.set_definitions(Arc::new(DefinitionTree {
        project: Some(project),
        top: None,
    }));
}

const PROJECT: &str = "schema = 1\ntitle = \"P\"\nrepositories = [\"app\"]\n";

fn project_with_rule(node: &str) -> String {
    format!(
        "{PROJECT}\n[[gates]]\nworkflow = \"gated\"\nlayer = \"project\"\nhash = \"{HASH}\"\nnode = \"{node}\"\n"
    )
}

#[test]
fn the_rules_are_read_from_the_verified_definitions_only_while_the_setting_is_on() {
    let temp = TempDir::new().unwrap();
    let (projects, writer) = verified_project(temp.path(), &project_with_rule("first"));
    let source = VerifiedGateRules::new(projects);
    let enabled = source.enabled();

    // Off (the default): a matching rule still asks.
    assert_eq!(source.rules(RUN), GateRules::Off);
    enabled.store(true, Ordering::SeqCst);
    assert_eq!(source.rules(RUN), GateRules::Read(vec![rule("first")]));
    // Withdrawn from the verified definitions: read at once.
    set_verified(&writer, PROJECT);
    assert_eq!(source.rules(RUN), GateRules::Read(Vec::new()));
    // A run whose project is not known cannot be read: it asks.
    assert!(matches!(source.rules("another-run"), GateRules::Unread(_)));
}

#[test]
fn with_the_setting_off_a_rule_in_the_verified_definitions_asks_and_on_it_closes() {
    for on in [false, true] {
        let temp = TempDir::new().unwrap();
        let (projects, _writer) = verified_project(temp.path(), &project_with_rule("first"));
        let source = VerifiedGateRules::new(projects);
        source.enabled().store(on, Ordering::SeqCst);
        let mut runtime = runtime_with(
            temp.path(),
            GATED,
            Box::new(source),
            Some(facts("gated")),
            true,
        );
        runtime.tick();
        assert_eq!(policy_closes(&runtime).len(), usize::from(on), "on: {on}");
        let open = open_nodes(&runtime.state(RUN).unwrap());
        if on {
            assert!(open.is_empty(), "{open:?}");
            assert_eq!(started(&runtime), ["first"]);
        } else {
            assert_eq!(open, ["first"]);
            assert!(started(&runtime).is_empty());
        }
    }
}

/// A shared state on a remote that holds nothing and takes no write: the gate decision never
/// reads or writes it.
struct EmptyRemote;

impl bongos_project_repo::SharedState for EmptyRemote {
    fn read_fresh(
        &self,
        _keys: &[bongos_project_repo_model::authority::RecordKey],
    ) -> gpui::Task<anyhow::Result<bongos_project_repo::Fresh>> {
        gpui::Task::ready(Ok(bongos_project_repo::Fresh::default()))
    }

    fn swap(
        &self,
        _writes: Vec<bongos_project_repo::RecordWrite>,
    ) -> gpui::Task<Result<bongos_project_repo::Swapped, bongos_project_repo::StateError>> {
        gpui::Task::ready(Err(bongos_project_repo::StateError::Contention {
            attempts: 1,
        }))
    }

    fn append(
        &self,
        _append: bongos_project_repo::LedgerAppend,
    ) -> gpui::Task<Result<(), bongos_project_repo::StateError>> {
        gpui::Task::ready(Err(bongos_project_repo::StateError::Contention {
            attempts: 1,
        }))
    }
}

/// A remote authority: the shared writes go to [`EmptyRemote`], the rest is the local system's.
struct RemoteAuthority {
    local: bongos_project_repo::LocalAuthority,
}

impl bongos_project_repo::AuthoritySystem for RemoteAuthority {
    fn engine_id(&self) -> &bongos_project_repo_model::authority::EngineId {
        self.local.engine_id()
    }

    fn record(&self) -> &bongos_project_repo_model::authority::AuthorityRecord {
        self.local.record()
    }

    fn sentence(&self) -> String {
        "kept on a remote".to_string()
    }

    fn shared(&self) -> bongos_project_repo::SharedWrites {
        bongos_project_repo::SharedWrites::Remote(Arc::new(EmptyRemote))
    }

    fn landing(&self) -> bongos_project_repo::LandingRoute {
        self.local.landing()
    }

    fn locks(&self) -> Option<Arc<dyn bongos_project_repo::SharedLocks>> {
        None
    }

    fn provenance(&self, namespace: &str) -> bongos_project_repo_model::authority::Provenance {
        self.local.provenance(namespace)
    }

    fn approvals_here(&self) -> bool {
        false
    }

    fn readiness(
        &self,
        env: &bongos_project_repo::EngineEnvironment,
    ) -> gpui::Task<Vec<bongos_project_repo::Missing>> {
        self.local.readiness(env)
    }

    fn refresh(&self) -> gpui::Task<anyhow::Result<bongos_project_repo::RefreshReport>> {
        self.local.refresh()
    }

    fn handoff(&self) -> Arc<dyn bongos_project_repo::HandoffSide> {
        self.local.handoff()
    }
}

#[test]
fn under_a_remote_authority_a_matching_rule_closes_the_gate_and_another_asks() {
    for (node, closes) in [("first", true), ("second-of-another", false)] {
        let temp = TempDir::new().unwrap();
        let (projects, _writer) = verified_project(temp.path(), &project_with_rule(node));
        let repo = projects.lock().unwrap().get(RUN).cloned().unwrap();
        repo.use_authority(Arc::new(RemoteAuthority {
            local: bongos_project_repo::LocalAuthority::new(
                bongos_project_repo_model::authority::EngineId::new("laptop").unwrap(),
                Default::default(),
            ),
        }));
        assert!(matches!(
            repo.opened_authority().unwrap().shared(),
            bongos_project_repo::SharedWrites::Remote(_)
        ));
        let source = VerifiedGateRules::new(projects);
        source.enabled().store(true, Ordering::SeqCst);
        let mut runtime = runtime_with(
            temp.path(),
            GATED,
            Box::new(source),
            Some(facts("gated")),
            true,
        );
        runtime.tick();
        let open = open_nodes(&runtime.state(RUN).unwrap());
        if closes {
            assert_eq!(policy_closes(&runtime).len(), 1, "{node}");
            assert!(open.is_empty(), "{open:?}");
            assert_eq!(started(&runtime), ["first"]);
        } else {
            assert!(policy_closes(&runtime).is_empty(), "{node}");
            assert_eq!(open, ["first"]);
            assert!(started(&runtime).is_empty());
        }
    }
}

const COMMIT: &str = "0123456789abcdef0123";

fn line() -> String {
    bongos_project_repo_model::hosted_approvals::unattended_line(COMMIT)
}

fn recorded(runtime: &Runtime<FakeRunner>) -> Vec<bongos_workflow_model::record::RecordedDecision> {
    runtime.state(RUN).unwrap().decisions
}

/// Runs `GATED` with `rules` and unattended approvals on at [`COMMIT`], tries finishing at once.
fn run_unattended(root: &Path, rules: GateRules) -> Runtime<FakeRunner> {
    let source = FixedGateRules::new(rules);
    source.set_unattended(Some(COMMIT));
    let mut runtime = runtime_with(root, GATED, Box::new(source), Some(facts("gated")), false);
    drive(&mut runtime);
    runtime
}

#[test]
fn unattended_approvals_close_a_gate_with_the_line_and_record_one_pending_decision() {
    let temp = TempDir::new().unwrap();
    let source = FixedGateRules::new(GateRules::Read(Vec::new()));
    source.set_unattended(Some(COMMIT));
    let mut runtime = runtime_with(
        temp.path(),
        GATED,
        Box::new(source),
        Some(facts("gated")),
        true,
    );
    runtime.tick();
    assert_eq!(
        policy_closes(&runtime),
        [("first".to_string(), Some(line()))]
    );
    assert_eq!(started(&runtime), ["first"]);
    let decisions = recorded(&runtime);
    assert_eq!(decisions.len(), 1);
    assert_eq!(decisions[0].key, NodeKey::new("first", 1));
    let decision = &decisions[0].decision;
    assert_eq!(decision.question, "Start first?");
    assert_eq!(decision.options, ["approve", "cancel"]);
    assert_eq!(decision.default, "approve");
    assert_eq!(decision.why, UNATTENDED_REASON);
    // The open, the close and the decision are one write: the log replays to the same state.
    assert_eq!(
        replay(&log_events(temp.path())),
        runtime.state(RUN).unwrap()
    );
}

#[test]
fn a_matching_rule_wins_over_unattended_approvals() {
    let temp = TempDir::new().unwrap();
    let runtime = run_unattended(temp.path(), GateRules::Read(vec![rule("first")]));
    let closes = policy_closes(&runtime);
    assert_eq!(
        closes[0],
        ("first".to_string(), Some(describe(&rule("first"))))
    );
    // `second` has no rule: the unattended line closes it, and only it records a decision.
    assert_eq!(closes[1], ("second".to_string(), Some(line())));
    assert_eq!(recorded(&runtime).len(), 1);
    assert_eq!(recorded(&runtime)[0].key, NodeKey::new("second", 1));
}

#[test]
fn an_ask_rule_still_asks_with_unattended_approvals_on() {
    let mut asking = rule("first");
    asking.ask = true;
    let temp = TempDir::new().unwrap();
    let runtime = run_unattended(temp.path(), GateRules::Read(vec![asking.clone()]));
    assert!(policy_closes(&runtime).is_empty());
    assert_eq!(open_nodes(&runtime.state(RUN).unwrap()), ["first"]);
    assert!(recorded(&runtime).is_empty());
    assert_eq!(
        closing_rule(
            &GateRules::Read(vec![asking]),
            &facts("gated"),
            "first",
            Some(COMMIT)
        ),
        None
    );
}

#[test]
fn unreadable_or_off_rules_still_ask_with_unattended_approvals_on() {
    for rules in [GateRules::Off, GateRules::Unread("broken".to_string())] {
        let temp = TempDir::new().unwrap();
        let runtime = run_unattended(temp.path(), rules);
        assert!(policy_closes(&runtime).is_empty());
        assert_eq!(open_nodes(&runtime.state(RUN).unwrap()), ["first"]);
        assert!(recorded(&runtime).is_empty());
    }
}

#[test]
fn with_unattended_approvals_never_set_every_gate_behaves_as_before() {
    let temp = TempDir::new().unwrap();
    let runtime = run_gated(temp.path(), GateRules::Read(vec![rule("first")]));
    assert_eq!(
        policy_closes(&runtime),
        [("first".to_string(), Some(describe(&rule("first"))))]
    );
    assert_eq!(open_nodes(&runtime.state(RUN).unwrap()), ["second"]);
    assert!(recorded(&runtime).is_empty());
    assert_eq!(
        closing_rule(&GateRules::Read(Vec::new()), &facts("gated"), "first", None),
        None
    );
    assert_eq!(
        closing_rule(
            &GateRules::Read(Vec::new()),
            &facts("gated"),
            "first",
            Some(COMMIT)
        ),
        Some(GateClose {
            comment: line(),
            unattended: true
        })
    );
}

#[test]
fn a_run_of_a_project_not_switched_on_asks_while_another_project_closes() {
    for (switched, closes) in [("project-1", true), ("project-2", false)] {
        let temp = TempDir::new().unwrap();
        let (projects, _writer) = verified_project(temp.path(), PROJECT);
        let source = VerifiedGateRules::new(projects);
        source.enabled().store(true, Ordering::SeqCst);
        source
            .unattended_projects()
            .lock()
            .unwrap()
            .insert(switched.to_string(), COMMIT.to_string());
        assert_eq!(source.unattended("another-run"), None);
        let mut runtime = runtime_with(
            temp.path(),
            GATED,
            Box::new(source),
            Some(facts("gated")),
            true,
        );
        runtime.tick();
        assert_eq!(
            policy_closes(&runtime).len(),
            usize::from(closes),
            "{switched}"
        );
        assert_eq!(recorded(&runtime).len(), usize::from(closes), "{switched}");
        let open = open_nodes(&runtime.state(RUN).unwrap());
        assert_eq!(open.is_empty(), closes, "{switched}");
    }
}

#[test]
fn a_log_cut_after_the_open_of_an_unattended_close_replays_as_an_open_gate_that_asks() {
    let temp = TempDir::new().unwrap();
    let source = FixedGateRules::new(GateRules::Read(Vec::new()));
    source.set_unattended(Some(COMMIT));
    {
        let mut runtime = runtime_with(
            temp.path(),
            GATED,
            Box::new(source.clone()),
            Some(facts("gated")),
            true,
        );
        runtime.tick();
        assert_eq!(policy_closes(&runtime).len(), 1);
        runtime.quit();
    }
    // Cut the log inside the close, as a write torn by a crash would leave it.
    let path = temp.path().join("attempt").join(EVENTS_FILE);
    let text = fs::read_to_string(&path).unwrap();
    let close = text.rfind("GateClosed").unwrap();
    let line_start = text[..close].rfind('\n').map_or(0, |at| at + 1);
    let line_len = text[line_start..].find('\n').unwrap();
    fs::write(&path, &text[..line_start + line_len / 2]).unwrap();
    assert!(matches!(
        log_events(temp.path()).last(),
        Some(Event::GateOpened { .. })
    ));

    let mut relaunched = Runtime::new(Limits::default(), FakeRunner::new());
    relaunched.set_gate_rules(Box::new(source));
    relaunched.load(spec(temp.path(), GATED)).unwrap();
    relaunched.bind(RUN, binding(temp.path(), Some(facts("gated"))));
    relaunched.tick();
    relaunched.tick();
    assert!(policy_closes(&relaunched).is_empty());
    assert!(recorded(&relaunched).is_empty());
    assert_eq!(open_nodes(&relaunched.state(RUN).unwrap()), ["first"]);
}

#[test]
fn a_setting_changed_between_gates_applies_at_the_next_gate() {
    let temp = TempDir::new().unwrap();
    let source = FixedGateRules::new(GateRules::Read(Vec::new()));
    let mut runtime = runtime_with(
        temp.path(),
        GATED,
        Box::new(source.clone()),
        Some(facts("gated")),
        true,
    );
    runtime.tick();
    // The first gate asked; a person closes it, and the setting goes on while `first` runs.
    assert_eq!(open_nodes(&runtime.state(RUN).unwrap()), ["first"]);
    source.set_unattended(Some(COMMIT));
    runtime
        .close_gate(RUN, NodeKey::new("first", 1), BY_PERSON, None, None)
        .unwrap();
    runtime.tick();
    runtime.runner_mut().release_all();
    runtime.tick();
    runtime.runner_mut().release_all();
    runtime.tick();
    assert_eq!(started(&runtime), ["first", "second"]);
    let closes = policy_closes(&runtime);
    assert_eq!(closes, [("second".to_string(), Some(line()))]);
    assert_eq!(recorded(&runtime).len(), 1);
}
