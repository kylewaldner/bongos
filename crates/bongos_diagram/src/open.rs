//! The commands that find diagrams: `diagram: open` picks one of the diagrams of the task in focus
//! (the one of the diagram open now, else the focused task) and opens it in a tab, `diagram: list`
//! picks among the diagrams of every task, `diagram: reveal files` shows the diagram's file in
//! the system's file manager, and the debug command `diagram: dump state` writes down where the
//! view is. A pick lists each diagram by its title, kind, box count and when it was modified, and
//! when it was published for one with a publish record.

use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bongos_review::thread_blocks::parse_rfc3339;
use bongos_work::WorkStore;
use gpui::{App, Context, Window};
use serde_json::{Value, json};
use settings::Settings as _;
use workspace::Workspace;

use crate::DiagramSettings;
use crate::actions::{NO_DIAGRAM_MESSAGE, show_toast};
use crate::publish::flow::applicable_url;
use crate::store::disk::{self, DiagramSummary};
use crate::store::{ActiveDiagram, DiagramStore};
use crate::view::{DiagramView, ViewRow};

/// The toast when there is no task to look for diagrams in.
pub const NO_TASK_MESSAGE: &str = "No task is focused";

/// The toast when the tasks have no diagrams.
pub const NO_DIAGRAMS_MESSAGE: &str = "No diagrams yet";

/// A diagram of a task, as a pick lists it.
#[derive(Clone, Debug, PartialEq)]
pub struct Listed {
    pub task_id: String,
    pub task_dir: PathBuf,
    pub summary: DiagramSummary,
}

/// `time` as `YYYY-MM-DD HH:MM` in UTC; `unknown` when there is none.
pub fn format_modified(time: Option<SystemTime>) -> String {
    let Some(time) = time else {
        return "unknown".to_string();
    };
    let seconds = match time.duration_since(UNIX_EPOCH) {
        Ok(after) => after.as_secs() as i64,
        Err(before) => -(before.duration().as_secs() as i64),
    };
    let days = seconds.div_euclid(86_400);
    let in_day = seconds.rem_euclid(86_400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}",
        in_day / 3_600,
        in_day % 3_600 / 60
    )
}

/// When the diagram of `listed` was published, for a record that applies to it there (the record
/// publish would update); `None` for no record or another task's.
fn published_at(listed: &Listed) -> Option<Option<SystemTime>> {
    let published = listed.summary.published.as_ref()?;
    applicable_url(published, &listed.task_id, &listed.summary.slug)?;
    let at = published.at.as_deref().and_then(parse_rfc3339);
    Some(
        at.and_then(|seconds| Some(UNIX_EPOCH + Duration::from_secs(u64::try_from(seconds).ok()?))),
    )
}

/// The line of the diagram in a pick: title, kind, box count, modified, and when it was published
/// for a diagram with a record.
pub fn label(listed: &Listed) -> String {
    let summary = &listed.summary;
    let kind = summary
        .kind
        .as_ref()
        .map_or("diagram", |kind| kind.as_str());
    let boxes = if summary.boxes == 1 { "box" } else { "boxes" };
    let mut label = format!(
        "{}  [{kind}]  {} {boxes}  {}",
        summary.title,
        summary.boxes,
        format_modified(summary.modified)
    );
    if let Some(at) = published_at(listed) {
        label.push_str(&format!("  published {}", format_modified(at)));
    }
    if let Some(error) = &summary.error {
        label.push_str(&format!("  (unreadable: {error})"));
    }
    label
}

/// The diagrams of the tasks in `tasks` (id and directory) the store has listed, task by task.
pub fn listed(tasks: &[(String, PathBuf)], store: &DiagramStore) -> Vec<Listed> {
    tasks
        .iter()
        .flat_map(|(task_id, task_dir)| {
            store.diagrams(task_dir).iter().map(|summary| Listed {
                task_id: task_id.clone(),
                task_dir: task_dir.clone(),
                summary: summary.clone(),
            })
        })
        .collect()
}

/// The task the commands act on: the one of the diagram open now, else the focused task.
pub(crate) fn current_task(cx: &App) -> Option<(String, PathBuf)> {
    if let Some(active) =
        DiagramStore::global(cx).and_then(|store| store.read(cx).active().cloned())
    {
        return Some((active.task_id, active.task_dir));
    }
    let work = WorkStore::global(cx)?;
    let tree = work.read(cx).snapshot()?;
    let id = bongos_work::focused(&tree, cx)?;
    let dir = tree.task_by_id(&id)?.dir.clone();
    Some((id, dir))
}

/// Every task of the work store with an id: its id and directory.
fn every_task(cx: &App) -> Vec<(String, PathBuf)> {
    let Some(tree) = WorkStore::global(cx).and_then(|work| work.read(cx).snapshot()) else {
        return Vec::new();
    };
    tree.tasks()
        .into_iter()
        .filter_map(|task| Some((task.id()?.to_string(), task.dir.clone())))
        .collect()
}

/// `diagram: open` (`all` false) and `diagram: list` (`all` true): lists the diagrams, picks one
/// and opens it in a tab.
pub fn choose(
    workspace: &mut Workspace,
    all: bool,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let tasks = if all {
        every_task(cx)
    } else {
        current_task(cx).into_iter().collect()
    };
    if tasks.is_empty() {
        show_toast(workspace, NO_TASK_MESSAGE.to_string(), cx);
        return;
    }
    let fs = workspace.project().read(cx).fs().clone();
    let store = DiagramStore::install(fs, cx);
    let reads: Vec<_> = store.update(cx, |store, cx| {
        tasks
            .iter()
            .map(|(_, task_dir)| {
                store.open_task(task_dir, cx);
                store.reload(task_dir, cx)
            })
            .collect()
    });
    cx.spawn_in(window, async move |workspace, cx| {
        for read in reads {
            read.await;
        }
        workspace
            .update_in(cx, |workspace, window, cx| {
                let found = listed(&tasks, store.read(cx));
                if found.is_empty() {
                    show_toast(workspace, NO_DIAGRAMS_MESSAGE.to_string(), cx);
                    return;
                }
                let labels = found.iter().map(label).collect();
                bongos_work::pick(
                    workspace,
                    "Diagram",
                    labels,
                    0,
                    Box::new(move |index, workspace, window, cx| {
                        if let Some(chosen) = found.get(index) {
                            open_tab(workspace, chosen, window, cx);
                        }
                    }),
                    window,
                    cx,
                );
            })
            .ok();
    })
    .detach();
}

/// Shows `chosen` in a tab: the one already open, else a new one in the active pane.
pub fn open_tab(
    workspace: &mut Workspace,
    chosen: &Listed,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let row = ViewRow::new(chosen.task_id.clone(), chosen.summary.slug.clone());
    let open = workspace
        .items_of_type::<DiagramView>(cx)
        .find(|view| view.read(cx).row() == row);
    if let Some(view) = open {
        workspace.activate_item(&view, true, true, window, cx);
        return;
    }
    let fs = workspace.project().read(cx).fs().clone();
    let project = workspace.project().downgrade();
    let store = DiagramStore::install(fs, cx);
    match DiagramView::from_row(&row, Some(chosen.task_dir.clone()), store, project, cx) {
        Ok(view) => workspace.add_item_to_active_pane(Box::new(view), None, true, window, cx),
        Err(error) => show_toast(workspace, error.to_string(), cx),
    }
}

/// `diagram: reveal files`: shows the file of the diagram open now, else the diagrams folder of
/// the focused task, in the system's file manager.
pub fn reveal_files(workspace: &mut Workspace, cx: &mut Context<Workspace>) {
    let Some((_, task_dir)) = current_task(cx) else {
        show_toast(workspace, NO_TASK_MESSAGE.to_string(), cx);
        return;
    };
    let file = DiagramStore::global(cx)
        .and_then(|store| store.read(cx).active().cloned())
        .map(|active| disk::canvas_path(&active.task_dir, &active.slug))
        .filter(|path| path.is_file());
    let path = file.unwrap_or_else(|| disk::diagrams_dir(&task_dir));
    if path.exists() {
        cx.reveal_path(&path);
    } else {
        show_toast(workspace, NO_DIAGRAMS_MESSAGE.to_string(), cx);
    }
}

/// Where the view is, as `diagram: dump state` writes it down.
pub fn state_json(view: Option<&DiagramView>, active: Option<&ActiveDiagram>) -> Value {
    json!({
        "active": active.map(|active| json!({
            "task": active.task_id,
            "slug": active.slug,
        })),
        "view": view.map(DiagramView::dump_json),
    })
}

/// Focus mode of the workspace as JSON: the box, the file and rows of the code pane, the note pane;
/// `null` outside focus mode.
fn focus_json(cx: &mut Context<Workspace>) -> Value {
    let Some(info) = crate::focus::info(&cx.entity(), cx) else {
        return Value::Null;
    };
    let code_path = info
        .code_editor
        .as_ref()
        .and_then(|editor| editor.update(cx, |editor, cx| editor.target_file_abs_path(cx)))
        .map(|path| path.to_string_lossy().into_owned());
    let code_rows: Vec<(u32, u32)> = info
        .code_editor
        .as_ref()
        .map(|editor| crate::focus::highlighted_rows(editor, cx))
        .unwrap_or_default();
    let note_text = info
        .note_editor
        .as_ref()
        .map(|(editor, _)| editor.read(cx).text(cx));
    json!({
        "box": info.box_id,
        "strip_shown": info.strip_shown,
        "code_pane": info.code_pane.is_some(),
        "note_pane": info.note_pane.is_some(),
        "code_path": code_path,
        "code_rows": code_rows.iter().map(|(first, last)| json!([first + 1, last + 1])).collect::<Vec<_>>(),
        "banner": info.banner.as_ref().map(|banner| banner.read(cx).reason().to_string()),
        "note_path": info.note_editor.as_ref().map(|(_, key)| key.clone()),
        "note_text": note_text,
        "note_placeholder": info.note_placeholder.is_some(),
    })
}

/// `diagram: dump state`: the state of the diagram tab in view as JSON, in a toast and the log.
pub fn dump_state(workspace: &mut Workspace, window: &Window, cx: &mut Context<Workspace>) {
    let active = DiagramStore::global(cx).and_then(|store| store.read(cx).active().cloned());
    // In focus mode the active tab is the code, so look for the diagram of the active row.
    let view = workspace.active_item_as::<DiagramView>(cx).or_else(|| {
        let slug = active.as_ref()?.slug.clone();
        workspace
            .items_of_type::<DiagramView>(cx)
            .find(|view| view.read(cx).row().slug == slug)
    });
    if view.is_none() && active.is_none() {
        show_toast(workspace, NO_DIAGRAM_MESSAGE.to_string(), cx);
        return;
    }
    let mut dump = state_json(view.as_ref().map(|view| view.read(cx)), active.as_ref());
    dump["focus"] = focus_json(cx);
    dump["freeform_setting"] = json!(DiagramSettings::get_global(cx).freeform);
    if let Some(view) = view.as_ref().map(|view| view.read(cx)) {
        // What a freeform tab keeps beyond the scene: the tool, the palette and the whole selection.
        dump["tool"] = json!(crate::freeform::tools::active(view).label());
        dump["palette"] = json!(crate::freeform::palette::visible(view, cx));
        dump["selection"] = json!({
            "nodes": crate::freeform::select::node_ids(view),
            "edges": crate::freeform::select::edge_ids(view),
        });
    }
    // Where the keys go: whether the diagram tab has the keyboard and the key contexts of what has.
    dump["keyboard"] = json!({
        "canvas": view
            .as_ref()
            .is_some_and(|view| view.read(cx).has_keyboard(window, cx)),
        "contexts": window
            .context_stack()
            .iter()
            .map(|context| format!("{context:?}"))
            .collect::<Vec<_>>(),
    });
    if let Err(error) = crate::view::write_dump_file(&dump, cx) {
        log::warn!("could not write the diagram state: {error}");
    }
    let mut short = dump.clone();
    if let Some(view) = short.get_mut("view").and_then(Value::as_object_mut) {
        view.remove("box_list");
    }
    let text = serde_json::to_string_pretty(&short).unwrap_or_default();
    log::info!("diagram state: {text}");
    show_toast(workspace, text, cx);
}

/// Registers this part of diagrams.
pub fn register(_cx: &mut App) {}

#[cfg(test)]
#[path = "open_tests.rs"]
mod tests;
