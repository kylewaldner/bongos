use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use bongos_project_repo::{
    ApprovalInput, ApprovalOpinion, ApprovalPolicy, AutomaticRule, Location, RepositoryLocations,
    StateApplyHooks, StateStore,
};
use bongos_project_repo_model::checks::{Judgment, LiveFacts, judge};
use bongos_project_repo_model::{
    Author, AuthorKind, ChangeMeta, ChangeSummary, DefinitionTree, FileChange,
};
use gpui::{BorrowAppContext as _, TestAppContext};
use settings::SettingsStore;
use tempfile::TempDir;

use crate::heal::heal_approval::{
    HEALER_NOTES_HOOK, HEALER_PROTECTED_HOOK, HEALER_REVIEW_HOOK, Switch, heal_hooks,
};
use crate::heal::heal_rows::{
    HEAL_NAMESPACE, HealChangeKind, HealChangeRow, HealReviewRow, ProjectStateRows, change_digest,
    change_key, review_key,
};

const CHANGE: &str = "change-1";
const PROJECT: &str = "project-1";
const NOTES: &str = "healing/build.md";

/// The `heal` rows of [`PROJECT`], written into a real project state store under a temporary
/// folder and read back through [`ProjectStateRows`].
struct MapRows {
    _root: TempDir,
    rows: ProjectStateRows,
}

impl Default for MapRows {
    /// No project is recorded, so no row is found.
    fn default() -> Self {
        Self::from_rows(BTreeMap::new())
    }
}

impl MapRows {
    fn from_rows(rows: BTreeMap<String, toml::Value>) -> Self {
        let root = TempDir::new().unwrap();
        let file = root.path().join("project-repositories.toml");
        if !rows.is_empty() {
            let location = location(&root);
            let hooks = StateApplyHooks::default();
            let writer = StateStore::open_writer_with_hooks(&location, &hooks).unwrap();
            writer
                .transact(|tx| {
                    for (key, value) in &rows {
                        tx.kv(HEAL_NAMESPACE).put(key, value.clone())?;
                    }
                    Ok(())
                })
                .unwrap();
            RepositoryLocations::load(&file)
                .unwrap()
                .record(location)
                .unwrap();
        }
        Self {
            rows: ProjectStateRows::new(&file),
            _root: root,
        }
    }
}

fn change_row(kind: HealChangeKind) -> HealChangeRow {
    HealChangeRow {
        heal_id: "h1".to_string(),
        kind,
        workflow: "build".to_string(),
        notes_path: NOTES.to_string(),
    }
}

fn review_row(digest: &str) -> HealReviewRow {
    HealReviewRow {
        heal_id: "h1".to_string(),
        verdict: "ship".to_string(),
        round: 2,
        reviewer_session: "session-review".to_string(),
        fix_sessions: vec!["session-fix-1".to_string(), "session-fix-2".to_string()],
        reviewed_digest: digest.to_string(),
        at: None,
    }
}

fn rows(change: Option<HealChangeRow>, review: Option<HealReviewRow>) -> MapRows {
    let mut rows = BTreeMap::new();
    if let Some(change) = change {
        rows.insert(change_key(CHANGE), change.to_value());
    }
    if let Some(review) = review {
        rows.insert(review_key(CHANGE), review.to_value());
    }
    MapRows::from_rows(rows)
}

/// A master checkout and a change checkout, each with `definitions/` under it.
struct Trees {
    master: TempDir,
    change: TempDir,
}

fn write(root: &Path, path: &str, text: &str) {
    let path = root.join("definitions").join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

impl Trees {
    fn new() -> Self {
        Self {
            master: TempDir::new().unwrap(),
            change: TempDir::new().unwrap(),
        }
    }

    fn master(self, path: &str, text: &str) -> Self {
        write(self.master.path(), path, text);
        self
    }

    fn change(self, path: &str, text: &str) -> Self {
        write(self.change.path(), path, text);
        self
    }
}

fn summary(paths: &[&str]) -> ChangeSummary {
    ChangeSummary {
        files: paths
            .iter()
            .map(|path| (path.to_string(), FileChange::Modified))
            .collect(),
        ..ChangeSummary::default()
    }
}

/// Each hook's opinion of the change of `paths` by `author` between `trees`.
fn opinions(
    on: bool,
    rows: MapRows,
    trees: &Trees,
    paths: &[&str],
    author: Author,
) -> BTreeMap<String, (Option<AutomaticRule>, ApprovalOpinion)> {
    let summary = summary(paths);
    let meta = ChangeMeta::new("Heal build: the prompt", author);
    let live = LiveFacts::default();
    let tree = DefinitionTree::default();
    let input = ApprovalInput {
        change_id: CHANGE,
        project_id: PROJECT,
        summary: &summary,
        meta: &meta,
        live: &live,
        master: &tree,
        change: &tree,
        master_root: trees.master.path(),
        change_root: trees.change.path(),
        stamp_paths: &[],
    };
    heal_hooks(&Switch::new(on), Arc::new(rows.rows))
        .into_iter()
        .map(|hook| (hook.name().to_string(), (hook.rule(), hook.judge(&input))))
        .collect()
}

fn opinion(
    all: &BTreeMap<String, (Option<AutomaticRule>, ApprovalOpinion)>,
    name: &str,
) -> ApprovalOpinion {
    all[name].1.clone()
}

/// The landing's verdict over these opinions for a healer's change with the default policy
/// (`healer = "independent-review"`) and no person's approval.
fn verdict(
    all: &BTreeMap<String, (Option<AutomaticRule>, ApprovalOpinion)>,
) -> bongos_project_repo::ApprovalVerdict {
    let policy = ApprovalPolicy::default();
    let mut rule_opinions = Vec::new();
    let mut hook_opinions = Vec::new();
    for (name, (rule, opinion)) in all {
        match rule {
            None => hook_opinions.push((name.clone(), opinion.clone())),
            Some(rule) if Some(*rule) == policy.rule_for(AuthorKind::Healer) => {
                rule_opinions.push((name.clone(), opinion.clone()))
            }
            Some(_) => {}
        }
    }
    judge(&Judgment {
        policy: &policy,
        author_kind: AuthorKind::Healer,
        rows: &[],
        amend_patch_id: "",
        rule_opinions: &rule_opinions,
        hook_opinions: &hook_opinions,
        rollback: None,
    })
}

fn prompt_fix() -> Trees {
    Trees::new()
        .master("workflows/build/prompts/fix.md", "old prompt\n")
        .change("workflows/build/prompts/fix.md", "new prompt\n")
}

const PROMPT: &str = "workflows/build/prompts/fix.md";

fn digest_of(trees: &Trees, paths: &[&str]) -> String {
    change_digest(trees.change.path(), &summary(paths).files)
}

#[test]
fn the_heal_hooks_are_named_with_their_rules() {
    let all = opinions(
        true,
        MapRows::default(),
        &prompt_fix(),
        &[PROMPT],
        Author::healer("heal h1"),
    );
    assert_eq!(all[HEALER_PROTECTED_HOOK].0, None);
    assert_eq!(
        all[HEALER_REVIEW_HOOK].0,
        Some(AutomaticRule::IndependentReview)
    );
    assert_eq!(
        all[HEALER_NOTES_HOOK].0,
        Some(AutomaticRule::IndependentReview)
    );
}

#[test]
fn a_reviewed_fix_is_approved_only_with_a_matching_independent_ship_row() {
    let trees = prompt_fix();
    let digest = digest_of(&trees, &[PROMPT]);
    let approved = opinions(
        true,
        rows(
            Some(change_row(HealChangeKind::Fix)),
            Some(review_row(&digest)),
        ),
        &trees,
        &[PROMPT],
        Author::healer("heal h1"),
    );
    assert_eq!(
        opinion(&approved, HEALER_REVIEW_HOOK),
        ApprovalOpinion::Approve(
            "independent review said ship (heal h1, review round 2)".to_string()
        )
    );
    assert!(verdict(&approved).is_approved());

    // The review ran in one of the fix sessions: the author reviewed itself.
    let mut own = review_row(&digest);
    own.reviewer_session = "session-fix-2".to_string();
    let all = opinions(
        true,
        rows(Some(change_row(HealChangeKind::Fix)), Some(own)),
        &trees,
        &[PROMPT],
        Author::healer("heal h1"),
    );
    assert_eq!(
        opinion(&all, HEALER_REVIEW_HOOK),
        ApprovalOpinion::NoOpinion
    );
    assert!(!verdict(&all).is_approved());

    // The review did not say ship.
    let mut sent_back = review_row(&digest);
    sent_back.verdict = "fix_first".to_string();
    let all = opinions(
        true,
        rows(Some(change_row(HealChangeKind::Fix)), Some(sent_back)),
        &trees,
        &[PROMPT],
        Author::healer("heal h1"),
    );
    assert_eq!(
        opinion(&all, HEALER_REVIEW_HOOK),
        ApprovalOpinion::NoOpinion
    );

    // The review is of another heal.
    let mut other = review_row(&digest);
    other.heal_id = "h2".to_string();
    let all = opinions(
        true,
        rows(Some(change_row(HealChangeKind::Fix)), Some(other)),
        &trees,
        &[PROMPT],
        Author::healer("heal h1"),
    );
    assert_eq!(
        opinion(&all, HEALER_REVIEW_HOOK),
        ApprovalOpinion::NoOpinion
    );
}

#[test]
fn a_fix_whose_files_differ_from_the_reviewed_ones_waits_for_a_person() {
    let trees = prompt_fix();
    let digest = digest_of(&trees, &[PROMPT]);
    // After a rebase, say, the prompt is not the one reviewed.
    let trees = trees.change(PROMPT, "rebased prompt\n");
    let all = opinions(
        true,
        rows(
            Some(change_row(HealChangeKind::Fix)),
            Some(review_row(&digest)),
        ),
        &trees,
        &[PROMPT],
        Author::healer("heal h1"),
    );
    assert_eq!(
        opinion(&all, HEALER_REVIEW_HOOK),
        ApprovalOpinion::NoOpinion
    );
    assert!(!verdict(&all).is_approved());
}

#[test]
fn session_ids_are_trimmed_before_the_independence_check() {
    let trees = prompt_fix();
    let digest = digest_of(&trees, &[PROMPT]);
    let mut own = review_row(&digest);
    own.reviewer_session = " session-fix-2\n".to_string();
    let all = opinions(
        true,
        rows(Some(change_row(HealChangeKind::Fix)), Some(own)),
        &trees,
        &[PROMPT],
        Author::healer("heal h1"),
    );
    assert_eq!(
        opinion(&all, HEALER_REVIEW_HOOK),
        ApprovalOpinion::NoOpinion
    );
}

#[cfg(unix)]
fn review_opinion(trees: &Trees, digest: &str, paths: &[&str]) -> ApprovalOpinion {
    let all = opinions(
        true,
        rows(
            Some(change_row(HealChangeKind::Fix)),
            Some(review_row(digest)),
        ),
        trees,
        paths,
        Author::healer("heal h1"),
    );
    opinion(&all, HEALER_REVIEW_HOOK)
}

#[cfg(unix)]
#[test]
fn a_reviewed_file_swapped_for_a_same_content_symlink_is_not_approved() {
    let trees = prompt_fix();
    let digest = digest_of(&trees, &[PROMPT]);
    assert!(matches!(
        review_opinion(&trees, &digest, &[PROMPT]),
        ApprovalOpinion::Approve(_)
    ));
    let target = trees.change.path().join("definitions/real.md");
    std::fs::write(&target, "new prompt\n").unwrap();
    let link = trees.change.path().join("definitions").join(PROMPT);
    std::fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(&target, &link).unwrap();
    assert_ne!(digest_of(&trees, &[PROMPT]), digest);
    assert_eq!(
        review_opinion(&trees, &digest, &[PROMPT]),
        ApprovalOpinion::NoOpinion
    );
    // Even a digest taken of the symlink itself is not approved.
    let linked = digest_of(&trees, &[PROMPT]);
    assert_eq!(
        review_opinion(&trees, &linked, &[PROMPT]),
        ApprovalOpinion::NoOpinion
    );
}

#[cfg(unix)]
#[test]
fn a_mode_only_change_is_not_approved() {
    use std::os::unix::fs::PermissionsExt as _;
    let trees = prompt_fix();
    let digest = digest_of(&trees, &[PROMPT]);
    let file = trees.change.path().join("definitions").join(PROMPT);
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_ne!(digest_of(&trees, &[PROMPT]), digest);
    assert_eq!(
        review_opinion(&trees, &digest, &[PROMPT]),
        ApprovalOpinion::NoOpinion
    );
}

#[cfg(unix)]
#[test]
fn a_symlinked_parent_directory_is_not_approved_and_needs_a_person() {
    let trees = Trees::new().change("elsewhere/fix.md", "new prompt\n");
    let definitions = trees.change.path().join("definitions");
    std::os::unix::fs::symlink(definitions.join("elsewhere"), definitions.join("workflows"))
        .unwrap();
    let path = "workflows/fix.md";
    let digest = digest_of(&trees, &[path]);
    assert_eq!(
        review_opinion(&trees, &digest, &[path]),
        ApprovalOpinion::NoOpinion
    );
    let all = opinions(
        true,
        MapRows::default(),
        &trees,
        &[path],
        Author::healer("heal h1"),
    );
    assert!(matches!(
        opinion(&all, HEALER_PROTECTED_HOOK),
        ApprovalOpinion::NeedsPerson(_)
    ));
}

#[cfg(unix)]
#[test]
fn a_protected_path_that_is_a_symlink_needs_a_person() {
    let trees = Trees::new()
        .master("policy/network.toml", "allow = []\n")
        .change("real.toml", "allow = []\n");
    let definitions = trees.change.path().join("definitions");
    std::fs::create_dir_all(definitions.join("policy")).unwrap();
    std::os::unix::fs::symlink(
        definitions.join("real.toml"),
        definitions.join("policy/network.toml"),
    )
    .unwrap();
    let all = opinions(
        true,
        MapRows::default(),
        &trees,
        &["policy/network.toml"],
        Author::healer("heal h1"),
    );
    let ApprovalOpinion::NeedsPerson(reason) = opinion(&all, HEALER_PROTECTED_HOOK) else {
        panic!("{all:?}");
    };
    assert!(reason.contains("symlink"), "{reason}");
}

#[test]
fn the_digest_leaves_out_the_task_tree() {
    let trees = prompt_fix().change("tasks/a/task.toml", "first\n");
    let paths = [PROMPT, "tasks/a/task.toml"];
    let before = digest_of(&trees, &paths);
    let trees = trees.change("tasks/a/task.toml", "stamped\n");
    assert_eq!(digest_of(&trees, &paths), before);
    assert_eq!(digest_of(&trees, &[PROMPT]), before);
    let trees = trees.change(PROMPT, "other\n");
    assert_ne!(digest_of(&trees, &paths), before);
}

#[test]
fn a_change_with_no_heal_row_gets_no_approval() {
    let trees = prompt_fix();
    let digest = digest_of(&trees, &[PROMPT]);
    // A ship review row alone, with no row of the change.
    let all = opinions(
        true,
        rows(None, Some(review_row(&digest))),
        &trees,
        &[PROMPT],
        Author::healer("heal h1"),
    );
    for name in [HEALER_PROTECTED_HOOK, HEALER_REVIEW_HOOK, HEALER_NOTES_HOOK] {
        assert_eq!(opinion(&all, name), ApprovalOpinion::NoOpinion, "{name}");
    }
    assert!(!verdict(&all).is_approved());

    // A fix with no review row.
    let all = opinions(
        true,
        rows(Some(change_row(HealChangeKind::Fix)), None),
        &trees,
        &[PROMPT],
        Author::healer("heal h1"),
    );
    assert_eq!(
        opinion(&all, HEALER_REVIEW_HOOK),
        ApprovalOpinion::NoOpinion
    );
    assert!(!verdict(&all).is_approved());
}

#[test]
fn a_healer_change_touching_the_protected_section_waits_for_a_person_even_with_a_ship_row() {
    let trees = prompt_fix()
        .master(
            "workflows/build/workflow.toml",
            "schema = 1\nname = \"build\"\nstart = \"only\"\n\n[heal]\nenabled = true\nmax_per_job = 3\n",
        )
        .change(
            "workflows/build/workflow.toml",
            "schema = 1\nname = \"build\"\nstart = \"only\"\n\n[heal]\nenabled = true\nmax_per_job = 9\n",
        )
        .change("policy/network.toml", "allow = [\"*\"]\n");
    let paths = [
        PROMPT,
        "workflows/build/workflow.toml",
        "policy/network.toml",
    ];
    let digest = digest_of(&trees, &paths);
    let all = opinions(
        true,
        rows(
            Some(change_row(HealChangeKind::Fix)),
            Some(review_row(&digest)),
        ),
        &trees,
        &paths,
        Author::healer("heal h1"),
    );
    let ApprovalOpinion::NeedsPerson(reason) = opinion(&all, HEALER_PROTECTED_HOOK) else {
        panic!("{all:?}");
    };
    assert!(
        reason.contains("touches the protected section: policy-files: policy/network.toml"),
        "{reason}"
    );
    assert!(
        reason.contains(
            "touches the protected section: workflow-heal: workflows/build/workflow.toml: heal"
        ),
        "{reason}"
    );
    // The review approves, but the protected violation wins.
    assert!(matches!(
        opinion(&all, HEALER_REVIEW_HOOK),
        ApprovalOpinion::Approve(_)
    ));
    let verdict = verdict(&all);
    assert!(!verdict.is_approved());
    assert!(
        verdict.waiting_reason().is_some_and(
            |reason| reason.contains("healer-protected: touches the protected section")
        ),
        "{verdict:?}"
    );
}

#[test]
fn a_project_protected_addition_on_master_holds_a_healer_change() {
    let trees = Trees::new()
        .master(
            "supervision/protected.toml",
            "[[paths]]\nid = \"billing\"\nglobs = [\"billing/**\"]\nwhy = \"money\"\n",
        )
        .master("billing/rates.toml", "rate = 1\n")
        .change("billing/rates.toml", "rate = 2\n");
    let all = opinions(
        true,
        MapRows::default(),
        &trees,
        &["billing/rates.toml"],
        Author::healer("heal h1"),
    );
    assert_eq!(
        opinion(&all, HEALER_PROTECTED_HOOK),
        ApprovalOpinion::NeedsPerson(
            "touches the protected section: billing: billing/rates.toml".to_string()
        )
    );
    // Another author's change is not the healer's to judge.
    let all = opinions(
        true,
        MapRows::default(),
        &trees,
        &["billing/rates.toml"],
        Author::workflow("run 3"),
    );
    assert_eq!(
        opinion(&all, HEALER_PROTECTED_HOOK),
        ApprovalOpinion::NoOpinion
    );
}

#[test]
fn a_notes_only_change_of_a_heal_is_approved_and_one_with_another_file_is_not() {
    let trees = Trees::new()
        .master(NOTES, "# Healing notes: build\n")
        .change(NOTES, "# Healing notes: build\n\n## Entries\n")
        .change("workflows/build/prompts/fix.md", "sneaked in\n");
    let all = opinions(
        true,
        rows(Some(change_row(HealChangeKind::Notes)), None),
        &trees,
        &[NOTES],
        Author::healer("heal h1"),
    );
    assert_eq!(
        opinion(&all, HEALER_NOTES_HOOK),
        ApprovalOpinion::Approve("notes-only change of heal h1".to_string())
    );
    assert_eq!(
        opinion(&all, HEALER_PROTECTED_HOOK),
        ApprovalOpinion::NoOpinion
    );
    assert!(verdict(&all).is_approved());

    let all = opinions(
        true,
        rows(Some(change_row(HealChangeKind::Notes)), None),
        &trees,
        &[NOTES, "workflows/build/prompts/fix.md"],
        Author::healer("heal h1"),
    );
    assert_eq!(opinion(&all, HEALER_NOTES_HOOK), ApprovalOpinion::NoOpinion);
    assert!(!verdict(&all).is_approved());

    // A fix that only changes the notes file is not a notes change.
    let all = opinions(
        true,
        rows(Some(change_row(HealChangeKind::Fix)), None),
        &trees,
        &[NOTES],
        Author::healer("heal h1"),
    );
    assert_eq!(opinion(&all, HEALER_NOTES_HOOK), ApprovalOpinion::NoOpinion);
}

#[test]
fn a_proposal_gets_no_approval_from_any_heal_hook() {
    let trees = Trees::new().master(NOTES, "old\n").change(NOTES, "new\n");
    let digest = digest_of(&trees, &[NOTES]);
    for kind in [HealChangeKind::Proposal, HealChangeKind::Test] {
        let all = opinions(
            true,
            rows(Some(change_row(kind)), Some(review_row(&digest))),
            &trees,
            &[NOTES],
            Author::healer("heal h1"),
        );
        for (name, (_, opinion)) in &all {
            assert!(
                !matches!(opinion, ApprovalOpinion::Approve(_)),
                "{kind:?} {name}: {opinion:?}"
            );
        }
        assert!(!verdict(&all).is_approved(), "{kind:?}");
    }
}

#[test]
fn every_heal_hook_has_no_opinion_while_supervision_is_off() {
    let trees = prompt_fix().change("policy/network.toml", "allow = [\"*\"]\n");
    let paths = [PROMPT, "policy/network.toml"];
    let digest = digest_of(&trees, &paths);
    for kind in [HealChangeKind::Fix, HealChangeKind::Notes] {
        let mut change = change_row(kind);
        change.notes_path = PROMPT.to_string();
        let all = opinions(
            false,
            rows(Some(change), Some(review_row(&digest))),
            &trees,
            &paths,
            Author::healer("heal h1"),
        );
        assert_eq!(all.len(), 3);
        for (name, (_, opinion)) in &all {
            assert_eq!(*opinion, ApprovalOpinion::NoOpinion, "{kind:?} {name}");
        }
    }
}

fn location(root: &TempDir) -> Location {
    let folder = root.path().join("project");
    let state = folder.join("state");
    std::fs::create_dir_all(&state).unwrap();
    Location {
        id: PROJECT.to_string(),
        repository: folder.join("repository"),
        working_copies: folder.join("working-copies"),
        files: folder.join("files"),
        state,
        folder,
        remote: None,
        converted_from: None,
    }
}

#[test]
fn the_project_state_rows_are_read_from_the_project_store() {
    let root = TempDir::new().unwrap();
    let location = location(&root);
    let hooks = StateApplyHooks::default();
    let writer = StateStore::open_writer_with_hooks(&location, &hooks).unwrap();
    let change = change_row(HealChangeKind::Notes);
    let review = review_row("abc");
    writer
        .transact(|tx| {
            tx.kv(HEAL_NAMESPACE)
                .put(&change_key(CHANGE), change.to_value())?;
            tx.kv(HEAL_NAMESPACE)
                .put(&review_key(CHANGE), review.to_value())
        })
        .unwrap();
    let file = root.path().join("project-repositories.toml");
    RepositoryLocations::load(&file)
        .unwrap()
        .record(location)
        .unwrap();

    let rows = ProjectStateRows::new(&file);
    assert_eq!(rows.change(PROJECT, CHANGE), Some(change));
    assert_eq!(rows.review(PROJECT, CHANGE), Some(review));
    assert_eq!(rows.change(PROJECT, "change-2"), None);
    assert_eq!(rows.change("project-2", CHANGE), None);
}

#[gpui::test]
fn the_heal_hooks_follow_the_supervision_setting(cx: &mut TestAppContext) {
    let switch = cx.update(|cx| {
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        crate::install_with_switch(cx).1
    });
    assert!(switch.on());
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.supervision.get_or_insert_default().enabled = Some(false);
            });
        });
    });
    assert!(!switch.on());
}
