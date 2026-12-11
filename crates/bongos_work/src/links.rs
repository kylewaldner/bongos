//! The handlers of the edge and result commands: `task: add edge`, `remove edge`, `show blockers`,
//! `set unblock point`, `set merge ship`, `retarget`, `set result` and `clear result`. They chain
//! pickers and prompts like the commands in `commands`, and a refusal reaches a toast.

use bongos_work_model::commands::{self as model, Retarget};
use bongos_work_model::deps::DepGraph;
use bongos_work_model::derive::{self, Shape};
use bongos_work_model::graph::state_label;
use bongos_work_model::rules::{EdgeKind, Place};
use bongos_work_model::store::{Task, WorkTree};
use bongos_work_model::{EdgeScope, Extra, ResultKind, ResultState, TaskResult, UnblockPoint};
use editor::{Editor, MultiBuffer};
use gpui::{AppContext as _, Context, Window};
use language::Capability;
use settings::Settings as _;
use workspace::Workspace;

use crate::WorkSettings;
use crate::actions::task;
use crate::blockers::{BLOCKERS_TITLE, BlockerSources, blockers_text_with};
use crate::commands::{ready, show_toast, submit, with_task};
use crate::modals::{self, Then};

pub fn register(workspace: &mut Workspace) {
    workspace
        .register_action(|w, _: &task::AddEdge, window, cx| add_edge(w, window, cx))
        .register_action(|w, _: &task::RemoveEdge, window, cx| remove_edge(w, window, cx))
        .register_action(|w, _: &task::ShowBlockers, window, cx| show_blockers(w, window, cx))
        .register_action(|w, _: &task::SetUnblockPoint, window, cx| {
            set_unblock_point(w, window, cx)
        })
        .register_action(|w, _: &task::SetMergeShip, window, cx| set_merge_ship(w, window, cx))
        .register_action(|w, _: &task::Retarget, window, cx| retarget(w, window, cx))
        .register_action(|w, _: &task::SetResult, window, cx| set_result(w, window, cx))
        .register_action(|w, _: &task::ClearResult, window, cx| clear_result(w, window, cx));
}

const UNBLOCK_POINTS: [UnblockPoint; 3] = [
    UnblockPoint::Review,
    UnblockPoint::Implemented,
    UnblockPoint::Merged,
];

/// The siblings of the task `id`: the tasks sharing its parent, not itself.
fn siblings_of<'a>(tree: &'a WorkTree, id: &str) -> Vec<&'a Task> {
    Place::locate(tree, id)
        .map(|place| {
            place
                .siblings
                .iter()
                .filter(|task| task.dir != place.task.dir)
                .collect()
        })
        .unwrap_or_default()
}

/// Whether the task has an edge of any form: `after`, `stacked on` or `depends_on`. Readers honor
/// an existing `depends_on` whatever `work.cross_task_edges` says.
fn has_edge(task: &Task, _: &WorkTree) -> bool {
    task.file.as_ref().is_some_and(|file| {
        !file.after.is_empty() || file.stacked_on.is_some() || !file.depends_on().is_empty()
    })
}

fn state_text(task: &Task, tree: &WorkTree) -> &'static str {
    state_label(derive::state(task, tree))
}

/// The tasks the edge picker offers for the task `id`, as `(id, label)`. With `cross` off: its
/// siblings. With it on: every task of its project except itself, its ancestors and its
/// descendants, by display path, leaves first and then groups.
pub(crate) fn edge_targets(tree: &WorkTree, id: &str, cross: bool) -> Vec<(String, String)> {
    if !cross {
        return siblings_of(tree, id)
            .into_iter()
            .filter_map(|sibling| {
                let label = format!(
                    "{} ({})  [{}]",
                    sibling.named_goal(),
                    sibling.slug,
                    state_text(sibling, tree)
                );
                Some((sibling.id()?.to_string(), label))
            })
            .collect();
    }
    let Ok(place) = Place::locate(tree, id) else {
        return Vec::new();
    };
    let Some(project) = place.project else {
        return Vec::new();
    };
    let graph = DepGraph::from_project(&project.task);
    let (mut leaves, mut groups) = (Vec::new(), Vec::new());
    for task in project.task.walk() {
        let Some(task_id) = task.id() else {
            continue;
        };
        let nested = task.dir.starts_with(&place.task.dir) || place.task.dir.starts_with(&task.dir);
        if nested {
            continue;
        }
        let label = format!(
            "{}  [{}]",
            graph.display_path(task_id),
            state_text(task, tree)
        );
        let entry = (task_id.to_string(), label);
        if derive::shape(task, tree) == Shape::Leaf {
            leaves.push(entry);
        } else {
            groups.push(entry);
        }
    }
    leaves.extend(groups);
    leaves
}

fn has_targets(cross: bool) -> impl Fn(&Task, &WorkTree) -> bool {
    move |task, tree| {
        task.file.is_some()
            && task
                .id()
                .is_some_and(|id| !edge_targets(tree, id, cross).is_empty())
    }
}

fn cross_edges_on(cx: &gpui::App) -> bool {
    WorkSettings::get_global(cx).cross_task_edges
}

/// One edge of a task as `remove edge` and `set unblock point` list it: the target the model
/// command takes (a sibling's slug, or the id of a `depends_on` target) and the scope to pass.
pub(crate) struct EdgeChoice {
    pub target: String,
    pub scope: EdgeScope,
    pub label: String,
}

/// The edges of the task `id`: its sibling edges, then its `depends_on` entries by display path.
pub(crate) fn edge_choices(tree: &WorkTree, id: &str) -> Vec<EdgeChoice> {
    let mut choices = Vec::new();
    let Some(task) = tree.task_by_id(id) else {
        return choices;
    };
    if let Some(file) = &task.file {
        for edge in &file.after {
            choices.push(EdgeChoice {
                target: edge.task.clone(),
                scope: EdgeScope::Siblings,
                label: format!(
                    "after {} ({})",
                    edge.task,
                    model::unblock_name(edge.unblock)
                ),
            });
        }
        if let Some(edge) = &file.stacked_on {
            choices.push(EdgeChoice {
                target: edge.task.clone(),
                scope: EdgeScope::Siblings,
                label: format!(
                    "stacked on {} ({})",
                    edge.task,
                    model::unblock_name(edge.unblock)
                ),
            });
        }
    }
    for link in derive::cross_links(task, tree) {
        choices.push(EdgeChoice {
            label: format!(
                "needs {} ({})",
                link.path,
                model::unblock_name(link.unblock)
            ),
            target: link.id,
            scope: EdgeScope::Project,
        });
    }
    choices
}

fn is_leaf(task: &Task, tree: &WorkTree) -> bool {
    task.file.is_some() && derive::shape(task, tree) == Shape::Leaf
}

/// Asks which task the edge from the task `id` may name, then calls `then` with its id and whether
/// it is a sibling. Siblings only, unless `work.cross_task_edges` is on.
fn with_target(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
    id: &str,
    placeholder: &'static str,
    cross: bool,
    then: Then<(String, bool)>,
) {
    let Some(tree) = ready(workspace, cx) else {
        return;
    };
    let (ids, labels): (Vec<String>, Vec<String>) =
        edge_targets(&tree, id, cross).into_iter().unzip();
    if ids.is_empty() {
        let none = if cross {
            "That task has no one to depend on"
        } else {
            "That task has no siblings"
        };
        show_toast(workspace, none.to_string(), cx);
        return;
    }
    let siblings: Vec<bool> = ids
        .iter()
        .map(|target| {
            siblings_of(&tree, id)
                .iter()
                .any(|s| s.id() == Some(target))
        })
        .collect();
    modals::pick(
        workspace,
        placeholder,
        labels,
        0,
        Box::new(move |index, workspace, window, cx| {
            then((ids[index].clone(), siblings[index]), workspace, window, cx)
        }),
        window,
        cx,
    );
}

/// Asks which edge of the task `id`, then calls `then` with the target the model command takes and
/// its scope.
fn with_edge(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
    id: &str,
    placeholder: &'static str,
    then: Then<(String, EdgeScope)>,
) {
    let Some(tree) = ready(workspace, cx) else {
        return;
    };
    let choices = edge_choices(&tree, id);
    if choices.is_empty() {
        show_toast(workspace, "That task has no edges".to_string(), cx);
        return;
    }
    let labels = choices.iter().map(|choice| choice.label.clone()).collect();
    let targets: Vec<(String, EdgeScope)> = choices
        .into_iter()
        .map(|choice| (choice.target, choice.scope))
        .collect();
    modals::pick(
        workspace,
        placeholder,
        labels,
        0,
        Box::new(move |index, workspace, window, cx| {
            then(targets[index].clone(), workspace, window, cx)
        }),
        window,
        cx,
    );
}

/// Asks for the unblock point, starting on `default`, then calls `then`.
fn with_unblock_point(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
    default: Option<UnblockPoint>,
    then: Then<UnblockPoint>,
) {
    let labels = UNBLOCK_POINTS
        .iter()
        .map(|point| {
            if Some(*point) == default {
                format!("{} (default)", model::unblock_name(*point))
            } else {
                model::unblock_name(*point).to_string()
            }
        })
        .collect();
    let selected = UNBLOCK_POINTS
        .iter()
        .position(|point| Some(*point) == default)
        .unwrap_or(0);
    modals::pick(
        workspace,
        "Unblocks when the other task reaches",
        labels,
        selected,
        Box::new(move |index, workspace, window, cx| {
            then(UNBLOCK_POINTS[index], workspace, window, cx)
        }),
        window,
        cx,
    );
}

fn add_edge(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let cross = cross_edges_on(cx);
    let scope = if cross {
        EdgeScope::Project
    } else {
        EdgeScope::Siblings
    };
    with_task(
        workspace,
        window,
        cx,
        "Add an edge to which task?",
        if cross {
            "No task has another task to depend on"
        } else {
            "No task has a sibling to depend on"
        },
        has_targets(cross),
        Box::new(move |id, workspace, window, cx| {
            let task = id.clone();
            with_target(
                workspace,
                window,
                cx,
                &task,
                "Depend on which task?",
                cross,
                Box::new(move |(target, sibling), workspace, window, cx| {
                    // Only a sibling can be stacked on; any other task is an `after` edge.
                    if sibling {
                        modals::pick(
                            workspace,
                            "Kind of edge",
                            vec!["after".to_string(), "stacked on".to_string()],
                            0,
                            Box::new(move |choice, workspace, window, cx| {
                                let kind = [EdgeKind::After, EdgeKind::StackedOn][choice];
                                finish_add_edge(workspace, window, cx, id, target, kind, scope)
                            }),
                            window,
                            cx,
                        )
                    } else {
                        finish_add_edge(workspace, window, cx, id, target, EdgeKind::After, scope)
                    }
                }),
            )
        }),
    );
}

fn finish_add_edge(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
    id: String,
    target: String,
    kind: EdgeKind,
    scope: EdgeScope,
) {
    with_unblock_point(
        workspace,
        window,
        cx,
        Some(model::default_unblock(kind)),
        Box::new(move |point, workspace, window, cx| {
            submit(workspace, window, cx, move |tree, ctx| {
                model::add_edge(tree, ctx, &id, &target, kind, Some(point), scope)
            })
        }),
    )
}

fn remove_edge(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    with_task(
        workspace,
        window,
        cx,
        "Remove an edge of which task?",
        "No task has an edge",
        has_edge,
        Box::new(|id, workspace, window, cx| {
            let task = id.clone();
            with_edge(
                workspace,
                window,
                cx,
                &task,
                "Remove which edge?",
                Box::new(move |(target, scope), workspace, window, cx| {
                    submit(workspace, window, cx, move |tree, ctx| {
                        model::remove_edge(tree, ctx, &id, &target, scope)
                    })
                }),
            )
        }),
    );
}

/// What holds the task `id` back, as one sentence.
pub fn blockers_message(tree: &WorkTree, id: &str) -> String {
    let Some(task) = tree.task_by_id(id) else {
        return format!("no task has the id {id}");
    };
    let blockers = derive::blocking_targets(task, tree);
    if blockers.is_empty() {
        return format!("{} is not blocked by any edge", task.slug);
    }
    let names: Vec<String> = blockers
        .iter()
        .map(|blocker| {
            format!(
                "{} ({})",
                blocker.slug,
                state_label(derive::state(blocker, tree))
            )
        })
        .collect();
    format!("{} is blocked by {}", task.slug, names.join(", "))
}

fn show_blockers(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    with_task(
        workspace,
        window,
        cx,
        "Show what blocks which task?",
        "There is no task to show",
        |task, _| task.file.is_some(),
        Box::new(|id, workspace, window, cx| {
            let Some(tree) = ready(workspace, cx) else {
                return;
            };
            let sources = cx
                .try_global::<BlockerSources>()
                .cloned()
                .unwrap_or_default();
            let text = {
                let app: &gpui::App = cx;
                blockers_text_with(
                    &tree,
                    &id,
                    &|project, task, top| sources.standing(project, task, top, app),
                    &|project, task| crate::wait_arrival::task_arrival(project, task, app),
                )
            };
            open_blockers_buffer(text, workspace, window, cx);
        }),
    );
}

/// Opens `text` in a new read-only buffer, in memory only.
fn open_blockers_buffer(
    text: String,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let project = workspace.project().clone();
    let buffer = project.update(cx, |project, cx| project.create_buffer(None, false, cx));
    cx.spawn_in(window, async move |workspace, cx| {
        let Ok(buffer) = buffer.await else {
            workspace
                .update(cx, |workspace, cx| {
                    show_toast(workspace, "Could not open the blockers".to_string(), cx)
                })
                .ok();
            return;
        };
        buffer.update(cx, |buffer, cx| {
            buffer.set_text(text, cx);
            buffer.set_capability(Capability::ReadOnly, cx);
        });
        workspace
            .update_in(cx, |workspace, window, cx| {
                let multi_buffer = cx
                    .new(|cx| MultiBuffer::singleton(buffer, cx).with_title(BLOCKERS_TITLE.into()));
                let editor = cx.new(|cx| {
                    let mut editor =
                        Editor::for_multibuffer(multi_buffer, Some(project), window, cx);
                    editor.set_read_only(true);
                    editor
                });
                workspace.add_item_to_active_pane(Box::new(editor), None, true, window, cx);
            })
            .ok();
    })
    .detach();
}

fn set_unblock_point(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    with_task(
        workspace,
        window,
        cx,
        "Set the unblock point of an edge of which task?",
        "No task has an edge",
        has_edge,
        Box::new(|id, workspace, window, cx| {
            let task = id.clone();
            with_edge(
                workspace,
                window,
                cx,
                &task,
                "Set the unblock point of which edge?",
                Box::new(move |(target, scope), workspace, window, cx| {
                    with_unblock_point(
                        workspace,
                        window,
                        cx,
                        None,
                        Box::new(move |point, workspace, window, cx| {
                            submit(workspace, window, cx, move |tree, ctx| {
                                model::set_unblock_point(tree, ctx, &id, &target, point, scope)
                            })
                        }),
                    )
                }),
            )
        }),
    );
}

fn set_merge_ship(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    const VALUES: [Option<bool>; 3] = [Some(true), Some(false), None];
    with_task(
        workspace,
        window,
        cx,
        "Set merge ship of which task?",
        "There is no leaf task",
        is_leaf,
        Box::new(|id, workspace, window, cx| {
            modals::pick(
                workspace,
                "Does a merged PR complete the ships todo?",
                vec![
                    "on".to_string(),
                    "off".to_string(),
                    "repository default".to_string(),
                ],
                0,
                Box::new(move |choice, workspace, window, cx| {
                    let value = VALUES[choice];
                    submit(workspace, window, cx, move |tree, ctx| {
                        model::set_merge_ship(tree, ctx, &id, value)
                    })
                }),
                window,
                cx,
            )
        }),
    );
}

/// Where a retargeted task points, as the picker lists it.
#[derive(Clone)]
enum Target {
    StackedOn(String),
    After(String),
    Main,
}

fn retarget(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    with_task(
        workspace,
        window,
        cx,
        "Retarget which stacked task?",
        "No task is stacked on another",
        |task, _| {
            task.file
                .as_ref()
                .is_some_and(|file| file.stacked_on.is_some())
        },
        Box::new(|id, workspace, window, cx| {
            let Some(tree) = ready(workspace, cx) else {
                return;
            };
            let mut targets = Vec::new();
            let mut labels = Vec::new();
            for sibling in siblings_of(&tree, &id) {
                let Some(sibling_id) = sibling.id() else {
                    continue;
                };
                for (target, verb) in [
                    (Target::StackedOn(sibling_id.to_string()), "stacked on"),
                    (Target::After(sibling_id.to_string()), "after"),
                ] {
                    targets.push(target);
                    labels.push(format!("{verb} {}", sibling.slug));
                }
            }
            targets.push(Target::Main);
            labels.push("main (no edge)".to_string());
            modals::pick(
                workspace,
                "Point it at",
                labels,
                0,
                Box::new(move |choice, workspace, window, cx| {
                    let to = match targets[choice].clone() {
                        Target::StackedOn(target) => Retarget::StackedOn(target),
                        Target::After(target) => Retarget::After(target),
                        Target::Main => Retarget::Main,
                    };
                    submit(workspace, window, cx, move |tree, ctx| {
                        model::retarget(tree, ctx, &id, to.clone())
                    })
                }),
                window,
                cx,
            )
        }),
    );
}

const RESULT_KINDS: [(ResultKind, &str); 6] = [
    (ResultKind::Pr, "pr"),
    (ResultKind::Prs, "prs"),
    (ResultKind::Document, "document"),
    (ResultKind::Link, "link"),
    (ResultKind::Findings, "findings"),
    (ResultKind::Branch, "branch"),
];

const RESULT_STATES: [(Option<ResultState>, &str); 5] = [
    (None, "no state"),
    (Some(ResultState::Open), "open"),
    (Some(ResultState::Approved), "approved"),
    (Some(ResultState::Merged), "merged"),
    (Some(ResultState::Closed), "closed"),
];

fn set_result(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    with_task(
        workspace,
        window,
        cx,
        "Set the result of which task?",
        "There is no leaf task",
        is_leaf,
        Box::new(|id, workspace, window, cx| {
            modals::pick(
                workspace,
                "Kind of result",
                RESULT_KINDS
                    .iter()
                    .map(|(_, name)| name.to_string())
                    .collect(),
                0,
                Box::new(move |choice, workspace, window, cx| {
                    let kind = RESULT_KINDS[choice].0;
                    modals::ask(
                        workspace,
                        "URL or path of the result; for prs, several separated by spaces; may be empty",
                        "",
                        true,
                        Box::new(move |url, workspace, window, cx| {
                            modals::pick(
                                workspace,
                                "State of the result",
                                RESULT_STATES
                                    .iter()
                                    .map(|(_, name)| name.to_string())
                                    .collect(),
                                0,
                                Box::new(move |choice, workspace, window, cx| {
                                    let state = RESULT_STATES[choice].0;
                                    let result = build_result(kind, &url, state);
                                    submit(workspace, window, cx, move |tree, ctx| {
                                        model::set_result(tree, ctx, &id, result.clone())
                                    })
                                }),
                                window,
                                cx,
                            )
                        }),
                        window,
                        cx,
                    )
                }),
                window,
                cx,
            )
        }),
    );
}

fn build_result(kind: ResultKind, url: &str, state: Option<ResultState>) -> TaskResult {
    let (url, urls) = if kind == ResultKind::Prs {
        (None, url.split_whitespace().map(str::to_string).collect())
    } else {
        ((!url.is_empty()).then(|| url.to_string()), Vec::new())
    };
    TaskResult {
        kind,
        url,
        state,
        urls,
        extra: Extra::new(),
    }
}

fn clear_result(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    with_task(
        workspace,
        window,
        cx,
        "Clear the result of which task?",
        "No task has a result",
        |task, _| task.file.as_ref().is_some_and(|file| file.result.is_some()),
        Box::new(|id, workspace, window, cx| {
            submit(workspace, window, cx, move |tree, ctx| {
                model::clear_result(tree, ctx, &id)
            })
        }),
    );
}
