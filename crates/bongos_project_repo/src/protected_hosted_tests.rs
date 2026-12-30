//! `hosted-protected` over in-memory trees: each tree is its files by path, from the repository
//! root, with their text.

use std::collections::BTreeMap;

use bongos_project_repo_model::AuthorKind;
use bongos_project_repo_model::checks::CheckOutcome;

use crate::protected::{
    HostedProtectedInput, HostedTree, hosted_protected, is_hosted_text, judged_kind,
};

type Tree = BTreeMap<String, String>;

const PROJECT: &str = "definitions/project.toml";
const LANES: &str = "definitions/lanes/lanes.toml";
const GITHUB: &str = "definitions/github/github.toml";
const DESK: &str = "definitions/profiles/desk/profile.toml";
const CI: &str = "definitions/profiles/ci/profile.toml";
const CI_SCRIPT: &str = "definitions/profiles/ci/install.sh";
const WORKFLOW: &str = ".github/workflows/bongos-dispatch.yml";

const PROJECT_TEXT: &str = "schema = 1\nid = \"p\"\ntitle = \"P\"\n";
const LANES_TEXT: &str = "schema = 1\n[[kind]]\nname = \"build\"\n";
const HOSTED_LANES_TEXT: &str =
    "schema = 1\n[[kind]]\nname = \"build\"\n[[kind]]\nname = \"ci\"\nrunner = \"gh-linux\"\n";
const PROFILE_TEXT: &str = "schema = 1\nname = \"Desk\"\n";
const LABELLED_PROFILE_TEXT: &str =
    "schema = 1\nname = \"CI\"\n[runner]\nlabels = [\"linux-x64\"]\n";
const GATES: &str = "[[gates]]\nname = \"build\"\nkind = \"ci\"\n";
const CODE_REPOSITORY: &str = "[code_repository.app]\nurl = \"https://example.com/app.git\"\n";

/// A project with no hosted declaration: a task, a workflow, a lane table with no runner and a
/// profile with no runner labels.
fn plain() -> Tree {
    [
        (PROJECT, PROJECT_TEXT),
        ("definitions/task.toml", "schema = 1\nid = \"g1\"\n"),
        ("definitions/tasks/a/task.toml", "schema = 1\nid = \"a\"\n"),
        ("definitions/workflows/w/workflow.toml", "name = \"w\"\n"),
        ("definitions/workflows/w/prompt.md", "Do the work.\n"),
        (LANES, LANES_TEXT),
        (DESK, PROFILE_TEXT),
        ("definitions/profiles/desk/install.sh", "echo desk\n"),
        (".gitattributes", "* text=auto\n"),
    ]
    .into_iter()
    .map(|(path, text)| (path.to_string(), text.to_string()))
    .collect()
}

/// A project that declares hosted lanes: settings, a hosted kind, gates, a code repository, a
/// generated workflow and a profile with runner labels.
fn hosted() -> Tree {
    let mut tree = plain();
    tree.insert(
        PROJECT.into(),
        format!("{PROJECT_TEXT}{CODE_REPOSITORY}{GATES}"),
    );
    tree.insert(LANES.into(), HOSTED_LANES_TEXT.into());
    tree.insert(GITHUB.into(), "schema = 1\n".into());
    tree.insert(CI.into(), LABELLED_PROFILE_TEXT.into());
    tree.insert(CI_SCRIPT.into(), "echo ci\n".into());
    tree.insert(WORKFLOW.into(), "name: dispatch\n".into());
    tree
}

fn with(tree: &Tree, path: &str, text: &str) -> Tree {
    let mut tree = tree.clone();
    tree.insert(path.into(), text.into());
    tree
}

fn without(tree: &Tree, path: &str) -> Tree {
    let mut tree = tree.clone();
    tree.remove(path);
    tree
}

fn view(tree: &Tree) -> HostedTree<'_> {
    HostedTree {
        files: tree
            .iter()
            .map(|(path, text)| (path.as_str(), ("100644", "blob", text.as_str())))
            .collect(),
        texts: tree
            .iter()
            .filter(|(path, _)| is_hosted_text(path))
            .map(|(path, text)| (path.as_str(), text.as_str()))
            .collect(),
    }
}

fn verdict(master: &Tree, new: &Tree, author: AuthorKind) -> CheckOutcome {
    hosted_protected(&HostedProtectedInput {
        master: view(master),
        new: view(new),
        author,
    })
}

/// Every kind a change is judged as that is not a person: the jobs (also when a person lands
/// them), and a peer's claimed person.
fn not_persons() -> Vec<AuthorKind> {
    let mut kinds: Vec<AuthorKind> = [
        AuthorKind::Agent,
        AuthorKind::Workflow,
        AuthorKind::Healer,
        AuthorKind::Unattributed,
    ]
    .into_iter()
    .map(|job| judged_kind(Some(job), AuthorKind::Person))
    .collect();
    kinds.push(judged_kind(
        Some(AuthorKind::PersonClaimed),
        AuthorKind::PersonClaimed,
    ));
    kinds
}

/// The change from `master` to `new` is refused for every non-person, naming `named` and the
/// approval, and passes for a person.
#[track_caller]
fn refused_but_a_person_lands(master: &Tree, new: &Tree, named: &str) {
    for kind in not_persons() {
        match verdict(master, new, kind) {
            CheckOutcome::Fail { message, .. } => {
                assert!(message.contains(named), "{kind:?}: {message}");
                assert!(
                    message.contains("the owner's own commit is the approval"),
                    "{kind:?}: {message}"
                );
            }
            other => panic!("{kind:?} expected a refusal naming {named}, got {other:?}"),
        }
    }
    assert_eq!(verdict(master, new, AuthorKind::Person), CheckOutcome::Pass);
}

#[track_caller]
fn lands_for_everyone(master: &Tree, new: &Tree) {
    for kind in not_persons().into_iter().chain([AuthorKind::Person]) {
        assert_eq!(verdict(master, new, kind), CheckOutcome::Pass, "{kind:?}");
    }
}

#[test]
fn hosted_a_github_settings_key_is_a_persons_to_change() {
    let master = hosted();
    let new = with(&master, GITHUB, "schema = 1\nworkflow_host = \"me/app\"\n");
    refused_but_a_person_lands(&master, &new, GITHUB);
    let other = with(&master, "definitions/github/notes.md", "hi\n");
    refused_but_a_person_lands(&master, &other, "definitions/github/notes.md");
    refused_but_a_person_lands(&master, &without(&master, GITHUB), GITHUB);
}

#[test]
fn hosted_a_code_repository_field_is_a_persons_to_change() {
    let master = hosted();
    let project = format!(
        "{PROJECT_TEXT}{}{GATES}",
        CODE_REPOSITORY.replace("app.git", "fork.git")
    );
    let new = with(&master, PROJECT, &project);
    refused_but_a_person_lands(&master, &new, "project.toml [code_repository.app]");
    let added =
        format!("{PROJECT_TEXT}{CODE_REPOSITORY}[code_repository.docs]\nurl = \"d\"\n{GATES}");
    refused_but_a_person_lands(
        &master,
        &with(&master, PROJECT, &added),
        "[code_repository.docs]",
    );
}

#[test]
fn hosted_a_gates_rule_is_a_persons_to_change() {
    let master = hosted();
    let project = format!(
        "{PROJECT_TEXT}{CODE_REPOSITORY}{GATES}[[gates]]\nname = \"lint\"\nkind = \"ci\"\n"
    );
    refused_but_a_person_lands(&master, &with(&master, PROJECT, &project), "[[gates]]");
}

const GRANT_A: &str = "[[token_grants]]\nhash = \"a1b2c3\"\nworkflow = \"review\"\n";
const GRANT_B: &str = "[[token_grants]]\nhash = \"d4e5f6\"\nworkflow = \"release\"\n";
const GRANTS_NAMED: &str = "definitions/project.toml [[token_grants]]";
const REPOSITORY_NAMED: &str = "definitions/project.toml [code_repository.app]";

/// The hosted project's file with `grants` after its gates.
fn hosted_project_with(grants: &str) -> String {
    format!("{PROJECT_TEXT}{CODE_REPOSITORY}{GATES}{grants}")
}

/// The hosted project's file with `tokens` (the sub-tables of `[code_repository.app]`).
fn hosted_project_with_tokens(tokens: &str) -> String {
    format!("{PROJECT_TEXT}{CODE_REPOSITORY}{tokens}{GATES}")
}

#[test]
fn hosted_a_token_grant_or_a_repository_token_is_a_persons_to_change() {
    let master = with(&hosted(), PROJECT, &hosted_project_with(GRANT_A));
    let grants = |grants: &str| with(&master, PROJECT, &hosted_project_with(grants));
    let both = format!("{GRANT_A}{GRANT_B}");
    // Added, removed, its hash edited, its workflow edited.
    refused_but_a_person_lands(&master, &grants(&both), GRANTS_NAMED);
    refused_but_a_person_lands(&master, &grants(""), GRANTS_NAMED);
    refused_but_a_person_lands(
        &master,
        &grants(&GRANT_A.replace("a1b2c3", "a1b2c4")),
        GRANTS_NAMED,
    );
    refused_but_a_person_lands(
        &master,
        &grants(&GRANT_A.replace("review", "deploy")),
        GRANTS_NAMED,
    );
    // Reordered.
    let master_both = grants(&both);
    refused_but_a_person_lands(
        &master_both,
        &with(
            &master,
            PROJECT,
            &hosted_project_with(&format!("{GRANT_B}{GRANT_A}")),
        ),
        GRANTS_NAMED,
    );

    // The `tokens` sub-tables of a code repository are part of its table.
    let read = "[code_repository.app.tokens.read]\nscope = \"contents:read\"\n";
    let write = "[code_repository.app.tokens.write]\nscope = \"contents:write\"\n";
    let master = with(&hosted(), PROJECT, &hosted_project_with_tokens(read));
    let tokens = |tokens: &str| with(&master, PROJECT, &hosted_project_with_tokens(tokens));
    refused_but_a_person_lands(
        &master,
        &tokens(&format!("{read}{write}")),
        REPOSITORY_NAMED,
    );
    refused_but_a_person_lands(
        &master,
        &tokens(&read.replace("contents:read", "contents:write")),
        REPOSITORY_NAMED,
    );
    refused_but_a_person_lands(&master, &tokens(""), REPOSITORY_NAMED);
}

#[test]
fn hosted_a_job_cannot_add_the_first_token_grant() {
    // The check takes no setting (no scoped-tokens switch among its input), so the first grant
    // is refused in a plain project as in a hosted one.
    let plain_master = plain();
    let first = format!("{PROJECT_TEXT}{GRANT_A}");
    refused_but_a_person_lands(
        &plain_master,
        &with(&plain_master, PROJECT, &first),
        GRANTS_NAMED,
    );
    let hosted_master = hosted();
    refused_but_a_person_lands(
        &hosted_master,
        &with(&hosted_master, PROJECT, &hosted_project_with(GRANT_A)),
        GRANTS_NAMED,
    );

    // A change that leaves the grants alone lands as before, with grants or without.
    let renamed = "schema = 1\nid = \"p\"\ntitle = \"Renamed\"\n";
    lands_for_everyone(&plain_master, &with(&plain_master, PROJECT, renamed));
    let plain_granted = with(&plain_master, PROJECT, &first);
    lands_for_everyone(
        &plain_granted,
        &with(&plain_granted, PROJECT, &format!("{renamed}{GRANT_A}")),
    );
    let hosted_granted = with(&hosted_master, PROJECT, &hosted_project_with(GRANT_A));
    let renamed_hosted = format!("{renamed}{CODE_REPOSITORY}{GATES}{GRANT_A}");
    lands_for_everyone(
        &hosted_granted,
        &with(&hosted_granted, PROJECT, &renamed_hosted),
    );
}

#[test]
fn hosted_a_runner_key_added_removed_or_changed_is_a_persons_to_change() {
    let master = hosted();
    let named = "lanes/lanes.toml kind ci runner";
    let changed = HOSTED_LANES_TEXT.replace("gh-linux", "gh-mac");
    refused_but_a_person_lands(&master, &with(&master, LANES, &changed), named);
    let removed = HOSTED_LANES_TEXT.replace("runner = \"gh-linux\"\n", "");
    refused_but_a_person_lands(&master, &with(&master, LANES, &removed), named);
    let added = HOSTED_LANES_TEXT.replace(
        "name = \"build\"\n",
        "name = \"build\"\nrunner = \"gh-linux\"\n",
    );
    refused_but_a_person_lands(
        &master,
        &with(&master, LANES, &added),
        "lanes/lanes.toml kind build runner",
    );
    // A kind with a runner removed whole takes its runner with it.
    refused_but_a_person_lands(&master, &with(&master, LANES, LANES_TEXT), named);
}

#[test]
fn hosted_a_lane_change_that_leaves_every_runner_alone_lands() {
    let master = hosted();
    let new = with(
        &master,
        LANES,
        &HOSTED_LANES_TEXT.replace("name = \"build\"\n", "name = \"build\"\ncount = 2\n"),
    );
    lands_for_everyone(&master, &new);
}

#[test]
fn hosted_an_unparsable_lane_table_change_is_a_persons_to_make() {
    let master = hosted();
    refused_but_a_person_lands(&master, &with(&master, LANES, "not = [toml"), LANES);
}

#[test]
fn hosted_any_file_of_a_profile_with_runner_labels_is_a_persons_to_change() {
    let master = hosted();
    refused_but_a_person_lands(
        &master,
        &with(&master, CI_SCRIPT, "echo changed\n"),
        CI_SCRIPT,
    );
    refused_but_a_person_lands(
        &master,
        &with(
            &master,
            CI,
            &LABELLED_PROFILE_TEXT.replace("linux-x64", "mac"),
        ),
        CI,
    );
    // Labels gone after the change still count: they were there before.
    refused_but_a_person_lands(
        &master,
        &with(&master, CI, "schema = 1\nname = \"CI\"\n"),
        CI,
    );
}

#[test]
fn hosted_a_profile_gaining_its_first_label_is_a_persons_to_change() {
    let master = hosted();
    let labelled = format!("{PROFILE_TEXT}[runner]\nlabels = [\"desk-1\"]\n");
    refused_but_a_person_lands(&master, &with(&master, DESK, &labelled), DESK);
}

#[test]
fn hosted_a_profile_without_labels_still_lands_in_a_hosted_project() {
    let master = hosted();
    let new = with(
        &master,
        "definitions/profiles/desk/install.sh",
        "echo new\n",
    );
    lands_for_everyone(&master, &new);
}

#[test]
fn hosted_a_bongos_workflow_file_is_a_persons_to_change() {
    let master = hosted();
    refused_but_a_person_lands(
        &master,
        &with(&master, WORKFLOW, "name: changed\n"),
        WORKFLOW,
    );
    let added = ".github/workflows/bongos-lane-ci.yml";
    refused_but_a_person_lands(&master, &with(&master, added, "name: ci\n"), added);
    refused_but_a_person_lands(&master, &without(&master, WORKFLOW), WORKFLOW);
}

#[test]
fn hosted_a_job_cannot_add_the_first_hosted_declaration() {
    let master = plain();
    let gates = format!("{PROJECT_TEXT}{GATES}");
    refused_but_a_person_lands(&master, &with(&master, PROJECT, &gates), "[[gates]]");
    refused_but_a_person_lands(&master, &with(&master, GITHUB, "schema = 1\n"), GITHUB);
    refused_but_a_person_lands(
        &master,
        &with(&master, LANES, HOSTED_LANES_TEXT),
        "lanes/lanes.toml kind ci runner",
    );
    // A project with no lane table at all.
    let bare = without(&master, LANES);
    refused_but_a_person_lands(
        &bare,
        &with(&bare, LANES, HOSTED_LANES_TEXT),
        "lanes/lanes.toml kind ci runner",
    );
    let repository = format!("{PROJECT_TEXT}{CODE_REPOSITORY}");
    refused_but_a_person_lands(
        &master,
        &with(&master, PROJECT, &repository),
        "[code_repository.app]",
    );
    refused_but_a_person_lands(&master, &with(&master, WORKFLOW, "name: x\n"), WORKFLOW);
}

#[test]
fn hosted_a_profile_change_lands_as_today_without_a_hosted_declaration() {
    let master = plain();
    let labelled = format!("{PROFILE_TEXT}[runner]\nlabels = [\"desk-1\"]\n");
    let new = with(&master, DESK, &labelled);
    lands_for_everyone(&master, &new);
    let further = with(&new, "definitions/profiles/desk/install.sh", "echo more\n");
    lands_for_everyone(&new, &further);
}

#[test]
fn hosted_ordinary_job_changes_pass_without_a_hosted_declaration() {
    let master = plain();
    lands_for_everyone(
        &master,
        &with(
            &master,
            "definitions/tasks/b/task.toml",
            "schema = 1\nid = \"b\"\n",
        ),
    );
    lands_for_everyone(
        &master,
        &with(
            &master,
            "definitions/workflows/w/prompt.md",
            "Do it again.\n",
        ),
    );
    lands_for_everyone(
        &master,
        &with(&master, DESK, "schema = 1\nname = \"Desk two\"\n"),
    );
    lands_for_everyone(
        &master,
        &with(
            &master,
            PROJECT,
            "schema = 1\nid = \"p\"\ntitle = \"Renamed\"\n",
        ),
    );
    lands_for_everyone(
        &master,
        &with(&master, LANES, &LANES_TEXT.replace("\"build\"", "\"make\"")),
    );
    lands_for_everyone(&master, &master);
}

#[test]
fn hosted_ordinary_job_changes_pass_in_a_hosted_project() {
    let master = hosted();
    lands_for_everyone(
        &master,
        &with(
            &master,
            "definitions/tasks/b/task.toml",
            "schema = 1\nid = \"b\"\n",
        ),
    );
    let project = format!("schema = 1\nid = \"p\"\ntitle = \"Renamed\"\n{CODE_REPOSITORY}{GATES}");
    lands_for_everyone(&master, &with(&master, PROJECT, &project));
}

#[test]
fn hosted_the_verdict_reads_no_setting() {
    // The input is both trees and the judged author, nothing else: a machine's settings
    // (`github_lanes.enabled` among them) cannot reach the check. The same input judged
    // again gives the same refusal.
    let master = plain();
    let new = with(&master, GITHUB, "schema = 1\n");
    let input = HostedProtectedInput {
        master: view(&master),
        new: view(&new),
        author: AuthorKind::Agent,
    };
    let first = hosted_protected(&input);
    assert!(matches!(first, CheckOutcome::Fail { .. }), "{first:?}");
    assert_eq!(hosted_protected(&input), first);
}

fn entry<'a>(mode: &'a str, kind: &'a str, object: &'a str) -> (&'a str, &'a str, &'a str) {
    (mode, kind, object)
}

fn verdict_of(master: HostedTree, new: HostedTree) -> CheckOutcome {
    hosted_protected(&HostedProtectedInput {
        master,
        new,
        author: AuthorKind::Agent,
    })
}

fn refusal_text(outcome: &CheckOutcome) -> String {
    format!("{outcome:?}")
}

#[test]
fn a_mode_only_change_of_a_hosted_workflow_is_a_change() {
    let master = HostedTree {
        files: BTreeMap::from([(WORKFLOW, entry("100644", "blob", "abc"))]),
        texts: BTreeMap::new(),
    };
    let mut new = master.clone();
    new.files.insert(WORKFLOW, entry("100755", "blob", "abc"));
    let outcome = verdict_of(master.clone(), new);
    assert_ne!(outcome, CheckOutcome::Pass);
    assert!(refusal_text(&outcome).contains(WORKFLOW));
    assert_eq!(verdict_of(master.clone(), master), CheckOutcome::Pass);
}

#[test]
fn a_submodule_at_a_protected_path_is_a_change() {
    let master = HostedTree {
        files: BTreeMap::from([(WORKFLOW, entry("100644", "blob", "abc"))]),
        texts: BTreeMap::new(),
    };
    let mut new = master.clone();
    new.files.insert(WORKFLOW, entry("160000", "commit", "abc"));
    assert_ne!(verdict_of(master, new), CheckOutcome::Pass);
}

#[test]
fn a_project_or_lane_table_that_is_not_utf8_is_a_parse_error_not_missing() {
    for path in [PROJECT, LANES] {
        let master = HostedTree {
            files: BTreeMap::from([(path, entry("100644", "blob", "a"))]),
            texts: BTreeMap::from([(
                path,
                if path == PROJECT {
                    PROJECT_TEXT
                } else {
                    LANES_TEXT
                },
            )]),
        };
        let new = HostedTree {
            files: BTreeMap::from([(path, entry("100644", "blob", "b"))]),
            texts: BTreeMap::from([(path, crate::protected::NOT_UTF8)]),
        };
        let outcome = verdict_of(master, new);
        assert_ne!(outcome, CheckOutcome::Pass, "{path}");
        assert!(refusal_text(&outcome).contains("does not parse"), "{path}");
    }
}
