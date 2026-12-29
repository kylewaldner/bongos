use bongos_project_profile_model::validate::Rules;
use bongos_project_repo::LandingCheck;
use bongos_project_repo_model::checks::CheckPhase;
use bongos_project_repo_model::{ChangeSummary, FileChange};

use crate::definition_files::DefinitionFiles;
use crate::folder::{default_rules, validate_profiles_folder};
use crate::landing::{
    CHECK_NAME, ProfileLandingCheck, changed_paths, profile_problems, refusals,
    touches_profile_folders,
};

const PROFILE: &str = "profiles/desk/profile.toml";

const LANES: &str = r#"schema = 1

[[kind]]
name = "build"
count = 1
[kind.binding]
dirs = ["target", "scratch"]
trees = [{ repo = "app", mode = "persistent" }]
[kind.binding.hooks]
before_job = { run = "hooks/before.sh" }

[[kind]]
name = "review"
count = 1
"#;

const POOLS: &str = r#"schema = 1

[[pool]]
name = "compile"
kind = "slots"
size = 2

[[pool]]
name = "reads"
kind = "rw"
"#;

const POOLS_WITHOUT_COMPILE: &str = r#"schema = 1

[[pool]]
name = "reads"
kind = "rw"
"#;

const TRIGGERS: &str = r#"schema = 1

[[trigger]]
name = "nightly"
on = { timer = { at = ["04:30"] } }
action = { dispatcher = {} }

[[trigger]]
name = "after-x"
on = { task_done = "x" }
action = { dispatcher = {} }
"#;

fn rules() -> Rules {
    default_rules()
}

/// The project's declarations with one profile.
fn tree_with(profile: &str, pools: &str) -> DefinitionFiles {
    DefinitionFiles::new([
        ("lanes/lanes.toml".to_string(), LANES.to_string()),
        ("pools/pools.toml".to_string(), pools.to_string()),
        ("triggers/triggers.toml".to_string(), TRIGGERS.to_string()),
        (PROFILE.to_string(), profile.to_string()),
    ])
}

fn without_profile() -> DefinitionFiles {
    DefinitionFiles::new([
        ("lanes/lanes.toml".to_string(), LANES.to_string()),
        ("pools/pools.toml".to_string(), POOLS.to_string()),
        ("triggers/triggers.toml".to_string(), TRIGGERS.to_string()),
    ])
}

fn profile_change() -> Vec<String> {
    vec![PROFILE.to_string()]
}

/// The refusals of a landing that adds `profile` to a project that had none.
fn landing(profile: &str) -> Vec<String> {
    refusals(
        &without_profile(),
        &tree_with(profile, POOLS),
        &profile_change(),
        &rules(),
    )
    .iter()
    .map(ToString::to_string)
    .collect()
}

fn line_of(text: &str, needle: &str) -> usize {
    text.lines()
        .position(|line| line.contains(needle))
        .map(|index| index + 1)
        .unwrap_or_else(|| panic!("`{needle}` is not in the text"))
}

const GOOD: &str = r#"schema = 1
name = "Desk"

[lanes.build]
count = 2
[[lanes.build.lane]]
match = "build-{lane_index}"
dirs = { target = { path = "/data/{lane}/target" } }
trees = { app = { path = "/data/{lane}/app" } }

[pools.compile]
size = 1

[timers.nightly]
at = ["04:30"]

[hooks]
before_job = "scripts/before.sh"
"#;

#[test]
fn a_profile_that_matches_the_declarations_lands() {
    assert_eq!(landing(GOOD), Vec::<String>::new());
}

#[test]
fn an_undeclared_lane_kind_is_refused_with_file_and_line() {
    let text = GOOD.replace("[lanes.build]", "[lanes.buidl]");
    let line = line_of(&text, "[lanes.buidl]");
    let refused = landing(&text);
    assert_eq!(
        refused,
        [format!(
            "{PROFILE} line {line}: lane kind `buidl` is not in lanes/lanes.toml"
        )]
    );
}

#[test]
fn an_undeclared_pool_is_refused_with_file_and_line() {
    let text = GOOD.replace("[pools.compile]", "[pools.compil]");
    let line = line_of(&text, "[pools.compil]");
    assert_eq!(
        landing(&text),
        [format!(
            "{PROFILE} line {line}: pool `compil` is not declared in pools/pools.toml"
        )]
    );
}

#[test]
fn an_undeclared_timer_is_refused_with_file_and_line() {
    let text = GOOD.replace("[timers.nightly]", "[timers.weekly]");
    let line = line_of(&text, "[timers.weekly]");
    assert_eq!(
        landing(&text),
        [format!(
            "{PROFILE} line {line}: timer `weekly` is not declared in triggers/triggers.toml"
        )]
    );
}

#[test]
fn a_trigger_that_is_not_a_timer_is_refused() {
    let text = GOOD.replace("[timers.nightly]", "[timers.after-x]");
    let refused = landing(&text);
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert!(refused[0].contains("is not a timer"), "{refused:?}");
}

#[test]
fn a_size_on_a_pool_kind_without_one_is_refused() {
    let text = GOOD.replace("[pools.compile]\nsize = 1", "[pools.reads]\nsize = 1");
    let line = line_of(&text, "size = 1");
    assert_eq!(
        landing(&text),
        [format!(
            "{PROFILE} line {line}: pool `reads` is a rw pool and has no size"
        )]
    );
}

#[test]
fn hook_points_must_be_declared_by_the_binding() {
    // The all-kinds form is fine when some kind declares the point, and an error when none does.
    let none = GOOD.replace("before_job = ", "after_job = ");
    let refused = landing(&none);
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert!(
        refused[0].contains("no lane kind in lanes/lanes.toml declares hook point `after_job`"),
        "{refused:?}"
    );

    // The per-kind form names a kind and a point of that kind.
    let per_kind = format!("{GOOD}\n[hooks.kinds.review]\nbefore_job = \"scripts/x.sh\"\n");
    let refused = landing(&per_kind);
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert!(
        refused[0].contains("lane kind `review` does not declare hook point `before_job`"),
        "{refused:?}"
    );
    let per_kind = format!("{GOOD}\n[hooks.kinds.build]\nbefore_job = \"scripts/x.sh\"\n");
    assert_eq!(landing(&per_kind), Vec::<String>::new());
}

#[test]
fn locations_must_be_in_the_binding() {
    let text = GOOD
        .replace("dirs = { target", "dirs = { cache")
        .replace("trees = { app", "trees = { web");
    let refused = landing(&text);
    assert_eq!(refused.len(), 2, "{refused:?}");
    assert!(
        refused.iter().any(|r| r.contains("no directory `cache`")),
        "{refused:?}"
    );
    assert!(
        refused.iter().any(|r| r.contains("no tree `web`")),
        "{refused:?}"
    );
}

#[test]
fn settings_outside_the_overridable_keys_are_refused() {
    let text = format!("{GOOD}\n[settings]\nnot_a_project_key = 1\n");
    let refused = landing(&text);
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert!(refused[0].contains("not_a_project_key"), "{refused:?}");
}

#[test]
fn removing_a_pool_a_profile_sizes_lands_and_validation_reports_the_stale_entry() {
    let before = tree_with(GOOD, POOLS);
    let after = tree_with(GOOD, POOLS_WITHOUT_COMPILE);
    let changed = vec!["pools/pools.toml".to_string()];
    assert_eq!(refusals(&before, &after, &changed, &rules()), vec![]);

    let reported = profile_problems(&after, &rules());
    assert_eq!(reported.len(), 1, "{reported:?}");
    assert_eq!(
        reported[0].to_string(),
        format!(
            "{PROFILE} line {}: pool `compile` is not declared in pools/pools.toml",
            line_of(GOOD, "[pools.compile]")
        )
    );
}

#[test]
fn an_error_that_predates_the_change_does_not_refuse_it() {
    let stale = GOOD.replace("[pools.compile]", "[pools.gone]");
    let before = tree_with(&stale, POOLS);
    // An unrelated edit of the same profile keeps the old error and adds none.
    let after = tree_with(&format!("{stale}\n# edited\n"), POOLS);
    assert_eq!(
        refusals(&before, &after, &profile_change(), &rules()),
        vec![]
    );
    // A new error in the same profile is still refused.
    let worse = format!("{stale}\n[timers.weekly]\nat = [\"01:00\"]\n");
    let refused = refusals(
        &before,
        &tree_with(&worse, POOLS),
        &profile_change(),
        &rules(),
    );
    assert_eq!(refused.len(), 1, "{refused:?}");
}

#[test]
fn secret_name_and_pattern_settings_apply() {
    let text = format!(
        "{GOOD}\n[[variable]]\nscope = \"all\"\nname = \"MONKEY\"\nvalue = \"x\"\n\
         [[variable]]\nscope = \"all\"\nname = \"BUILD_ID\"\nvalue = \"corp-1234\"\n"
    );
    // With the built-in rules neither is a secret.
    assert_eq!(landing(&text), Vec::<String>::new());
    let custom = Rules {
        secret_patterns: vec!["corp-[0-9]+".to_string()],
        secret_name_patterns: vec!["monkey".to_string()],
        ..rules()
    };
    let refused = refusals(
        &without_profile(),
        &tree_with(&text, POOLS),
        &profile_change(),
        &custom,
    );
    assert_eq!(refused.len(), 2, "{refused:?}");
}

#[cfg(unix)]
#[test]
fn a_link_that_leaves_the_project_is_refused() {
    let temp = tempfile::tempdir().unwrap();
    let outside = temp.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("secret.sh"), "echo hi").unwrap();
    let definitions = temp.path().join("project").join("definitions");
    let scripts = definitions.join("profiles/desk/scripts");
    std::fs::create_dir_all(&scripts).unwrap();
    std::fs::write(definitions.join(PROFILE), "schema = 1\nname = \"Desk\"\n").unwrap();
    std::fs::write(scripts.join("fine.sh"), "echo ok").unwrap();
    std::os::unix::fs::symlink(outside.join("secret.sh"), scripts.join("leaves.sh")).unwrap();
    std::os::unix::fs::symlink("fine.sh", scripts.join("stays.sh")).unwrap();

    let after = DefinitionFiles::load(&definitions);
    assert_eq!(
        after.escaping().collect::<Vec<_>>(),
        ["profiles/desk/scripts/leaves.sh"]
    );
    let refused = refusals(
        &DefinitionFiles::default(),
        &after,
        &["profiles/desk/scripts/leaves.sh".to_string()],
        &rules(),
    );
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert!(
        refused[0]
            .to_string()
            .contains("is a symbolic link that leaves the project"),
        "{refused:?}"
    );
}

#[test]
fn load_reads_the_files_of_the_folders() {
    let temp = tempfile::tempdir().unwrap();
    let definitions = temp.path().join("definitions");
    std::fs::create_dir_all(definitions.join("profiles/desk")).unwrap();
    std::fs::create_dir_all(definitions.join("lanes")).unwrap();
    std::fs::write(definitions.join(PROFILE), GOOD).unwrap();
    std::fs::write(definitions.join("lanes/lanes.toml"), LANES).unwrap();
    let files = DefinitionFiles::load(&definitions);
    assert_eq!(files.text(PROFILE), Some(GOOD));
    assert_eq!(files.profiles().len(), 1);
}

#[test]
fn the_check_applies_to_the_folders_it_reads() {
    let summary = |path: &str| {
        ChangeSummary::default().with_files(vec![(path.to_string(), FileChange::Modified)])
    };
    for path in [
        "profiles/desk/profile.toml",
        "lanes/lanes.toml",
        "pools/pools.toml",
        "triggers/triggers.toml",
    ] {
        assert!(touches_profile_folders(&summary(path)), "{path}");
    }
    for path in ["tasks/a/task.toml", "profiles-old/x", "project.toml"] {
        assert!(!touches_profile_folders(&summary(path)), "{path}");
    }
    let check = ProfileLandingCheck::new(std::sync::Arc::new(std::sync::RwLock::new(rules())));
    assert_eq!(check.name(), CHECK_NAME);
    assert_eq!(check.phase(), CheckPhase::InQueue);
    assert!(check.applies(&summary("pools/pools.toml")));
    assert!(!check.applies(&summary("project.toml")));
}

#[test]
fn removed_files_are_not_changed_paths() {
    let summary = ChangeSummary::default().with_files(vec![
        ("profiles/a/profile.toml".to_string(), FileChange::Removed),
        ("profiles/b/profile.toml".to_string(), FileChange::Added),
    ]);
    assert_eq!(changed_paths(&summary), ["profiles/b/profile.toml"]);
}

#[test]
fn the_folder_validator_names_file_and_line() {
    let text = GOOD.replace("name = \"Desk\"", "name = \"Desk\"\nbogus = 1");
    let problems = validate_profiles_folder(std::path::Path::new(PROFILE), &text);
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert_eq!(problems[0].path, PROFILE);
    assert!(problems[0].reason.starts_with("line 3: "), "{problems:?}");

    assert!(validate_profiles_folder(std::path::Path::new(PROFILE), GOOD).is_empty());
    let loose = validate_profiles_folder(std::path::Path::new("profiles/profile.toml"), GOOD);
    assert_eq!(loose.len(), 1);
    let bad_slug =
        validate_profiles_folder(std::path::Path::new("profiles/Desk/profile.toml"), GOOD);
    assert!(
        bad_slug
            .iter()
            .any(|p| p.reason.contains("not a profile name"))
    );
    // A script or a stray workflow is not itself a problem.
    assert!(
        validate_profiles_folder(std::path::Path::new("profiles/desk/workflow.toml"), "x")
            .is_empty()
    );
}

#[test]
fn the_rule_set_judges_the_profiles_of_a_tree_as_project_profile_does() {
    use bongos_project_repo::{CheckSettings, DefinitionRuleSet, OwnedTreeFiles, RuleContext};

    let text = GOOD.replace("[lanes.build]", "[lanes.buidl]");
    let line = line_of(&text, "[lanes.buidl]");
    let tree = |profile: &str| {
        OwnedTreeFiles::from_files(
            [
                ("lanes/lanes.toml", LANES),
                ("pools/pools.toml", POOLS),
                ("triggers/triggers.toml", TRIGGERS),
                (PROFILE, profile),
            ]
            .map(|(path, text)| (path.to_string(), text.as_bytes().to_vec())),
        )
    };
    let mut on = DefinitionRuleSet::default();
    crate::contribute(
        &mut on,
        &RuleContext::new(CheckSettings::empty().with("project_profile.enabled", true.into())),
    );
    let found = on.tree_diagnostics(&tree(&text).view());
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].rule, CHECK_NAME);
    let problem = found[0].to_problem();
    assert_eq!(problem.path, PROFILE);
    assert_eq!(
        problem.reason,
        format!("line {line}: lane kind `buidl` is not in lanes/lanes.toml")
    );
    assert!(found[0].machine.is_none());
    // The landing of the same profile into a project that had none says the same.
    let shown = format!("{} {}", problem.path, problem.reason);
    assert_eq!(landing(&text), [shown]);

    assert!(on.tree_diagnostics(&tree(GOOD).view()).is_empty());
    let mut off = DefinitionRuleSet::default();
    crate::contribute(&mut off, &RuleContext::new(CheckSettings::empty()));
    assert!(off.tree_checks().is_empty());
}

/// What the `profiles` folder validator prints for each kind of finding.
#[test]
fn the_profiles_folder_validator_prints_the_text_it_always_did() {
    let check = |path: &str, text: &str| -> Vec<String> {
        validate_profiles_folder(std::path::Path::new(path), text)
            .iter()
            .map(|problem| format!("{}|{}", problem.path, problem.reason))
            .collect()
    };
    assert_eq!(
        check("profiles/profile.toml", GOOD),
        ["profiles/profile.toml|line 1: a profile is a folder, profiles/<name>/profile.toml"]
    );
    assert_eq!(
        check("profiles/Desk/profile.toml", GOOD),
        ["profiles/Desk/profile.toml|line 1: `Desk` is not a profile name; use a-z, 0-9 and -"]
    );
    assert_eq!(
        check(PROFILE, "schema = 1\nname = [\n"),
        [format!("{PROFILE}|line 3: invalid array\nexpected `]`")]
    );
    assert_eq!(
        check(PROFILE, "schema = 7\nname = \"x\"\n"),
        [format!(
            "{PROFILE}|line 1: schema 7 is not supported; this version reads schema 1"
        )]
    );
    assert_eq!(
        check(PROFILE, &GOOD.replace("name = \"Desk\"", "name = \"\"")),
        [format!("{PROFILE}|line 2: name is empty")]
    );
    let unknown = check(
        PROFILE,
        &GOOD.replace("name = \"Desk\"", "name = \"Desk\"\nbogus = 1"),
    );
    assert_eq!(unknown.len(), 1, "{unknown:?}");
    assert!(
        unknown[0].starts_with(&format!(
            "{PROFILE}|line 3: unknown field `bogus`, expected one of `schema`, `name`, "
        )),
        "{unknown:?}"
    );
    assert!(check(PROFILE, GOOD).is_empty());
    // The findings carry their line as the span.
    let found =
        crate::folder::profiles_folder_diagnostics(std::path::Path::new(PROFILE), "schema = 7\n");
    assert_eq!(
        found
            .iter()
            .map(|found| found.span.map(|span| span.line))
            .collect::<Vec<_>>(),
        [Some(1)]
    );
}

/// What the `project-profile` tree check prints for each finding.
#[test]
fn the_project_profile_tree_check_prints_the_text_it_always_did() {
    use bongos_project_repo::{CheckSettings, DefinitionRuleSet, OwnedTreeFiles, RuleContext};

    let mut on = DefinitionRuleSet::default();
    crate::contribute(
        &mut on,
        &RuleContext::new(CheckSettings::empty().with("project_profile.enabled", true.into())),
    );
    let printed = |profile: &str| -> Vec<String> {
        let tree = OwnedTreeFiles::from_files(
            [
                ("lanes/lanes.toml", LANES),
                ("pools/pools.toml", POOLS),
                ("triggers/triggers.toml", TRIGGERS),
                (PROFILE, profile),
            ]
            .map(|(path, text)| (path.to_string(), text.as_bytes().to_vec())),
        );
        on.tree_diagnostics(&tree.view())
            .iter()
            .map(|found| {
                let problem = found.to_problem();
                format!(
                    "{}|{}|{}|{}",
                    found.rule,
                    problem.path,
                    problem.reason,
                    found.machine.is_some()
                )
            })
            .collect()
    };
    assert_eq!(
        printed(&GOOD.replace("[lanes.build]", "[lanes.buidl]")),
        [format!(
            "project-profile|{PROFILE}|line 4: lane kind `buidl` is not in lanes/lanes.toml|false"
        )]
    );
    assert_eq!(
        printed(&GOOD.replace("[pools.compile]", "[pools.compil]")),
        [format!(
            "project-profile|{PROFILE}|line 11: pool `compil` is not declared in pools/pools.toml|false"
        )]
    );
    assert_eq!(
        printed("schema = 1\nname = [\n"),
        [format!(
            "project-profile|{PROFILE}|line 3: invalid array\nexpected `]`|false"
        )]
    );
    assert!(printed(GOOD).is_empty());
}
