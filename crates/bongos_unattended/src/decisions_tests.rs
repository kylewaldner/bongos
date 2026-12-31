//! The decisions store: rows in the state store, `decisions.md` regenerated atomically, the
//! exporter, and overturns whose change waits for a person even with automatic rules on. Real
//! git and real SQLite, each project in its own `TempDir`; times are fixed.

#![cfg_attr(not(test), allow(dead_code, unused_imports))]

use std::sync::Arc;

use bongos_project_repo::{
    ApprovalHook, ApprovalInput, ApprovalOpinion, AutomaticRule, Git, Identity, LandMode,
    LandRequest, LandingEvent, LandingResult, Location, MAIN_BRANCH, ProjectRepo, StateApplyHooks,
    StateExporter as _, StateHandle, StateStore, StateWriter,
};
use bongos_project_repo_model::{Author, ChangeMeta};
use bongos_unattended_model::decisions::{
    DECISIONS_FILE, Decision, DecisionStatus, render_markdown,
};
use bongos_work_model::PersonAtKeyboard;
use bongos_work_model::commands::Context as WorkContext;
use chrono::{DateTime, Utc};
use futures::channel::mpsc::UnboundedReceiver;
use futures::executor::block_on;
use futures::future::{BoxFuture, Fuse};
use futures::{FutureExt as _, StreamExt as _};
use tempfile::TempDir;

use crate::decisions::{
    DecisionStore, DecisionsExporter, OverturnedDecisionHook, Overturner, land_overturn, overturn,
};

pub(crate) fn now() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-03-01T10:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

pub(crate) fn later() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-03-02T09:30:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

fn task(id: &str, goal: &str) -> String {
    format!(
        "schema = 1\nid = \"{id}\"\ngoal = \"{goal}\"\nkind = \"other\"\n\
         created = 2026-01-01T10:00:00Z\n\n[[todos]]\nid = \"{id}-t\"\nname = \"do it\"\n"
    )
}

fn write(path: &std::path::Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn location(temp: &TempDir) -> Location {
    let folder = std::fs::canonicalize(temp.path()).unwrap().join("project");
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
    std::fs::create_dir_all(&location.state).unwrap();
    std::fs::create_dir_all(&location.files).unwrap();
    location
}

fn writer(location: &Location) -> Arc<StateWriter> {
    Arc::new(StateStore::open_writer_with_hooks(location, &StateApplyHooks::new()).unwrap())
}

/// A store over a project's state with no repository.
fn store(temp: &TempDir) -> DecisionStore {
    let location = location(temp);
    DecisionStore::new(writer(&location), location.state.join(DECISIONS_FILE))
}

pub(crate) struct Project {
    pub(crate) repo: ProjectRepo,
    pub(crate) store: DecisionStore,
    _temp: TempDir,
}

/// Approves every change it is asked about under its rule: the automatic rules turned on.
struct ApproveRule(AutomaticRule);

impl ApprovalHook for ApproveRule {
    fn name(&self) -> &str {
        "test rule"
    }

    fn rule(&self) -> Option<AutomaticRule> {
        Some(self.0)
    }

    fn judge(&self, _input: &ApprovalInput) -> ApprovalOpinion {
        ApprovalOpinion::Approve("test rule".to_string())
    }
}

/// A project repository with the task `backfill` (l1) under the top group (g1), every automatic
/// rule approving and the `overturned-decision` hook over its decisions.
pub(crate) fn project() -> Project {
    let temp = TempDir::new().unwrap();
    let location = location(&temp);
    let definitions = location.repository.join("definitions");
    write(
        &definitions.join("project.toml"),
        "schema = 1\nid = \"project-1\"\ntitle = \"Invoicing\"\n",
    );
    write(&definitions.join("plan.md"), "");
    write(&definitions.join("task.toml"), &task("g1", "Invoicing"));
    write(
        &definitions.join("tasks/backfill/task.toml"),
        &task("l1", "Backfill"),
    );
    let git = Git::locate().expect("git is installed").isolated();
    block_on(async {
        git.init_repo(&location.repository, MAIN_BRANCH)
            .await
            .unwrap();
        git.commit_all(&location.repository, "create", &Identity::default())
            .await
            .unwrap();
    });
    let writer = writer(&location);
    let store = DecisionStore::new(writer.clone(), location.state.join(DECISIONS_FILE));
    let repo = bongos_project_repo::test_signer::with_test_signer(
        ProjectRepo::new(location, git).with_state(StateHandle::Writer(writer)),
    );
    for rule in [
        AutomaticRule::OwnSubtree,
        AutomaticRule::DeclaredScope,
        AutomaticRule::IndependentReview,
    ] {
        repo.add_approval_hook(Arc::new(ApproveRule(rule)));
    }
    repo.add_approval_hook(Arc::new(OverturnedDecisionHook::over_store(store.clone())));
    Project {
        repo,
        store,
        _temp: temp,
    }
}

pub fn decision(id: &str, at: DateTime<Utc>) -> Decision {
    Decision {
        id: id.to_string(),
        question: "Which store should the ledger use?".to_string(),
        options: vec!["postgres".to_string(), "sqlite".to_string()],
        default: "sqlite".to_string(),
        why: "fewer moving parts".to_string(),
        run: "run-7".to_string(),
        node: "build".to_string(),
        task: "l1".to_string(),
        at: at.to_rfc3339(),
        status: DecisionStatus::Pending,
    }
}

fn keyboard() -> WorkContext {
    WorkContext::at_keyboard(PersonAtKeyboard::for_test())
}

fn main_commit(repo: &ProjectRepo) -> String {
    block_on(repo.git().rev_parse(&repo.location().repository, "main")).unwrap()
}

type Landing = Fuse<BoxFuture<'static, anyhow::Result<LandingResult>>>;

/// Drives `landing` until `change_id` waits for approval; its reason. A landing that ends first
/// fails the test.
async fn until_waiting(
    mut landing: &mut Landing,
    events: &mut UnboundedReceiver<(String, LandingEvent)>,
    change_id: &str,
) -> String {
    loop {
        futures::select! {
            result = landing => panic!("{change_id} ended before it waited: {result:?}"),
            next = events.next() => {
                let (id, event) = next.expect("the landing events");
                if id == change_id
                    && let LandingEvent::Waiting { reason, .. } = event
                {
                    return reason.to_string();
                }
            }
        }
    }
}

#[test]
fn a_decision_is_kept_once_and_decisions_md_has_every_field() {
    let temp = TempDir::new().unwrap();
    let store = store(&temp);
    assert!(store.record(decision("d-1", now())).unwrap());
    // A reload hands the decision on again: nothing changes.
    let mut again = decision("d-1", later());
    again.why = "another text".to_string();
    assert!(!store.record(again).unwrap());
    assert_eq!(store.get("d-1").unwrap(), Some(decision("d-1", now())));

    let accepted = store.accept("d-1", "ana", later()).unwrap();
    assert_eq!(
        accepted.status,
        DecisionStatus::Accepted {
            by: "ana".to_string(),
            at: later().to_rfc3339(),
        }
    );
    let text = std::fs::read_to_string(store.file()).unwrap();
    assert_eq!(text, render_markdown(&store.all().unwrap()));
    for line in [
        "## Decision d-1: Which store should the ledger use?",
        "- id: d-1",
        &format!("- status: accepted by ana at {}", later().to_rfc3339()),
        "- question: Which store should the ledger use?",
        "- options: postgres; sqlite",
        "- default: sqlite",
        "- why: fewer moving parts",
        "- run: run-7",
        "- node: build",
        "- task: l1",
        &format!("- at: {}", now().to_rfc3339()),
    ] {
        assert!(text.contains(line), "{line:?} missing in:\n{text}");
    }
    // An accepted decision cannot be accepted again.
    assert!(store.accept("d-1", "ana", later()).is_err());
    assert!(store.accept("d-9", "ana", later()).is_err());
}

#[test]
fn decisions_md_is_replaced_whole_by_a_rename() {
    let temp = TempDir::new().unwrap();
    let store = store(&temp);
    std::fs::write(store.file(), "stale text that is longer than nothing\n").unwrap();
    store.record(decision("d-1", now())).unwrap();
    store.record(decision("d-2", later())).unwrap();
    let text = std::fs::read_to_string(store.file()).unwrap();
    assert!(!text.contains("stale"), "{text}");
    // Newest first.
    assert!(text.find("Decision d-2").unwrap() < text.find("Decision d-1").unwrap());
    let leftovers: Vec<String> = std::fs::read_dir(store.file().parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains("tmp"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

#[test]
fn the_exporter_writes_decisions_md_and_imports_the_rows_back() {
    let temp = TempDir::new().unwrap();
    let source = store(&temp);
    source.record(decision("d-1", now())).unwrap();
    source.record(decision("d-2", later())).unwrap();
    source.accept("d-1", "ana", later()).unwrap();
    source
        .overturned("d-2", "change-9", "ana", later())
        .unwrap();

    let files = source
        .writer()
        .read(|read| DecisionsExporter.export(read))
        .unwrap();
    let names: Vec<&str> = files.iter().map(|(path, _)| path.as_unix_str()).collect();
    assert_eq!(
        names,
        ["decisions/decisions.md", "decisions/decisions.toml"]
    );
    assert_eq!(files[0].1, render_markdown(&source.all().unwrap()));

    let other = TempDir::new().unwrap();
    let target = store(&other);
    target.record(decision("d-gone", now())).unwrap();
    target
        .writer()
        .transact(|tx| DecisionsExporter.import(tx, &files))
        .unwrap();
    assert_eq!(target.all().unwrap(), source.all().unwrap());
    assert_eq!(
        target.overturn_of("change-9").unwrap().as_deref(),
        Some("d-2")
    );
    assert_eq!(target.get("d-gone").unwrap(), None);

    // A file that is not the decisions' refuses the import and changes nothing.
    let mut bad = files.clone();
    bad.push((
        util::rel_path::RelPath::unix("decisions/other.txt")
            .unwrap()
            .to_rel_path_buf(),
        String::new(),
    ));
    assert!(
        target
            .writer()
            .transact(|tx| DecisionsExporter.import(tx, &bad))
            .is_err()
    );
    assert_eq!(target.all().unwrap(), source.all().unwrap());
}

#[test]
fn an_unattested_overturn_waits_for_a_person_even_with_automatic_rules_on() {
    let project = project();
    let (repo, store) = (&project.repo, &project.store);
    store.record(decision("d-1", now())).unwrap();
    let by = Overturner::Unattested {
        name: "ana".to_string(),
    };
    assert!(!by.is_attested());
    let change = block_on(overturn(store, repo, "d-1", "postgres", &by, later())).unwrap();

    // The change is a rework task under the decision's task, with the decision in its documents.
    assert_eq!(
        change.task_folder,
        "tasks/backfill/tasks/rework-decision-d-1"
    );
    let copy = repo.working_copy_path("overturn-d-1").join("definitions");
    let task_toml =
        std::fs::read_to_string(copy.join(&change.task_folder).join("task.toml")).unwrap();
    assert!(
        task_toml.contains(
            "goal = \"Rework: Which store should the ledger use?: use postgres instead of sqlite (decision d-1)\""
        ),
        "{task_toml}"
    );
    let document =
        std::fs::read_to_string(copy.join(&change.task_folder).join("documents/decision.md"))
            .unwrap();
    assert!(document.contains("- default: sqlite"), "{document}");
    assert_eq!(
        store.overturn_of(&change.change_id).unwrap().as_deref(),
        Some("d-1")
    );
    assert!(matches!(
        store.get("d-1").unwrap().unwrap().status,
        DecisionStatus::Overturned { ref by, .. } if by == "ana"
    ));
    // Overturned once: a second overturn is refused.
    assert!(block_on(overturn(store, repo, "d-1", "postgres", &by, later())).is_err());

    let before = main_commit(repo);
    let mut events = repo.landing_events();
    let mut landing: Landing = {
        let (store, repo, change) = (store.clone(), repo.clone(), change.clone());
        async move { land_overturn(&store, &repo, &change, by, later()).await }
            .boxed()
            .fuse()
    };
    let result = block_on(async {
        let reason = until_waiting(&mut landing, &mut events, &change.change_id).await;
        assert!(
            reason.contains("overturned-decision: overturns decision d-1; a person approves it"),
            "{reason}"
        );
        let main = repo
            .git()
            .rev_parse(&repo.location().repository, "main")
            .await
            .unwrap();
        assert_eq!(main, before);
        // A person at a window approves it.
        repo.approve(&change.change_id, keyboard(), later())
            .await
            .unwrap();
        landing.await.unwrap()
    });
    let LandingResult::Landed { commit } = result else {
        panic!("expected a landing, got {result:?}");
    };
    assert_eq!(
        store.get("d-1").unwrap().unwrap().status,
        DecisionStatus::OverturnLanded { commit }
    );
    let text = std::fs::read_to_string(store.file()).unwrap();
    assert!(text.contains("- status: overturn landed in "), "{text}");
}

#[test]
fn a_person_at_the_keyboard_lands_their_overturn_by_landing_it() {
    let project = project();
    let (repo, store) = (&project.repo, &project.store);
    store.record(decision("d-1", now())).unwrap();
    let by = Overturner::AtKeyboard(keyboard());
    assert!(by.is_attested());
    let change = block_on(overturn(store, repo, "d-1", "postgres", &by, later())).unwrap();
    let result = block_on(land_overturn(store, repo, &change, by, later())).unwrap();
    let LandingResult::Landed { commit } = result else {
        panic!("expected a landing, got {result:?}");
    };
    assert_eq!(
        store.get("d-1").unwrap().unwrap().status,
        DecisionStatus::OverturnLanded { commit }
    );
}

#[test]
fn the_hook_holds_an_overturn_change_that_an_automatic_rule_approves() {
    let project = project();
    let (repo, store) = (&project.repo, &project.store);
    store.record(decision("d-1", now())).unwrap();
    let agent = Author::agent("chat 1");
    let request = |subject: &str| LandRequest {
        meta: ChangeMeta::new(subject, agent.clone()),
        mode: LandMode::Land,
    };
    let add = |name: &str| {
        let copy = block_on(repo.create_working_copy(name, "work/", &agent, now())).unwrap();
        write(
            &copy
                .path
                .join("definitions/tasks/backfill/documents/notes.md"),
            &format!("{name}\n"),
        );
        copy
    };

    // Without an overturn row the agent's change lands by its automatic rule.
    let plain = add("plain");
    let landed = block_on(repo.land_now(&plain.change_id, request("plain"), now())).unwrap();
    assert!(matches!(landed, LandingResult::Landed { .. }), "{landed:?}");

    // The same change recorded as an overturn waits for a person.
    let held = add("held");
    store
        .overturned("d-1", &held.change_id, "ana", now())
        .unwrap();
    let mut events = repo.landing_events();
    let mut landing: Landing = {
        let (repo, change_id, request) = (repo.clone(), held.change_id.clone(), request("held"));
        async move { repo.land_now(&change_id, request, now()).await }
            .boxed()
            .fuse()
    };
    let reason = block_on(until_waiting(&mut landing, &mut events, &held.change_id));
    assert!(
        reason.contains("overturned-decision: overturns decision d-1"),
        "{reason}"
    );
}

#[test]
fn a_secret_in_a_recorded_decision_is_redacted_in_every_field() {
    use bongos_unattended_model::secrets::{PatternList, SecretPatterns};
    use bongos_workflow::NewDecision;
    use bongos_workflow_model::record::{DecisionEntry, NodeKey, RecordedDecision};

    let patterns = SecretPatterns::compile(&[PatternList::new(
        "unattended.secret_patterns",
        &["tok_[a-z0-9]+".to_string()],
    )]);
    let new = NewDecision {
        run: "run-7".to_string(),
        task_id: "l1".to_string(),
        decision: RecordedDecision {
            key: NodeKey::new("build", 1),
            id: "d-1".to_string(),
            decision: DecisionEntry {
                question: "Use tok_abc1 for the call?".to_string(),
                options: vec!["tok_abc2".to_string(), "none".to_string()],
                default: "tok_abc3".to_string(),
                why: "tok_abc4 is what the host has".to_string(),
            },
        },
    };
    let decision = crate::decisions::decision_of(&new, now(), &patterns);
    let redacted = "[redacted: secret pattern 1 (unattended.secret_patterns)]";
    assert_eq!(decision.question, format!("Use {redacted} for the call?"));
    assert_eq!(decision.options, [redacted.to_string(), "none".to_string()]);
    assert_eq!(decision.default, redacted);
    assert_eq!(decision.why, format!("{redacted} is what the host has"));
}
