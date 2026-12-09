//! The preview of an apply (D7 step 6): the text of `bongos_builder_model::preview` in a read-only
//! buffer titled `Proposal N preview`, opened in the active pane, as `chat: show artifacts` opens
//! its list. The text of the last preview is kept for `proposal: dump preview`.

use bongos_builder_model::offers::{self, Offer};
use editor::{Editor, MultiBuffer};
use gpui::{App, AppContext as _, Context, Global, Window};
use language::{Capability, Point};
use settings::Settings as _;
use workspace::Workspace;

use crate::TaskBuilderSettings;
use crate::actions::show_toast;
use crate::choose::Chosen;
use crate::live::KnownNames;
use crate::view;

/// What runs once the preview is open, on the workspace.
pub(crate) type Opened = Box<dyn FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>)>;

/// The text of the last preview opened in this process.
#[derive(Default)]
struct LastPreview(Option<String>);

impl Global for LastPreview {}

/// The title of the preview of proposal `number`.
pub(crate) fn title(number: u32) -> String {
    format!("Proposal {number} preview")
}

/// The text of the last preview opened, if any.
pub(crate) fn last_preview(cx: &App) -> Option<String> {
    cx.try_global::<LastPreview>()
        .and_then(|last| last.0.clone())
}

/// Opens `text`, the preview of proposal `number`, in a read-only buffer, then calls `then`. When
/// the buffer cannot be made, a toast says so and `then` is not called.
pub(crate) fn open(
    number: u32,
    text: String,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
    then: Opened,
) {
    cx.set_global(LastPreview(Some(text.clone())));
    let project = workspace.project().clone();
    let buffer = project.update(cx, |project, cx| project.create_buffer(None, false, cx));
    cx.spawn_in(window, async move |workspace, cx| {
        let Ok(buffer) = buffer.await else {
            workspace
                .update(cx, |workspace, cx| {
                    show_toast(workspace, "Could not open the preview".to_string(), cx)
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
                let multi_buffer =
                    cx.new(|cx| MultiBuffer::singleton(buffer, cx).with_title(title(number)));
                let editor = cx.new(|cx| {
                    let mut editor =
                        Editor::for_multibuffer(multi_buffer, Some(project), window, cx);
                    editor.set_read_only(true);
                    editor
                });
                workspace.add_item_to_active_pane(Box::new(editor), None, true, window, cx);
                then(workspace, window, cx);
            })
            .ok();
    })
    .detach();
}

/// The edge offers of the last preview: the proposal they are for, the row of the preview each
/// is on, and what its revalidation needs.
#[derive(Clone)]
struct Offered {
    chosen: Chosen,
    rows: Vec<(usize, Offer)>,
    names: KnownNames,
}

impl Global for Offered {}

/// `preview` followed by one line for each of `offers`, after a blank line. Remembers the offers
/// and the row of each, for `builder: accept edge offer`, replacing those of any earlier preview.
pub(crate) fn with_offers(
    preview: String,
    offers: Vec<Offer>,
    chosen: &Chosen,
    names: &KnownNames,
    cx: &mut App,
) -> String {
    if offers.is_empty() {
        cx.set_global(Offered {
            chosen: chosen.clone(),
            rows: Vec::new(),
            names: names.clone(),
        });
        return preview;
    }
    let mut text = preview;
    text.push('\n');
    let first_row = text.matches('\n').count();
    let mut rows = Vec::new();
    for (row, offer) in (first_row..).zip(offers) {
        text.push_str(&offer.preview_line());
        text.push('\n');
        rows.push((row, offer));
    }
    cx.set_global(Offered {
        chosen: chosen.clone(),
        rows,
        names: names.clone(),
    });
    text
}

/// The message of the toast the accept of an offer ends with.
pub(crate) fn accepted_message(line: &str, errors: usize) -> String {
    if errors == 0 {
        format!("Added {line} to the proposal; it validates clean")
    } else {
        format!("Added {line} to the proposal; it now has {errors} error(s)")
    }
}

/// `builder: accept edge offer`: the offer on the cursor's row of the preview adds its `after`
/// line under the task in the proposal's buffer, and the proposal is validated again. Nothing is
/// saved or applied.
pub(crate) fn accept_edge_offer(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(editor) = workspace.active_item_as::<Editor>(cx) else {
        show_toast(
            workspace,
            "Put the cursor on an offer in the preview".to_string(),
            cx,
        );
        return;
    };
    let row = editor.update(cx, |editor, cx| {
        let snapshot = editor.display_snapshot(cx);
        editor.selections.newest::<Point>(&snapshot).head().row as usize
    });
    let Some(offered) = cx.try_global::<Offered>().cloned() else {
        show_toast(
            workspace,
            "There is no edge offer in the preview".to_string(),
            cx,
        );
        return;
    };
    let Some((_, offer)) = offered.rows.iter().find(|(offer_row, _)| *offer_row == row) else {
        show_toast(
            workspace,
            "The cursor is not on an edge offer".to_string(),
            cx,
        );
        return;
    };
    let offer = offer.clone();
    let project = workspace.project().clone();
    let open = project.update(cx, |project, cx| {
        project.open_local_buffer(&offered.chosen.path, cx)
    });
    cx.spawn_in(window, async move |workspace, cx| {
        let buffer = open.await;
        workspace
            .update_in(cx, |workspace, _, cx| {
                let Ok(buffer) = buffer else {
                    show_toast(workspace, "Could not open the proposal".to_string(), cx);
                    return;
                };
                let text = buffer.read(cx).text();
                let Some((offset, added)) = offers::insertion(&text, &offer) else {
                    show_toast(
                        workspace,
                        "The proposal changed since the preview; apply again to see the offer"
                            .to_string(),
                        cx,
                    );
                    return;
                };
                buffer.update(cx, |buffer, cx| {
                    buffer.edit([(offset..offset, added)], None, cx)
                });
                if let Some(Offered { rows, .. }) = cx.try_global::<Offered>().cloned() {
                    let rows = rows
                        .into_iter()
                        .filter(|(_, other)| *other != offer)
                        .collect();
                    cx.set_global(Offered {
                        rows,
                        ..offered.clone()
                    });
                }
                let Some(tree) = bongos_work::ready(workspace, cx) else {
                    return;
                };
                let text = buffer.read(cx).text();
                let live = crate::live::collect(&tree, cx);
                let analysis = view::analyze(
                    &text,
                    offered.chosen.number,
                    &offered.chosen.task_id,
                    &tree,
                    &live,
                    TaskBuilderSettings::get_global(cx).todo_warning,
                    TaskBuilderSettings::get_global(cx).chat_text_proposals,
                    offered.names.clone(),
                );
                let errors = analysis
                    .problems
                    .iter()
                    .filter(|problem| problem.severity == bongos_builder_model::Severity::Error)
                    .count();
                show_toast(workspace, accepted_message(&offer.edge_line(), errors), cx);
            })
            .ok();
    })
    .detach();
}
