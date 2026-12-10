//! Test mode for workflow runs: the rules every test run enforces, shipped with the app and
//! merged with a project's own `policy/test-mode.toml`, and the plan of `workflow: run tests`.

use bongos_workflow::tool_policy::TestModeRules;
use bongos_workflow::workflow_tests::{Case, Discovery};
use gpui::App;
use settings::Settings as _;

use crate::SupervisionSettings;

/// The shipped test-mode rules: no push, no pull request created or merged, no release, no
/// write through the GitHub API.
pub const SHIPPED_TEST_MODE_RULES: &str = include_str!("../assets/test-mode.toml");

/// The text of the test-mode policy file: the shipped rules, then the `[[rules]]` of the
/// project's `policy/test-mode.toml` when it has one. The union keeps every shipped rule, and a
/// project rule that reuses a shipped id is an error rather than a replacement, so a project can
/// add refusals but never loosen a shipped one. The project's `mode` is ignored: test runs are
/// always enforced. A project file that does not parse is an error naming its lines.
pub fn test_mode_rule_text(project: Option<&str>) -> Result<String, String> {
    let Some(project) = project else {
        return Ok(SHIPPED_TEST_MODE_RULES.to_string());
    };
    // The project file alone must be a valid policy file, so its problems name its own lines.
    bongos_unattended_model::policy::parse_policy_file(project).map_err(|problems| {
        let lines: Vec<String> = problems
            .into_iter()
            .map(|p| format!("line {}: {}", p.line, p.message))
            .collect();
        format!("policy/test-mode.toml: {}", lines.join("; "))
    })?;
    let parsed = |text: &str, what: &str| {
        text.parse::<toml::Table>()
            .map_err(|error| format!("{what}: {}", error.message()))
    };
    let mut table = parsed(SHIPPED_TEST_MODE_RULES, "shipped test-mode rules")?;
    let project_table = parsed(project, "policy/test-mode.toml")?;
    let mut rules = match table.remove("rules") {
        Some(toml::Value::Array(rules)) => rules,
        _ => Vec::new(),
    };
    if let Some(toml::Value::Array(extra)) = project_table.get("rules") {
        rules.extend(extra.iter().cloned());
    }
    let mut merged = toml::Table::new();
    merged.insert("rules".to_string(), toml::Value::Array(rules));
    let text = toml::to_string(&merged).map_err(|error| error.to_string())?;
    // A duplicate id across the two files shows up here.
    bongos_unattended_model::policy::parse_policy_file(&text).map_err(|problems| {
        let words: Vec<String> = problems.into_iter().map(|p| p.message).collect();
        format!("test-mode rules: {}", words.join("; "))
    })?;
    Ok(text)
}

/// Registers the test-mode rules (the shipped ones plus `project`'s) with the workflow crate.
/// While `supervision.enabled` is off it registers none and clears any registered before, so no
/// test run starts or goes on.
pub fn register_test_mode_rules(project: Option<&str>, cx: &mut App) -> Result<(), String> {
    if !SupervisionSettings::get_global(cx).enabled {
        if cx.has_global::<TestModeRules>() && !TestModeRules::rules(cx).is_empty() {
            TestModeRules::set("", cx).map_err(|problems| {
                let words: Vec<String> = problems.into_iter().map(|p| p.message).collect();
                words.join("; ")
            })?;
        }
        return Ok(());
    }
    let text = test_mode_rule_text(project)?;
    TestModeRules::set(&text, cx).map_err(|problems| {
        let words: Vec<String> = problems.into_iter().map(|p| p.message).collect();
        words.join("; ")
    })
}

/// The project's own test-mode rules: `policy/test-mode.toml` in the definitions of the first
/// open project repository that has one.
fn project_rule_text(cx: &App) -> Option<String> {
    bongos_work::OpenProjectRepos::listed(cx)
        .iter()
        .find_map(|loaded| {
            let file = loaded
                .repo()
                .location()
                .repository
                .join(bongos_project_repo_model::layout::DEFINITIONS_DIR)
                .join("policy")
                .join("test-mode.toml");
            std::fs::read_to_string(file).ok()
        })
}

/// The project rule text and `supervision.enabled` the rules were last registered for.
#[derive(Default)]
struct RegisteredFor(Option<(Option<String>, bool)>);

impl gpui::Global for RegisteredFor {}

fn register(cx: &mut App) {
    let project = project_rule_text(cx);
    let enabled = SupervisionSettings::get_global(cx).enabled;
    cx.set_global(RegisteredFor(Some((project.clone(), enabled))));
    if let Err(problem) = register_test_mode_rules(project.as_deref(), cx) {
        log::warn!("supervision: the project's test-mode rules are not used: {problem}");
        if let Err(problem) = register_test_mode_rules(None, cx) {
            log::error!("supervision: the shipped test-mode rules do not load: {problem}");
        }
    }
}

/// Registers the rules again when the project's `policy/test-mode.toml` changed (a landing, or a
/// project opened) since they were last registered. Called on every look of the heal wiring.
pub fn refresh(cx: &mut App) {
    let Some(enabled) = SupervisionSettings::try_get(cx).map(|settings| settings.enabled) else {
        return;
    };
    let project = project_rule_text(cx);
    let same = cx
        .try_global::<RegisteredFor>()
        .and_then(|registered| registered.0.as_ref())
        .is_some_and(|(text, on)| *text == project && *on == enabled);
    if !same {
        register(cx);
    }
}

/// Registers the test-mode rules now, again whenever the settings change, and again when the
/// project's rules file changes ([`refresh`]), so a test run, which is refused while no rules are
/// loaded, can start while supervision is on and not while it is off. A project file that does
/// not parse is logged and the shipped rules alone are registered.
pub fn install(cx: &mut App) {
    register(cx);
    cx.observe_global::<settings::SettingsStore>(register)
        .detach();
}

/// What `workflow: run tests` is about to do for one workflow.
#[derive(Debug, Clone, PartialEq)]
pub struct RunTestsPlan {
    /// The workflow's cases, in name order; empty when it has no `tests/` folder.
    pub cases: Vec<Case>,
    /// How many of them are `live = true` (a case that does not parse counts as not live).
    pub live_count: usize,
    /// The question to ask before running, when any case is live.
    pub confirmation: Option<String>,
}

impl RunTestsPlan {
    pub fn new(discovery: Discovery) -> Self {
        let cases = match discovery {
            Discovery::Untested => Vec::new(),
            Discovery::Cases(cases) => cases,
        };
        let live_count = cases
            .iter()
            .filter(|case| case.file.as_ref().is_ok_and(|file| file.live))
            .count();
        let confirmation = (live_count > 0)
            .then(|| format!("Run {live_count} live cases? They call real agents."));
        Self {
            cases,
            live_count,
            confirmation,
        }
    }
}
