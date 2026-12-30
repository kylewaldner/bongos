use std::sync::Arc;

use gpui::TestAppContext;

use crate::project_hooks::{ProjectHooks, project_hooks, set_project_hooks};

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
