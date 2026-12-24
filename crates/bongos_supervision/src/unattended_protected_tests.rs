use std::path::Path;

use bongos_project_repo::{ApprovalHook as _, ApprovalInput, ApprovalOpinion};
use bongos_project_repo_model::checks::LiveFacts;
use bongos_project_repo_model::{Author, ChangeMeta, ChangeSummary, DefinitionTree, FileChange};
use tempfile::TempDir;

use crate::unattended_protected::{UNATTENDED_PROTECTED_HOOK, UnattendedProtected};

const SETTINGS: &str = "github/github.toml";
const ON: &str = "schema = 1\n\n[approvals]\nunattended = true\n";
const OFF: &str = "schema = 1\n\n[approvals]\nunattended = false\n";
const PROTECTED: &str = "policy/network.toml";
const ORDINARY: &str = "workflows/build/prompts/fix.md";

fn write(root: &Path, path: &str, text: &str) {
    let path = root.join("definitions").join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// A master checkout and a change checkout that changes the protected `policy/network.toml` and
/// an ordinary prompt, with master's settings file holding `settings` (none when `None`).
struct Trees {
    master: TempDir,
    change: TempDir,
}

impl Trees {
    fn new(settings: Option<&str>) -> Self {
        let trees = Self {
            master: TempDir::new().unwrap(),
            change: TempDir::new().unwrap(),
        };
        write(trees.master.path(), PROTECTED, "allow = []\n");
        write(trees.change.path(), PROTECTED, "allow = [\"*\"]\n");
        write(trees.master.path(), ORDINARY, "old prompt\n");
        write(trees.change.path(), ORDINARY, "new prompt\n");
        if let Some(text) = settings {
            write(trees.master.path(), SETTINGS, text);
        }
        trees
    }

    /// The hook's opinion of the change of `paths` by `author`.
    fn opinion(&self, paths: &[&str], author: Author) -> ApprovalOpinion {
        let summary = ChangeSummary {
            files: paths
                .iter()
                .map(|path| (path.to_string(), FileChange::Modified))
                .collect(),
            ..ChangeSummary::default()
        };
        let meta = ChangeMeta::new("change", author);
        let live = LiveFacts::default();
        let tree = DefinitionTree::default();
        UnattendedProtected.judge(&ApprovalInput {
            change_id: "change-1",
            project_id: "project-1",
            summary: &summary,
            meta: &meta,
            live: &live,
            master: &tree,
            change: &tree,
            master_root: self.master.path(),
            change_root: self.change.path(),
            stamp_paths: &[],
        })
    }
}

fn authors() -> Vec<Author> {
    vec![
        Author::agent("chat 1"),
        Author::workflow("run 3"),
        Author::healer("heal h1"),
        Author::unattributed("a write"),
    ]
}

#[test]
fn the_hook_implements_no_rule_and_is_asked_only_while_approvals_are_deferred() {
    let hook = UnattendedProtected;
    assert_eq!(hook.name(), UNATTENDED_PROTECTED_HOOK);
    assert_eq!(hook.rule(), None);
    assert!(hook.deferred_only());
}

#[test]
fn no_opinion_while_the_setting_is_off() {
    for settings in [None, Some(OFF), Some("schema = 1\n")] {
        let trees = Trees::new(settings);
        for author in authors() {
            assert_eq!(
                trees.opinion(&[PROTECTED], author.clone()),
                ApprovalOpinion::NoOpinion,
                "{settings:?} {author:?}"
            );
        }
    }
}

#[test]
fn an_unreadable_setting_is_off() {
    for text in [
        "this is not toml [",
        "[approvals]\nunattended = \"yes\"\n",
        "approvals = 1\n",
    ] {
        let trees = Trees::new(Some(text));
        assert_eq!(
            trees.opinion(&[PROTECTED], Author::agent("chat 1")),
            ApprovalOpinion::NoOpinion,
            "{text}"
        );
    }
}

#[test]
fn a_protected_section_change_by_an_agent_waits_while_it_is_on() {
    let trees = Trees::new(Some(ON));
    for author in authors() {
        let ApprovalOpinion::NeedsPerson(reason) =
            trees.opinion(&[ORDINARY, PROTECTED], author.clone())
        else {
            panic!("{author:?} expected to wait for a person");
        };
        assert!(
            reason.contains("touches the protected section: policy-files: policy/network.toml"),
            "{reason}"
        );
    }
}

#[test]
fn an_ordinary_change_gets_no_opinion() {
    let trees = Trees::new(Some(ON));
    for author in authors() {
        assert_eq!(
            trees.opinion(&[ORDINARY], author.clone()),
            ApprovalOpinion::NoOpinion,
            "{author:?}"
        );
    }
}

#[test]
fn the_setting_is_read_from_master_never_from_the_change() {
    let trees = Trees::new(Some(OFF));
    write(trees.change.path(), SETTINGS, ON);
    assert_eq!(
        trees.opinion(&[PROTECTED, SETTINGS], Author::agent("chat 1")),
        ApprovalOpinion::NoOpinion
    );
}

/// The hook ignores the author; that a person must land such a change is covered by the check-9
/// tests of the project repository. Only the waiting half is asserted here.
fn approval_table_change_waits(author: Author, master: &str, change: &str) {
    let trees = Trees::new(Some(ON));
    write(trees.master.path(), "project.toml", master);
    write(trees.change.path(), "project.toml", change);
    let ApprovalOpinion::NeedsPerson(reason) = trees.opinion(&["project.toml"], author.clone())
    else {
        panic!("{author:?} expected to wait for a person");
    };
    assert!(reason.contains("project-tables"), "{reason}");
}

#[test]
fn a_workflow_adding_a_paired_key_id_waits_for_a_person() {
    approval_table_change_waits(
        Author::workflow("run 3"),
        "[approval]\npaired_key_ids = []\n",
        "[approval]\npaired_key_ids = [\"key-1\"]\n",
    );
}

#[test]
fn an_agent_dropping_confinement_waits_for_a_person() {
    approval_table_change_waits(
        Author::agent("chat 1"),
        "[approval]\nagent = \"person\"\n",
        "[approval]\nagent = \"person\"\nrequire_confined_agents = false\n",
    );
}
