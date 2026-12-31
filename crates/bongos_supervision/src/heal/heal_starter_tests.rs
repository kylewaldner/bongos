use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use bongos_supervision_model::bounds::{AppHeal, ProjectHeal, effective};
use bongos_supervision_model::brief::{BriefEvidence, BriefFailure, BriefInput, WatcherReport};
use bongos_supervision_model::heal::{ActiveHeal, HealLogRow, Trigger};
use bongos_unattended_model::routing::RoutingTable;
use bongos_work_model::AuthorKind;
use bongos_workflow::{RunTree, StartRequest};
use bongos_workflow_model::{InputValue, UnattendedChoice, UnattendedSource, record::StartedBy};

use crate::core::ports::HealFailure;
use crate::heal::heal_seams::HealStart;
use crate::heal::heal_starter::*;
use crate::test_support::{FakeEngine, FakeProject};

pub(crate) const TABLE: &str = r#"
[tiers.light]
runner = "claude"
model = ""

[tiers.standard]
runner = "claude"
model = ""

[tiers.review]
runner = "claude"
model = ""

[tiers.heavy]
runner = "claude"
model = ""
"#;

/// The shared fakes of the two ports, set up the way the starter's tests read: the routing table,
/// the app's bounds and limits, and the failure, the unattended choice and the brief of
/// `heal-1`.
pub(crate) struct Fakes {
    pub(crate) project: Arc<FakeProject>,
    pub(crate) engine: Arc<FakeEngine>,
    app: Mutex<AppHeal>,
}

impl Fakes {
    pub(crate) fn new(table: Option<&str>) -> Arc<Self> {
        let fakes = Arc::new(Self {
            project: Arc::new(FakeProject::default()),
            engine: Arc::new(FakeEngine::default()),
            app: Mutex::new(AppHeal::default()),
        });
        fakes.project.set(|answers| {
            if let Some(table) = table {
                answers
                    .routing
                    .insert("p".into(), RoutingTable::parse(table).unwrap());
            }
            answers.enforcing_runners.insert("claude".into());
            answers
                .copies
                .insert("heal-1".into(), PathBuf::from("/copies/heal-1"));
            answers.unattended = Some(UnattendedChoice {
                value: true,
                source: UnattendedSource::Project,
            });
        });
        fakes.set_failure(false, None);
        fakes
    }

    pub(crate) fn starter(self: &Arc<Self>) -> HealRunStarter {
        HealRunStarter::new(HealRunSeams {
            project: self.project.clone(),
            engine: self.engine.clone(),
        })
    }

    /// Edits the app's bounds and limits, which the effective bounds of `build` follow.
    fn tune(&self, edit: impl FnOnce(&mut AppHeal)) {
        let mut app = self.app.lock().unwrap();
        edit(&mut app);
        let bounds = effective(None, "build", &ProjectHeal::default(), &app);
        self.project.set(|answers| {
            answers.effective.insert("build".into(), bounds);
        });
    }

    fn set_table(&self, table: &str) {
        self.project.set(|answers| {
            answers
                .routing
                .insert("p".into(), RoutingTable::parse(table).unwrap());
        });
    }

    fn set_failure(&self, program_node: bool, override_from: Option<PathBuf>) {
        self.project.set(|answers| {
            answers.failures.insert(
                "heal-1".into(),
                HealFailure {
                    text: "node work failed".into(),
                    program_node,
                    override_from,
                },
            );
        });
    }

    fn set_unattended(&self, value: bool) {
        self.project.set(|answers| {
            answers.unattended = Some(UnattendedChoice {
                value,
                source: UnattendedSource::Project,
            });
        });
    }

    /// The copy `heal-1` is made at `path`.
    fn set_copy_path(&self, path: PathBuf) {
        self.project.set(|answers| {
            answers.copies.insert("heal-1".into(), path);
        });
    }

    /// Edits the input of the brief of `heal-1`.
    pub(crate) fn brief(&self, edit: impl FnOnce(&mut BriefInput)) {
        self.project.set(|answers| {
            edit(answers.briefs.entry("heal-1".into()).or_default());
        });
    }
}

pub(crate) fn heal() -> ActiveHeal {
    ActiveHeal {
        heal_id: "heal-1".into(),
        workflow: "build".into(),
        run: "run-0".into(),
        job: "job-0".into(),
        key: "work:exit".into(),
        trigger: Trigger::Failure,
        started_at: 1,
        muted: 0,
        heal_number: 1,
        of: 3,
        class: None,
        edit_by: None,
        cause: None,
        landing: None,
        rerun: None,
        recurring: false,
        overrun_line: None,
    }
}

fn tier_of(request: &StartRequest, node: &str) -> String {
    request
        .node_tiers
        .iter()
        .find(|tier| tier.node == node)
        .unwrap()
        .tier
        .clone()
}

fn start_one(fakes: &Arc<Fakes>) -> StartRequest {
    fakes.starter().start("p", &heal()).unwrap();
    fakes.engine.take_started().remove(0)
}

#[test]
fn heal_starter_refuses_a_tier_the_table_lacks() {
    let fakes = Fakes::new(Some(TABLE));
    fakes.tune(|app| app.limits.fix_tier = Some("missing".into()));
    let error = fakes.starter().start("p", &heal()).unwrap_err();
    assert_eq!(
        error.to_string(),
        "heal tier missing is not in the routing table"
    );
    assert!(fakes.engine.take_started().is_empty());
    assert!(fakes.project.authors().is_empty());
}

#[test]
fn heal_starter_refuses_a_runner_that_cannot_enforce_policy() {
    let fakes = Fakes::new(Some(&TABLE.replace(
        "[tiers.review]\nrunner = \"claude\"",
        "[tiers.review]\nrunner = \"codex\"",
    )));
    let error = fakes.starter().start("p", &heal()).unwrap_err();
    let error = error.to_string();
    assert!(error.contains("heal tier review") && error.contains("cannot enforce"));
    assert!(fakes.engine.take_started().is_empty());
}

#[test]
fn heal_starter_triage_tier_goes_one_up_for_a_program_node() {
    let fakes = Fakes::new(Some(TABLE));
    let request = start_one(&fakes);
    assert_eq!(tier_of(&request, "triage"), "light");
    assert_eq!(tier_of(&request, "fix"), "standard");
    assert_eq!(tier_of(&request, "review"), "review");
    fakes.set_failure(true, None);
    let request = start_one(&fakes);
    assert_eq!(tier_of(&request, "triage"), "standard");
}

#[test]
fn heal_starter_triage_tier_never_goes_above_the_last_tier() {
    let fakes = Fakes::new(Some(TABLE));
    fakes.set_failure(true, None);
    fakes.tune(|app| app.limits.triage_tier = Some("heavy".into()));
    assert_eq!(tier_of(&start_one(&fakes), "triage"), "heavy");
    let ceiling = format!("ceiling = \"standard\"\n{TABLE}");
    fakes.set_table(&ceiling);
    fakes.tune(|app| app.limits.triage_tier = Some("standard".into()));
    assert_eq!(tier_of(&start_one(&fakes), "triage"), "standard");
}

#[test]
fn heal_starter_pass_limits_carry_the_effective_rounds() {
    let fakes = Fakes::new(Some(TABLE));
    fakes.tune(|app| {
        app.bounds.fix_rounds = Some(4);
        app.bounds.review_rounds = Some(5);
    });
    let request = start_one(&fakes);
    let max = |from: &str| {
        request
            .pass_limits
            .iter()
            .find(|l| l.from == from && l.to == "fix")
            .unwrap()
            .max
    };
    assert_eq!((max("check"), max("review")), (4, 5));
    fakes
        .project
        .set(|answers| answers.max_fix_rounds = Some(2));
    let request = start_one(&fakes);
    assert!(request.pass_limits.iter().all(|limit| limit.max == 2));
    fakes.set_unattended(false);
    let request = start_one(&fakes);
    assert_eq!(request.pass_limits[0].max, 4);
}

#[test]
fn heal_starter_without_a_routing_table_still_starts() {
    let fakes = Fakes::new(None);
    let request = start_one(&fakes);
    assert!(request.node_tiers.is_empty());
}

#[test]
fn heal_starter_request_is_a_healer_run_in_the_working_copy() {
    let fakes = Fakes::new(Some(TABLE));
    fakes.set_unattended(false);
    let request = start_one(&fakes);
    assert_eq!(request.started_by, StartedBy::Healer);
    assert_eq!(request.workflow.as_deref(), Some("heal"));
    assert_eq!(request.unattended.map(|choice| choice.value), Some(false));
    assert_eq!(
        request.tree,
        RunTree::Existing {
            path: PathBuf::from("/copies/heal-1")
        }
    );
    assert_eq!(fakes.project.authors()[0].kind(), AuthorKind::Healer);
}

fn brief_input() -> BriefInput {
    BriefInput {
        notes: "NOTES-MARKER keep the output name stable".into(),
        log_rows: vec![HealLogRow {
            at: 7,
            run: "run-old".into(),
            workflow: "build".into(),
            key: "work:exit".into(),
            action: "LOG-MARKER retry".into(),
            class: "task".into(),
            cause: "a flaky tool".into(),
            cost_usd: 0.25,
            ..HealLogRow::default()
        }],
        failure: BriefFailure {
            class: "definition".into(),
            reason: "node output invalid".into(),
            key: "work:exit".into(),
            detail: "FAILURE-MARKER no summary".into(),
            node: "work".into(),
        },
        evidence: BriefEvidence {
            stream: "/runs/run-0/stream.jsonl".into(),
            policy: "/runs/run-0/policy.jsonl".into(),
        },
        watcher_reports: vec![WatcherReport {
            watcher: "stall".into(),
            text: "WATCHER-MARKER quiet for 10 minutes".into(),
        }],
        ..BriefInput::default()
    }
}

#[test]
fn heal_starter_passes_the_brief_as_an_input_and_writes_it_as_a_run_file() {
    let fakes = Fakes::new(Some(TABLE));
    fakes.brief(|input| *input = brief_input());
    let request = start_one(&fakes);
    let Some(InputValue::Text(brief)) = request.overrides.get("brief").cloned() else {
        panic!("no brief input: {:?}", request.overrides);
    };
    for marker in [
        "NOTES-MARKER",
        "LOG-MARKER",
        "FAILURE-MARKER",
        "WATCHER-MARKER",
        "/runs/run-0/stream.jsonl",
        "/runs/run-0/policy.jsonl",
    ] {
        assert!(brief.contains(marker), "{marker} missing from {brief}");
    }
    assert!(!brief.to_lowercase().contains("transcript"), "{brief}");
    assert_eq!(
        fakes.project.run_files(),
        vec![("heal-1".to_string(), "heal-brief.md".to_string(), brief)]
    );
}

#[test]
fn heal_starter_marks_a_heal_a_person_allowed_to_edit() {
    let fakes = Fakes::new(Some(TABLE));
    let mut allowed = heal();
    allowed.edit_by = Some("ada".into());
    let brief = fakes.starter().brief("p", &allowed);
    assert!(brief.contains("class: definition (by ada)"), "{brief}");
    assert!(!fakes.starter().brief("p", &heal()).contains("(by "));
}

#[test]
fn heal_starter_copies_a_shipped_definition_into_the_copy_as_a_project_override() {
    let temp = tempfile::tempdir().unwrap();
    let shipped = temp.path().join("shipped").join("build");
    std::fs::create_dir_all(shipped.join("tests")).unwrap();
    std::fs::write(shipped.join("workflow.toml"), "name = \"build\"\n").unwrap();
    std::fs::write(
        shipped.join("tests").join("one.toml"),
        "description = \"x\"\n",
    )
    .unwrap();
    let fakes = Fakes::new(Some(TABLE));
    fakes.set_copy_path(temp.path().join("copies/heal-1"));
    fakes.set_failure(false, Some(shipped.clone()));
    start_one(&fakes);
    let copied = temp
        .path()
        .join("copies/heal-1/definitions/workflows/build");
    assert_eq!(
        std::fs::read_to_string(copied.join("workflow.toml")).unwrap(),
        "name = \"build\"\n"
    );
    assert!(copied.join("tests/one.toml").is_file());

    // A project that already overrides the definition keeps its own files.
    std::fs::write(copied.join("workflow.toml"), "name = \"mine\"\n").unwrap();
    assert_eq!(
        copy_as_override(&shipped, &temp.path().join("copies/heal-1")),
        Ok(None)
    );
    assert_eq!(
        std::fs::read_to_string(copied.join("workflow.toml")).unwrap(),
        "name = \"mine\"\n"
    );
}

#[test]
fn heal_starter_raised_review_is_one_tier_up_never_above_the_ceiling() {
    let fakes = Fakes::new(Some(TABLE));
    fakes.tune(|app| {
        app.limits.fix_tier = Some("light".into());
        app.bounds.review_tier = Some("standard".into());
    });
    let request = start_one(&fakes);
    assert_eq!(tier_of(&request, "review"), "standard");
    assert_eq!(tier_of(&request, "review_raised"), "review");
    let ceiling = format!("ceiling = \"standard\"\n{TABLE}");
    fakes.set_table(&ceiling);
    let request = start_one(&fakes);
    assert_eq!(tier_of(&request, "review_raised"), "standard");
}
