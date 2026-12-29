//! The rule set of the definitions check: what the app registers for check 1 and the landing
//! checks, built with no app from the owning crates' `contribute` functions.

use bongos_project_repo::{BUILTIN_RULES, Contributor, DefinitionRuleSet, RuleContext};

/// Every contributor the app installs, in the order the `init`s install them: the one list the
/// rule set is built from and the app's installed contributors are compared with.
pub const CONTRIBUTORS: &[Contributor] = &[
    BUILTIN_RULES,
    bongos_checks::RULES,
    bongos_checks::landing::RULES,
    bongos_lanes::RULES,
    bongos_pools::RULES,
    bongos_unattended::RULES,
    bongos_project_profile::RULES,
    bongos_supervision::RULES,
    bongos_graph::RULES,
    bongos_workflow::landing::RULES,
];

/// The rules the definitions check applies under `context`: the built-in checks of the project
/// repository and everything the owning crates contribute. It reads only `context`, never an
/// `init` that ran in the process, so a process with no app holds the same rules as the app.
pub fn rule_set(context: &RuleContext) -> DefinitionRuleSet {
    let mut set = DefinitionRuleSet::new(context.clone());
    for contributor in CONTRIBUTORS {
        (contributor.contribute)(&mut set, context);
    }
    set
}

#[cfg(test)]
mod tests {
    use super::*;
    use bongos_project_repo::{
        CheckSettings, DefinitionFolders, InstalledRules, installed_rules, registered_checks,
    };

    fn rule_set(settings: &CheckSettings) -> DefinitionRuleSet {
        super::rule_set(&RuleContext::new(settings.clone()))
    }
    use gpui::TestAppContext;
    use settings::SettingsStore;

    /// What a rule set holds, as plain values: folder names with their validators, hooks, kind and
    /// check names, amending checks with their stamp paths and whether a workflow resolver is
    /// installed. Tree checks are left out because the registry never holds them (the no-init
    /// test asserts them directly), and `bongos_checks::landing::register(engine)` is not part
    /// of the comparison. Each list is sorted, since the init functions register in their own order.
    /// Folders are named with their validator's name, hooks by their names.
    #[derive(Debug, PartialEq)]
    struct Snapshot {
        folders: Vec<(String, String)>,
        hooks: Vec<String>,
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
        let rules = set.snapshot();
        Snapshot {
            folders: sorted(rules.folders),
            hooks: sorted(rules.hooks),
            kinds: sorted(rules.kinds),
            checks: sorted(rules.checks),
            amending: sorted(rules.amending.into_iter().map(|(name, _)| name).collect()),
            stamp_paths: sorted(set.stamp_paths()),
            has_workflow_resolver: rules.has_workflow_resolver,
        }
    }

    /// Runs the `init` of every owning crate under the shipped settings and gives the rules
    /// installed: the installed contributors and what the registration functions registered.
    fn registered(cx: &mut TestAppContext) -> DefinitionRuleSet {
        cx.update(|cx| {
            let store = SettingsStore::new(cx, &settings::default_settings());
            cx.set_global(store);
            bongos_project_repo::init(cx);
            bongos_checks::init(cx);
            bongos_lanes::init(cx);
            bongos_pools::init(cx);
            bongos_unattended::init(cx);
            bongos_project_profile::init(cx);
            bongos_supervision::init(cx);
            bongos_graph::init(cx);
            bongos_workflow::init(cx);
            (*installed_rules(cx)).clone()
        })
    }

    /// An app that ran every crate's `init` installed exactly the contributors of
    /// [`CONTRIBUTORS`], by name.
    #[gpui::test]
    fn the_inits_install_exactly_the_contributors(cx: &mut TestAppContext) {
        registered(cx);
        let mut installed: Vec<&str> =
            cx.update(|cx| cx.global::<InstalledRules>().contributor_names().collect());
        installed.retain(|name| *name != bongos_project_repo::LEGACY_CONTRIBUTOR);
        installed.sort_unstable();
        let mut listed: Vec<&str> = CONTRIBUTORS.iter().map(|c| c.name).collect();
        listed.sort_unstable();
        assert_eq!(installed, listed);
    }

    #[gpui::test]
    fn the_registered_rules_equal_the_rule_set(cx: &mut TestAppContext) {
        let from_init = registered(cx);
        let built = rule_set(&CheckSettings::shipped());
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

    fn installed(settings: CheckSettings) -> InstalledRules {
        let mut rules = InstalledRules::new(settings);
        for contributor in CONTRIBUTORS {
            rules.install(*contributor);
        }
        rules
    }

    /// Pools turned on and then off again give the rules of a start with pools off.
    #[test]
    fn pools_on_then_off_give_the_rules_of_a_start_with_pools_off() {
        let off = CheckSettings::shipped().with("pools.enabled", false.into());
        let on = CheckSettings::shipped().with("pools.enabled", true.into());
        let fresh = installed(off.clone());
        let mut toggled = installed(off.clone());
        assert!(toggled.rebuild_with(Ok(on.clone())));
        let while_on = toggled.set();
        assert!(while_on.has_folder("pools"));
        assert_ne!(while_on.snapshot(), fresh.set().snapshot());
        assert!(toggled.rebuild_with(Ok(off.clone())));
        assert_eq!(*toggled.set(), *fresh.set());
        assert_eq!(toggled.set().snapshot(), fresh.set().snapshot());
        // Each equals the rules the definitions check applies with no app.
        assert_eq!(fresh.set().snapshot(), rule_set(&off).snapshot());
        assert_eq!(while_on.snapshot(), rule_set(&on).snapshot());
        for folder in ["pools", "queues", "triggers"] {
            assert!(!toggled.set().has_folder(folder), "{folder} is off");
        }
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
