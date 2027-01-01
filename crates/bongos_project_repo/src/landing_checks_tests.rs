use std::sync::Arc;

use bongos_project_repo_model::{Author, ChangeMeta};
use bongos_work_model::TodoState;
use futures::channel::oneshot;
use futures::executor::block_on;
use tempfile::TempDir;

use crate::LandingCheck as _;

use crate::builtin_checks::{schema_check, schema_check_files};
use crate::check_fakes::FakeCheck;
use crate::test_support::{
    PROJECT_TOML, add_task, fixture_project, land, land_as, landed, main_commit, new_copy, person,
    request, run_git, start, task_with_todos, write_definition,
};
use crate::{CheckOutcome, CheckPhase, DefinitionRuleSet, LandMode, LandRequest, LandingResult};

fn check_only(repo: &crate::ProjectRepo, copy: &crate::WorkingCopy) -> LandingResult {
    block_on(land_as(
        &repo,
        &copy.change_id,
        LandRequest {
            meta: ChangeMeta::new("check", copy_author()),
            mode: LandMode::CheckOnly,
        },
        start(),
    ))
    .unwrap()
}

fn copy_author() -> Author {
    Author::agent("chat 1")
}

fn refusals(result: LandingResult) -> Vec<String> {
    match result {
        LandingResult::Refused { reasons } => reasons.iter().map(ToString::to_string).collect(),
        other => panic!("expected a refusal, got {other:?}"),
    }
}

fn waiting(result: LandingResult) -> String {
    match result {
        LandingResult::NoVerdict { reason } => reason.to_string(),
        other => panic!("expected no verdict, got {other:?}"),
    }
}

#[test]
fn a_landing_checks_entry_with_phase_amending_is_refused_by_the_schema_check() {
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    let author = copy_author();
    let copy = new_copy(&repo, "amber-otter-0001", &author);
    write_definition(
        &copy,
        "project.toml",
        &format!(
            "{PROJECT_TOML}\n[[landing.checks]]\nname = \"rebalance-mine\"\nphase = \"amending\"\n\
             run = {{ workflow = \"rebalance\" }}\n"
        ),
    );
    let old = main_commit(&repo);
    let reasons = refusals(land(&repo, &copy, &author));
    assert!(
        reasons
            .iter()
            .any(|reason| reason.starts_with("schema:") && reason.contains("phase \"amending\"")),
        "{reasons:?}"
    );
    assert_eq!(main_commit(&repo), old);
}

#[test]
fn a_slow_check_on_one_change_does_not_hold_up_another_landing() {
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    let slow = Arc::new(FakeCheck::new("slow", CheckPhase::BeforeQueue));
    let (started_tx, started_rx) = oneshot::channel();
    let (release_tx, release_rx) = oneshot::channel();
    *slow.gate.lock() = Some((started_tx, release_rx));
    repo.add_landing_check(slow.clone());
    let author = copy_author();
    let first = new_copy(&repo, "amber-otter-0001", &author);
    let second = new_copy(&repo, "calm-heron-0002", &author);
    add_task(&first, "alpha", "a1");
    add_task(&second, "beta", "b1");

    let land_first = land_as(&repo, &first.change_id, request("first", &author), start());
    let land_second = async {
        started_rx.await.unwrap();
        // The first change's slow check is running: the second lands meanwhile.
        let result = land_as(
            &repo,
            &second.change_id,
            request("second", &author),
            start(),
        )
        .await;
        release_tx.send(()).unwrap();
        result
    };
    let (first_result, second_result) = block_on(async { futures::join!(land_first, land_second) });
    let second_commit = landed(second_result.unwrap());
    let first_commit = landed(first_result.unwrap());
    assert_eq!(main_commit(&repo), first_commit);
    assert_eq!(
        run_git(&repo, &["rev-parse", &format!("{first_commit}^")]),
        second_commit
    );
    // The first change's tree moved under its slow check, which ran again on the rebased tree.
    let seen = slow.seen.lock().clone();
    assert_eq!(seen.len(), 3, "{seen:?}");
    assert_eq!(
        seen.last().unwrap().tree,
        run_git(&repo, &["rev-parse", "main^{tree}"])
    );
}

#[test]
fn a_land_asked_while_a_check_of_the_change_runs_waits_for_it_and_lands() {
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    let slow = Arc::new(FakeCheck::new("slow", CheckPhase::BeforeQueue));
    let (started_tx, started_rx) = oneshot::channel();
    let (release_tx, release_rx) = oneshot::channel();
    *slow.gate.lock() = Some((started_tx, release_rx));
    repo.add_landing_check(slow);
    let author = copy_author();
    let copy = new_copy(&repo, "amber-otter-0001", &author);
    add_task(&copy, "alpha", "a1");
    let mut events = repo.landing_events();

    let checking = land_as(
        &repo,
        &copy.change_id,
        LandRequest {
            meta: ChangeMeta::new("check", author.clone()),
            mode: LandMode::CheckOnly,
        },
        start(),
    );
    let landing = async {
        started_rx.await.unwrap();
        let mut land = std::pin::pin!(land_as(
            &repo,
            &copy.change_id,
            request("land", &author),
            start()
        ));
        // The check holds the change: the land waits instead of answering "already landing".
        assert!(futures::poll!(land.as_mut()).is_pending());
        release_tx.send(()).unwrap();
        land.await
    };
    let (checked, landed_result) = block_on(async { futures::join!(checking, landing) });
    assert!(
        matches!(checked.unwrap(), LandingResult::Checked { .. }),
        "the check ends with its own result"
    );
    let commit = landed(landed_result.unwrap());
    assert_eq!(main_commit(&repo), commit);
    let ended = std::iter::from_fn(|| events.try_recv().ok())
        .filter(|(change, _)| *change == copy.change_id)
        .any(|(_, event)| {
            event
                == crate::LandingEvent::Landed {
                    commit: commit.clone(),
                }
        });
    assert!(ended, "the land reports its end");
}

#[test]
fn a_result_for_another_tree_is_never_counted_and_no_verdict_is_retried() {
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    let counting = Arc::new(FakeCheck::new("counting", CheckPhase::BeforeQueue));
    repo.add_landing_check(counting.clone());
    let unsure = Arc::new(
        FakeCheck::new("unsure", CheckPhase::BeforeQueue)
            .answering(vec![CheckOutcome::no_verdict("not sure yet")]),
    );
    repo.add_landing_check(unsure.clone());
    let author = copy_author();
    let copy = new_copy(&repo, "amber-otter-0001", &author);
    add_task(&copy, "alpha", "a1");

    let LandingResult::Checked {
        tree: first_tree,
        checks,
    } = check_only(&repo, &copy)
    else {
        panic!("expected check results");
    };
    assert!(checks.iter().any(|result| result.check == "unsure"
        && matches!(result.outcome, CheckOutcome::NoVerdict { .. })));
    // The same tree again: the stored pass is used, the no verdict is tried again.
    let LandingResult::Checked { tree, .. } = check_only(&repo, &copy) else {
        panic!("expected check results");
    };
    assert_eq!(tree, first_tree);
    assert_eq!(counting.calls(), 1);
    assert_eq!(unsure.calls(), 2);

    // Another tree: the result stored for the first tree is not counted for it.
    // Committed by the check's first step.
    add_task(&copy, "gamma", "c1");
    let LandingResult::Checked {
        tree: second_tree, ..
    } = check_only(&repo, &copy)
    else {
        panic!("expected check results");
    };
    assert_ne!(second_tree, first_tree);
    assert_eq!(counting.calls(), 2);
    let on_first = repo.check_results_on(&copy.change_id, &first_tree).unwrap();
    let on_second = repo
        .check_results_on(&copy.change_id, &second_tree)
        .unwrap();
    assert!(on_first.iter().any(|result| result.check == "counting"));
    assert!(on_second.iter().any(|result| result.check == "counting"));
    assert!(on_second.iter().all(|result| result.tree == second_tree));
}

#[test]
fn a_task_started_while_the_change_waits_is_refused() {
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    let unsure = Arc::new(
        FakeCheck::new("unsure", CheckPhase::BeforeQueue)
            .answering(vec![CheckOutcome::no_verdict("not sure yet")]),
    );
    repo.add_landing_check(unsure);
    let author = copy_author();
    let copy = new_copy(&repo, "amber-otter-0001", &author);
    // Retags `backfill`, which nobody has started yet.
    write_definition(
        &copy,
        "tasks/backfill/task.toml",
        &crate::test_support::definition_toml(
            "l1",
            "Backfill",
            "other",
            &[("t1", "implement"), ("t2", "review"), ("t3", "check")],
        )
        .replace(
            "kind = \"other\"\n",
            "kind = \"other\"\nareas = [\"billing\"]\n",
        ),
    );
    assert_eq!(waiting(land(&repo, &copy, &author)), "unsure: not sure yet");
    let passed = repo.check_results(&copy.change_id).unwrap();
    assert!(
        passed
            .iter()
            .any(|result| result.check == "started-unchanged"
                && result.outcome == CheckOutcome::Pass)
    );

    // While it waits, the task is started.
    repo.writer_or_error()
        .unwrap()
        .transact(|tx| tx.set_task("l1", task_with_todos(&[("t1", TodoState::Done)])))
        .unwrap();
    let reasons = refusals(land(&repo, &copy, &author));
    assert!(
        reasons
            .iter()
            .any(|reason| reason.starts_with("started-unchanged:") && reason.contains("backfill")),
        "{reasons:?}"
    );
}

#[test]
fn a_nested_group_branch_is_refused_and_a_project_without_one_lands_unchanged() {
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    let author = copy_author();
    let copy = new_copy(&repo, "amber-otter-0001", &author);
    add_task(&copy, "gamma", "c1");
    let LandingResult::Checked { checks, .. } = check_only(&repo, &copy) else {
        panic!("expected check results");
    };
    assert!(
        checks
            .iter()
            .any(|result| result.check == "group-branches" && result.outcome == CheckOutcome::Pass),
        "{checks:?}"
    );

    // A branch on the top group and on a task below it.
    let branch = "\n[group_branch]\nname = \"feature\"\n";
    write_definition(
        &copy,
        "task.toml",
        &format!(
            "{}{branch}",
            crate::test_support::definition_toml("g1", "Invoicing", "other", &[])
        ),
    );
    write_definition(
        &copy,
        "tasks/report/task.toml",
        &format!(
            "{}{branch}",
            crate::test_support::definition_toml("l2", "Report", "other", &[])
        ),
    );
    let reasons = refusals(land(&repo, &copy, &author));
    assert!(
        reasons
            .iter()
            .any(|reason| reason.starts_with("group-branches:")),
        "{reasons:?}"
    );
}

/// A prefetch that answers the finish facts `started` (group ids), or fails when `fail` is set,
/// and keeps the branch groups of each tree it was handed.
#[derive(Default)]
struct FakeFinishes {
    started: Vec<String>,
    fail: bool,
    seen: parking_lot::Mutex<Vec<Vec<String>>>,
}

struct StartedFinishes(Vec<String>);

impl crate::LiveSource for StartedFinishes {
    fn name(&self) -> &str {
        "fake-groups"
    }

    fn started(&self, _task_id: &str) -> bool {
        false
    }

    fn group_finish_started(&self, group_id: &str) -> bool {
        self.0.iter().any(|id| id == group_id)
    }
}

impl crate::LivePrefetch for FakeFinishes {
    fn fetch(
        &self,
        _repo: &crate::ProjectRepo,
        new: &bongos_project_repo_model::DefinitionTree,
    ) -> futures::future::BoxFuture<'static, anyhow::Result<Arc<dyn crate::LiveSource>>> {
        let groups = new
            .nodes()
            .into_iter()
            .filter(|node| node.definition.group_branch.is_some())
            .map(|node| node.definition.id.clone())
            .collect();
        self.seen.lock().push(groups);
        let answer: anyhow::Result<Arc<dyn crate::LiveSource>> = if self.fail {
            Err(anyhow::anyhow!("the group records could not be read"))
        } else {
            Ok(Arc::new(StartedFinishes(self.started.clone())))
        };
        Box::pin(futures::future::ready(answer))
    }
}

/// Lands the branch group `feature` (`f1`) with the child `a` (`a1`) under the top group.
fn with_branch_group(repo: &crate::ProjectRepo) {
    let author = person();
    let setup = new_copy(repo, "amber-otter-0001", &author);
    write_definition(
        &setup,
        "tasks/feature/task.toml",
        &format!(
            "{}\n[group_branch]\nname = \"feature\"\n",
            crate::test_support::definition_toml("f1", "Feature", "other", &[])
        ),
    );
    write_definition(
        &setup,
        "tasks/feature/tasks/a/task.toml",
        &crate::test_support::definition_toml("a1", "a", "other", &[]),
    );
    landed(land(repo, &setup, &author));
}

fn add_child(repo: &crate::ProjectRepo) -> crate::WorkingCopy {
    let copy = new_copy(repo, "calm-heron-0002", &person());
    write_definition(
        &copy,
        "tasks/feature/tasks/b/task.toml",
        &crate::test_support::definition_toml("b1", "b", "other", &[]),
    );
    copy
}

#[test]
fn a_child_added_after_the_group_finish_started_is_refused_with_the_prefetched_fact() {
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    with_branch_group(&repo);
    let finishes = Arc::new(FakeFinishes {
        started: vec!["f1".to_string()],
        ..FakeFinishes::default()
    });
    repo.add_live_prefetch(finishes.clone());
    let old = main_commit(&repo);
    let copy = add_child(&repo);
    let reasons = refusals(land(&repo, &copy, &person()));
    let expected = bongos_project_repo_model::checks::group_finish_has_started("feature");
    assert!(
        reasons
            .iter()
            .any(|reason| reason.starts_with("group-branches:") && reason.contains(&expected)),
        "{reasons:?}"
    );
    assert_eq!(main_commit(&repo), old);
    // The facts were read for the new tree's branch groups, before the checks ran.
    let seen = finishes.seen.lock().clone();
    assert!(!seen.is_empty());
    assert!(
        seen.iter().all(|groups| groups == &vec!["f1".to_string()]),
        "{seen:?}"
    );
}

#[test]
fn a_failed_read_of_the_prefetched_facts_fails_the_landing() {
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    with_branch_group(&repo);
    repo.add_live_prefetch(Arc::new(FakeFinishes {
        fail: true,
        ..FakeFinishes::default()
    }));
    let old = main_commit(&repo);
    let copy = add_child(&repo);
    let error = block_on(land_as(
        &repo,
        &copy.change_id,
        request("land it", &person()),
        start(),
    ))
    .unwrap_err();
    assert!(
        format!("{error:#}").contains("the group records could not be read"),
        "{error:#}"
    );
    assert_eq!(main_commit(&repo), old);
}

#[test]
fn a_secret_pattern_in_changed_text_is_refused_without_quoting_it() {
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    let author = person();
    let copy = new_copy(&repo, "amber-otter-0001", &author);
    let secret = "AKIAABCDEFGHIJKLMNOP";
    write_definition(
        &copy,
        "documents/notes.md",
        &format!("deploy with {secret}\n"),
    );
    let reasons = refusals(land(&repo, &copy, &author));
    assert_eq!(reasons.len(), 1, "{reasons:?}");
    assert!(reasons[0].starts_with("secrets: definitions/documents/notes.md:1"));
    assert!(!reasons[0].contains(secret));
}

#[test]
fn a_disabled_built_in_does_not_run_and_the_always_on_ones_cannot_be_disabled() {
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    let author = person();
    let setup = new_copy(&repo, "amber-otter-0001", &author);
    write_definition(
        &setup,
        "project.toml",
        &format!("{PROJECT_TOML}\n[[landing.checks]]\nname = \"secrets\"\nenabled = false\n"),
    );
    landed(land(&repo, &setup, &author));
    let copy = new_copy(&repo, "calm-heron-0002", &author);
    write_definition(&copy, "documents/notes.md", "AKIAABCDEFGHIJKLMNOP\n");
    landed(land(&repo, &copy, &author));

    let refused = new_copy(&repo, "dark-ibis-0003", &author);
    write_definition(
        &refused,
        "project.toml",
        &format!("{PROJECT_TOML}\n[[landing.checks]]\nname = \"schema\"\nenabled = false\n"),
    );
    let reasons = refusals(land(&repo, &refused, &author));
    assert!(reasons[0].contains("cannot be disabled"), "{reasons:?}");
}

#[test]
fn a_landing_without_a_subject_takes_one_generated_from_the_change() {
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    let author = person();
    let copy = new_copy(&repo, "amber-otter-0001", &author);
    add_task(&copy, "alpha", "a1");
    let commit = landed(
        block_on(land_as(
            &repo,
            &copy.change_id,
            request("", &author),
            start(),
        ))
        .unwrap(),
    );
    assert_eq!(
        run_git(&repo, &["log", "-1", "--format=%s", &commit]),
        "Add 1 task"
    );
}

/// A folder validator that accepts every file.
fn accept_any() -> crate::FolderValidator {
    crate::FolderValidator::new("accept_any", |_, _, _| Vec::new())
}

#[cfg(unix)]
fn write_script(copy: &crate::WorkingCopy, relative: &str, text: &str) {
    use std::os::unix::fs::PermissionsExt as _;
    write_definition(copy, relative, text);
    let path = copy.path.join("definitions").join(relative);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(unix)]
#[test]
fn a_script_check_passes_on_exit_0_fails_on_1_and_gives_no_verdict_otherwise() {
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    repo.add_definition_rules(|rules| rules.add_folder_validator("checks", accept_any()));
    let author = person();
    let setup = new_copy(&repo, "amber-otter-0001", &author);
    write_script(
        &setup,
        "checks/verdict.sh",
        "#!/bin/sh\ncode=$(cat \"$1/definitions/documents/exit.txt\" 2>/dev/null || echo 0)\n\
         case \"$2\" in *tasks_added*) ;; *) echo \"no summary\"; exit 4;; esac\n\
         echo \"verdict $code\"\nexit \"$code\"\n",
    );
    write_script(
        &setup,
        "checks/broken.sh",
        "#!/nonexistent/interpreter\nexit 0\n",
    );
    write_definition(
        &setup,
        "project.toml",
        &format!(
            "{PROJECT_TOML}\n[[landing.checks]]\nname = \"verdict\"\n\
             run = {{ script = \"checks/verdict.sh\" }}\n\n[[landing.checks]]\nname = \"broken\"\n\
             applies = {{ paths = [\"definitions/documents/broken/**\"] }}\n\
             run = {{ script = \"checks/broken.sh\" }}\n"
        ),
    );
    // Master has no declarations yet, so the change that adds them lands unchecked by them.
    landed(land(&repo, &setup, &author));

    let with_exit = |name: &str, code: &str| {
        let copy = new_copy(&repo, name, &author);
        write_definition(&copy, "documents/exit.txt", code);
        copy
    };
    let pass = with_exit("bold-crane-0002", "0\n");
    landed(land(&repo, &pass, &author));
    let fail = with_exit("calm-heron-0003", "1\n");
    assert_eq!(
        refusals(land(&repo, &fail, &author)),
        vec!["verdict: checks/verdict.sh: verdict 1".to_string()]
    );
    let other = with_exit("dark-ibis-0004", "3\n");
    let reason = waiting(land(&repo, &other, &author));
    assert!(
        reason.starts_with("verdict: checks/verdict.sh exited with 3"),
        "{reason}"
    );
    let broken = with_exit("eager-lark-0005", "0\n");
    write_definition(&broken, "documents/broken/x.md", "x\n");
    let reason = waiting(land(&repo, &broken, &author));
    assert!(
        reason.starts_with("broken: checks/broken.sh could not run"),
        "{reason}"
    );
}

#[cfg(unix)]
#[test]
fn a_hung_script_check_is_stopped_with_no_verdict_and_runs_again_on_the_next_try() {
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    repo.add_definition_rules(|rules| rules.add_folder_validator("checks", accept_any()));
    let author = person();
    let ready = root.path().join("ready");
    let setup = new_copy(&repo, "amber-otter-0001", &author);
    write_script(
        &setup,
        "checks/slow.sh",
        &format!(
            "#!/bin/sh\n[ -f '{}' ] && exit 0\nexec sleep 600\n",
            ready.display()
        ),
    );
    write_definition(
        &setup,
        "project.toml",
        &format!(
            "{PROJECT_TOML}\n[[landing.checks]]\nname = \"slow\"\n\
             run = {{ script = \"checks/slow.sh\" }}\n"
        ),
    );
    landed(land(&repo, &setup, &author));

    let copy = new_copy(&repo, "bold-crane-0002", &author);
    add_task(&copy, "alpha", "a1");
    // The script hangs until its time is up.
    repo.set_timer(crate::check_fakes::elapsed_timer());
    let reason = waiting(land(&repo, &copy, &author));
    assert!(
        reason.starts_with("slow: checks/slow.sh ran longer than 600 seconds and was stopped"),
        "{reason}"
    );
    // The no verdict is not kept: the same tree runs the script again, which now ends.
    repo.set_timer(crate::check_fakes::ManualTimer::default().timer());
    std::fs::write(&ready, "").unwrap();
    landed(land(&repo, &copy, &author));
}

/// A folder validator that refuses a file whose text is `bad`.
fn refuse_bad() -> crate::FolderValidator {
    crate::FolderValidator::new("refuse_bad", |path, text, _| {
        if text == "bad" {
            vec![bongos_project_repo_model::Diagnostic::new(
                path.to_string_lossy(),
                "rejected",
            )]
        } else {
            Vec::new()
        }
    })
}

/// The fixture project's definitions as a tree with the folder `notes` holding a bad and a good
/// file and the folder `scratch` holding one, and the folder files the `notes` rule reads.
fn rule_tree() -> crate::builtin_checks::TreeFacts {
    let mut entries = Vec::new();
    let mut files = Vec::new();
    for (path, text) in crate::test_support::fixture_definitions() {
        entries.push(tree_entry(&format!("definitions/{path}")));
        let name = path.rsplit('/').next().unwrap_or(path);
        if name == "project.toml" || name == "task.toml" {
            files.push((
                bongos_project_repo_model::RelPath::new(path).unwrap(),
                text.into_bytes(),
            ));
        }
    }
    let folder_files = vec![
        ("notes/bad.txt".to_string(), b"bad".to_vec()),
        ("notes/ok.txt".to_string(), b"ok".to_vec()),
    ];
    for path in ["notes/bad.txt", "notes/ok.txt", "scratch/x.txt"] {
        entries.push(tree_entry(&format!("definitions/{path}")));
    }
    let definitions = bongos_project_repo_model::DefinitionTree::parse_files(files.clone());
    crate::builtin_checks::TreeFacts {
        id: "tree".to_string(),
        entries,
        files,
        folder_files,
        hosted_texts: Vec::new(),
        definitions,
    }
}

fn tree_entry(path: &str) -> crate::git::TreeEntry {
    crate::git::TreeEntry {
        mode: "100644".to_string(),
        kind: "blob".to_string(),
        object: "0".repeat(40),
        path: path.to_string(),
    }
}

const NOT_KNOWN: &str = "scratch/x.txt: not a known file or folder of definitions/";

#[test]
fn a_landing_refuses_a_bad_file_of_a_registered_folder_and_a_file_of_an_unregistered_one() {
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    repo.add_definition_rules(|rules| rules.add_folder_validator("notes", refuse_bad()));
    let author = copy_author();
    let copy = new_copy(&repo, "amber-otter-0001", &author);
    write_definition(&copy, "notes/bad.txt", "bad");
    write_definition(&copy, "notes/ok.txt", "ok");
    write_definition(&copy, "scratch/x.txt", "x");
    let old = main_commit(&repo);
    assert_eq!(
        refusals(land(&repo, &copy, &author)),
        vec![format!("schema: {NOT_KNOWN}; notes/bad.txt: rejected")]
    );
    assert_eq!(main_commit(&repo), old);
}

#[test]
fn the_file_list_form_of_the_schema_check_equals_the_tree_form() {
    let tree = rule_tree();
    let mut rules = DefinitionRuleSet::default();
    rules.add_folder_validator("notes", refuse_bad());
    let from_tree = schema_check(&tree, &rules);
    let from_files = schema_check_files(
        tree.paths(),
        tree.files.clone(),
        &tree.folder_files,
        &rules,
        &[],
    );
    let shown: Vec<String> = from_tree.iter().map(ToString::to_string).collect();
    assert_eq!(
        shown,
        vec![NOT_KNOWN.to_string(), "notes/bad.txt: rejected".to_string()]
    );
    assert_eq!(from_files, from_tree);
}

#[test]
fn a_folder_missing_from_the_rule_set_is_refused_by_the_file_list_form() {
    let tree = rule_tree();
    let problems = schema_check_files(
        tree.paths(),
        tree.files.clone(),
        &tree.folder_files,
        &DefinitionRuleSet::default(),
        &[],
    );
    let shown: Vec<String> = problems.iter().map(ToString::to_string).collect();
    let unknown = |path: &str| format!("{path}: not a known file or folder of definitions/");
    assert_eq!(
        shown,
        vec![
            unknown("notes/bad.txt"),
            unknown("notes/ok.txt"),
            unknown("scratch/x.txt"),
        ]
    );
}

/// The fixture project's definitions with `extra` appended to `project.toml`.
fn definitions_with_project_extra(
    extra: &str,
) -> Vec<(bongos_project_repo_model::RelPath, Vec<u8>)> {
    crate::test_support::fixture_definitions()
        .into_iter()
        .filter(|(path, _)| path.ends_with("project.toml") || path.ends_with("task.toml"))
        .map(|(path, text)| {
            let text = if path == "project.toml" {
                format!("{text}{extra}")
            } else {
                text
            };
            (
                bongos_project_repo_model::RelPath::new(path).unwrap(),
                text.into_bytes(),
            )
        })
        .collect()
}

const UNKNOWN_KIND_ENTRIES: &str = "\n[[landing.checks]]\nname = \"lint\"\nrun = { nope = \"x\" }\n\n[[landing.checks]]\nname = \"ghost\"\n";

#[test]
fn the_file_list_form_of_the_entry_check_equals_the_registry_form() {
    let files = definitions_with_project_extra(UNKNOWN_KIND_ENTRIES);
    let rules = DefinitionRuleSet::default();
    let tree = bongos_project_repo_model::DefinitionTree::parse_files(files.clone()).unwrap();
    let from_registry = crate::declared_checks::entry_problems(tree.project.as_ref(), &rules);
    let from_files = crate::entry_problems_in_files(&files, &rules);
    let shown: Vec<String> = from_registry.iter().map(ToString::to_string).collect();
    assert_eq!(
        shown,
        vec![
            "project.toml: landing check lint: unknown check kind nope".to_string(),
            "project.toml: landing check ghost: names no check bongos knows and has no run"
                .to_string(),
        ]
    );
    assert_eq!(from_files, from_registry);
}

#[test]
fn a_landing_check_entry_with_an_unknown_kind_is_refused_by_the_rule_set() {
    let files = definitions_with_project_extra(UNKNOWN_KIND_ENTRIES);
    let mut rules = DefinitionRuleSet::default();
    rules.add_check_name("ghost");
    let problems = crate::entry_problems_in_files(&files, &rules);
    let shown: Vec<String> = problems.iter().map(ToString::to_string).collect();
    assert_eq!(
        shown,
        vec!["project.toml: landing check lint: unknown check kind nope".to_string()]
    );
}

#[test]
fn the_stamp_paths_of_amending_checks_in_the_rule_set_are_admitted() {
    let tree = rule_tree();
    let stamp = bongos_project_repo_model::RelPath::new("notes/stamp.json").unwrap();
    let mut rules = DefinitionRuleSet::default();
    rules.add_amending("stamper", &[stamp]);
    let paths = || tree.paths().chain(["definitions/notes/stamp.json"]);
    let without = schema_check_files(paths(), tree.files.clone(), &[], &rules, &[]);
    assert!(
        without
            .iter()
            .any(|problem| problem.path == "notes/stamp.json"),
        "{without:?}"
    );
    assert_eq!(rules.stamp_paths(), vec!["notes/stamp.json".to_string()]);
    let admitted = schema_check_files(
        paths(),
        tree.files.clone(),
        &[],
        &rules,
        &rules.stamp_paths(),
    );
    assert!(
        admitted
            .iter()
            .all(|problem| problem.path != "notes/stamp.json"),
        "{admitted:?}"
    );
}

fn checked_on(result: LandingResult) -> (String, Vec<crate::CheckResult>) {
    match result {
        LandingResult::Checked { tree, checks } => (tree, checks),
        other => panic!("expected check results, got {other:?}"),
    }
}

fn result_of<'a>(checks: &'a [crate::CheckResult], name: &str) -> &'a crate::CheckResult {
    checks
        .iter()
        .find(|result| result.check == name)
        .unwrap_or_else(|| panic!("no result for {name}: {checks:?}"))
}

fn edit_todo(copy: &crate::WorkingCopy, from: &str, to: &str) {
    let path = copy.path.join("definitions/tasks/backfill/task.toml");
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains(from), "{text}");
    write_definition(copy, "tasks/backfill/task.toml", &text.replace(from, to));
}

/// What a check saw across a rebase: its calls before and after the second check of the change,
/// the two trees, and the results of the second check.
struct Rebased {
    calls_before: usize,
    calls_after: usize,
    first: String,
    second: String,
    checks: Vec<crate::CheckResult>,
}

/// A change is checked, another change lands (moving master), then the first change is checked
/// again. `own` edits the first change before its first check, `other` the other change; `again`
/// edits the first change once more before its second check.
fn check_across_a_landing(
    repo: &crate::ProjectRepo,
    watched: &FakeCheck,
    own: impl Fn(&crate::WorkingCopy),
    other: impl Fn(&crate::WorkingCopy),
    again: impl Fn(&crate::WorkingCopy),
) -> Rebased {
    let author = copy_author();
    let copy = new_copy(repo, "amber-otter-0001", &author);
    add_task(&copy, "alpha", "a1");
    own(&copy);
    let (first, _) = checked_on(check_only(repo, &copy));
    let landing = new_copy(repo, "calm-heron-0002", &author);
    other(&landing);
    landed(land(repo, &landing, &author));
    again(&copy);
    let calls_before = watched.calls();
    let (second, checks) = checked_on(check_only(repo, &copy));
    Rebased {
        calls_before,
        calls_after: watched.calls(),
        first,
        second,
        checks,
    }
}

fn add_beta(copy: &crate::WorkingCopy) {
    add_task(copy, "beta", "b1");
}

fn nothing(_: &crate::WorkingCopy) {}

fn watched(name: &'static str, survives: bool) -> Arc<FakeCheck> {
    let check = FakeCheck::new(name, CheckPhase::BeforeQueue);
    Arc::new(if survives { check.surviving() } else { check })
}

#[test]
fn a_workflow_judgment_stands_after_a_rebase_over_unrelated_files() {
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    let judging = watched("judging", true);
    repo.add_landing_check(judging.clone());
    let run = check_across_a_landing(&repo, &judging, nothing, add_beta, nothing);
    assert_ne!(run.first, run.second);
    assert_eq!(
        run.calls_after, run.calls_before,
        "ran again after the rebase"
    );
    let carried = result_of(&run.checks, "judging");
    assert_eq!(carried.tree, run.second);
    assert_eq!(carried.ran_on.as_deref(), Some(run.first.as_str()));
    assert!(matches!(carried.outcome, CheckOutcome::Pass));
}

#[test]
fn a_carried_failure_still_refuses_and_a_check_that_does_not_carry_runs_again() {
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    let judging = Arc::new(
        FakeCheck::new("judging", CheckPhase::BeforeQueue)
            .surviving()
            .answering(vec![CheckOutcome::fail("not good")]),
    );
    let strict = watched("strict", false);
    repo.add_landing_check(judging.clone());
    repo.add_landing_check(strict.clone());
    let run = check_across_a_landing(&repo, &strict, nothing, add_beta, nothing);
    assert_eq!(
        run.calls_after,
        run.calls_before + 1,
        "a plain check carries nothing"
    );
    let strict_result = result_of(&run.checks, "strict");
    assert_eq!(strict_result.ran_on, None);
    let carried = result_of(&run.checks, "judging");
    assert!(
        matches!(carried.outcome, CheckOutcome::Fail { .. }),
        "{carried:?}"
    );
    assert_eq!(carried.ran_on.as_deref(), Some(run.first.as_str()));
    assert_eq!(judging.calls(), 2, "once for each change, never again");
}

#[test]
fn a_workflow_judgment_runs_again_when_master_changed_a_file_of_the_change() {
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    let judging = watched("judging", true);
    repo.add_landing_check(judging.clone());
    let run = check_across_a_landing(
        &repo,
        &judging,
        |copy| edit_todo(copy, "name = \"implement\"", "name = \"build\""),
        |copy| edit_todo(copy, "name = \"check\"", "name = \"verify\""),
        nothing,
    );
    assert_eq!(run.calls_after, run.calls_before + 1);
    assert_eq!(result_of(&run.checks, "judging").ran_on, None);
}

#[test]
fn a_workflow_judgment_runs_again_when_the_change_itself_changed() {
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    let judging = watched("judging", true);
    repo.add_landing_check(judging.clone());
    let run = check_across_a_landing(&repo, &judging, nothing, add_beta, |copy| {
        add_task(copy, "gamma", "c1")
    });
    assert_eq!(run.calls_after, run.calls_before + 1);
    assert_eq!(result_of(&run.checks, "judging").ran_on, None);
}

#[test]
fn a_workflow_judgment_runs_again_after_every_rebase_with_the_setting_off() {
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    repo.set_land_options(crate::LandOptions {
        judgment_survives_unrelated: false,
        ..crate::LandOptions::default()
    });
    let judging = watched("judging", true);
    repo.add_landing_check(judging.clone());
    let run = check_across_a_landing(&repo, &judging, nothing, add_beta, nothing);
    assert_eq!(run.calls_after, run.calls_before + 1);
    assert_eq!(result_of(&run.checks, "judging").ran_on, None);
}

#[test]
fn a_no_verdict_is_never_carried_over_a_rebase() {
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    let judging = Arc::new(
        FakeCheck::new("judging", CheckPhase::BeforeQueue)
            .surviving()
            .answering(vec![CheckOutcome::no_verdict("not sure yet")]),
    );
    repo.add_landing_check(judging.clone());
    let run = check_across_a_landing(&repo, &judging, nothing, add_beta, nothing);
    assert_eq!(run.calls_after, run.calls_before + 1);
    let again = result_of(&run.checks, "judging");
    assert!(matches!(again.outcome, CheckOutcome::Pass), "{again:?}");
    assert_eq!(again.ran_on, None);
}

#[test]
fn a_declared_check_reports_whether_its_inner_check_survives() {
    let surviving = crate::DeclaredCheck::wrapping(watched("judging", true));
    let plain = crate::DeclaredCheck::wrapping(watched("strict", false));
    assert!(surviving.survives_unrelated());
    assert!(!plain.survives_unrelated());
}

#[test]
fn a_declared_workflow_judgment_stands_after_a_rebase_over_unrelated_files() {
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    let judging = watched("judging", true);
    repo.add_landing_check(Arc::new(crate::DeclaredCheck::wrapping(judging.clone())));
    let run = check_across_a_landing(&repo, &judging, nothing, add_beta, nothing);
    assert_eq!(
        run.calls_after, run.calls_before,
        "ran again after the rebase"
    );
    let carried = result_of(&run.checks, "judging");
    assert_eq!(carried.ran_on.as_deref(), Some(run.first.as_str()));
    assert!(matches!(carried.outcome, CheckOutcome::Pass));
}

#[test]
fn a_declared_check_that_does_not_survive_runs_again_after_a_rebase() {
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    let strict = watched("strict", false);
    repo.add_landing_check(Arc::new(crate::DeclaredCheck::wrapping(strict.clone())));
    let run = check_across_a_landing(&repo, &strict, nothing, add_beta, nothing);
    assert_eq!(run.calls_after, run.calls_before + 1);
    assert_eq!(result_of(&run.checks, "strict").ran_on, None);
}
