//! Tests of the opt-in columns and multi-pick of a session: aligned cells that narrow with the
//! input, marking rows with `minibuffer::ToggleMark`, what RET answers, and that M-m keeps its
//! meaning in every other minibuffer.

use std::cell::RefCell;
use std::rc::Rc;

use gpui::{BorrowAppContext as _, Entity, TestAppContext, VisualTestContext};
use settings::{KeymapFile, KeymapFileLoadResult, MinibufferStyleContent, SettingsStore};
use workspace::{MinibufferHost, Workspace};
use zed_actions::minibuffer;

use crate::session_tests::{HOST, open_session, shown, text_of, view, window};
use crate::{Candidate, CandidateCell, Column, Session, Source};

type Picked = Rc<RefCell<Vec<Vec<String>>>>;

/// Name, directory (narrowed) and size (drawn only).
const FILES: [(&str, &str, &str); 4] = [
    ("main.rs", "src", "120"),
    ("lib.rs", "src/app", "9"),
    ("README.md", "docs", "4096"),
    ("a.rs", "tests", "33"),
];

fn files() -> Source {
    Source::Fixed(
        FILES
            .iter()
            .map(|(name, directory, size)| {
                Candidate::text(*name).with_cells(vec![
                    CandidateCell::filtered(*directory),
                    CandidateCell::new(*size),
                ])
            })
            .collect(),
    )
}

fn columns(session: Session) -> Session {
    session.columns(vec![Column::new(), Column::new().right_aligned()])
}

fn multi(picked: &Picked, source: Source) -> Session {
    let picked = picked.clone();
    Session::completing_read(HOST, "Pick: ")
        .source(source)
        .multi_pick(move |values, _, _| {
            picked
                .borrow_mut()
                .push(values.iter().map(text_of).collect())
        })
}

fn plain(items: &[&str]) -> Source {
    Source::Fixed(items.iter().map(|item| Candidate::text(*item)).collect())
}

fn marks(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Vec<bool> {
    let view = view(workspace, cx).expect("a session is open");
    view.read_with(cx, |view, cx| view.picker.read(cx).delegate.shown_marks())
}

fn press(cx: &mut VisualTestContext, action: impl gpui::Action) {
    cx.dispatch_action(action);
    cx.run_until_parked();
}

#[gpui::test]
async fn columns_align_by_the_widest_cell_and_filter_by_the_marked_cells(cx: &mut TestAppContext) {
    let (workspace, mut cx) = window(cx, &[HOST]).await;
    let cx = &mut cx;
    let handle = open_session(&workspace, cx, columns(multi(&Picked::default(), files())));

    let columns = view(&workspace, cx)
        .expect("a session is open")
        .read_with(cx, |view, cx| view.picker.read(cx).delegate.shown_columns());
    // Every row is as wide as the widest cell of each column, the size column to the right.
    assert_eq!(columns[0], ["main.rs  ", "src    ", " 120"]);
    assert_eq!(columns[1], ["lib.rs   ", "src/app", "   9"]);
    assert_eq!(columns[2], ["README.md", "docs   ", "4096"]);

    // The directory is narrowed with the name; the size is not.
    cx.simulate_input("docs");
    assert_eq!(shown(&workspace, cx), ["README.md"]);
    cx.update(|window, cx| handle.set_input("4096", window, cx));
    cx.run_until_parked();
    assert!(
        shown(&workspace, cx).is_empty(),
        "a cell that is only drawn is not narrowed"
    );
}

#[gpui::test]
async fn marking_two_rows_and_confirming_answers_both(cx: &mut TestAppContext) {
    let (workspace, mut cx) = window(cx, &[HOST]).await;
    let cx = &mut cx;
    let picked = Picked::default();
    open_session(
        &workspace,
        cx,
        multi(&picked, plain(&["alpha", "beta", "gamma"])),
    );

    press(cx, minibuffer::SelectNext);
    press(cx, minibuffer::ToggleMark);
    press(cx, minibuffer::SelectNext);
    press(cx, minibuffer::ToggleMark);
    assert_eq!(marks(&workspace, cx), [false, true, true]);
    press(cx, minibuffer::Confirm);

    assert_eq!(*picked.borrow(), [["beta", "gamma"]]);
    assert!(view(&workspace, cx).is_none(), "the session closed");
}

#[gpui::test]
async fn confirming_with_nothing_marked_answers_the_selected_row(cx: &mut TestAppContext) {
    let (workspace, mut cx) = window(cx, &[HOST]).await;
    let cx = &mut cx;
    let picked = Picked::default();
    open_session(
        &workspace,
        cx,
        multi(&picked, plain(&["alpha", "beta", "gamma"])),
    );

    press(cx, minibuffer::SelectNext);
    press(cx, minibuffer::Confirm);

    assert_eq!(*picked.borrow(), [["beta"]]);
}

#[gpui::test]
async fn toggling_a_mark_again_unmarks_the_row(cx: &mut TestAppContext) {
    let (workspace, mut cx) = window(cx, &[HOST]).await;
    let cx = &mut cx;
    let picked = Picked::default();
    open_session(
        &workspace,
        cx,
        multi(&picked, plain(&["alpha", "beta", "gamma"])),
    );

    press(cx, minibuffer::ToggleMark);
    press(cx, minibuffer::SelectNext);
    press(cx, minibuffer::ToggleMark);
    assert_eq!(marks(&workspace, cx), [true, true, false]);
    press(cx, minibuffer::ToggleMark);
    assert_eq!(marks(&workspace, cx), [true, false, false]);
    press(cx, minibuffer::Confirm);

    assert_eq!(*picked.borrow(), [["alpha"]]);
}

/// The shipped Emacs keymap and the minibuffer overrides, loaded as the app loads them.
fn bind_shipped_keymaps(cx: &mut VisualTestContext) {
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../../assets/keymaps/");
    for file in ["linux/emacs.json", "specific-overrides.json"] {
        let contents = std::fs::read_to_string(format!("{root}{file}")).expect("a shipped keymap");
        let bindings = cx.update(|_, cx| match KeymapFile::load(&contents, cx) {
            KeymapFileLoadResult::Success { key_bindings }
            | KeymapFileLoadResult::SomeFailedToLoad { key_bindings, .. } => key_bindings,
            _ => panic!("{file} does not load"),
        });
        cx.update(|_, cx| cx.bind_keys(bindings));
    }
}

#[gpui::test]
async fn meta_m_marks_in_the_centered_dialog_too(cx: &mut TestAppContext) {
    let (workspace, mut cx) = window(cx, &[HOST]).await;
    let cx = &mut cx;
    bind_shipped_keymaps(cx);
    cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.minibuffer.get_or_insert_default().style =
                    Some(MinibufferStyleContent::Modal);
            });
        });
    });
    cx.run_until_parked();

    open_session(
        &workspace,
        cx,
        multi(&Picked::default(), plain(&["alpha", "beta"])),
    );
    let host = view(&workspace, cx)
        .expect("a session is open")
        .read_with(cx, |view, _| view.host());
    assert_eq!(host, Some(MinibufferHost::Dialog));
    cx.simulate_keystrokes("alt-m");
    cx.run_until_parked();
    assert_eq!(marks(&workspace, cx), [true, false]);
}

#[gpui::test]
async fn meta_m_marks_only_in_a_multi_pick_and_elsewhere_stays_the_editors(
    cx: &mut TestAppContext,
) {
    let (workspace, mut cx) = window(cx, &[HOST]).await;
    let cx = &mut cx;
    bind_shipped_keymaps(cx);

    let picked = Picked::default();
    open_session(&workspace, cx, multi(&picked, plain(&["alpha", "beta"])));
    cx.simulate_keystrokes("alt-m");
    cx.run_until_parked();
    assert_eq!(marks(&workspace, cx), [true, false]);
    cx.simulate_keystrokes("ctrl-g");
    cx.run_until_parked();

    // A session that is not a multi-pick keeps the editor's M-m: the cursor of the one-line input
    // goes to its start (a one-line editor has no indentation to stop at), so the next
    // character goes there.
    open_session(
        &workspace,
        cx,
        Session::completing_read(HOST, "Pick: ")
            .source(plain(&["a"]))
            .free_input(true),
    );
    cx.simulate_input("  abc");
    cx.simulate_keystrokes("alt-m");
    cx.simulate_input("X");
    let input = view(&workspace, cx)
        .expect("a session is open")
        .read_with(cx, |view, cx| view.picker.read(cx).query(cx));
    assert_eq!(input, "X  abc");
}

#[gpui::test]
async fn marks_stay_on_rows_the_input_hides(cx: &mut TestAppContext) {
    let (workspace, mut cx) = window(cx, &[HOST]).await;
    let cx = &mut cx;
    let picked = Picked::default();
    open_session(
        &workspace,
        cx,
        multi(&picked, plain(&["alpha", "beta", "gamma"])),
    );

    press(cx, minibuffer::ToggleMark);
    cx.simulate_input("gam");
    assert_eq!(shown(&workspace, cx), ["gamma"]);
    assert_eq!(marks(&workspace, cx), [false]);
    press(cx, minibuffer::ToggleMark);
    cx.simulate_input("zz");
    cx.run_until_parked();
    assert!(shown(&workspace, cx).is_empty());
    press(cx, minibuffer::Confirm);

    // The list order, not the order of marking, and the hidden row included.
    assert_eq!(*picked.borrow(), [["alpha", "gamma"]]);
}
