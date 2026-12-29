use std::path::Path;
use std::time::Duration;

use bongos_checks::CheckPoolsRegistry;
use bongos_lanes::lanes_diagnostics;
use bongos_project_repo::{CheckSettings, DefinitionRuleSet};
use gpui::{BorrowAppContext as _, TestAppContext};
use settings::{Settings as _, SettingsStore};

use crate::{
    HooksSettings, LANE_TABLE, LANE_TABLE_KEYS, OtherWorkflows, PoolsSettings, QueuesSettings,
    TriggersSettings, is_registered, pools_for_checks, validate_pools_folder,
    validate_queues_folder, validate_triggers_folder, workflow_reference_diagnostics_over,
};

/// The problems of one file of the `lanes` folder for the lane table keys `accepted`.
fn validate_folder_accepting(
    path: &Path,
    text: &str,
    accepted: &[&str],
) -> Vec<bongos_project_repo_model::Problem> {
    lanes_diagnostics(path, text, accepted)
        .iter()
        .map(bongos_project_repo_model::Diagnostic::to_problem)
        .collect()
}

fn use_default_settings(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        crate::init(cx);
    });
}

/// The default settings with `pools.enabled` turned off by the user before anything starts.
fn use_disabled_settings(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.pools.get_or_insert_default().enabled = Some(false);
            });
        });
        crate::init(cx);
    });
}

fn set_enabled(cx: &mut TestAppContext, enabled: bool) {
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.pools.get_or_insert_default().enabled = Some(enabled);
            });
        });
    });
}

#[gpui::test]
fn settings_defaults_match_the_design(cx: &mut TestAppContext) {
    use_default_settings(cx);
    cx.update(|cx| {
        let pools = PoolsSettings::get_global(cx);
        assert_eq!(
            *pools,
            PoolsSettings {
                enabled: true,
                machine_store_dir: None,
                poll_interval: Duration::from_millis(1000),
                lock_timeout: Duration::from_secs(10),
                mixed_head: Duration::from_secs(60),
                guard_interval: Duration::from_secs(5),
                guard_settle: Duration::from_secs(5),
                guard_script_timeout: Duration::from_secs(30),
                max_hold: None,
            }
        );
        assert_eq!(
            *QueuesSettings::get_global(cx),
            QueuesSettings {
                fix_scope: true,
                max_attempts: 3,
                failures_kept: 10,
                links: true,
            }
        );
        assert_eq!(
            *TriggersSettings::get_global(cx),
            TriggersSettings {
                keep_host_alive: false,
                scheduled_tolerance: Duration::from_secs(30 * 60),
                history_limit: 50,
                preflight_timeout: Duration::from_secs(120),
            }
        );
        assert_eq!(
            *HooksSettings::get_global(cx),
            HooksSettings {
                timeout: Duration::from_secs(900),
                output_tail_bytes: 16 * 1024,
            }
        );
    });
}

const BAD_POOLS: &str = "schema = 1\n[[pool]]\nname = \"jobs\"\nkind = \"slots\"\n";
const PULLS_TABLE: &str = "schema = 1\n\n[[kind]]\nname = \"build\"\npulls = [{ queue = \"fixes\" }]\n[kind.binding]\npools = [\"jobs\"]\n";

#[gpui::test]
fn nothing_is_registered_or_judged_while_disabled(cx: &mut TestAppContext) {
    use_disabled_settings(cx);
    cx.update(|cx| {
        assert!(!is_registered(cx));
        assert!(
            CheckPoolsRegistry::get(cx).is_none(),
            "checks run every part at once"
        );
        assert!(pools_for_checks(cx).is_none());
    });
    let refused = validate_folder_accepting(Path::new("lanes/lanes.toml"), PULLS_TABLE, &[]);
    assert_eq!(refused.len(), 2, "{refused:?}");
}

// The rules are built from settings values alone, no process state.
#[test]
fn contributing_gives_the_pools_folders_only_while_pools_enabled_is_on_in_the_settings() {
    let contributed = |enabled: bool| {
        let settings = CheckSettings::shipped().with("pools.enabled", enabled.into());
        let mut set = DefinitionRuleSet::default();
        crate::contribute(&mut set, &bongos_project_repo::RuleContext::new(settings));
        set
    };
    let off = contributed(false);
    assert_eq!(off.folder_names().count(), 0);
    let on = contributed(true);
    assert_eq!(
        on.folder_names().collect::<Vec<_>>(),
        [
            crate::POOLS_FOLDER,
            crate::QUEUES_FOLDER,
            crate::TRIGGERS_FOLDER
        ]
    );
    let pools = on.folder_file_problems("pools/pools.toml", BAD_POOLS.as_bytes());
    assert_eq!(pools.len(), 1, "{pools:?}");
    assert_eq!(pools[0].path, "pools/pools.toml");
    assert!(
        on.folder_file_problems("pools/pools.toml", b"schema = 1\n")
            .is_empty()
    );
}

#[gpui::test]
fn enabling_registers_the_folders_and_the_lane_table_keys(cx: &mut TestAppContext) {
    use_default_settings(cx);
    set_enabled(cx, true);
    cx.update(|cx| {
        assert!(is_registered(cx));
        assert!(CheckPoolsRegistry::get(cx).is_some());
        assert!(pools_for_checks(cx).is_some());
        assert!(crate::job_pools(cx).is_some());
        assert_eq!(bongos_lanes::JobHooks::hooks(cx).len(), 1);
        let reason = bongos_lanes_model::WaitReason::Pool {
            name: "jobs".to_string(),
            detail: "release check holds it exclusive, queued 03:00".to_string(),
        };
        assert_eq!(
            bongos_lanes::WaitTextFormatters::global(cx).text(&reason),
            "waiting for `jobs` (release check holds it exclusive, queued 03:00)"
        );
    });
    cx.update(|cx| {
        bongos_project_repo::install_contributor(bongos_lanes::RULES, cx);
        let rules = bongos_project_repo::installed_rules(cx);
        assert_eq!(
            rules.accepted_keys(LANE_TABLE),
            LANE_TABLE_KEYS.map(String::from).to_vec()
        );
        let problems = rules.folder_file_problems("lanes/lanes.toml", PULLS_TABLE.as_bytes());
        assert!(problems.is_empty(), "{problems:?}");
    });

    let problems = validate_pools_folder(Path::new("pools/pools.toml"), BAD_POOLS);
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert_eq!(problems[0].path, "pools/pools.toml");
    assert_eq!(
        problems[0].reason,
        "line 2: slots pool `jobs` needs a size of at least 1"
    );
    assert!(validate_pools_folder(Path::new("pools/scripts/enough-swap"), "#!/bin/sh").is_empty());
    assert_eq!(
        validate_queues_folder(
            Path::new("queues/queues.toml"),
            "schema = 1\n[[queue]]\nname = \"q\"\nitem = { t = { type = \"text\" } }\ntask_field = \"t\"\n"
        )
        .len(),
        1
    );
    assert_eq!(
        validate_triggers_folder(
            Path::new("triggers/triggers.toml"),
            "schema = 1\n[[trigger]]\nname = \"t\"\non = { task_done = \"x\" }\naction = { workflow = \"w\", base = \"main\" }\n"
        )
        .len(),
        1
    );
}

// The app registers the group jobs right after the pools; with `pools.enabled` turned on only
// later, the queue pull registered then is still asked before the group jobs, so it keeps first
// claim on a free lane.
#[gpui::test]
fn the_queue_pull_is_asked_before_the_group_jobs_whenever_it_registers(cx: &mut TestAppContext) {
    use bongos_lanes_model::{JobRecord, LaneId, LaneRecord, LaneState, LanesState, RunSubject};

    use_disabled_settings(cx);
    cx.update(bongos_lanes::group_jobs::init);
    cx.update(|cx| assert_eq!(bongos_lanes::PickExtensions::extensions(cx).len(), 1));
    set_enabled(cx, true);

    // A lane running a group job, which only the group jobs explain.
    let lane = LaneId::new("build", 1);
    let mut record = LaneRecord::new(&lane, LaneState::Running);
    record.job = Some(JobRecord {
        run_id: "0190run".to_string(),
        subject: RunSubject::Task(bongos_lanes_model::TaskId::new("g")),
        workflow: "design".to_string(),
        started: "2026-01-01T00:00:00Z".to_string(),
        definition_commit: None,
        extension: Some(bongos_lanes_model::GROUP_JOB_KIND.to_string()),
    });
    let state = LanesState {
        lanes: [(lane, record)].into_iter().collect(),
        ..LanesState::default()
    };
    let table =
        bongos_lanes_model::parse("schema = 1\n[[kind]]\nname = \"build\"\ncount = 1\n").unwrap();
    cx.update(|cx| {
        let extensions = bongos_lanes::PickExtensions::extensions(cx);
        assert_eq!(extensions.len(), 2);
        let explains_group = |index: usize| {
            extensions[index]
                .explain("p1", &state, &table)
                .iter()
                .any(|line| line.contains("for group g"))
        };
        assert!(!explains_group(0), "the queue pull is asked first");
        assert!(explains_group(1), "the group jobs are asked last");
    });
}

#[test]
fn the_lane_table_seam_accepts_only_registered_keys() {
    let path = Path::new("lanes/lanes.toml");
    let refused = validate_folder_accepting(path, PULLS_TABLE, &[]);
    let reasons: Vec<&str> = refused
        .iter()
        .map(|problem| problem.reason.as_str())
        .collect();
    assert_eq!(
        reasons,
        [
            "line 5: pulls are not available yet",
            "line 7: unknown key \"pools\" in [kind.binding]",
        ]
    );
    let only_pulls = validate_folder_accepting(path, PULLS_TABLE, &["kind.pulls"]);
    let reasons: Vec<&str> = only_pulls
        .iter()
        .map(|problem| problem.reason.as_str())
        .collect();
    assert_eq!(reasons, ["line 7: unknown key \"pools\" in [kind.binding]"]);
    assert!(validate_folder_accepting(path, PULLS_TABLE, &LANE_TABLE_KEYS).is_empty());
}

#[test]
fn the_validation_hook_reports_problems_in_the_workflows_own_file() {
    let root = tempfile::tempdir().unwrap();
    let definitions = root.path().join("definitions");
    let dir = definitions.join("workflows").join("build");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(definitions.join("project.toml"), "").unwrap();
    let text = "schema = 1\nname = \"build\"\nstart = \"work\"\n[nodes.work]\nkind = \"agent\"\nprompt = \"work.md\"\nneeds = [\"jobs\"]\n";
    std::fs::write(dir.join("workflow.toml"), text).unwrap();
    let definition = bongos_workflow_model::parse(text).unwrap();

    let hook = |definition: &bongos_workflow_model::Definition| {
        bongos_workflow::run_hooks_on_disk(
            &[bongos_workflow::NamedHook::new(
                "pool-references",
                |definition, source| {
                    workflow_reference_diagnostics_over(definition, source, OtherWorkflows::Unknown)
                },
            )],
            definition,
            &dir,
        )
    };
    let diagnostics = hook(&definition);
    let messages: Vec<(usize, &str)> = diagnostics
        .iter()
        .map(|diagnostic| (diagnostic.line, diagnostic.message.as_str()))
        .collect();
    assert_eq!(
        messages,
        [(7, "pool `jobs` is not declared in pools/pools.toml")]
    );

    std::fs::create_dir_all(definitions.join("pools")).unwrap();
    std::fs::write(
        definitions.join("pools/pools.toml"),
        "schema = 1\n[[pool]]\nname = \"jobs\"\nkind = \"rw\"\n",
    )
    .unwrap();
    assert!(hook(&definition).is_empty());

    // A workflow outside a project's definitions reports nothing.
    std::fs::remove_file(definitions.join("project.toml")).unwrap();
    std::fs::remove_file(definitions.join("pools/pools.toml")).unwrap();
    assert!(hook(&definition).is_empty());
}

#[test]
fn the_contributed_hook_is_named_and_present_only_while_pools_are_on() {
    let contributed = |enabled: bool, layers: Option<bongos_workflow_model::LayerDirs>| {
        let settings = CheckSettings::shipped().with("pools.enabled", enabled.into());
        let mut context = bongos_project_repo::RuleContext::new(settings);
        if let Some(layers) = layers {
            context = context.with_workflow_layers(layers);
        }
        let mut set = DefinitionRuleSet::default();
        crate::contribute(&mut set, &context);
        set
    };
    assert!(
        contributed(false, None)
            .hook(crate::POOL_REFERENCES_HOOK)
            .is_none()
    );
    assert!(
        contributed(true, None)
            .hook(crate::POOL_REFERENCES_HOOK)
            .is_some()
    );
    let layers = bongos_workflow_model::LayerDirs::default();
    let set = contributed(true, Some(layers));
    let hook = set.hook(crate::POOL_REFERENCES_HOOK).unwrap();
    // A source with no project.toml is not a project's: nothing to report, layers or not.
    let definition = bongos_workflow_model::parse(
        "schema = 1\nname = \"build\"\nstart = \"done\"\n[ends.done]\nkind = \"success\"\n",
    )
    .unwrap();
    let root = tempfile::tempdir().unwrap();
    let empty = bongos_workflow_model::FsSource::new(root.path());
    assert!(hook.run(&definition, &empty).is_empty());
}

/// With no views installed, a trigger's lanes start goes to the engine's own starter, which
/// answers that the project is not open here rather than that no starter is installed.
#[gpui::test]
async fn a_trigger_lanes_start_has_an_engine_starter_with_no_views(cx: &mut TestAppContext) {
    use crate::{AppTriggerHost, TriggerHost as _};

    use_default_settings(cx);
    let starting = cx.update(|cx| {
        assert!(cx.has_global::<crate::LanesStarter>());
        AppTriggerHost {
            project: "p1".to_string(),
        }
        .start_lanes("p1", None, cx)
    });
    let error = starting.await.unwrap_err();
    assert_eq!(error, "project p1 is not open in this process");
}

const NEEDS_WORKFLOW: &str = r#"
schema = 1
name = "gpu-job"
start = "work"

[nodes.work]
kind = "agent"
prompt = "p"
needs = ["m"]
output = { summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

/// A definitions directory whose one workflow has a node with `needs`.
fn definitions_with_needs() -> tempfile::TempDir {
    let temp = tempfile::TempDir::new().unwrap();
    let dir = temp.path().join("workflows/gpu-job");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("workflow.toml"), NEEDS_WORKFLOW).unwrap();
    std::fs::write(dir.join("p"), "Work.").unwrap();
    temp
}

fn contributed_with(enabled: bool) -> DefinitionRuleSet {
    let settings = CheckSettings::shipped().with("pools.enabled", enabled.into());
    let mut set = DefinitionRuleSet::default();
    crate::contribute(&mut set, &bongos_project_repo::RuleContext::new(settings));
    set
}

fn needs_errors(report: &bongos_workflow::definitions::Report) -> Vec<String> {
    report
        .definitions
        .iter()
        .flat_map(|definition| &definition.diagnostics)
        .filter(|diagnostic| diagnostic.severity == bongos_workflow_model::Severity::Error)
        .map(|diagnostic| diagnostic.message.clone())
        .collect()
}

// Offline (`project check`) and through a landing, a node with `needs` is clean while pools are on
// and refused with today's text while they are off.
#[test]
fn a_node_with_needs_is_clean_with_pools_on_and_refused_with_pools_off() {
    let temp = definitions_with_needs();
    let source = bongos_workflow_model::FsSource::new(temp.path());
    let context = bongos_workflow_model::ValidationContext::default();
    let refused = vec![bongos_workflow::NEEDS_NOT_AVAILABLE.to_string()];
    for (enabled, expected) in [(true, Vec::new()), (false, refused)] {
        let set = contributed_with(enabled);
        let report = bongos_workflow::definitions::validate_project_definitions_from(
            &source, None, &context, &set,
        )
        .unwrap();
        assert_eq!(needs_errors(&report), expected, "offline, pools {enabled}");
        let lines = bongos_workflow::landing::problems(
            &temp.path().join("workflows"),
            &["gpu-job".to_string()],
            set.hooks(),
            set.node_key_rule("needs"),
        );
        assert_eq!(
            lines.len(),
            expected.len(),
            "landing, pools {enabled}: {lines:?}"
        );
        for line in &lines {
            assert!(
                line.contains(bongos_workflow::NEEDS_NOT_AVAILABLE),
                "landing, pools {enabled}: {line}"
            );
        }
    }
}

// Two rule sets built in one process answer for themselves, in either order.
#[test]
fn rule_sets_built_with_pools_on_and_off_give_their_own_needs_results() {
    let temp = definitions_with_needs();
    let source = bongos_workflow_model::FsSource::new(temp.path());
    let context = bongos_workflow_model::ValidationContext::default();
    let on = contributed_with(true);
    let off = contributed_with(false);
    assert!(on.node_key_rule("needs").is_some());
    assert!(off.node_key_rule("needs").is_none());
    for _ in 0..2 {
        let found = |set: &DefinitionRuleSet| {
            let report = bongos_workflow::definitions::validate_project_definitions_from(
                &source, None, &context, set,
            )
            .unwrap();
            needs_errors(&report)
        };
        assert!(found(&on).is_empty());
        assert_eq!(found(&off), [bongos_workflow::NEEDS_NOT_AVAILABLE]);
    }
}

const LANE_KEYS_TABLE: &str = "schema = 1\n\n[[kind]]\nname = \"build\"\npulls = [{ queue = \"fixes\" }]\n[kind.binding]\npools = [\"jobs\"]\nhooks = { before_job = \"setup\" }\n";

/// A rule set of the lanes and pools contributors over settings with `pools.enabled` as given.
fn lane_rules(enabled: bool) -> DefinitionRuleSet {
    let context = bongos_project_repo::RuleContext::new(
        CheckSettings::shipped().with("pools.enabled", enabled.into()),
    );
    let mut set = DefinitionRuleSet::new(context.clone());
    bongos_lanes::contribute(&mut set, &context);
    crate::contribute(&mut set, &context);
    set
}

#[test]
fn rule_sets_with_pools_on_and_off_judge_the_lane_keys_side_by_side() {
    let on = lane_rules(true);
    let off = lane_rules(false);
    let table = "lanes/lanes.toml";
    let on_problems = on.folder_file_problems(table, LANE_KEYS_TABLE.as_bytes());
    assert!(on_problems.is_empty(), "{on_problems:?}");
    let reasons: Vec<String> = off
        .folder_file_problems(table, LANE_KEYS_TABLE.as_bytes())
        .into_iter()
        .map(|problem| problem.reason)
        .collect();
    assert_eq!(
        reasons,
        [
            "line 5: pulls are not available yet".to_string(),
            "line 7: unknown key \"pools\" in [kind.binding]".to_string(),
            "line 8: unknown key \"hooks\" in [kind.binding]".to_string(),
        ]
    );
    // Asked again, in the other order: neither set holds the other's answer.
    assert!(
        on.folder_file_problems(table, LANE_KEYS_TABLE.as_bytes())
            .is_empty()
    );
    assert_eq!(on.accepted_keys(LANE_TABLE), LANE_TABLE_KEYS.to_vec());
    assert!(off.accepted_keys(LANE_TABLE).is_empty());
    assert!(on.has_check(crate::POOL_REFERENCES));
    assert!(!off.has_check(crate::POOL_REFERENCES));
}

#[test]
fn with_no_contributor_declaring_the_lanes_validator_refuses_the_keys() {
    let context = bongos_project_repo::RuleContext::new(CheckSettings::shipped());
    let mut set = DefinitionRuleSet::new(context.clone());
    bongos_lanes::contribute(&mut set, &context);
    let reasons: Vec<String> = set
        .folder_file_problems("lanes/lanes.toml", PULLS_TABLE.as_bytes())
        .into_iter()
        .map(|problem| problem.reason)
        .collect();
    assert_eq!(
        reasons,
        [
            "line 5: pulls are not available yet".to_string(),
            "line 7: unknown key \"pools\" in [kind.binding]".to_string(),
        ]
    );
}

/// What the `pools`, `queues` and `triggers` folder validators print, byte for byte, and the line
/// each finding carries as its span.
#[test]
fn the_declaration_folder_validators_print_the_text_they_always_did() {
    let check = |validate: fn(&Path, &str) -> Vec<bongos_project_repo_model::Problem>,
                 path: &str,
                 text: &str| {
        validate(Path::new(path), text)
            .iter()
            .map(|problem| format!("{}|{}", problem.path, problem.reason))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        check(validate_pools_folder, "pools/pools.toml", BAD_POOLS),
        ["pools/pools.toml|line 2: slots pool `jobs` needs a size of at least 1"]
    );
    let queue = "schema = 1\n[[queue]]\nname = \"q\"\nitem = { t = { type = \"text\" } }\ntask_field = \"t\"\n";
    let trigger = "schema = 1\n[[trigger]]\nname = \"t\"\non = { task_done = \"x\" }\naction = { workflow = \"w\", base = \"main\" }\n";
    let expected =
        |validate: fn(&str, &str) -> Vec<bongos_pools_model::Problem>, file: &str, text: &str| {
            validate(file, text)
                .iter()
                .map(|problem| {
                    format!(
                        "{}|line {}: {}",
                        problem.file, problem.line, problem.message
                    )
                })
                .collect::<Vec<_>>()
        };
    let queues = check(validate_queues_folder, "queues/queues.toml", queue);
    assert_eq!(queues.len(), 1);
    assert_eq!(
        queues,
        expected(
            bongos_pools_model::validate_queues,
            "queues/queues.toml",
            queue
        )
    );
    let triggers = check(validate_triggers_folder, "triggers/triggers.toml", trigger);
    assert_eq!(triggers.len(), 1);
    assert_eq!(
        triggers,
        expected(
            bongos_pools_model::validate_triggers,
            "triggers/triggers.toml",
            trigger
        )
    );

    let mut on = DefinitionRuleSet::default();
    crate::contribute(
        &mut on,
        &bongos_project_repo::RuleContext::new(
            CheckSettings::shipped().with("pools.enabled", true.into()),
        ),
    );
    let (_, pools) = on
        .folders()
        .iter()
        .find(|(name, _)| name == crate::POOLS_FOLDER)
        .unwrap();
    let found = (pools.validate)(Path::new("pools/pools.toml"), BAD_POOLS, &on);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].span.map(|span| span.line), Some(2));
    assert_eq!(
        found[0].message,
        "slots pool `jobs` needs a size of at least 1"
    );
    assert!(
        (pools.validate)(Path::new("pools/other.toml"), BAD_POOLS, &on).is_empty(),
        "only the declaration file is judged"
    );
}
