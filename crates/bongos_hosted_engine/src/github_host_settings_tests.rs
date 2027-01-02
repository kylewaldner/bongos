//! The `github` host's hosted settings file over a real project repository: what an unreadable
//! file keeps, the spread limit and the fan cap it sets, and the gate flags.

use std::collections::BTreeMap;
use std::rc::Rc;

use bongos_hosted_model::HostedSettings;
use gpui::TestAppContext;

use crate::test_support::hosted::{GITHUB_AUTHORITY, project};

#[test]
fn a_hosted_file_that_does_not_parse_is_unreadable_and_no_file_is_none() {
    use bongos_lanes::github_host::settings_of_file;
    assert_eq!(settings_of_file(None), Some(None));
    assert_eq!(settings_of_file(Some("schema = [[[")), None);
    assert_eq!(settings_of_file(Some("schema = 99\n")), None);
    assert!(matches!(
        settings_of_file(Some("schema = 1\n")),
        Some(Some(_))
    ));
}

#[test]
fn reading_the_hosted_file_sets_and_clears_the_spread_limit() {
    use bongos_lanes::github_host::settings_of_file_placed;
    let wiring = bongos_workflow::extensions::EngineWiring::new();
    let parsed = HostedSettings::parse("schema = 1\n").unwrap();
    let (max_branches, setting) = parsed.spread_limit();
    assert!(settings_of_file_placed(Some("schema = 1\n"), false, &wiring).is_some());
    let limit = wiring.spread_limit().expect("a file sets the limit");
    assert_eq!(limit.max_branches, max_branches);
    assert_eq!(limit.setting, setting);
    assert_eq!(settings_of_file_placed(None, false, &wiring), Some(None));
    assert_eq!(wiring.spread_limit(), None);
    settings_of_file_placed(Some("schema = 1\n"), false, &wiring);
    assert!(wiring.spread_limit().is_some());
    assert_eq!(
        settings_of_file_placed(Some("schema = [[["), false, &wiring),
        None
    );
    assert_eq!(wiring.spread_limit(), None);
}

#[test]
fn a_spread_branch_is_held_to_the_hosted_fan_job_minutes() {
    use bongos_lanes::github_host::settings_of_file_placed;
    use bongos_workflow::WorkflowsSettings;
    use bongos_workflow_model::definition::AgentKind;
    use bongos_workflow_model::definition::parse;
    use bongos_workflow_model::validate;
    use std::collections::BTreeSet;

    const FIXTURE: &str = include_str!("../../bongos_workflow_model/test-fixtures/valid.toml");
    const ROUTE: &str =
        "routes = [{ fan_out = { over = \"items\", to = \"implement_item\", width = 8 } }]";
    const FILES: [&str; 6] = [
        "triage.md",
        "plan.md",
        "implement_item.md",
        "run_tests.py",
        "fix.md",
        "review.md",
    ];
    let program = |minutes: u32| {
        format!(
            "\n[nodes.lint]\nkind = \"program\"\nscript = \"run_tests.py\"\nlanguage = \"python\"\nmax_minutes = {minutes}\npermissions = {{ commands = [\"cargo\"], network = [], mcp = [] }}\noutput = {{ status = {{ type = \"choice\", values = [\"pass\", \"fail\"] }} }}\nroutes = [{{ to = \"test\" }}]\n"
        )
    };
    assert_eq!(FIXTURE.matches(ROUTE).count(), 1);
    let wiring = bongos_workflow::extensions::EngineWiring::new();
    // The messages about the branch's max_minutes under the context read from the settings.
    let refusals = |minutes: u32| -> Vec<String> {
        let text = FIXTURE.replacen(ROUTE, "routes = [{ to = [\"lint\"], spread = true }]", 1)
            + &program(minutes);
        let settings = WorkflowsSettings {
            fan_out_checks: true,
            ..WorkflowsSettings::default()
        };
        let mut context = settings.validation_context(&wiring);
        assert!(context.spread_kinds);
        context.files = FILES.iter().map(|file| file.to_string()).collect();
        context.mcp_servers =
            BTreeMap::from([(AgentKind::Claude, BTreeSet::from(["github".to_string()]))]);
        validate(&parse(&text).unwrap(), &context)
            .iter()
            .filter(|diagnostic| diagnostic.message.contains("max_minutes"))
            .map(ToString::to_string)
            .collect()
    };

    let hosted = "schema = 1\n[fan]\njob_minutes = 180\n";
    assert!(matches!(
        settings_of_file_placed(Some(hosted), false, &wiring),
        Some(Some(_))
    ));
    assert_eq!(refusals(150), Vec::<String>::new());
    let over = refusals(200);
    assert_eq!(over.len(), 1, "{over:?}");
    assert!(
        over[0].contains("above the ceiling 180 (fan.job_minutes)"),
        "{over:?}"
    );

    // With no file only the user ceiling applies.
    assert_eq!(settings_of_file_placed(None, false, &wiring), Some(None));
    assert_eq!(refusals(200), Vec::<String>::new());
    let over = refusals(400);
    assert_eq!(over.len(), 1, "{over:?}");
    assert!(
        over[0].contains("above the ceiling 360 (workflows.ceilings.spread_max_minutes)"),
        "{over:?}"
    );
    assert!(!over[0].contains("fan.job_minutes"));
}

#[gpui::test]
fn an_unreadable_hosted_file_keeps_the_last_good_settings(cx: &mut TestAppContext) {
    use bongos_lanes::github_host::{hosted_settings_read_kept, on_hosted_settings};
    let told: Rc<std::cell::RefCell<Vec<Option<HostedSettings>>>> = Rc::default();
    let seen = told.clone();
    cx.update(|cx| {
        on_hosted_settings(
            Rc::new(move |settings, _cx| seen.borrow_mut().push(settings.cloned())),
            cx,
        );
        let good = HostedSettings::parse("schema = 1\n").unwrap();
        hosted_settings_read_kept("project-kept", Some(Some(good.clone())), cx);
        // A failed read tells the observers nothing, so they keep the good settings.
        hosted_settings_read_kept("project-kept", None, cx);
        assert_eq!(*told.borrow(), [Some(good)]);
        // A project with no file is told so.
        hosted_settings_read_kept("project-kept", Some(None), cx);
        assert_eq!(told.borrow().last(), Some(&None));
    });
}

// With the job budget on, `hosted_jobs = 40` makes the spread limit and the fan cap 16; off, they
// are the settings' own.
#[test]
fn the_job_budget_sets_the_spread_limit_and_the_fan_cap() {
    use bongos_lanes::github_host::{fan_out_of, settings_of_file_placed, spread_limit_of};
    let wiring = bongos_workflow::extensions::EngineWiring::new();
    let text = "schema = 1\n[caps]\nhosted_jobs = 40\n";
    let settings = HostedSettings::parse(text).unwrap();

    assert_eq!(spread_limit_of(&settings, true).0, 16);
    assert_eq!(fan_out_of(&settings, true), 16);
    let (written, name) = settings.spread_limit();
    assert_eq!(
        spread_limit_of(&settings, false),
        (written, name.to_string())
    );
    assert_eq!(fan_out_of(&settings, false), settings.caps.fan_out);

    settings_of_file_placed(Some(text), true, &wiring);
    assert_eq!(wiring.spread_limit().unwrap().max_branches, 16);
    settings_of_file_placed(Some(text), false, &wiring);
    assert_eq!(wiring.spread_limit().unwrap().max_branches, written);
}

/// The four settings that gate later work: all off by default, read when set, and carried to the
/// hosted plan and the validation context.
mod gate_flag_tests {
    use bongos_checks::TaskChecksSettings;
    use bongos_project_repo::GithubLanesSettings;
    use bongos_workflow::WorkflowsSettings;
    use bongos_workflow_model::ValidationContext;
    use futures::executor::block_on;
    use settings::{RootUserSettings as _, Settings as _, SettingsContent};
    use tempfile::TempDir;

    use super::{GITHUB_AUTHORITY, project};
    use crate::plan::load_at;
    use bongos_lanes::github_host::PlanSettings;

    fn settings_with_cache_limits(cache_limits: bool) -> PlanSettings {
        PlanSettings {
            budget: false,
            warm_setup: false,
            cache_limits,
            scoped_tokens: false,
        }
    }

    fn shipped() -> SettingsContent {
        SettingsContent::parse_json_with_comments(&settings::default_settings()).unwrap()
    }

    fn flags(content: &SettingsContent) -> [bool; 4] {
        [
            WorkflowsSettings::from_settings(content).fan_beside,
            TaskChecksSettings::from_settings(content).flaky_slices,
            TaskChecksSettings::from_settings(content).flaky_project_close,
            GithubLanesSettings::from_settings(content).cache_limits,
        ]
    }

    /// The shipped settings with the four gates turned off.
    fn turned_off() -> SettingsContent {
        let mut content = shipped();
        content.workflows.as_mut().unwrap().fan_beside = Some(false);
        content.task_checks.as_mut().unwrap().flaky_slices = Some(false);
        content.task_checks.as_mut().unwrap().flaky_project_close = Some(false);
        content.github_lanes.as_mut().unwrap().cache_limits = Some(false);
        content
    }

    #[test]
    fn the_four_gate_settings_default_on() {
        assert_eq!(flags(&shipped()), [true; 4]);
        assert!(WorkflowsSettings::default().fan_beside);
        assert!(ValidationContext::default().fan_beside);
    }

    #[test]
    fn the_four_gate_settings_overrides_are_read() {
        let mut content = turned_off();
        assert_eq!(flags(&content), [false; 4]);
        content.workflows.as_mut().unwrap().fan_beside = Some(true);
        content.task_checks.as_mut().unwrap().flaky_slices = Some(true);
        assert_eq!(flags(&content), [true, true, false, false]);
        content.task_checks.as_mut().unwrap().flaky_project_close = Some(true);
        content.github_lanes.as_mut().unwrap().cache_limits = Some(true);
        assert_eq!(flags(&content), [true; 4]);
    }

    #[test]
    fn the_hosted_plan_cache_limits_flag_follows_the_setting() {
        let root = TempDir::new().unwrap();
        let repo = project(&root, &[("project.toml", GITHUB_AUTHORITY)]);
        let mut content = turned_off();
        let off = GithubLanesSettings::from_settings(&content).cache_limits;
        let plan = block_on(load_at(
            &repo,
            true,
            settings_with_cache_limits(off),
            0,
            None,
        ))
        .unwrap()
        .plan;
        assert!(!plan.cache_limits);
        content.github_lanes.as_mut().unwrap().cache_limits = Some(true);
        let on = GithubLanesSettings::from_settings(&content).cache_limits;
        let plan = block_on(load_at(
            &repo,
            true,
            settings_with_cache_limits(on),
            0,
            None,
        ))
        .unwrap()
        .plan;
        assert!(plan.cache_limits);
    }

    #[test]
    fn the_validation_context_fan_beside_flag_follows_the_setting() {
        let mut content = turned_off();
        let off = WorkflowsSettings::from_settings(&content);
        assert!(!off.validation_context_with(None).fan_beside);
        content.workflows.as_mut().unwrap().fan_beside = Some(true);
        let on = WorkflowsSettings::from_settings(&content);
        assert!(on.validation_context_with(None).fan_beside);
    }
}
