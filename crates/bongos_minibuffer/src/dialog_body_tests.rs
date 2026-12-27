//! Tests of a session drawn in the centered dialog (`minibuffer.style` is `modal`): the dialog
//! body shows what the strip shows for the same session and input, caps and scrolls the list,
//! lays out the input row, and answers the keys and clicks of the minibuffer.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use db::kvp::KeyValueStore;
use gpui::{
    BorrowAppContext as _, Bounds, Entity, Focusable as _, KeyBinding, Modifiers, MouseButton,
    MouseDownEvent, MouseUpEvent, Pixels, SharedString, TestAppContext, VisualTestContext,
    WindowHandle, px,
};
use gpui::{IntoElement as _, ParentElement as _, Styled as _};
use picker::PickerDelegate as _;
use project::Project;
use settings::{MinibufferStyleContent, SettingsStore};
use ui::IconName;
use workspace::{AppState, MinibufferHost, MinibufferStyle, MultiWorkspace, Workspace};
use zed_actions::minibuffer;

use crate::{Candidate, HistoryStore, Outcome, Session, SessionHandle, SessionView, Source, open};

const HOST: &str = "test_host";

#[derive(Default)]
struct Log {
    confirmed: Vec<String>,
    actions: Vec<String>,
}

type Shared = Rc<RefCell<Log>>;

fn text_of(value: &Arc<dyn std::any::Any + Send + Sync>) -> String {
    value.downcast_ref::<String>().cloned().unwrap_or_default()
}

/// A session over `items` that logs what it answers into `log`.
fn session(log: &Shared, items: &[&str]) -> Session {
    let confirmed = log.clone();
    Session::completing_read(HOST, "Pick: ")
        .source(Source::Fixed(
            items.iter().map(|item| Candidate::text(*item)).collect(),
        ))
        .on_confirm(move |outcome, _, _| {
            confirmed.borrow_mut().confirmed.push(match outcome {
                Outcome::Candidate(value) => text_of(&value),
                Outcome::Input(input) => format!("input:{input}"),
            })
        })
}

/// A window with `HOST` routed, the keys of the minibuffer bound as the default keymap binds
/// them, and the given style.
async fn window(
    cx: &mut TestAppContext,
    style: MinibufferStyleContent,
) -> (Entity<Workspace>, VisualTestContext) {
    let app_state: Arc<AppState> = cx.update(|cx| {
        let app_state = AppState::test(cx);
        command_palette_hooks::init(cx);
        editor::init(cx);
        crate::init(cx);
        app_state
    });
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                let minibuffer = content.minibuffer.get_or_insert_default();
                minibuffer.enabled_for = Some(vec![HOST.to_string()]);
                minibuffer.max_rows = Some(5);
                minibuffer.style = Some(style);
            });
        });
    });
    cx.update(|cx| {
        let editor = Some("Minibuffer > Editor");
        let picker = Some("Minibuffer > Picker > Editor");
        cx.bind_keys([
            KeyBinding::new("enter", minibuffer::Confirm, editor),
            KeyBinding::new("ctrl-j", minibuffer::ConfirmInput, editor),
            KeyBinding::new("ctrl-n", minibuffer::SelectNext, editor),
            KeyBinding::new("down", minibuffer::SelectNext, editor),
            KeyBinding::new("ctrl-p", minibuffer::SelectPrev, editor),
            KeyBinding::new("up", minibuffer::SelectPrev, editor),
            KeyBinding::new("alt-p", minibuffer::HistoryPrev, editor),
            KeyBinding::new("alt-o", minibuffer::Actions, picker),
        ]);
    });
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window: WindowHandle<MultiWorkspace> =
        cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    workspace.update_in(&mut cx, |workspace, window, cx| {
        window.focus(&workspace.focus_handle(cx), cx);
    });
    cx.run_until_parked();
    (workspace, cx)
}

fn set_style(style: MinibufferStyleContent, cx: &mut VisualTestContext) {
    cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.minibuffer.get_or_insert_default().style = Some(style);
            });
        });
    });
    cx.run_until_parked();
}

/// Opens `session` and draws it twice, so the rows are capped by their measured height.
fn open_session(
    workspace: &Entity<Workspace>,
    cx: &mut VisualTestContext,
    session: Session,
) -> SessionHandle {
    let handle = workspace.update_in(cx, |workspace, window, cx| {
        open(workspace, session, window, cx)
    });
    cx.run_until_parked();
    redraw(workspace, cx);
    handle
}

fn redraw(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) {
    if let Some(view) = view(workspace, cx) {
        let picker = view.read_with(cx, |view, _| view.picker.clone());
        picker.update(cx, |_, cx| cx.notify());
    }
    cx.run_until_parked();
}

fn view(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Option<Entity<SessionView>> {
    workspace.read_with(cx, |workspace, cx| {
        workspace.active_modal::<SessionView>(cx)
    })
}

fn host(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Option<MinibufferHost> {
    workspace.read_with(cx, |workspace, cx| {
        workspace.modal_layer().read(cx).minibuffer_modal()
    })
}

fn bounds(selector: &'static str, cx: &mut VisualTestContext) -> Bounds<Pixels> {
    cx.debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is drawn"))
}

fn row_bounds(ix: usize, cx: &mut VisualTestContext) -> Option<Bounds<Pixels>> {
    let selector: &'static str = Box::leak(format!("picker-item-{ix}").into_boxed_str());
    cx.debug_bounds(selector)
}

/// The rows of the list that are drawn.
fn drawn_rows(count: usize, cx: &mut VisualTestContext) -> Vec<usize> {
    (0..count)
        .filter(|ix| row_bounds(*ix, cx).is_some())
        .collect()
}

/// What a host shows of a session: the row texts, the highlighted indices of each row, which
/// rows are drawn, the count and the hints.
#[derive(Debug, PartialEq)]
struct Shown {
    rows: Vec<String>,
    highlights: Vec<Vec<usize>>,
    drawn: Vec<usize>,
    count: Option<SharedString>,
    hints: Vec<SharedString>,
}

fn shown(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Shown {
    let picker = view(workspace, cx)
        .expect("a session is open")
        .read_with(cx, |view, _| view.picker.clone());
    let (rows, highlights) = picker.read_with(cx, |picker, _| {
        let delegate = &picker.delegate;
        let highlights = (0..delegate.match_count())
            .map(|ix| delegate.row_style(ix).map(|(indices, _)| indices))
            .collect::<Option<Vec<_>>>()
            .expect("every row has a style");
        (delegate.shown_texts(), highlights)
    });
    let (count, hints) = picker.update_in(cx, |picker, window, cx| {
        picker.minibuffer_count_and_hints(window, cx)
    });
    Shown {
        drawn: drawn_rows(rows.len(), cx),
        rows,
        highlights,
        count,
        hints,
    }
}

fn selected(handle: &SessionHandle, cx: &mut VisualTestContext) -> Option<usize> {
    cx.update(|_, cx| handle.selected_index(cx))
}

fn input(handle: &SessionHandle, cx: &mut VisualTestContext) -> Option<String> {
    cx.update(|_, cx| handle.input(cx))
}

fn double_click(position: gpui::Point<Pixels>, cx: &mut VisualTestContext) {
    cx.simulate_click(position, Modifiers::none());
    cx.simulate_event(MouseDownEvent {
        position,
        modifiers: Modifiers::none(),
        button: MouseButton::Left,
        click_count: 2,
        first_mouse: false,
    });
    cx.simulate_event(MouseUpEvent {
        position,
        modifiers: Modifiers::none(),
        button: MouseButton::Left,
        click_count: 2,
    });
    cx.run_until_parked();
}

#[gpui::test]
async fn minibuffer_dialog_shows_the_rows_count_and_hints_of_the_strip(cx: &mut TestAppContext) {
    let (workspace, mut cx) = window(cx, MinibufferStyleContent::Minibuffer).await;
    let cx = &mut cx;
    let commands = |log: &Shared| {
        session(log, &[])
            .source(Source::Fixed(vec![
                Candidate::text("task: focus").highlights(vec![0..1]),
                Candidate::text("task: new from feature").highlights(vec![0..1]),
                Candidate::text("goto-line").highlights(vec![2..3]),
                Candidate::text("kill-rectangle").highlights(vec![7..8]),
                Candidate::text("query-replace"),
            ]))
            .hint(minibuffer::Confirm, "run")
            .hint(minibuffer::Actions, "actions")
            .hint(minibuffer::PageUp, "never bound")
            .dialog_note("recent first")
    };

    open_session(&workspace, cx, commands(&Shared::default()));
    assert_eq!(host(&workspace, cx), Some(MinibufferHost::Strip));
    cx.simulate_input("t");
    redraw(&workspace, cx);
    let strip = shown(&workspace, cx);
    assert!(cx.debug_bounds("minibuffer-input").is_some());
    cx.dispatch_action(minibuffer::Cancel);
    cx.run_until_parked();

    set_style(MinibufferStyleContent::Modal, cx);
    open_session(&workspace, cx, commands(&Shared::default()));
    assert_eq!(host(&workspace, cx), Some(MinibufferHost::Dialog));
    cx.simulate_input("t");
    redraw(&workspace, cx);
    let dialog = shown(&workspace, cx);
    assert!(cx.debug_bounds("minibuffer-dialog-input").is_some());
    assert!(cx.debug_bounds("minibuffer-dialog-footer").is_some());
    assert!(
        cx.debug_bounds("minibuffer-input").is_none(),
        "the strip's input row is not drawn in the dialog"
    );

    assert_eq!(dialog, strip);
    assert_eq!(dialog.rows.len(), 4, "{:?}", dialog.rows);
    assert_eq!(dialog.drawn, [0, 1, 2, 3]);
    assert_eq!(dialog.count.as_deref(), Some("1/4"));
    assert_eq!(dialog.hints, ["Enter run", "M-o actions"]);
    assert!(dialog.highlights.iter().any(|indices| !indices.is_empty()));
    // The note rides in the delegate for the dialog's footer; it is not one of the strip's hints.
    let picker = view(&workspace, cx)
        .expect("a session is open")
        .read_with(cx, |view, _| view.picker.clone());
    let note = picker.read_with(cx, |picker, cx| picker.delegate.minibuffer_dialog_note(cx));
    assert_eq!(note.as_deref(), Some("recent first"));
}

#[gpui::test]
async fn minibuffer_dialog_draws_at_most_max_rows_and_scrolls(cx: &mut TestAppContext) {
    let (workspace, mut cx) = window(cx, MinibufferStyleContent::Modal).await;
    let cx = &mut cx;
    let items: Vec<String> = (0..40).map(|ix| format!("item {ix:03}")).collect();
    let items: Vec<&str> = items.iter().map(String::as_str).collect();
    let handle = open_session(&workspace, cx, session(&Shared::default(), &items));
    assert_eq!(host(&workspace, cx), Some(MinibufferHost::Dialog));

    let drawn = drawn_rows(40, cx);
    assert!(
        (4..=5).contains(&drawn.len()),
        "at most max_rows rows are drawn: {drawn:?}"
    );
    assert_eq!(drawn[0], 0);
    let list = bounds("minibuffer-dialog-list", cx);

    for _ in 0..20 {
        cx.dispatch_action(minibuffer::SelectNext);
    }
    cx.run_until_parked();
    assert_eq!(selected(&handle, cx), Some(20));
    let drawn = drawn_rows(40, cx);
    assert!(
        drawn.contains(&20),
        "the selected row is scrolled in: {drawn:?}"
    );
    assert!(!drawn.contains(&0), "the first row scrolled out: {drawn:?}");
    assert!(drawn.len() <= 5, "{drawn:?}");
    assert_eq!(
        bounds("minibuffer-dialog-list", cx).size.height,
        list.size.height,
        "the list scrolls inside the same height"
    );
}

#[gpui::test]
async fn minibuffer_dialog_input_row_is_44_px_with_the_count_on_the_right(cx: &mut TestAppContext) {
    let (workspace, mut cx) = window(cx, MinibufferStyleContent::Modal).await;
    let cx = &mut cx;
    open_session(
        &workspace,
        cx,
        session(&Shared::default(), &["alpha", "beta", "gamma"]),
    );
    let dialog = bounds("modal-dialog", cx);
    let input = bounds("minibuffer-dialog-input", cx);
    let count = bounds("minibuffer-dialog-count", cx);
    let list = bounds("minibuffer-dialog-list", cx);

    assert_eq!(input.size.height, px(44.));
    assert!(
        input.top() <= dialog.top() + px(1.),
        "the input row is at the top of the dialog: {input:?} {dialog:?}"
    );
    assert!(
        list.top() >= input.bottom() - px(1.),
        "the list is below the input row: {list:?} {input:?}"
    );
    assert!(
        count.left() > input.center().x,
        "the count is on the right: {count:?} {input:?}"
    );
    let right_gap = input.right() - count.right();
    assert!(
        right_gap >= px(0.) && right_gap <= px(17.),
        "the count ends at the row's right padding: {right_gap:?}"
    );
    assert!(count.top() >= input.top() && count.bottom() <= input.bottom());
}

#[gpui::test]
async fn minibuffer_dialog_arrows_and_emacs_keys_move_and_enter_confirms_once(
    cx: &mut TestAppContext,
) {
    let (workspace, mut cx) = window(cx, MinibufferStyleContent::Modal).await;
    let cx = &mut cx;
    let log = Shared::default();
    let handle = open_session(
        &workspace,
        cx,
        session(&log, &["one", "two", "three", "four"]),
    );
    assert_eq!(selected(&handle, cx), Some(0));

    for (keys, expected) in [
        ("down", 1),
        ("ctrl-n", 2),
        ("ctrl-p", 1),
        ("up", 0),
        ("down", 1),
    ] {
        cx.simulate_keystrokes(keys);
        cx.run_until_parked();
        assert_eq!(selected(&handle, cx), Some(expected), "after {keys}");
    }

    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(log.borrow().confirmed, ["two"]);
    assert!(view(&workspace, cx).is_none(), "the dialog closed");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(log.borrow().confirmed, ["two"], "confirmed once");
}

#[gpui::test]
async fn minibuffer_dialog_click_selects_and_double_click_confirms(cx: &mut TestAppContext) {
    let (workspace, mut cx) = window(cx, MinibufferStyleContent::Modal).await;
    let cx = &mut cx;
    let log = Shared::default();
    let handle = open_session(&workspace, cx, session(&log, &["one", "two", "three"]));

    let third = row_bounds(2, cx).expect("the third row is drawn").center();
    cx.simulate_click(third, Modifiers::none());
    cx.run_until_parked();
    assert_eq!(selected(&handle, cx), Some(2), "one click selects");
    assert!(
        log.borrow().confirmed.is_empty(),
        "one click does not confirm"
    );
    assert!(view(&workspace, cx).is_some());

    let second = row_bounds(1, cx).expect("the second row is drawn").center();
    double_click(second, cx);
    assert_eq!(
        log.borrow().confirmed,
        ["two"],
        "a double click confirms once"
    );
    assert!(view(&workspace, cx).is_none(), "the dialog closed");
}

#[gpui::test]
async fn minibuffer_dialog_menu_opens_in_place_and_its_key_runs_the_entry(cx: &mut TestAppContext) {
    let (workspace, mut cx) = window(cx, MinibufferStyleContent::Modal).await;
    let cx = &mut cx;
    let log = Shared::default();
    let actions = log.clone();
    open_session(
        &workspace,
        cx,
        session(&log, &["alpha", "beta"]).action("Open in split", 's', move |value, _, _| {
            actions.borrow_mut().actions.push(text_of(&value))
        }),
    );
    cx.simulate_input("be");
    cx.run_until_parked();
    let input_row = bounds("minibuffer-dialog-input", cx);

    cx.simulate_keystrokes("alt-o");
    cx.run_until_parked();
    let menu = bounds("minibuffer-menu", cx);
    let list = bounds("minibuffer-dialog-list", cx);
    let dialog = bounds("modal-dialog", cx);
    assert!(
        menu.top() >= input_row.bottom() - px(1.) && list.contains(&menu.center()),
        "the menu replaces the list below the input row: {menu:?} {list:?}"
    );
    assert!(
        dialog.contains(&menu.center()),
        "the menu is inside the dialog"
    );
    assert!(row_bounds(0, cx).is_none(), "the rows give way to the menu");

    cx.simulate_keystrokes("s");
    cx.run_until_parked();
    assert_eq!(log.borrow().actions, ["beta"]);
    assert!(log.borrow().confirmed.is_empty());
    assert!(view(&workspace, cx).is_none());
}

#[gpui::test]
async fn minibuffer_dialog_history_prev_recalls_the_last_input(cx: &mut TestAppContext) {
    let store = HistoryStore::new(KeyValueStore::open_test_db("minibuffer_dialog_history").await);
    cx.update(|cx| store.clone().install(cx));
    let (workspace, mut cx) = window(cx, MinibufferStyleContent::Modal).await;
    let cx = &mut cx;
    let log = Shared::default();

    open_session(&workspace, cx, session(&log, &["alpha", "beta"]));
    cx.simulate_input("be");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(log.borrow().confirmed, ["beta"]);

    let handle = open_session(&workspace, cx, session(&log, &["alpha", "beta"]));
    assert_eq!(host(&workspace, cx), Some(MinibufferHost::Dialog));
    assert_eq!(input(&handle, cx).as_deref(), Some(""));
    cx.simulate_keystrokes("alt-p");
    cx.run_until_parked();
    assert_eq!(input(&handle, cx).as_deref(), Some("be"));
}

#[gpui::test]
async fn minibuffer_dialog_ctrl_j_confirms_the_input_of_a_free_input_session(
    cx: &mut TestAppContext,
) {
    let (workspace, mut cx) = window(cx, MinibufferStyleContent::Modal).await;
    let cx = &mut cx;
    let log = Shared::default();
    open_session(&workspace, cx, session(&log, &["alpha"]).free_input(true));
    assert_eq!(host(&workspace, cx), Some(MinibufferHost::Dialog));
    cx.simulate_input("al");
    cx.run_until_parked();
    assert!(
        row_bounds(0, cx).is_some(),
        "a candidate matches, and C-j still answers the input"
    );

    cx.simulate_keystrokes("ctrl-j");
    cx.run_until_parked();
    assert_eq!(log.borrow().confirmed, ["input:al"]);
    assert!(view(&workspace, cx).is_none(), "the dialog closed");
}

const LONG_DIRECTORY: &str = "src/main/kotlin/com/acme/billing/service/internal/implementation/details/of/the/ledger/and/the/invoice/handlers/and/everything/else/that/is/nested/deeply/below/the/project/root/directory";

fn selector(prefix: &str, ix: usize) -> &'static str {
    Box::leak(format!("{prefix}-{ix}").into_boxed_str())
}

/// A session of two file-like rows with both row options set: a long directory and a short one.
fn file_rows(log: &Shared) -> Session {
    session(log, &[]).source(Source::Fixed(vec![
        Candidate::text("Ledger.kt")
            .secondary(LONG_DIRECTORY)
            .leading_icon(IconName::ChevronDown)
            .secondary_right_aligned(),
        Candidate::text("Note.md")
            .secondary("docs")
            .leading_icon(IconName::ChevronDown)
            .secondary_right_aligned(),
    ]))
}

#[gpui::test]
async fn minibuffer_dialog_draws_the_icon_and_the_cut_right_aligned_secondary(
    cx: &mut TestAppContext,
) {
    let (workspace, mut cx) = window(cx, MinibufferStyleContent::Modal).await;
    let cx = &mut cx;
    open_session(&workspace, cx, file_rows(&Shared::default()));
    assert_eq!(host(&workspace, cx), Some(MinibufferHost::Dialog));

    let row = row_bounds(0, cx).expect("row 0 is drawn");
    let icon = bounds(selector("minibuffer-icon", 0), cx);
    let long = bounds(selector("minibuffer-secondary", 0), cx);
    let short = bounds(selector("minibuffer-secondary", 1), cx);
    assert!(icon.left() >= row.left() && icon.right() < long.left());
    // The long directory is cut to the room that is left, its end at the right edge of the row;
    // the short one ends at the same edge.
    assert!(long.size.width < row.size.width);
    assert!(long.right() <= row.right());
    assert!((long.right() - short.right()).abs() < px(1.));
    assert!(short.left() > icon.right());
}

#[gpui::test]
async fn minibuffer_strip_draws_neither_the_icon_nor_the_right_aligned_secondary(
    cx: &mut TestAppContext,
) {
    let (workspace, mut cx) = window(cx, MinibufferStyleContent::Minibuffer).await;
    let cx = &mut cx;
    open_session(&workspace, cx, file_rows(&Shared::default()));
    assert_eq!(host(&workspace, cx), Some(MinibufferHost::Strip));

    assert!(row_bounds(0, cx).is_some());
    for ix in 0..2 {
        assert!(cx.debug_bounds(selector("minibuffer-icon", ix)).is_none());
        assert!(
            cx.debug_bounds(selector("minibuffer-secondary", ix))
                .is_none()
        );
    }
}

#[gpui::test]
async fn minibuffer_a_candidate_with_neither_option_is_unchanged_in_both_hosts(
    cx: &mut TestAppContext,
) {
    let (workspace, mut cx) = window(cx, MinibufferStyleContent::Minibuffer).await;
    let cx = &mut cx;
    let plain = |log: &Shared| {
        session(log, &[]).source(Source::Fixed(vec![
            Candidate::text("Ledger.kt").secondary("billing"),
            Candidate::text("Note.md"),
        ]))
    };

    open_session(&workspace, cx, plain(&Shared::default()));
    let strip = shown(&workspace, cx);
    cx.dispatch_action(minibuffer::Cancel);
    cx.run_until_parked();

    set_style(MinibufferStyleContent::Modal, cx);
    open_session(&workspace, cx, plain(&Shared::default()));
    assert_eq!(host(&workspace, cx), Some(MinibufferHost::Dialog));
    assert_eq!(shown(&workspace, cx), strip);
    for ix in 0..2 {
        assert!(cx.debug_bounds(selector("minibuffer-icon", ix)).is_none());
        assert!(
            cx.debug_bounds(selector("minibuffer-secondary", ix))
                .is_none()
        );
    }
}

// The strip look of a row: semibold accent matches, the secondary muted after the name, the kind
// at the right edge.

fn strip_rows() -> Session {
    session(&Shared::default(), &[]).source(Source::Fixed(vec![
        Candidate::text("Ledger.kt")
            .secondary("billing")
            .kind("file")
            .highlights(vec![0..2]),
        Candidate::text("Note.md")
            .secondary(LONG_DIRECTORY)
            .kind("file"),
    ]))
}

#[test]
fn minibuffer_strip_primary_draws_its_matches_semibold() {
    let candidate = Candidate::text("Ledger.kt").highlights(vec![0..2, 4..5]);
    let label = crate::session_view::strip_primary(&candidate);
    assert_eq!(label.highlight_indices(), [0, 1, 4]);
    assert_eq!(label.highlighted_weight(), Some(gpui::FontWeight::SEMIBOLD));
}

#[test]
fn minibuffer_strip_secondary_is_muted_ui_size_with_a_ten_pixel_gap() {
    assert_eq!(
        crate::session_view::STRIP_SECONDARY_STYLE,
        (ui::Color::Muted, ui::LabelSize::Default)
    );
    assert_eq!(crate::session_view::STRIP_ROW_GAP, px(10.));
}

#[gpui::test]
async fn minibuffer_strip_row_puts_the_secondary_after_the_name_left_of_the_middle(
    cx: &mut TestAppContext,
) {
    let (workspace, mut cx) = window(cx, MinibufferStyleContent::Minibuffer).await;
    let cx = &mut cx;
    open_session(&workspace, cx, strip_rows());
    assert_eq!(host(&workspace, cx), Some(MinibufferHost::Strip));

    let row = row_bounds(0, cx).expect("row 0 is drawn");
    let secondary = bounds(selector("minibuffer-strip-secondary", 0), cx);
    let middle = row.left() + row.size.width / 2.;
    // Left aligned after the name, not pushed to the right.
    assert!(secondary.left() > row.left());
    assert!(secondary.right() < middle, "{secondary:?} {row:?}");
    assert!(
        cx.debug_bounds(selector("minibuffer-secondary", 0))
            .is_none()
    );
    // A long one is cut to the room that is left.
    let long = bounds(selector("minibuffer-strip-secondary", 1), cx);
    let kind = bounds(selector("minibuffer-strip-kind", 1), cx);
    assert!(long.right() <= kind.left(), "{long:?} {kind:?}");
    assert!(long.right() <= row.right());
}

#[gpui::test]
async fn minibuffer_strip_row_keeps_the_kind_at_the_right_edge(cx: &mut TestAppContext) {
    let (workspace, mut cx) = window(cx, MinibufferStyleContent::Minibuffer).await;
    let cx = &mut cx;
    open_session(&workspace, cx, strip_rows());

    let row = row_bounds(0, cx).expect("row 0 is drawn");
    let secondary = bounds(selector("minibuffer-strip-secondary", 0), cx);
    let kind = bounds(selector("minibuffer-strip-kind", 0), cx);
    assert!(kind.left() > row.left() + row.size.width / 2.);
    assert!(kind.left() > secondary.right());
    assert!(
        row.right() - kind.right() < px(24.),
        "{kind:?} is at the right edge of {row:?}"
    );
}

#[gpui::test]
async fn style_modal_opens_a_dialog_under_the_minibuffer_setting(cx: &mut TestAppContext) {
    let (workspace, mut cx) = window(cx, MinibufferStyleContent::Minibuffer).await;
    let cx = &mut cx;
    open_session(
        &workspace,
        cx,
        session(&Shared::default(), &["a"]).style(MinibufferStyle::Modal),
    );
    assert_eq!(host(&workspace, cx), Some(MinibufferHost::Dialog));
    assert!(cx.debug_bounds("minibuffer-dialog-input").is_some());
}

#[gpui::test]
async fn style_minibuffer_opens_the_strip_under_the_modal_setting(cx: &mut TestAppContext) {
    let (workspace, mut cx) = window(cx, MinibufferStyleContent::Modal).await;
    let cx = &mut cx;
    open_session(
        &workspace,
        cx,
        session(&Shared::default(), &["a"]).style(MinibufferStyle::Minibuffer),
    );
    assert_eq!(host(&workspace, cx), Some(MinibufferHost::Strip));
    assert!(cx.debug_bounds("minibuffer-dialog-input").is_none());
}

#[gpui::test]
async fn no_style_follows_the_setting(cx: &mut TestAppContext) {
    let (workspace, mut cx) = window(cx, MinibufferStyleContent::Modal).await;
    let cx = &mut cx;
    open_session(&workspace, cx, session(&Shared::default(), &["a"]));
    assert_eq!(host(&workspace, cx), Some(MinibufferHost::Dialog));
    cx.dispatch_action(minibuffer::Cancel);
    cx.run_until_parked();
    set_style(MinibufferStyleContent::Minibuffer, cx);
    open_session(&workspace, cx, session(&Shared::default(), &["a"]));
    assert_eq!(host(&workspace, cx), Some(MinibufferHost::Strip));
}

#[gpui::test]
async fn an_unrouted_name_is_centered_whatever_the_style(cx: &mut TestAppContext) {
    let (workspace, mut cx) = window(cx, MinibufferStyleContent::Modal).await;
    let cx = &mut cx;
    for style in [MinibufferStyle::Modal, MinibufferStyle::Minibuffer] {
        let unrouted = Session::completing_read("unrouted_host", "Pick: ")
            .source(Source::Fixed(vec![Candidate::text("a")]))
            .style(style);
        open_session(&workspace, cx, unrouted);
        assert_eq!(host(&workspace, cx), None, "{style:?}");
        assert!(view(&workspace, cx).is_some());
        let view_host = view(&workspace, cx)
            .unwrap()
            .read_with(cx, |view, _| view.host());
        assert_eq!(view_host, None, "{style:?}");
    }
}

#[gpui::test]
async fn dialog_controls_draw_in_the_dialog_and_not_in_the_strip(cx: &mut TestAppContext) {
    let (workspace, mut cx) = window(cx, MinibufferStyleContent::Minibuffer).await;
    let cx = &mut cx;
    let with_controls = |style| {
        session(&Shared::default(), &["a", "b"])
            .style(style)
            .dialog_controls(Rc::new(|_, _| {
                gpui::div()
                    .h(gpui::px(20.))
                    .child("controls")
                    .into_any_element()
            }))
    };
    open_session(&workspace, cx, with_controls(MinibufferStyle::Modal));
    assert_eq!(host(&workspace, cx), Some(MinibufferHost::Dialog));
    let controls = bounds("minibuffer-dialog-controls", cx);
    let input = bounds("minibuffer-dialog-input", cx);
    let list = bounds("minibuffer-dialog-list", cx);
    assert!(controls.top() >= input.bottom() - px(1.));
    assert!(list.top() >= controls.bottom() - px(1.));
    cx.dispatch_action(minibuffer::Cancel);
    cx.run_until_parked();

    open_session(&workspace, cx, with_controls(MinibufferStyle::Minibuffer));
    assert_eq!(host(&workspace, cx), Some(MinibufferHost::Strip));
    assert!(cx.debug_bounds("minibuffer-dialog-controls").is_none());
}

#[gpui::test]
async fn changing_the_setting_leaves_an_open_prompts_host_unchanged(cx: &mut TestAppContext) {
    let (workspace, mut cx) = window(cx, MinibufferStyleContent::Minibuffer).await;
    let cx = &mut cx;
    open_session(
        &workspace,
        cx,
        session(&Shared::default(), &["a"]).style(MinibufferStyle::Modal),
    );
    assert_eq!(host(&workspace, cx), Some(MinibufferHost::Dialog));
    set_style(MinibufferStyleContent::Minibuffer, cx);
    redraw(&workspace, cx);
    assert_eq!(host(&workspace, cx), Some(MinibufferHost::Dialog));
    let view_host = view(&workspace, cx)
        .unwrap()
        .read_with(cx, |view, _| view.host());
    assert_eq!(view_host, Some(MinibufferHost::Dialog));
    assert!(cx.debug_bounds("minibuffer-dialog-input").is_some());
}
