use std::sync::Arc;

use gpui::TestAppContext;

use crate::project_hooks::{ProjectHooks, extend_unique, project_hooks, set_project_hooks};

#[gpui::test]
fn the_global_is_the_arc_the_binary_passed_in(cx: &mut TestAppContext) {
    let passed = Arc::new(ProjectHooks::new());
    cx.update(|cx| {
        assert!(project_hooks(cx).is_none());
        set_project_hooks(passed.clone(), cx);
        let installed = project_hooks(cx).expect("installed");
        assert!(Arc::ptr_eq(&installed, &passed));
    });
}

#[gpui::test]
fn two_contexts_stay_apart(cx: &mut TestAppContext) {
    let first = Arc::new(ProjectHooks::new());
    let second = Arc::new(ProjectHooks::new());
    first.state_apply_hooks.insert("a", Arc::new(NoHook));
    assert_eq!(first.state_apply_hooks.len(), 1);
    assert_eq!(second.state_apply_hooks.len(), 0);
    assert!(!Arc::ptr_eq(&first, &second));
    cx.update(|cx| {
        set_project_hooks(first.clone(), cx);
        assert!(Arc::ptr_eq(&project_hooks(cx).unwrap(), &first));
        set_project_hooks(second.clone(), cx);
        assert!(Arc::ptr_eq(&project_hooks(cx).unwrap(), &second));
        assert_eq!(project_hooks(cx).unwrap().state_apply_hooks.len(), 0);
    });
    assert_eq!(first.state_apply_hooks.len(), 1);
}

struct NoHook;

impl crate::state_hooks::StateApplyHook for NoHook {
    fn name(&self) -> &str {
        "no-hook"
    }

    fn apply(
        &self,
        _tx: &mut crate::state::StateTx,
        _change: &crate::state_hooks::StateApplyChange,
    ) -> anyhow::Result<()> {
        Ok(())
    }
}

struct Idle(&'static str);

impl crate::ActivitySource for Idle {
    fn name(&self) -> &str {
        self.0
    }

    fn activity(&self, _project_id: &str) -> Vec<String> {
        vec![format!("{} is running", self.0)]
    }

    fn hold_new_work(&self, _project_id: &str) {}

    fn release_new_work(&self, _project_id: &str) {}
}

struct Records(&'static str);

impl crate::MachineRecordSource for Records {
    fn name(&self) -> &str {
        self.0
    }

    fn count(&self, _project_id: &str) -> Vec<(String, usize)> {
        vec![(self.0.to_string(), 1)]
    }

    fn paths(&self, _project_id: &str) -> Vec<std::path::PathBuf> {
        Vec::new()
    }

    fn forget(&self, _project_id: &str) -> anyhow::Result<()> {
        Ok(())
    }
}

fn repo() -> (tempfile::TempDir, crate::ProjectRepo) {
    let dir = tempfile::tempdir().unwrap();
    let location = crate::test_support::location(&dir);
    let repo = crate::ProjectRepo::new(location, crate::Git::at("git".into()).isolated());
    (dir, repo)
}

#[gpui::test]
fn a_repo_reads_the_global_handle_after_use_registered_checks(cx: &mut TestAppContext) {
    let (_dir, repo) = repo();
    let clone = repo.clone();
    let global = Arc::new(ProjectHooks::new());
    assert!(!Arc::ptr_eq(&repo.hooks(), &global));
    cx.update(|cx| {
        set_project_hooks(global.clone(), cx);
        repo.use_registered_checks(cx);
    });
    assert!(Arc::ptr_eq(&repo.hooks(), &global));
    assert!(Arc::ptr_eq(&clone.hooks(), &global));
}

#[test]
fn a_repo_built_before_a_registration_sees_the_activity_source() {
    let (_dir, repo) = repo();
    let hooks = Arc::new(ProjectHooks::new());
    repo.use_hooks(hooks.clone());
    let before = repo.activity_sources().len();
    hooks
        .activity_sources
        .insert("late-activity", Arc::new(Idle("late-activity")));
    let sources = repo.activity_sources();
    assert_eq!(sources.len(), before + 1);
    assert_eq!(sources.last().unwrap().name(), "late-activity");
}

#[test]
fn remove_facts_built_before_a_registration_see_the_sources() {
    let dir = tempfile::tempdir().unwrap();
    let record = dir.path().join("locations.toml");
    let hooks = Arc::new(ProjectHooks::new());
    let facts = crate::RemoveFacts::machine(
        crate::RepositoryLocations::load(&record).unwrap(),
        crate::Git::at("git".into()).isolated(),
        hooks.clone(),
    );
    assert!(Arc::ptr_eq(&facts.hooks, &hooks));
    let activity = facts.activity_sources().len();
    let records = facts.record_sources().len();
    hooks
        .activity_sources
        .insert("late-activity", Arc::new(Idle("late-activity")));
    hooks
        .machine_record_sources
        .insert("late-records", Arc::new(Records("late-records")));
    assert_eq!(facts.activity_sources().len(), activity + 1);
    assert_eq!(facts.record_sources().len(), records + 1);
    assert_eq!(
        facts.record_sources().last().unwrap().name(),
        "late-records"
    );
}

#[test]
fn extend_unique_skips_entries_already_listed() {
    let first: Arc<dyn crate::state_hooks::StateApplyHook> = Arc::new(NoHook);
    let second: Arc<dyn crate::state_hooks::StateApplyHook> = Arc::new(NoHook);
    let mut all = vec![first.clone()];
    extend_unique(&mut all, &[first.clone(), second.clone(), second.clone()]);
    assert_eq!(all.len(), 2);
    assert!(Arc::ptr_eq(&all[0], &first));
    assert!(Arc::ptr_eq(&all[1], &second));
}
