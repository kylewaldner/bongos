//! Dependency edges across levels in proposals: `after <path>` read as a `depends_on` edge while
//! `work.cross_task_edges` is on, and refused as cross-level while it is off.

use std::fs;
use std::path::Path;

use bongos_work_model::commands::{Context, apply as write_change};
use bongos_work_model::layout;
use bongos_work_model::store::{WorkTree, load};
use bongos_work_model::{
    CrossEdge, Extra, Kind, Status, TaskFile, UnblockPoint, serialize_project, serialize_task,
};
use tempfile::TempDir;

use crate::apply::{Request, applied, file_hash};
use crate::diff::{Choices, Op, TaskRef, diff, fingerprint};
use crate::print::{LiveSet, print, print_with};
use crate::test_support::*;
use crate::validate::{Checks, validate};
use crate::{Parsed, Severity, parse};

fn ctx() -> Context {
    Context::new("kyle", timestamp("2026-11-09T12:00:00Z"))
}

fn on() -> Checks {
    Checks {
        cross_task_edges: true,
        ..Checks::default()
    }
}

fn choices_on() -> Choices {
    Choices {
        cross_task_edges: true,
        ..Choices::default()
    }
}

fn doc(body: &str) -> String {
    format!("proposal 1\nfor {}\n\n{body}", id_of("billing"))
}

fn depends(task: &mut bongos_work_model::store::Task, target: &str, unblock: UnblockPoint) {
    let file = file_mut(task);
    let mut edges = file.depends_on();
    edges.push(CrossEdge {
        id: id_of(target),
        unblock,
        extra: Extra::new(),
    });
    file.set_depends_on(&edges);
}

/// A project `proj`: `strip-picker` (with `step-0`, cancelled, `step-1` and `step-2`) and
/// `billing` (with `api` and `docs`). `edit` may change any task before the tree is placed.
fn project(edit: impl FnOnce(&mut Vec<bongos_work_model::store::Task>)) -> WorkTree {
    let mut step_0 = leaf("step-0", "step-0", Kind::PrShip);
    file_mut(&mut step_0).status = Status::Cancelled;
    let mut groups = vec![
        group(
            "strip-picker",
            "strip-picker",
            vec![
                step_0,
                leaf("step-1", "step-1", Kind::PrShip),
                leaf("step-2", "step-2", Kind::PrShip),
            ],
        ),
        group(
            "billing",
            "billing",
            vec![
                leaf("api", "api", Kind::PrShip),
                leaf("docs", "docs", Kind::Document),
            ],
        ),
    ];
    edit(&mut groups);
    tree(group("proj", "proj", groups))
}

fn find<'a>(
    tasks: &'a mut [bongos_work_model::store::Task],
    path: &[&str],
) -> &'a mut bongos_work_model::store::Task {
    let (first, rest) = path.split_first().expect("a path");
    let task = tasks
        .iter_mut()
        .find(|task| task.slug == *first)
        .expect("the task is in the fixture");
    if rest.is_empty() {
        task
    } else {
        find(&mut task.children, rest)
    }
}

fn problems(tree: &WorkTree, text: &str, checks: &Checks) -> Vec<String> {
    let parsed = parse(text);
    assert_eq!(parsed.problems, vec![], "the fixture must parse:\n{text}");
    validate(&parsed, tree, checks)
        .into_iter()
        .map(|problem| {
            let severity = match problem.severity {
                Severity::Error => "error",
                Severity::Warning => "warning",
            };
            format!("{} {severity}: {}", problem.line, problem.message)
        })
        .collect()
}

fn errors(tree: &WorkTree, text: &str, checks: &Checks) -> Vec<String> {
    problems(tree, text, checks)
        .into_iter()
        .filter(|problem| problem.contains(" error: "))
        .collect()
}

fn valid(tree: &WorkTree, text: &str) -> Parsed {
    assert_eq!(errors(tree, text, &on()), Vec::<String>::new(), "{text}");
    parse(text)
}

/// Writes the in-memory `tree` (rooted at `/w`) under `root`.
fn materialize(tree: &WorkTree, root: &Path) {
    for project in &tree.projects {
        let dir = layout::project_dir(root, &project.slug);
        fs::create_dir_all(&dir).unwrap();
        let file = project.file.as_ref().expect("a project file");
        fs::write(layout::project_file(&dir), serialize_project(file).unwrap()).unwrap();
    }
    for task in tree.tasks() {
        let dir = root.join(task.dir.strip_prefix(&tree.root).unwrap());
        fs::create_dir_all(&dir).unwrap();
        let file = task.file.as_ref().expect("a task file");
        fs::write(layout::task_file(&dir), serialize_task(file).unwrap()).unwrap();
    }
}

fn on_disk(memory: &WorkTree) -> (TempDir, WorkTree) {
    let temp = TempDir::new().unwrap();
    materialize(memory, temp.path());
    let tree = load(temp.path());
    assert!(tree.errors.is_empty(), "{:?}", tree.errors);
    (temp, tree)
}

fn file<'a>(tree: &'a WorkTree, id: &str) -> &'a TaskFile {
    tree.task_by_id(id)
        .and_then(|task| task.file.as_ref())
        .unwrap_or_else(|| panic!("no task {id}"))
}

fn edge(id: &str, unblock: UnblockPoint) -> CrossEdge {
    CrossEdge {
        id: id.to_string(),
        unblock,
        extra: Extra::new(),
    }
}

const API_AFTER_STEP: &str = "\
task billing: billing | id id-billing
  task api: api | id id-api
    after strip-picker/step-1
";

#[test]
fn a_path_to_an_existing_task_applies_as_depends_on_with_its_id() {
    let (temp, tree) = on_disk(&project(|_| {}));
    let text = doc(API_AFTER_STEP);
    let parsed = valid(&tree, &text);
    let previewed = diff(&parsed, &tree, &LiveSet::default(), &choices_on());
    let adds: Vec<&Op> = previewed
        .ops
        .iter()
        .filter(|op| matches!(op, Op::AddDependency { .. }))
        .collect();
    assert_eq!(
        adds,
        vec![&Op::AddDependency {
            line: 6,
            from: TaskRef::Existing {
                id: id_of("api"),
                slug: "api".to_string(),
            },
            target: TaskRef::Existing {
                id: id_of("step-1"),
                slug: "step-1".to_string(),
            },
            path: "strip-picker/step-1".to_string(),
            unblock: UnblockPoint::Merged,
        }]
    );

    let hash = file_hash(text.as_bytes());
    let request = Request {
        parsed,
        choices: choices_on(),
        fingerprint: fingerprint(&previewed, &choices_on(), &hash),
    };
    let change = request
        .run(&tree, &ctx(), &LiveSet::default(), text.as_bytes())
        .expect("the apply is built");
    write_change(temp.path(), &change).expect("the change is written");

    let after = load(temp.path());
    assert_eq!(
        file(&after, &id_of("api")).depends_on(),
        vec![edge(&id_of("step-1"), UnblockPoint::Merged)]
    );
    // The sibling edges are untouched.
    assert!(file(&after, &id_of("api")).after.is_empty());
}

#[test]
fn a_path_into_the_proposal_names_the_new_task_by_the_id_it_is_given() {
    let (temp, tree) = on_disk(&project(|_| {}));
    let text = doc("\
task billing: billing | id id-billing
  task api: api | id id-api
    after billing/wiring/hook
  task wiring: wiring
    task hook: hook
");
    let parsed = valid(&tree, &text);
    let diff = diff(&parsed, &tree, &LiveSet::default(), &choices_on());
    assert!(diff.ops.iter().any(|op| matches!(
        op,
        Op::AddDependency {
            target: TaskRef::New { line: 8, .. },
            ..
        }
    )));
    let built = applied(&parsed, &tree, &diff, &ctx(), &file_hash(text.as_bytes()))
        .expect("the apply is built");
    let hook_id = built.created.get(&8).expect("line 8 creates hook").clone();
    write_change(temp.path(), &built.change).expect("the change is written");

    let after = load(temp.path());
    // The edge and the task it names land in the same apply.
    assert_eq!(
        after.task_by_id(&hook_id).map(|task| task.slug.as_str()),
        Some("hook")
    );
    assert_eq!(
        file(&after, &id_of("api")).depends_on(),
        vec![edge(&hook_id, UnblockPoint::Merged)]
    );
}

#[test]
fn stacked_on_a_path_is_refused() {
    let tree = project(|_| {});
    let text = doc("\
task billing: billing | id id-billing
  task api: api | id id-api
    stacked on strip-picker/step-1
");
    assert_eq!(
        errors(&tree, &text, &on()),
        vec!["6 error: 'api stacked on strip-picker/step-1': stacked on joins siblings only"]
    );
}

#[test]
fn a_cycle_across_levels_is_refused_naming_the_chain() {
    let tree = project(|groups| {
        depends(
            find(groups, &["strip-picker", "step-1"]),
            "api",
            UnblockPoint::Merged,
        );
    });
    assert_eq!(
        errors(&tree, &doc(API_AFTER_STEP), &on()),
        vec![
            "6 error: 'api after strip-picker/step-1': cycle: billing / api needs strip-picker \
             / step-1, which needs billing / api"
        ]
    );
}

#[test]
fn a_cycle_through_a_new_task_is_refused_naming_the_chain() {
    let tree = project(|_| {});
    let text = doc("\
task billing: billing | id id-billing
  task api: api | id id-api
    after billing/wiring/hook
  task wiring: wiring
    task hook: hook
      after billing/api
");
    assert_eq!(
        errors(&tree, &text, &on()),
        vec![
            "9 error: 'hook after billing/api': cycle: billing / wiring / hook needs billing / \
             api, which needs billing / wiring / hook"
        ]
    );
}

#[test]
fn an_edge_to_a_cancelled_task_is_a_warning() {
    let tree = project(|_| {});
    let text = doc("\
task billing: billing | id id-billing
  task api: api | id id-api
    after strip-picker/step-0
");
    let found = problems(&tree, &text, &on());
    assert!(
        found.contains(
            &"6 warning: after strip-picker/step-0: target is cancelled (EdgeToCancelled)"
                .to_string()
        ),
        "{found:?}"
    );
    assert!(
        !found.iter().any(|problem| problem.contains(" error: ")),
        "{found:?}"
    );
}

#[test]
fn a_printed_tree_shows_depends_on_as_a_path_and_diffs_unchanged() {
    let tree = project(|groups| {
        depends(
            find(groups, &["billing", "api"]),
            "step-1",
            UnblockPoint::Review,
        );
    });
    let live = LiveSet::default();
    let printed = print_with(&tree, &id_of("billing"), &live, true).expect("prints");
    assert!(
        printed.contains("\n    after strip-picker/step-1 | unblock review\n"),
        "{printed}"
    );
    // While the setting is off nothing changes in the print.
    let plain = print(&tree, &id_of("billing"), &live).expect("prints");
    assert!(!plain.contains("strip-picker"), "{plain}");

    let parsed = valid(&tree, &printed);
    let unchanged = diff(&parsed, &tree, &live, &choices_on());
    assert!(unchanged.is_empty(), "{:?}", unchanged.ops);

    // Leaving the line out removes the edge.
    let without = printed.replace("    after strip-picker/step-1 | unblock review\n", "");
    let removed = diff(&parse(&without), &tree, &live, &choices_on());
    assert!(removed.ops.iter().any(|op| matches!(
        op,
        Op::RemoveDependency { id, target, unblock: UnblockPoint::Review, .. }
            if *id == id_of("api") && *target == id_of("step-1")
    )));
}

#[test]
fn with_the_setting_off_a_path_is_refused_as_before() {
    let tree = project(|_| {});
    let text = doc(API_AFTER_STEP);
    assert_eq!(
        errors(&tree, &text, &Checks::default()),
        vec!["6 error: cross-level: 'api after strip-picker/step-1' joins siblings only"]
    );
    let off = diff(
        &parse(&text),
        &tree,
        &LiveSet::default(),
        &Choices::default(),
    );
    assert!(
        !off.ops
            .iter()
            .any(|op| matches!(op, Op::AddDependency { .. } | Op::RemoveDependency { .. }))
    );
    assert!(off.ops.iter().any(|op| matches!(
        op,
        Op::Kept { reason, .. } if reason.starts_with("cross-level")
    )));
}

#[test]
fn sibling_edges_read_the_same_with_the_setting_on() {
    let tree = project(|_| {});
    let text = doc("\
task billing: billing | id id-billing
  task api: api | id id-api
    after docs
  task docs: docs | id id-docs
");
    assert_eq!(
        problems(&tree, &text, &on()),
        problems(&tree, &text, &Checks::default())
    );
    let parsed = parse(&text);
    assert_eq!(
        diff(&parsed, &tree, &LiveSet::default(), &choices_on()).ops,
        diff(&parsed, &tree, &LiveSet::default(), &Choices::default()).ops
    );
}

#[test]
fn an_apply_whose_target_was_removed_meanwhile_is_refused() {
    let tree = project(|_| {});
    let text = doc(API_AFTER_STEP);
    let parsed = valid(&tree, &text);
    let previewed = diff(&parsed, &tree, &LiveSet::default(), &choices_on());
    let hash = file_hash(text.as_bytes());
    let request = Request {
        parsed: parsed.clone(),
        choices: choices_on(),
        fingerprint: fingerprint(&previewed, &choices_on(), &hash),
    };
    let gone = project(|groups| {
        find(groups, &["strip-picker"])
            .children
            .retain(|task| task.slug != "step-1");
    });

    let refused = request
        .run(&gone, &ctx(), &LiveSet::default(), text.as_bytes())
        .expect_err("the apply is refused");
    assert_eq!(
        refused,
        "line 6: unknown task 'strip-picker/step-1' in 'api after strip-picker/step-1'"
    );
    // The previewed diff built on the new tree refuses too, rather than naming a missing id.
    let stale = applied(&parsed, &gone, &previewed, &ctx(), &hash).expect_err("refused");
    assert_eq!(
        stale,
        format!("no task has the id {}; the tree changed", id_of("step-1"))
    );
}

fn dependency_ops(diff: &crate::diff::Diff) -> Vec<&Op> {
    diff.ops
        .iter()
        .filter(|op| matches!(op, Op::AddDependency { .. } | Op::RemoveDependency { .. }))
        .collect()
}

#[test]
fn a_proposal_printed_with_the_setting_off_never_removes_depends_on() {
    let tree = project(|groups| {
        depends(
            find(groups, &["billing", "api"]),
            "step-1",
            UnblockPoint::Review,
        );
    });
    let live = LiveSet::default();
    let plain = print(&tree, &id_of("billing"), &live).expect("prints");
    assert!(!plain.contains("edges across"), "{plain}");
    assert!(
        print_with(&tree, &id_of("billing"), &live, true)
            .expect("prints")
            .contains("\nwhy\nedges across\n\n"),
    );

    // Applied with the setting on, the file it was printed under lists no edge across levels, so
    // the edge on disk stays.
    let parsed = valid(&tree, &plain);
    let unchanged = diff(&parsed, &tree, &live, &choices_on());
    assert!(unchanged.is_empty(), "{:?}", unchanged.ops);

    // A line written into it still adds its edge, and removes none.
    let mut added = String::new();
    for line in plain.lines() {
        added.push_str(line);
        added.push('\n');
        if line.starts_with("  task api: ") {
            added.push_str("    after strip-picker/step-2\n");
        }
    }
    assert!(added.contains("    after strip-picker/step-2\n"), "{added}");
    let parsed = valid(&tree, &added);
    let ops = diff(&parsed, &tree, &live, &choices_on());
    let deps = dependency_ops(&ops);
    assert_eq!(deps.len(), 1, "{deps:?}");
    assert!(matches!(
        deps[0],
        Op::AddDependency { target: TaskRef::Existing { id, .. }, .. } if *id == id_of("step-2")
    ));
}

#[test]
fn depends_on_a_sibling_or_an_ancestor_is_not_printed_and_diffs_unchanged() {
    let tree = project(|groups| {
        let api = find(groups, &["billing", "api"]);
        depends(api, "docs", UnblockPoint::Merged);
        depends(api, "billing", UnblockPoint::Merged);
        depends(api, "step-1", UnblockPoint::Merged);
        depends(find(groups, &["billing"]), "api", UnblockPoint::Merged);
    });
    let live = LiveSet::default();
    let printed = print_with(&tree, &id_of("billing"), &live, true).expect("prints");
    let after_lines: Vec<&str> = printed
        .lines()
        .filter(|line| line.trim_start().starts_with("after "))
        .collect();
    assert_eq!(
        after_lines,
        vec!["    after strip-picker/step-1"],
        "{printed}"
    );

    let parsed = valid(&tree, &printed);
    let unchanged = diff(&parsed, &tree, &live, &choices_on());
    assert!(unchanged.is_empty(), "{:?}", unchanged.ops);

    // Leaving out the one printed edge removes it and nothing else.
    let without = printed.replace("    after strip-picker/step-1\n", "");
    let ops = diff(&parse(&without), &tree, &live, &choices_on());
    let deps = dependency_ops(&ops);
    assert_eq!(deps.len(), 1, "{deps:?}");
    assert!(matches!(
        deps[0],
        Op::RemoveDependency { target, .. } if *target == id_of("step-1")
    ));
}

#[test]
fn a_broken_or_outside_depends_on_is_neither_printed_nor_removed() {
    let mut tree = project(|groups| {
        let api = find(groups, &["billing", "api"]);
        depends(api, "gone", UnblockPoint::Merged);
        depends(api, "elsewhere", UnblockPoint::Merged);
    });
    let other = crate::test_support::tree(group(
        "other",
        "other",
        vec![leaf("elsewhere", "elsewhere", Kind::PrShip)],
    ));
    tree.projects.extend(other.projects);
    let live = LiveSet::default();
    let printed = print_with(&tree, &id_of("billing"), &live, true).expect("prints");
    assert!(!printed.contains("    after "), "{printed}");

    let parsed = valid(&tree, &printed);
    let unchanged = diff(&parsed, &tree, &live, &choices_on());
    assert!(unchanged.is_empty(), "{:?}", unchanged.ops);
}

#[test]
fn a_live_tasks_unlisted_depends_on_is_kept() {
    let tree = project(|groups| {
        depends(
            find(groups, &["billing", "api"]),
            "step-1",
            UnblockPoint::Merged,
        );
    });
    let mut live = LiveSet::default();
    live.add_chat(id_of("api"));
    let printed = print_with(&tree, &id_of("billing"), &live, true).expect("prints");
    let without = printed.replace("    after strip-picker/step-1\n", "");
    assert_ne!(without, printed);
    let ops = diff(&parse(&without), &tree, &live, &choices_on());
    assert!(dependency_ops(&ops).is_empty(), "{:?}", ops.ops);
    assert!(
        ops.ops.iter().any(|op| matches!(
            op,
            Op::Kept { id, what, .. }
                if *id == id_of("api") && what == "edge 'api after strip-picker/step-1' not removed"
        )),
        "{:?}",
        ops.ops
    );
}
