//! The `graph-review` and `graph-settings` landing checks, through real landings of a project
//! repository: with `[graph] require_review` on, a workflow's change starts the review on the
//! change itself and a `revise` refuses the landing without waiting for a person, while a `ship`
//! passes; with it off, or for a change no workflow wrote, nothing is reviewed; master's table
//! rules, not the change's. `graph-settings` accepts the defaults and well-formed tables and
//! refuses wrong types, unknown keys and integers not above 0. The runs are a fake starter of
//! landing runs; no engine or agent runs.

use std::sync::{Arc, Mutex};

use bongos_project_repo::{
    CheckFailure, CheckOutcome, LandMode, LandRequest, LandingCheck as _, LandingRefusal,
    LandingResult, ProjectRepo,
};
use bongos_project_repo_model::{Author, AuthorKind, ChangeMeta};
use bongos_work_model::ProjectFile;
use bongos_workflow::EngineWiring;
use bongos_workflow::landing::{
    CHANGE_MASTER_INPUT, CHANGE_SUBJECT_INPUT, CHANGE_SUMMARY_INPUT, CHANGE_TREE_INPUT, ChangeRun,
    LandingRunEnd, LandingRuns,
};
use bongos_workflow::shipped::REVIEW_GRAPH_EDIT;
use bongos_workflow_model::InputValue;
use futures::executor::block_on;
use futures::future::BoxFuture;
use tempfile::TempDir;

use crate::review_checks::{
    GRAPH_REVIEW_CHECK, GRAPH_SETTINGS_CHECK, GraphReview, GraphSettings, GraphSettingsCheck,
    REVIEW_NOT_REQUIRED, REVIEW_TEXT_FIELD, review_workflow, settings_problems,
};
use crate::test_support::{PROJECT_ID, PROJECT_TITLE, now, project_with, task_toml};

/// A review the fake started: its workflow, its request, and whether the change's new task was
/// in its snapshot while it ran.
#[derive(Debug, Clone)]
struct Started {
    workflow: String,
    change: ChangeRun,
    saw_the_change: bool,
}

/// Starts nothing: every review ends as `end`, and each is recorded.
struct Reviews {
    end: LandingRunEnd,
    started: Arc<Mutex<Vec<Started>>>,
}

impl LandingRuns for Reviews {
    fn run(&self, _: &str, _: &str) -> BoxFuture<'static, LandingRunEnd> {
        panic!("graph-review never starts a run on a task")
    }

    fn run_on_change(
        &self,
        workflow: &str,
        change: ChangeRun,
    ) -> BoxFuture<'static, LandingRunEnd> {
        let saw_the_change = change
            .snapshot
            .join("definitions/tasks/run/tasks/d/task.toml")
            .is_file();
        self.started.lock().unwrap().push(Started {
            workflow: workflow.to_string(),
            change,
            saw_the_change,
        });
        let end = self.end.clone();
        Box::pin(async move { end })
    }
}

/// Makes every review end as `end`; what they were started with.
fn reviews_end(wiring: &EngineWiring, end: LandingRunEnd) -> Arc<Mutex<Vec<Started>>> {
    let started: Arc<Mutex<Vec<Started>>> = Arc::default();
    wiring.set_landing_runs(Some(Arc::new(Reviews {
        end,
        started: started.clone(),
    })));
    started
}

/// The project's `project.toml` with `tables` after it.
fn project_toml(tables: &str) -> String {
    format!("schema = 1\nid = \"{PROJECT_ID}\"\ntitle = \"{PROJECT_TITLE}\"\n{tables}")
}

/// The test project, `project.toml` holding `tables` on master, with both checks.
fn project(root: &TempDir, tables: &str) -> ProjectRepo {
    project_over(root, tables, &Arc::default())
}

/// [`project`] whose review check starts its runs through `wiring`.
fn project_over(root: &TempDir, tables: &str, wiring: &Arc<EngineWiring>) -> ProjectRepo {
    let repo = project_with(root, &[("project.toml", &project_toml(tables))]);
    repo.add_landing_check(Arc::new(GraphReview::new(wiring.clone())));
    repo.add_landing_check(Arc::new(GraphSettingsCheck));
    repo
}

fn planner() -> Author {
    let mut author = Author::workflow("planner");
    author.run = Some("01900000-0000-7000-8000-000000000701".to_string());
    author.step = Some("plan".to_string());
    author
}

/// A change of `repo` by `author` named `name` that adds the task `d` under `run`, and writes
/// `more` (paths under `definitions/`).
fn change(repo: &ProjectRepo, name: &str, author: &Author, more: &[(&str, String)]) -> String {
    let mut files = vec![("tasks/run/tasks/d/task.toml", task_toml("d", "Goal d", ""))];
    files.extend(more.iter().map(|(path, text)| (*path, text.clone())));
    block_on(async {
        let copy = repo
            .create_working_copy(name, "work/", author, now())
            .await
            .unwrap();
        for (path, text) in files {
            let path = copy.path.join("definitions").join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        copy.change_id
    })
}

fn land(repo: &ProjectRepo, change_id: &str, author: &Author, mode: LandMode) -> LandingResult {
    let request = LandRequest {
        meta: ChangeMeta::new("graph: add d", author.clone()),
        mode,
    };
    block_on(repo.land_now(change_id, request, now())).unwrap()
}

/// The outcome of `check` in a check-only landing of `change_id`.
fn checked(repo: &ProjectRepo, change_id: &str, author: &Author, check: &str) -> CheckOutcome {
    match land(repo, change_id, author, LandMode::CheckOnly) {
        LandingResult::Checked { checks, .. } => {
            checks
                .into_iter()
                .find(|result| result.check == check)
                .unwrap_or_else(|| panic!("no check {check}"))
                .outcome
        }
        other => panic!("expected the results of the checks, got {other:?}"),
    }
}

const REQUIRED: &str = "\n[graph]\nrequire_review = true\n";

#[test]
fn a_required_review_that_says_revise_refuses_the_landing_with_its_text_and_no_person() {
    let root = TempDir::new().unwrap();
    let wiring = Arc::new(EngineWiring::new());
    let repo = project_over(&root, REQUIRED, &wiring);
    let started = reviews_end(
        &wiring,
        LandingRunEnd::Failed("revise: the review asks for changes: split d into two".to_string()),
    );
    let author = planner();
    let change_id = change(&repo, "revised", &author, &[]);

    let result = land(&repo, &change_id, &author, LandMode::Land);

    // Refused by the check before the approval step: nobody is asked.
    let LandingResult::Refused { reasons } = result else {
        panic!("expected a refusal, got {result:?}");
    };
    assert_eq!(
        reasons,
        [LandingRefusal::Check {
            check: GRAPH_REVIEW_CHECK.to_string(),
            message: format!(
                "workflow {REVIEW_GRAPH_EDIT} failed: revise: the review asks for changes: split d \
                 into two"
            ),
            failure: CheckFailure::Other,
        }]
    );
    let started = started.lock().unwrap().clone();
    assert_eq!(started.len(), 1);
    let review = &started[0];
    assert_eq!(review.workflow, REVIEW_GRAPH_EDIT);
    assert_eq!(review.change.project, PROJECT_ID);
    assert_eq!(
        review.change.failure_text.as_deref(),
        Some(REVIEW_TEXT_FIELD)
    );
    assert!(review.saw_the_change, "the review reads the change's tree");
    for input in [
        CHANGE_TREE_INPUT,
        CHANGE_MASTER_INPUT,
        CHANGE_SUBJECT_INPUT,
        CHANGE_SUMMARY_INPUT,
    ] {
        assert!(
            matches!(review.change.inputs.get(input), Some(InputValue::Text(text)) if !text.is_empty()),
            "{input}: {:?}",
            review.change.inputs
        );
    }
    assert_eq!(
        review.change.inputs[CHANGE_SUBJECT_INPUT],
        InputValue::Text("graph: add d".to_string())
    );
}

#[test]
fn a_required_review_that_says_ship_passes() {
    let root = TempDir::new().unwrap();
    let wiring = Arc::new(EngineWiring::new());
    let repo = project_over(
        &root,
        "\n[graph]\nrequire_review = true\nreview_workflow = \"our review\"\n",
        &wiring,
    );
    let started = reviews_end(&wiring, LandingRunEnd::Succeeded);
    let author = planner();
    let change_id = change(&repo, "shipped", &author, &[]);
    let outcome = checked(&repo, &change_id, &author, GRAPH_REVIEW_CHECK);
    assert_eq!(outcome, CheckOutcome::Pass);
    let started = started.lock().unwrap();
    assert_eq!(started.len(), 1);
    assert_eq!(started[0].workflow, "our review");
}

#[test]
fn no_review_runs_when_it_is_not_required_or_no_workflow_wrote_the_change() {
    let wiring = Arc::new(EngineWiring::new());
    let started = reviews_end(&wiring, LandingRunEnd::Failed("never".to_string()));

    // Off by default.
    let root = TempDir::new().unwrap();
    let repo = project_over(&root, "", &wiring);
    let author = planner();
    let change_id = change(&repo, "off", &author, &[]);
    let off = checked(&repo, &change_id, &author, GRAPH_REVIEW_CHECK);

    // On, but an agent wrote the change.
    let root = TempDir::new().unwrap();
    let repo = project_over(&root, REQUIRED, &wiring);
    let agent = Author::agent("helper");
    let change_id = change(&repo, "by-agent", &agent, &[]);
    let by_agent = checked(&repo, &change_id, &agent, GRAPH_REVIEW_CHECK);

    // On in master: the change turning it off for itself is still reviewed.
    let root = TempDir::new().unwrap();
    let repo = project_over(&root, REQUIRED, &wiring);
    let change_id = change(
        &repo,
        "self-exempt",
        &author,
        &[(
            "project.toml",
            project_toml("\n[graph]\nrequire_review = false\n"),
        )],
    );
    let self_exempt = checked(&repo, &change_id, &author, GRAPH_REVIEW_CHECK);

    assert_eq!(off, CheckOutcome::Pass);
    assert_eq!(by_agent, CheckOutcome::Pass);
    assert_eq!(
        self_exempt,
        CheckOutcome::fail(format!("workflow {REVIEW_GRAPH_EDIT} failed: never"))
    );
    assert_eq!(
        started.lock().unwrap().len(),
        1,
        "only the last was reviewed"
    );

    let required = GraphSettings {
        require_review: true,
        ..GraphSettings::default()
    };
    assert_eq!(
        review_workflow(AuthorKind::Workflow, &GraphSettings::default()),
        Err(REVIEW_NOT_REQUIRED)
    );
    assert_eq!(
        review_workflow(AuthorKind::Agent, &required),
        Err(REVIEW_NOT_REQUIRED)
    );
    assert_eq!(
        review_workflow(AuthorKind::Workflow, &required),
        Ok(REVIEW_GRAPH_EDIT)
    );
}

#[test]
fn graph_review_applies_only_to_changes_touching_tasks() {
    let mut summary = bongos_project_repo_model::ChangeSummary::default();
    assert!(!GraphReview::new(Arc::default()).applies(&summary));
    summary.tasks_redefined.push("a".to_string());
    assert!(GraphReview::new(Arc::default()).applies(&summary));
}

fn parsed(tables: &str) -> ProjectFile {
    toml::from_str(&project_toml(tables)).unwrap()
}

#[test]
fn graph_settings_accepts_the_defaults_and_well_formed_tables() {
    assert_eq!(GraphSettings::of(&parsed("")), Ok(GraphSettings::default()));
    assert_eq!(GraphSettings::default().review_workflow, REVIEW_GRAPH_EDIT);
    assert!(!GraphSettings::default().require_review);
    let full = parsed(
        "\n[graph]\nrequire_review = true\nreview_workflow = \"our review\"\n\n\
         [rebalance]\non_landing = true\nmax_size = 12\nworkflow = \"rebalance\"\nreport_top_tags = 5\n",
    );
    assert_eq!(settings_problems(&full), Vec::<String>::new());
    assert_eq!(
        GraphSettings::of(&full),
        Ok(GraphSettings {
            require_review: true,
            review_workflow: "our review".to_string(),
        })
    );
    assert_eq!(
        settings_problems(&parsed("\n[graph]\n\n[rebalance]\n")),
        Vec::<String>::new()
    );
}

#[test]
fn graph_settings_refuses_wrong_types_unknown_keys_and_sizes_not_above_zero() {
    let cases = [
        (
            "\n[graph]\nrequire_review = \"yes\"\n",
            "[graph] require_review must be true or false",
        ),
        (
            "\n[graph]\nreview_workflow = 3\n",
            "[graph] review_workflow must be the name of a workflow",
        ),
        (
            "\n[graph]\nreview_workflow = \"  \"\n",
            "[graph] review_workflow must be the name of a workflow",
        ),
        (
            "\n[graph]\nrequire_reviews = true\n",
            "[graph] has no key \"require_reviews\"; it takes require_review, review_workflow",
        ),
        ("\ngraph = true\n", "[graph] must be a table"),
        (
            "\n[rebalance]\nmax_size = 0\n",
            "project.toml [rebalance] max_size: must be a whole number of at least 1",
        ),
        (
            "\n[rebalance]\nreport_top_tags = -2\n",
            "project.toml [rebalance] report_top_tags: must be a whole number of at least 0",
        ),
        (
            "\n[rebalance]\nmax_size = 1.5\n",
            "project.toml [rebalance] max_size: must be a whole number of at least 1",
        ),
        (
            "\n[rebalance]\non_landing = 1\n",
            "project.toml [rebalance] on_landing: must be true or false",
        ),
        (
            "\n[rebalance]\nworkflow = false\n",
            "project.toml [rebalance] workflow: must be a workflow name",
        ),
        (
            "\n[rebalance]\nsize = 3\n",
            "project.toml [rebalance] size: is not a key of this table",
        ),
        (
            "\nrebalance = 3\n",
            "project.toml [rebalance]: must be a table",
        ),
    ];
    for (tables, expected) in cases {
        assert_eq!(settings_problems(&parsed(tables)), [expected], "{tables}");
    }
    assert!(GraphSettings::of(&parsed("\n[graph]\nrequire_review = 1\n")).is_err());
}

#[test]
fn graph_settings_refuses_a_change_with_a_bad_graph_table_in_the_queue() {
    let root = TempDir::new().unwrap();
    let repo = project(&root, "");
    let agent = Author::agent("helper");
    let good = change(&repo, "good", &agent, &[]);
    let bad = change(
        &repo,
        "bad",
        &agent,
        &[(
            "project.toml",
            project_toml("\n[graph]\nrequire_review = \"no\"\n"),
        )],
    );
    assert_eq!(
        checked(&repo, &good, &agent, GRAPH_SETTINGS_CHECK),
        CheckOutcome::Pass
    );
    assert_eq!(
        checked(&repo, &bad, &agent, GRAPH_SETTINGS_CHECK),
        CheckOutcome::fail("[graph] require_review must be true or false")
    );
}

#[test]
fn the_rule_set_judges_the_graph_tables_of_a_tree_as_graph_settings_does() {
    use bongos_project_repo::{
        CheckSettings, DefinitionRuleSet, OwnedTreeFiles, outcome_diagnostics,
    };

    use crate::review_checks::settings_outcome;

    let files = |tables: &str| {
        OwnedTreeFiles::from_files(
            [
                ("project.toml", project_toml(tables)),
                (
                    "task.toml",
                    "schema = 1\nid = \"g1\"\ngoal = \"Invoicing\"\nkind = \"other\"\n\
                     created = 2026-01-01T10:00:00Z\n"
                        .to_string(),
                ),
            ]
            .map(|(path, text)| (path.to_string(), text.into_bytes())),
        )
    };
    let mut set = DefinitionRuleSet::default();
    crate::contribute(
        &mut set,
        &bongos_project_repo::RuleContext::new(CheckSettings::empty()),
    );
    assert_eq!(
        set.tree_checks()
            .iter()
            .map(|check| check.name.as_str())
            .collect::<Vec<_>>(),
        [GRAPH_SETTINGS_CHECK]
    );

    let bad = files("\n[graph]\nrequire_review = \"yes\"\n");
    let found = set.tree_diagnostics(&bad.view());
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].rule, GRAPH_SETTINGS_CHECK);
    assert_eq!(
        found[0].message,
        "[graph] require_review must be true or false"
    );
    assert!(found[0].machine.is_none());
    let project = bad
        .view()
        .definitions()
        .and_then(|tree| tree.project)
        .unwrap();
    assert_eq!(
        outcome_diagnostics(GRAPH_SETTINGS_CHECK, &settings_outcome(&project)),
        found
    );

    assert!(set.tree_diagnostics(&files("").view()).is_empty());
    let broken = OwnedTreeFiles::from_files([("project.toml".to_string(), b"= not toml".to_vec())]);
    assert!(set.tree_diagnostics(&broken.view()).is_empty());
}

/// What the `graph-settings` tree check prints, byte for byte: each refusal line of the landing
/// check is one finding with no file, no line and no machine dependence, and as a problem it is
/// the text it always was.
#[test]
fn the_graph_settings_tree_check_prints_the_text_the_landing_check_does() {
    use bongos_project_repo::{CheckSettings, DefinitionRuleSet, OwnedTreeFiles, RuleContext};

    let mut set = DefinitionRuleSet::default();
    crate::contribute(&mut set, &RuleContext::new(CheckSettings::empty()));
    let tables = "\n[graph]\nrequire_review = \"yes\"\nbogus = 1\n";
    let files = OwnedTreeFiles::from_files(
        [
            ("project.toml", project_toml(tables)),
            (
                "task.toml",
                "schema = 1\nid = \"g1\"\ngoal = \"Invoicing\"\nkind = \"other\"\n\
                 created = 2026-01-01T10:00:00Z\n"
                    .to_string(),
            ),
        ]
        .map(|(path, text)| (path.to_string(), text.into_bytes())),
    );
    let found = set.tree_diagnostics(&files.view());
    let project: ProjectFile = toml::from_str(&project_toml(tables)).unwrap();
    let lines = settings_problems(&project);
    assert!(!lines.is_empty());
    assert_eq!(found.len(), lines.len(), "{found:?}");
    for (diagnostic, line) in found.iter().zip(&lines) {
        assert_eq!(diagnostic.rule, GRAPH_SETTINGS_CHECK);
        assert_eq!(diagnostic.file, "");
        assert_eq!(diagnostic.span, None);
        assert_eq!(diagnostic.machine, None);
        assert_eq!(&diagnostic.message, line);
        assert_eq!(diagnostic.to_problem().reason, *line);
    }
    assert!(
        found
            .iter()
            .any(|diagnostic| diagnostic.message == "[graph] require_review must be true or false")
    );
}
