use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use bongos_supervision_model::bounds::{
    AppHeal, EffectiveHeal, HealBounds, HealLimits, ProjectHeal, effective,
};
use bongos_supervision_model::brief::{BriefEvidence, BriefFailure, BriefInput, WatcherReport};
use bongos_supervision_model::heal::{ActiveHeal, HealLogRow, Trigger};
use bongos_unattended_model::routing::RoutingTable;
use bongos_work_model::{Author, AuthorKind};
use bongos_workflow::{RunTree, StartRequest};
use bongos_workflow_model::{InputValue, UnattendedChoice, UnattendedSource, record::StartedBy};

use crate::heal::heal_seams::{HealBoundsSource, HealStart};
use crate::heal::heal_starter::*;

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

pub(crate) struct Fakes {
    table: Mutex<Option<RoutingTable>>,
    blind_runner: Mutex<Option<String>>,
    program_node: Mutex<bool>,
    unattended: Mutex<bool>,
    cap: Mutex<Option<u32>>,
    limits: Mutex<HealLimits>,
    bounds: Mutex<HealBounds>,
    started: Mutex<Vec<StartRequest>>,
    authors: Mutex<Vec<Author>>,
    pub(crate) brief_input: Mutex<BriefInput>,
    pub(crate) files: Mutex<Vec<(String, String, String)>>,
    override_from: Mutex<Option<PathBuf>>,
    root: Mutex<Option<PathBuf>>,
}

impl Fakes {
    pub(crate) fn new(table: Option<&str>) -> Arc<Self> {
        Arc::new(Self {
            table: Mutex::new(table.map(|text| RoutingTable::parse(text).unwrap())),
            blind_runner: Mutex::new(None),
            program_node: Mutex::new(false),
            unattended: Mutex::new(true),
            cap: Mutex::new(None),
            limits: Mutex::new(HealLimits::default()),
            bounds: Mutex::new(HealBounds::default()),
            started: Mutex::new(Vec::new()),
            authors: Mutex::new(Vec::new()),
            brief_input: Mutex::new(BriefInput::default()),
            files: Mutex::new(Vec::new()),
            override_from: Mutex::new(None),
            root: Mutex::new(None),
        })
    }

    pub(crate) fn starter(self: &Arc<Self>) -> HealRunStarter {
        HealRunStarter::new(HealRunSeams {
            engine: self.clone(),
            copies: self.clone(),
            routing: self.clone(),
            project: self.clone(),
            failures: self.clone(),
            briefs: self.clone(),
            bounds: self.clone(),
        })
    }
}

impl HealEngine for Fakes {
    fn start(&self, _project: &str, request: StartRequest) -> Result<String, String> {
        self.started.lock().unwrap().push(request);
        Ok("run-1".into())
    }

    fn cancel(&self, _: &str, _: &str, _: &str) -> Result<(), String> {
        Ok(())
    }

    fn retry(&self, _: &str, _: &str, _: &str, _: bool) -> Result<(), String> {
        Ok(())
    }

    fn revise(&self, _: &str, _: &str, _: &str, _: &str) -> Result<(), String> {
        Ok(())
    }

    fn cost_usd(&self, _: &str, _: &str) -> f64 {
        0.0
    }
}

impl HealBriefs for Fakes {
    fn input(&self, _project: &str, _heal: &ActiveHeal) -> BriefInput {
        self.brief_input.lock().unwrap().clone()
    }
}

impl HealWorkingCopies for Fakes {
    fn create(&self, _project: &str, name: &str, author: &Author) -> Result<PathBuf, String> {
        self.authors.lock().unwrap().push(author.clone());
        if let Some(root) = self.root.lock().unwrap().clone() {
            return Ok(root.join(name));
        }
        Ok(PathBuf::from(format!("/copies/{name}")))
    }

    fn abandon(&self, _: &str, _: &str) -> Result<(), String> {
        Ok(())
    }

    fn put_run_file(&self, _: &str, name: &str, file: &str, text: &str) -> Result<(), String> {
        self.files
            .lock()
            .unwrap()
            .push((name.into(), file.into(), text.into()));
        Ok(())
    }
}

impl HealRouting for Fakes {
    fn table(&self, _project: &str) -> Option<RoutingTable> {
        self.table.lock().unwrap().clone()
    }

    fn runner_enforces_policy(&self, _project: &str, runner: &str) -> bool {
        self.blind_runner.lock().unwrap().as_deref() != Some(runner)
    }
}

impl HealProject for Fakes {
    fn unattended(&self, _project: &str) -> UnattendedChoice {
        UnattendedChoice {
            value: *self.unattended.lock().unwrap(),
            source: UnattendedSource::Project,
        }
    }

    fn max_fix_rounds(&self, _project: &str) -> Option<u32> {
        *self.cap.lock().unwrap()
    }
}

impl HealFailures for Fakes {
    fn failure(&self, _project: &str, _heal: &ActiveHeal) -> HealFailure {
        HealFailure {
            text: "node work failed".into(),
            program_node: *self.program_node.lock().unwrap(),
            override_from: self.override_from.lock().unwrap().clone(),
        }
    }
}

impl HealBoundsSource for Fakes {
    fn effective(&self, _project: &str, workflow: &str) -> EffectiveHeal {
        effective(
            None,
            workflow,
            &ProjectHeal::default(),
            &AppHeal {
                bounds: self.bounds.lock().unwrap().clone(),
                limits: self.limits.lock().unwrap().clone(),
            },
        )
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
    fakes.started.lock().unwrap().remove(0)
}

#[test]
fn heal_starter_refuses_a_tier_the_table_lacks() {
    let fakes = Fakes::new(Some(TABLE));
    fakes.limits.lock().unwrap().fix_tier = Some("missing".into());
    let error = fakes.starter().start("p", &heal()).unwrap_err();
    assert_eq!(
        error.to_string(),
        "heal tier missing is not in the routing table"
    );
    assert!(fakes.started.lock().unwrap().is_empty());
    assert!(fakes.authors.lock().unwrap().is_empty());
}

#[test]
fn heal_starter_refuses_a_runner_that_cannot_enforce_policy() {
    let fakes = Fakes::new(Some(&TABLE.replace(
        "[tiers.review]\nrunner = \"claude\"",
        "[tiers.review]\nrunner = \"codex\"",
    )));
    *fakes.blind_runner.lock().unwrap() = Some("codex".into());
    let error = fakes.starter().start("p", &heal()).unwrap_err();
    let error = error.to_string();
    assert!(error.contains("heal tier review") && error.contains("cannot enforce"));
    assert!(fakes.started.lock().unwrap().is_empty());
}

#[test]
fn heal_starter_triage_tier_goes_one_up_for_a_program_node() {
    let fakes = Fakes::new(Some(TABLE));
    let request = start_one(&fakes);
    assert_eq!(tier_of(&request, "triage"), "light");
    assert_eq!(tier_of(&request, "fix"), "standard");
    assert_eq!(tier_of(&request, "review"), "review");
    *fakes.program_node.lock().unwrap() = true;
    let request = start_one(&fakes);
    assert_eq!(tier_of(&request, "triage"), "standard");
}

#[test]
fn heal_starter_triage_tier_never_goes_above_the_last_tier() {
    let fakes = Fakes::new(Some(TABLE));
    *fakes.program_node.lock().unwrap() = true;
    fakes.limits.lock().unwrap().triage_tier = Some("heavy".into());
    assert_eq!(tier_of(&start_one(&fakes), "triage"), "heavy");
    let ceiling = format!("ceiling = \"standard\"\n{TABLE}");
    *fakes.table.lock().unwrap() = Some(RoutingTable::parse(&ceiling).unwrap());
    fakes.limits.lock().unwrap().triage_tier = Some("standard".into());
    assert_eq!(tier_of(&start_one(&fakes), "triage"), "standard");
}

#[test]
fn heal_starter_pass_limits_carry_the_effective_rounds() {
    let fakes = Fakes::new(Some(TABLE));
    {
        let mut bounds = fakes.bounds.lock().unwrap();
        bounds.fix_rounds = Some(4);
        bounds.review_rounds = Some(5);
    }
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
    *fakes.cap.lock().unwrap() = Some(2);
    let request = start_one(&fakes);
    assert!(request.pass_limits.iter().all(|limit| limit.max == 2));
    *fakes.unattended.lock().unwrap() = false;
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
    *fakes.unattended.lock().unwrap() = false;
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
    assert_eq!(fakes.authors.lock().unwrap()[0].kind(), AuthorKind::Healer);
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
    *fakes.brief_input.lock().unwrap() = brief_input();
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
        *fakes.files.lock().unwrap(),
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
    *fakes.root.lock().unwrap() = Some(temp.path().join("copies"));
    *fakes.override_from.lock().unwrap() = Some(shipped.clone());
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
    fakes.limits.lock().unwrap().fix_tier = Some("light".into());
    fakes.bounds.lock().unwrap().review_tier = Some("standard".into());
    let request = start_one(&fakes);
    assert_eq!(tier_of(&request, "review"), "standard");
    assert_eq!(tier_of(&request, "review_raised"), "review");
    let ceiling = format!("ceiling = \"standard\"\n{TABLE}");
    *fakes.table.lock().unwrap() = Some(RoutingTable::parse(&ceiling).unwrap());
    let request = start_one(&fakes);
    assert_eq!(tier_of(&request, "review_raised"), "standard");
}
