use std::path::Path;
use std::time::Duration;

use bongos_checks::CheckPoolsRegistry;
use bongos_lanes::{LaneTableFields, validate_folder_accepting};
use bongos_project_repo::{CheckSettings, DefinitionRuleSet};
use gpui::{BorrowAppContext as _, TestAppContext};
use settings::{Settings as _, SettingsStore};

use crate::{
    HooksSettings, LANE_TABLE_KEYS, PoolsSettings, QueuesSettings, TriggersSettings, is_registered,
    pools_for_checks, validate_pools_folder, validate_queues_folder, validate_triggers_folder,
    workflow_reference_diagnostics,
};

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
    let refused = cx.update(|cx| {
        assert!(LaneTableFields::registered(cx).is_empty());
        LaneTableFields::validate_folder(Path::new("lanes/lanes.toml"), PULLS_TABLE, cx)
    });
    assert!(validate_pools_folder(Path::new("pools/pools.toml"), BAD_POOLS).is_empty());
    assert_eq!(refused.len(), 2, "{refused:?}");
}

// The rules are built from settings values alone: `ENABLED`, which the gated validators read, is
// never set here.
#[test]
fn contributing_gives_the_pools_folders_only_while_pools_enabled_is_on_in_the_settings() {
    let contributed = |enabled: bool| {
        let settings = CheckSettings::shipped().with("pools.enabled", enabled.into());
        let mut set = DefinitionRuleSet::new();
        crate::contribute(&mut set, &settings);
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
    let (mut registered, accepted) = cx.update(|cx| {
        (
            LaneTableFields::registered(cx),
            LaneTableFields::validate_folder(Path::new("lanes/lanes.toml"), PULLS_TABLE, cx),
        )
    });
    registered.sort();
    let mut expected = LANE_TABLE_KEYS.map(String::from).to_vec();
    expected.sort();
    assert_eq!(registered, expected);
    assert!(accepted.is_empty(), "{accepted:?}");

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

    set_enabled(cx, false);
    cx.update(|cx| assert!(LaneTableFields::registered(cx).is_empty()));
    assert!(validate_pools_folder(Path::new("pools/pools.toml"), BAD_POOLS).is_empty());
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
            &[bongos_workflow_model::ValidationHook::new(
                workflow_reference_diagnostics,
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
