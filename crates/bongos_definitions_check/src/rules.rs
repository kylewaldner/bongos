//! The rule set of the definitions check: what the app registers for check 1 and the landing
//! checks, built with no app from the owning crates' `contribute` functions.

use std::sync::Arc;

use bongos_project_repo::{CheckSettings, DefinitionRuleSet, contribute_builtins};
use bongos_workflow::EngineWiring;

/// The rules the definitions check applies with `settings`: the built-in checks of the project
/// repository and everything the owning crates contribute. It reads only `settings`, never an
/// `init` that ran in the process, so a process with no app holds the same rules as the app.
pub fn rule_set(settings: &CheckSettings) -> DefinitionRuleSet {
    rule_set_with(settings, &Arc::default())
}

/// [`rule_set`] over `wiring`: the workflow resolver and the `workflow` checks read it, as the
/// app's do read the wiring of its engine.
pub fn rule_set_with(settings: &CheckSettings, wiring: &Arc<EngineWiring>) -> DefinitionRuleSet {
    let mut set = DefinitionRuleSet::new();
    contribute_builtins(&mut set, settings);
    bongos_checks::contribute(&mut set, settings);
    bongos_checks::landing::contribute(&mut set, settings);
    bongos_lanes::contribute(&mut set, settings);
    bongos_pools::contribute(&mut set, settings);
    bongos_unattended::contribute(&mut set, settings);
    bongos_project_profile::contribute(&mut set, settings);
    bongos_supervision::contribute(&mut set, settings);
    bongos_graph::contribute(&mut set, settings);
    bongos_workflow::landing::contribute(&mut set, settings, wiring);
    set
}

#[cfg(test)]
mod tests {
    use super::*;
    use bongos_project_repo::{DefinitionFolders, registered_checks};
    use gpui::TestAppContext;
    use settings::SettingsStore;

    /// What a rule set holds, as plain values: folder names with what their validators answer for
    /// a probe file (a validator is a closure, so it has no address to compare), hooks, kind and
    /// check names, amending checks with their stamp paths and whether a workflow resolver is
    /// installed. Tree checks are left out because the registry never holds them (the no-init
    /// test asserts them directly), and `bongos_checks::landing::register(engine)` is not part
    /// of the comparison. Each list is sorted, since the init functions register in their own order.
    #[derive(Debug, PartialEq)]
    struct Snapshot {
        folders: Vec<(String, String)>,
        hooks: Vec<usize>,
        kinds: Vec<String>,
        checks: Vec<String>,
        amending: Vec<String>,
        stamp_paths: Vec<String>,
        has_workflow_resolver: bool,
    }

    fn sorted<T: Ord>(mut values: Vec<T>) -> Vec<T> {
        values.sort();
        values
    }

    fn snapshot(set: &DefinitionRuleSet) -> Snapshot {
        Snapshot {
            folders: sorted(
                set.folders()
                    .iter()
                    .map(|(name, validator)| {
                        let probe = format!("{name}/{name}.toml");
                        let answer = validator(std::path::Path::new(&probe), "not toml [\n");
                        (name.clone(), format!("{answer:?}"))
                    })
                    .collect(),
            ),
            hooks: sorted(set.hooks().iter().map(|hook| *hook as usize).collect()),
            kinds: sorted(set.kind_names().map(str::to_string).collect()),
            checks: sorted(set.check_names().map(str::to_string).collect()),
            amending: sorted(set.amending_names().map(str::to_string).collect()),
            stamp_paths: sorted(set.stamp_paths()),
            has_workflow_resolver: set.has_workflow_resolver(),
        }
    }

    /// Runs the `init` of every owning crate under the shipped settings and gives what they
    /// registered.
    fn registered(cx: &mut TestAppContext) -> DefinitionRuleSet {
        cx.update(|cx| {
            let store = SettingsStore::new(cx, &settings::default_settings());
            cx.set_global(store);
            bongos_project_repo::init(cx);
            bongos_checks::init(cx);
            bongos_lanes::init(cx);
            bongos_pools::init(cx);
            bongos_workflow::init(cx);
            bongos_unattended::init(cx);
            bongos_project_profile::init(cx);
            bongos_supervision::init(cx);
            bongos_graph::init(cx);
            registered_checks(cx).definition_rule_set()
        })
    }

    #[gpui::test]
    fn the_registered_rules_equal_the_rule_set(cx: &mut TestAppContext) {
        let from_init = registered(cx);
        let wiring = cx.update(|cx| {
            bongos_workflow::EngineExtensions::update(cx, |extensions| extensions.wiring.clone())
        });
        let built = rule_set_with(&CheckSettings::shipped(), &wiring);
        assert_eq!(snapshot(&from_init), snapshot(&built));
    }

    #[gpui::test]
    fn a_folder_only_an_init_registers_is_a_difference(cx: &mut TestAppContext) {
        let extra = cx.update(|cx| {
            DefinitionFolders::register("only-in-init", |_, _| Vec::new(), cx);
            registered_checks(cx).definition_rule_set()
        });
        let built = rule_set(&CheckSettings::shipped());
        assert_ne!(snapshot(&extra), snapshot(&built));
        assert!(extra.has_folder("only-in-init"));
        assert!(!built.has_folder("only-in-init"));
    }

    #[test]
    fn the_rule_set_holds_the_gated_rules_with_no_init() {
        let set = rule_set(&CheckSettings::shipped());
        for folder in ["pools", "profiles", "healing", "supervision", "watchers"] {
            assert!(set.has_folder(folder), "{folder} is a folder");
        }
        for check in ["project-profile", "heal-tiers"] {
            assert!(set.has_check(check), "{check} is a check");
            assert!(
                set.tree_checks().iter().any(|tree| tree.name == check),
                "{check} is a tree check"
            );
        }
    }
}
