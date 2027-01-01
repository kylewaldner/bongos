//! Tests of the preview driver and the navigation prompt builder.

use std::{cell::RefCell, rc::Rc};

use bongos_minibuffer::{Candidate, Preview as SessionPreview, Source, Value};
use bongos_test_window::{Options, World, app_with_window};
use gpui::{AppContext as _, Entity, Focusable, TestAppContext, VisualTestContext};
use workspace::Workspace;
use zed_actions::minibuffer;

use crate::nav_prompt::NavPrompt;
use crate::preview::PreviewSession;

const HOST: &str = "nav_prompt_test";

struct Marker(u32);

type Log = Rc<RefCell<Vec<String>>>;

async fn setup(cx: &mut TestAppContext) -> (Entity<Workspace>, VisualTestContext) {
    let world = app_with_window(
        cx,
        Options::default().minibuffer_hosts(&[HOST]).before(|cx| {
            command_palette_hooks::init(cx);
            bongos_minibuffer::init(cx);
            crate::init(cx);
        }),
    )
    .await;
    let World {
        workspace, mut cx, ..
    } = world;
    workspace.update_in(&mut cx, |workspace, window, cx| {
        window.focus(&workspace.focus_handle(cx), cx);
    });
    cx.run_until_parked();
    (workspace, cx)
}

fn marker_value(number: u32) -> Value {
    std::sync::Arc::new(Marker(number))
}

fn push(log: &Log, entry: impl Into<String>) {
    log.borrow_mut().push(entry.into());
}

#[gpui::test]
async fn the_driver_maps_highlight_and_passes_the_rest(cx: &mut TestAppContext) {
    let (workspace, mut cx) = setup(cx).await;
    let preview = cx.update(|_, cx| cx.new(|cx| PreviewSession::new(&workspace, cx)));
    let log: Log = Rc::default();
    let provide = Rc::new(RefCell::new(true));

    let driver = PreviewSession::driver(
        {
            let log = log.clone();
            let preview = preview.clone();
            let provide = provide.clone();
            move |create, _| {
                push(&log, format!("session create={create}"));
                provide.borrow().then(|| preview.clone())
            }
        },
        {
            let log = log.clone();
            move |value, _| {
                let marker = value.downcast_ref::<Marker>().map(|marker| marker.0);
                push(&log, format!("map {marker:?}"));
                None
            }
        },
    );

    let events = [
        SessionPreview::Highlight(marker_value(7)),
        SessionPreview::NoCandidate,
        SessionPreview::Confirmed,
        SessionPreview::Cancelled,
    ];
    for event in events {
        cx.update(|window, cx| driver(event, window, cx));
    }
    assert_eq!(
        *log.borrow(),
        [
            "session create=true",
            "map Some(7)",
            "session create=false",
            "session create=false",
            "session create=false",
        ],
        "only a highlight asks for a session to be made and maps its value"
    );

    log.borrow_mut().clear();
    *provide.borrow_mut() = false;
    cx.update(|window, cx| driver(SessionPreview::Highlight(marker_value(8)), window, cx));
    assert_eq!(
        *log.borrow(),
        ["session create=true"],
        "with no session the event is dropped before it is mapped"
    );
}

#[gpui::test]
async fn nav_prompt_wires_preview_choices_and_open_in_order(cx: &mut TestAppContext) {
    let (workspace, mut cx) = setup(cx).await;
    let log: Log = Rc::default();
    let candidates = vec![
        Candidate::new("first", Marker(1)),
        Candidate::new("second", Marker(2)),
    ];

    let build = |log: &Log| {
        NavPrompt::new(
            &workspace,
            HOST,
            "Pick: ",
            Source::Fixed(candidates.clone()),
        )
        .preview({
            let log = log.clone();
            move |value, _| {
                let marker = value.downcast_ref::<Marker>().map(|marker| marker.0);
                push(&log, format!("preview {marker:?}"));
                None
            }
        })
        .on_confirm({
            let log = log.clone();
            move |_, _, _| push(&log, "confirm")
        })
        .pane_choices(|_| true, {
            let log = log.clone();
            move |value, _, _, _| {
                let marker = value.downcast_ref::<Marker>().map(|marker| marker.0);
                push(&log, format!("choice {marker:?}"));
            }
        })
    };

    let opened = cx.update(|window, cx| build(&log).open(window, cx));
    cx.run_until_parked();
    assert!(
        opened.preview.is_some(),
        "open makes the preview session when none is supplied"
    );
    assert_eq!(*log.borrow(), ["preview Some(1)"], "the first row previews");
    cx.dispatch_action(minibuffer::Confirm);
    cx.run_until_parked();
    assert_eq!(
        *log.borrow(),
        ["preview Some(1)", "confirm"],
        "the preview runs before the confirm handler"
    );

    log.borrow_mut().clear();
    cx.update(|window, cx| build(&log).open(window, cx));
    cx.run_until_parked();
    cx.dispatch_action(minibuffer::Actions);
    cx.run_until_parked();
    cx.simulate_keystrokes("o");
    cx.run_until_parked();
    assert_eq!(
        *log.borrow(),
        ["preview Some(1)", "choice Some(1)"],
        "the M-o menu has the pane entries and they open the selected row"
    );
}

#[gpui::test]
async fn a_supplied_preview_session_replaces_the_one_open_makes(cx: &mut TestAppContext) {
    let (workspace, mut cx) = setup(cx).await;
    let asked: Rc<RefCell<Vec<bool>>> = Rc::default();
    let preview = cx.update(|_, cx| cx.new(|cx| PreviewSession::new(&workspace, cx)));
    let opened = cx.update(|window, cx| {
        NavPrompt::new(
            &workspace,
            HOST,
            "Pick: ",
            Source::Fixed(vec![Candidate::new("only", Marker(1))]),
        )
        .preview(|_, _| None)
        .preview_session({
            let asked = asked.clone();
            move |create, _| {
                asked.borrow_mut().push(create);
                Some(preview.clone())
            }
        })
        .open(window, cx)
    });
    cx.run_until_parked();
    assert!(opened.preview.is_none(), "open makes no session of its own");
    assert_eq!(
        asked.borrow().first(),
        Some(&true),
        "a highlight asks to create"
    );
}
