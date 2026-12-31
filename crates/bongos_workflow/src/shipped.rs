//! The definitions bongos ships (feature 20, step 20): "implement PR", "implement tasks", "ship
//! PR", "babysit PR" and the review workflows. Each lives under `shipped/<directory>/` as a `workflow.toml` with its
//! prompts and scripts, embedded in the binary with `include_str!` and written to
//! `<data dir>/workflows/shipped/<version>/` by [`crate::definitions::materialize`]. They are also
//! the templates `workflow: new` copies into the profile layer to be edited. The `lanes`
//! dispatcher ships beside them ([`DISPATCHERS`]) and is no template, and so do the workflows
//! landing checks start on a change ([`LANDING_WORKFLOWS`]).

use crate::definitions::ShippedFile;

/// One shipped definition: the name it has in the workflow list and the directory its files are
/// in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Template {
    pub name: &'static str,
    pub dir: &'static str,
    pub description: &'static str,
}

/// The name of the shipped `ship PR` workflow.
pub const SHIP_PR: &str = "ship PR";
/// The name of the shipped `babysit PR` workflow.
pub const BABYSIT_PR: &str = "babysit PR";

/// The shipped definitions, in the order the `workflow: new` list shows them.
pub const TEMPLATES: &[Template] = &[
    Template {
        name: "implement PR",
        dir: "implement-pr",
        description: "Triage, plan, fan out over work items, test and review",
    },
    Template {
        name: "implement tasks",
        dir: "implement-tasks",
        description: "One agent implements the current todo",
    },
    Template {
        name: SHIP_PR,
        dir: "ship-pr",
        description: "Rebase when the parent PR merged, wait for CI and fix it, ask before merging, merge and wait for the deploy",
    },
    Template {
        name: BABYSIT_PR,
        dir: "babysit-pr",
        description: "Watch a pull request: fix red CI (at most five passes), ask before merging when it is green",
    },
    Template {
        name: "explain PR",
        dir: "explain-pr",
        description: "Explain a pull request in a document, when the explain toggle is not no",
    },
    Template {
        name: "PR risk findings",
        dir: "pr-risk-findings",
        description: "List the risks in a pull request as review notes, when the findings toggle is not no",
    },
    Template {
        name: "full PR review",
        dir: "full-pr-review",
        description: "Explain a pull request and list its risks as review notes; each part has a toggle",
    },
    Template {
        name: EXPLAIN_AND_DIAGRAM,
        dir: "explain-diagram-pr",
        description: "Explain a pull request and draw its structure as a diagram; each part has a toggle",
    },
    Template {
        name: DIAGRAM_CODE,
        dir: "diagram-code",
        description: "Draw a diagram of some code as a draft the diagram canvas checks, lays out and opens",
    },
    Template {
        name: UPDATE_GROUP,
        dir: "update-group",
        description: "Merge the default branch into a group's branch, resolve a conflict with an agent in the run's tree, and give the run back to the group branch",
    },
    Template {
        name: DESIGN_GROUP,
        dir: "design-group",
        description: "Plan a group's steps with an agent, create them under the group in one call, and give the design documents back to the group branch",
    },
    Template {
        name: SHIP_GROUP,
        dir: "ship-group",
        description: "Bring a group's branch up to date, check every step landed in it, open one pull request into the default branch, wait for CI and fix it, ask before merging, and merge",
    },
];

/// The name of the shipped group run that brings a group's branch up to date with its default
/// branch.
pub const UPDATE_GROUP: &str = "update group branch";

/// The name of the shipped group run that plans a branch-owning group's steps.
pub const DESIGN_GROUP: &str = "design group";

/// The name of the shipped group run that finishes a branch-owning group: one pull request from
/// the group branch into the default branch, merged behind a gate.
pub const SHIP_GROUP: &str = "ship group";

/// The shipped group runs, each started on a branch-owning group and each with a
/// `group-give-back` node.
pub const GROUP_WORKFLOWS: &[&str] = &[DESIGN_GROUP, UPDATE_GROUP, SHIP_GROUP];

/// The name of the shipped review workflow that also draws a diagram of the pull request.
pub const EXPLAIN_AND_DIAGRAM: &str = "explain and diagram PR";

/// The name of the shipped workflow `diagram: generate` starts by default.
pub const DIAGRAM_CODE: &str = "diagram code";

/// The shipped dispatcher definitions. They are in the shipped layer like the others, but are not
/// templates: `workflow: new` never copies one, and no run is started on a task with one.
pub const DISPATCHERS: &[Template] = &[Template {
    name: "lanes",
    dir: "lanes",
    description: "Run the project's lanes",
}];

/// The name of the shipped review a project's `graph-review` landing check starts by default.
pub const REVIEW_GRAPH_EDIT: &str = "review graph edit";

/// The name of the shipped rebalancer a project's `rebalance` amending check starts by default.
pub const REBALANCE: &str = "rebalance";

/// The shipped definitions landing checks start on a change itself, as a project run in the
/// change's tree ([`crate::EngineWiring::run_on_change`]). They are in the shipped layer like the
/// others, but are not templates: `workflow: new` never copies one, and they take their inputs
/// from the landing, so none starts on a task.
pub const LANDING_WORKFLOWS: &[Template] = &[
    Template {
        name: REVIEW_GRAPH_EDIT,
        dir: "review-graph-edit",
        description: "Review a workflow's change to a project's tasks before it lands",
    },
    Template {
        name: REBALANCE,
        dir: "rebalance",
        description: "Refine dependency edges, area tags and sizes after the task list changes",
    },
];

/// The name of the shipped workflow that looks for why the lanes were slow.
pub const INVESTIGATE_THROUGHPUT: &str = "investigate throughput";

/// The name of the shipped workflow that says where the unattended runs stand.
pub const PROGRESS_REPORT: &str = "progress report";

/// The name of the shipped workflow that heals a failed run in a working copy.
pub const HEAL: &str = "heal";

/// The shipped definitions a person starts on the project itself, as a project run. They are in
/// the shipped layer like the others, but are not templates: `workflow: new` never copies one,
/// and none starts on a task.
pub const PROJECT_WORKFLOWS: &[Template] = &[
    Template {
        name: INVESTIGATE_THROUGHPUT,
        dir: "investigate-throughput",
        description: "Find why the lanes were slow, from the throughput report and the exported ledger files",
    },
    Template {
        name: PROGRESS_REPORT,
        dir: "progress-report",
        description: "Say in ten lines where the unattended runs stand, from a summary of the ledger",
    },
    Template {
        name: HEAL,
        dir: "heal",
        description: "Find why a run failed, fix its cause in a working copy, check the fix and review it",
    },
];

macro_rules! shipped_file {
    ($dir:literal, $file:literal) => {
        ShippedFile {
            path: concat!($dir, "/", $file),
            contents: include_str!(concat!("../shipped/", $dir, "/", $file)),
        }
    };
}

/// Every file of every shipped definition.
pub const FILES: &[ShippedFile] = &[
    shipped_file!("implement-pr", "workflow.toml"),
    shipped_file!("implement-pr", "triage.md"),
    shipped_file!("implement-pr", "plan.md"),
    shipped_file!("implement-pr", "implement.md"),
    shipped_file!("implement-pr", "implement_item.md"),
    shipped_file!("implement-pr", "fix.md"),
    shipped_file!("implement-pr", "review.md"),
    shipped_file!("implement-pr", "run_tests.py"),
    shipped_file!("implement-tasks", "workflow.toml"),
    shipped_file!("implement-tasks", "implement.md"),
    shipped_file!("ship-pr", "workflow.toml"),
    shipped_file!("ship-pr", "check_ci.py"),
    shipped_file!("ship-pr", "fix.md"),
    shipped_file!("ship-pr", "merge_pr.py"),
    shipped_file!("ship-pr", "push.py"),
    shipped_file!("ship-pr", "rebase_if_parent_merged.py"),
    shipped_file!("ship-pr", "resolve.md"),
    shipped_file!("ship-pr", "resolve_group.md"),
    shipped_file!("babysit-pr", "workflow.toml"),
    shipped_file!("babysit-pr", "check_ci.py"),
    shipped_file!("babysit-pr", "fix.md"),
    shipped_file!("babysit-pr", "merge_pr.py"),
    shipped_file!("babysit-pr", "push.py"),
    shipped_file!("explain-pr", "workflow.toml"),
    shipped_file!("explain-pr", "explain.md"),
    shipped_file!("explain-pr", "gate-explain.py"),
    shipped_file!("pr-risk-findings", "workflow.toml"),
    shipped_file!("pr-risk-findings", "findings.md"),
    shipped_file!("pr-risk-findings", "gate-findings.py"),
    shipped_file!("full-pr-review", "workflow.toml"),
    shipped_file!("full-pr-review", "explain.md"),
    shipped_file!("full-pr-review", "findings.md"),
    shipped_file!("full-pr-review", "gate-explain.py"),
    shipped_file!("full-pr-review", "gate-findings.py"),
    shipped_file!("explain-diagram-pr", "workflow.toml"),
    shipped_file!("explain-diagram-pr", "explain.md"),
    shipped_file!("explain-diagram-pr", "diagram.md"),
    shipped_file!("explain-diagram-pr", "gate-explain.py"),
    shipped_file!("explain-diagram-pr", "gate-diagram.py"),
    shipped_file!("diagram-code", "workflow.toml"),
    shipped_file!("diagram-code", "draft.md"),
    shipped_file!("update-group", "workflow.toml"),
    shipped_file!("update-group", "resolve.md"),
    shipped_file!("design-group", "workflow.toml"),
    shipped_file!("design-group", "design.md"),
    shipped_file!("ship-group", "workflow.toml"),
    shipped_file!("ship-group", "check_ci.py"),
    shipped_file!("ship-group", "fix.md"),
    shipped_file!("ship-group", "merge_pr.py"),
    shipped_file!("ship-group", "resolve.md"),
    shipped_file!("lanes", "workflow.toml"),
    shipped_file!("review-graph-edit", "workflow.toml"),
    shipped_file!("review-graph-edit", "review.md"),
    shipped_file!("rebalance", "workflow.toml"),
    shipped_file!("rebalance", "propose.md"),
    shipped_file!("investigate-throughput", "workflow.toml"),
    shipped_file!("investigate-throughput", "investigate.md"),
    shipped_file!("progress-report", "workflow.toml"),
    shipped_file!("progress-report", "report.md"),
    shipped_file!("heal", "workflow.toml"),
    shipped_file!("heal", "triage.md"),
    shipped_file!("heal", "fix.md"),
    shipped_file!("heal", "review.md"),
];

/// The template whose workflow name or directory is `key`.
pub fn template(key: &str) -> Option<&'static Template> {
    TEMPLATES
        .iter()
        .find(|template| template.name == key || template.dir == key)
}

/// The files of `template` with their path relative to its directory.
pub fn files_of(template: &Template) -> impl Iterator<Item = (&'static str, &'static str)> {
    FILES.iter().filter_map(move |file| {
        let relative = file.path.strip_prefix(template.dir)?.strip_prefix('/')?;
        Some((relative, file.contents))
    })
}
