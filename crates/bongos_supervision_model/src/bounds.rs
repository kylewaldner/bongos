//! The effective healing bounds: for every key, the value of the most specific layer that sets
//! it, and which layer that was.

use std::collections::BTreeMap;

use bongos_workflow_model::definition::HealDecl;

pub const DEFAULT_ENABLED: bool = false;
pub const DEFAULT_MAX_PER_JOB: u32 = 3;
pub const DEFAULT_SAME_KEY_LIMIT: u32 = 2;
pub const DEFAULT_FIX_ROUNDS: u32 = 3;
pub const DEFAULT_TIMEOUT_MINUTES: u32 = 60;
pub const DEFAULT_RERUN: bool = true;
pub const DEFAULT_REVIEW_ROUNDS: u32 = 2;
pub const DEFAULT_REVIEW_TIER: &str = "review";
pub const DEFAULT_CONTEXT_LIMIT_PERCENT: u32 = 60;
/// The notes file of a workflow, relative to the project; `{workflow}` is the workflow's name.
pub const DEFAULT_NOTES_PATH: &str = "healing/{workflow}.md";
pub const DEFAULT_NOTES_MAX_LINES: u32 = 200;
pub const DEFAULT_RECURRENCE_RUNS: u32 = 3;
pub const DEFAULT_RECURRENCE_DAYS: u32 = 7;
pub const DEFAULT_TRIAGE_TIER: &str = "light";
pub const DEFAULT_FIX_TIER: &str = "standard";
/// Whether the heal coordinator may stop a try that overran.
pub const DEFAULT_OVERRUN_CANCEL: bool = false;

/// Where a value came from, most specific first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Layer {
    /// The workflow definition's `[heal]` table.
    Definition,
    /// The project's `[heal.workflow.<name>]` table.
    ProjectWorkflow,
    /// The project's `[heal]` table.
    Project,
    /// The app settings (`supervision.heal.*`), or the built-in default when they do not set it.
    App,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Effective<T> {
    pub value: T,
    pub layer: Layer,
}

/// The keys every layer may set.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HealBounds {
    pub enabled: Option<bool>,
    pub max_per_job: Option<u32>,
    pub same_key_limit: Option<u32>,
    pub fix_rounds: Option<u32>,
    pub timeout_minutes: Option<u32>,
    pub rerun: Option<bool>,
    pub review_rounds: Option<u32>,
    pub review_tier: Option<String>,
}

/// The keys only the project and app layers have.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HealLimits {
    pub context_limit_percent: Option<u32>,
    pub notes_path: Option<String>,
    pub notes_max_lines: Option<u32>,
    pub recurrence_runs: Option<u32>,
    pub recurrence_days: Option<u32>,
    pub triage_tier: Option<String>,
    pub fix_tier: Option<String>,
    pub overrun_cancel: Option<bool>,
}

/// The project's healing tables: `[heal]` (`general` and `limits`) and `[heal.workflow.<name>]`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectHeal {
    pub workflow: BTreeMap<String, HealBounds>,
    pub general: HealBounds,
    pub limits: HealLimits,
}

/// The app settings `supervision.heal.*`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppHeal {
    pub bounds: HealBounds,
    pub limits: HealLimits,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveHeal {
    pub enabled: Effective<bool>,
    pub max_per_job: Effective<u32>,
    pub same_key_limit: Effective<u32>,
    pub fix_rounds: Effective<u32>,
    pub timeout_minutes: Effective<u32>,
    pub rerun: Effective<bool>,
    pub review_rounds: Effective<u32>,
    pub review_tier: Effective<String>,
    pub context_limit_percent: Effective<u32>,
    pub notes_path: Effective<String>,
    pub notes_max_lines: Effective<u32>,
    pub recurrence_runs: Effective<u32>,
    pub recurrence_days: Effective<u32>,
    pub triage_tier: Effective<String>,
    pub fix_tier: Effective<String>,
    pub overrun_cancel: Effective<bool>,
}

/// The first layer that sets a value wins; the app layer always answers.
fn pick<T: Clone>(
    definition: Option<T>,
    project_workflow: Option<&Option<T>>,
    project: Option<&Option<T>>,
    app: &Option<T>,
    default: T,
) -> Effective<T> {
    let set = |layer, value: Option<T>| value.map(|value| Effective { value, layer });
    set(Layer::Definition, definition)
        .or_else(|| {
            set(
                Layer::ProjectWorkflow,
                project_workflow.and_then(Clone::clone),
            )
        })
        .or_else(|| set(Layer::Project, project.and_then(Clone::clone)))
        .unwrap_or_else(|| Effective {
            value: app.clone().unwrap_or(default),
            layer: Layer::App,
        })
}

/// A key that only the project and app layers have: the definition is never read.
fn pick_limit<T: Clone>(project: &Option<T>, app: &Option<T>, default: T) -> Effective<T> {
    match project {
        Some(value) => Effective {
            value: value.clone(),
            layer: Layer::Project,
        },
        None => Effective {
            value: app.clone().unwrap_or(default),
            layer: Layer::App,
        },
    }
}

/// The effective bounds of a run of the workflow called `workflow`.
pub fn effective(
    definition: Option<&HealDecl>,
    workflow: &str,
    project: &ProjectHeal,
    app: &AppHeal,
) -> EffectiveHeal {
    let per_workflow = project.workflow.get(workflow);
    let general = &project.general;
    let review = definition.and_then(|heal| heal.review.as_ref());
    let tier_default = |name: &str| name.to_string();

    macro_rules! shared {
        ($field:ident, $decl:expr, $default:expr) => {
            pick(
                $decl,
                per_workflow.map(|bounds| &bounds.$field),
                Some(&general.$field),
                &app.bounds.$field,
                $default,
            )
        };
    }

    EffectiveHeal {
        enabled: shared!(
            enabled,
            definition
                .and_then(|heal| heal.enabled.as_ref())
                .map(|v| v.value),
            DEFAULT_ENABLED
        ),
        max_per_job: shared!(
            max_per_job,
            definition
                .and_then(|heal| heal.max_per_job.as_ref())
                .map(|v| v.value),
            DEFAULT_MAX_PER_JOB
        ),
        same_key_limit: shared!(
            same_key_limit,
            definition
                .and_then(|heal| heal.same_key_limit.as_ref())
                .map(|v| v.value),
            DEFAULT_SAME_KEY_LIMIT
        ),
        fix_rounds: shared!(
            fix_rounds,
            definition
                .and_then(|heal| heal.fix_rounds.as_ref())
                .map(|v| v.value),
            DEFAULT_FIX_ROUNDS
        ),
        timeout_minutes: shared!(
            timeout_minutes,
            definition
                .and_then(|heal| heal.timeout_minutes.as_ref())
                .map(|v| v.value),
            DEFAULT_TIMEOUT_MINUTES
        ),
        rerun: shared!(
            rerun,
            definition
                .and_then(|heal| heal.rerun.as_ref())
                .map(|v| v.value),
            DEFAULT_RERUN
        ),
        review_rounds: shared!(
            review_rounds,
            review
                .and_then(|r| r.value.rounds.as_ref())
                .map(|v| v.value),
            DEFAULT_REVIEW_ROUNDS
        ),
        review_tier: shared!(
            review_tier,
            review
                .and_then(|r| r.value.tier.as_ref())
                .map(|v| v.value.clone()),
            tier_default(DEFAULT_REVIEW_TIER)
        ),
        context_limit_percent: pick_limit(
            &project.limits.context_limit_percent,
            &app.limits.context_limit_percent,
            DEFAULT_CONTEXT_LIMIT_PERCENT,
        ),
        notes_path: pick_limit(
            &project.limits.notes_path,
            &app.limits.notes_path,
            DEFAULT_NOTES_PATH.to_string(),
        ),
        notes_max_lines: pick_limit(
            &project.limits.notes_max_lines,
            &app.limits.notes_max_lines,
            DEFAULT_NOTES_MAX_LINES,
        ),
        recurrence_runs: pick_limit(
            &project.limits.recurrence_runs,
            &app.limits.recurrence_runs,
            DEFAULT_RECURRENCE_RUNS,
        ),
        recurrence_days: pick_limit(
            &project.limits.recurrence_days,
            &app.limits.recurrence_days,
            DEFAULT_RECURRENCE_DAYS,
        ),
        triage_tier: pick_limit(
            &project.limits.triage_tier,
            &app.limits.triage_tier,
            tier_default(DEFAULT_TRIAGE_TIER),
        ),
        fix_tier: pick_limit(
            &project.limits.fix_tier,
            &app.limits.fix_tier,
            tier_default(DEFAULT_FIX_TIER),
        ),
        overrun_cancel: pick_limit(
            &project.limits.overrun_cancel,
            &app.limits.overrun_cancel,
            DEFAULT_OVERRUN_CANCEL,
        ),
    }
}

#[cfg(test)]
mod tests {
    use bongos_workflow_model::definition::{HealReviewDecl, Located};

    use super::*;

    fn at<T>(value: T) -> Option<Located<T>> {
        Some(Located { value, line: 1 })
    }

    fn only_max(heal: &EffectiveHeal) -> (u32, Layer) {
        (heal.max_per_job.value, heal.max_per_job.layer)
    }

    fn project_with(workflow: Option<u32>, general: Option<u32>) -> ProjectHeal {
        ProjectHeal {
            workflow: BTreeMap::from([(
                "ship".to_string(),
                HealBounds {
                    max_per_job: workflow,
                    ..HealBounds::default()
                },
            )]),
            general: HealBounds {
                max_per_job: general,
                ..HealBounds::default()
            },
            limits: HealLimits::default(),
        }
    }

    fn app_with(max: Option<u32>) -> AppHeal {
        AppHeal {
            bounds: HealBounds {
                max_per_job: max,
                ..HealBounds::default()
            },
            limits: HealLimits::default(),
        }
    }

    fn decl(max: Option<u32>) -> HealDecl {
        HealDecl {
            enabled: None,
            max_per_job: max.and_then(at),
            same_key_limit: None,
            fix_rounds: None,
            timeout_minutes: None,
            rerun: None,
            review: None,
        }
    }

    #[test]
    fn definition_layer_wins() {
        let heal = effective(
            Some(&decl(Some(1))),
            "ship",
            &project_with(Some(2), Some(3)),
            &app_with(Some(4)),
        );
        assert_eq!(only_max(&heal), (1, Layer::Definition));
    }

    #[test]
    fn project_workflow_layer_wins_over_project_and_app() {
        let heal = effective(
            Some(&decl(None)),
            "ship",
            &project_with(Some(2), Some(3)),
            &app_with(Some(4)),
        );
        assert_eq!(only_max(&heal), (2, Layer::ProjectWorkflow));
    }

    #[test]
    fn other_workflows_tables_are_not_read() {
        let heal = effective(
            None,
            "other",
            &project_with(Some(2), Some(3)),
            &app_with(None),
        );
        assert_eq!(only_max(&heal), (3, Layer::Project));
    }

    #[test]
    fn project_layer_wins_over_app() {
        let heal = effective(
            None,
            "ship",
            &project_with(None, Some(3)),
            &app_with(Some(4)),
        );
        assert_eq!(only_max(&heal), (3, Layer::Project));
    }

    #[test]
    fn app_layer_is_the_floor_and_supplies_defaults() {
        let set = effective(None, "ship", &ProjectHeal::default(), &app_with(Some(4)));
        assert_eq!(only_max(&set), (4, Layer::App));
        let unset = effective(None, "ship", &ProjectHeal::default(), &AppHeal::default());
        assert_eq!(only_max(&unset), (DEFAULT_MAX_PER_JOB, Layer::App));
        assert_eq!(unset.enabled.value, DEFAULT_ENABLED);
        assert_eq!(unset.review_tier.value, DEFAULT_REVIEW_TIER);
        assert_eq!(unset.fix_tier.value, DEFAULT_FIX_TIER);
        assert_eq!(
            unset.recurrence_days,
            Effective {
                value: 7,
                layer: Layer::App
            }
        );
    }

    #[test]
    fn each_key_picks_its_own_layer() {
        let definition = HealDecl {
            fix_rounds: at(5),
            review: at(HealReviewDecl {
                rounds: at(9),
                tier: None,
            }),
            ..decl(None)
        };
        let project = ProjectHeal {
            workflow: BTreeMap::from([(
                "ship".to_string(),
                HealBounds {
                    timeout_minutes: Some(30),
                    review_tier: Some("deep".to_string()),
                    ..HealBounds::default()
                },
            )]),
            general: HealBounds {
                rerun: Some(false),
                ..HealBounds::default()
            },
            limits: HealLimits::default(),
        };
        let app = AppHeal {
            bounds: HealBounds {
                enabled: Some(true),
                ..HealBounds::default()
            },
            limits: HealLimits::default(),
        };
        let heal = effective(Some(&definition), "ship", &project, &app);
        assert_eq!(
            heal.fix_rounds,
            Effective {
                value: 5,
                layer: Layer::Definition
            }
        );
        assert_eq!(
            heal.review_rounds,
            Effective {
                value: 9,
                layer: Layer::Definition
            }
        );
        assert_eq!(
            heal.timeout_minutes,
            Effective {
                value: 30,
                layer: Layer::ProjectWorkflow
            }
        );
        assert_eq!(
            heal.review_tier,
            Effective {
                value: "deep".to_string(),
                layer: Layer::ProjectWorkflow
            }
        );
        assert_eq!(
            heal.rerun,
            Effective {
                value: false,
                layer: Layer::Project
            }
        );
        assert_eq!(
            heal.enabled,
            Effective {
                value: true,
                layer: Layer::App
            }
        );
        assert_eq!(
            heal.same_key_limit,
            Effective {
                value: DEFAULT_SAME_KEY_LIMIT,
                layer: Layer::App
            }
        );
    }

    #[test]
    fn project_and_app_only_keys_ignore_the_definition_layers() {
        let project = ProjectHeal {
            limits: HealLimits {
                notes_max_lines: Some(50),
                fix_tier: Some("deep".to_string()),
                ..HealLimits::default()
            },
            ..ProjectHeal::default()
        };
        let app = AppHeal {
            limits: HealLimits {
                notes_max_lines: Some(80),
                context_limit_percent: Some(60),
                triage_tier: Some("tiny".to_string()),
                ..HealLimits::default()
            },
            ..AppHeal::default()
        };
        let heal = effective(Some(&decl(Some(1))), "ship", &project, &app);
        assert_eq!(
            heal.notes_max_lines,
            Effective {
                value: 50,
                layer: Layer::Project
            }
        );
        assert_eq!(
            heal.fix_tier,
            Effective {
                value: "deep".to_string(),
                layer: Layer::Project
            }
        );
        assert_eq!(
            heal.context_limit_percent,
            Effective {
                value: 60,
                layer: Layer::App
            }
        );
        assert_eq!(
            heal.triage_tier,
            Effective {
                value: "tiny".to_string(),
                layer: Layer::App
            }
        );
        assert_eq!(
            heal.recurrence_runs,
            Effective {
                value: DEFAULT_RECURRENCE_RUNS,
                layer: Layer::App
            }
        );
    }

    #[test]
    fn overrun_cancel_is_off_by_default_and_only_the_project_and_app_set_it() {
        let unset = effective(None, "ship", &ProjectHeal::default(), &AppHeal::default());
        assert_eq!(
            unset.overrun_cancel,
            Effective {
                value: false,
                layer: Layer::App
            }
        );
        let app = AppHeal {
            limits: HealLimits {
                overrun_cancel: Some(true),
                ..HealLimits::default()
            },
            ..AppHeal::default()
        };
        assert!(
            effective(None, "ship", &ProjectHeal::default(), &app)
                .overrun_cancel
                .value
        );
        let project = ProjectHeal {
            limits: HealLimits {
                overrun_cancel: Some(false),
                ..HealLimits::default()
            },
            ..ProjectHeal::default()
        };
        assert_eq!(
            effective(Some(&decl(Some(1))), "ship", &project, &app).overrun_cancel,
            Effective {
                value: false,
                layer: Layer::Project
            }
        );
    }
}
