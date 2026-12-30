//! Tests of the rows lanes adds to the settings editor.

use std::path::PathBuf;
use std::rc::Rc;

use bongos_lanes_model::{parse, pipeline_edit::set_pipeline_enabled};
use bongos_pools::EffectiveLines;
use bongos_settings_editor::{ExtraRows, Placement};
use gpui::{
    App, AppContext as _, Context, IntoElement, Modifiers, Render, TestAppContext,
    VisualTestContext, Window, WindowHandle, point, px,
};
use tempfile::TempDir;
use ui::prelude::*;

use crate::actions::lanes::TogglePipelining;
use crate::settings_rows::{
    BUTTON_SELECTOR, NO_PROJECT_TEXT, PIPELINING_ANCHOR, POOLS_ANCHOR, POOLS_NOTHING, PipelineRow,
    QUEUES_ANCHOR, QUEUES_NOTHING, Section, TRIGGERS_ANCHOR, TRIGGERS_NOTHING, effective_texts,
    pipeline_body, pipeline_row, register_with, rows,
};

const PROJECT: &str = "demo";
const SETTINGS: &str = "// my settings\n{\n  \"ui_font_size\": 15,\n}\n";

/// A project whose pipelining lives in `lanes.toml` under a temp directory.
struct Fixture {
    _dir: TempDir,
    lanes_toml: PathBuf,
    settings_json: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let lanes_toml = dir.path().join("lanes.toml");
        let settings_json = dir.path().join("settings.json");
        std::fs::write(&lanes_toml, "schema = 1\n").unwrap();
        std::fs::write(&settings_json, SETTINGS).unwrap();
        Self {
            _dir: dir,
            lanes_toml,
            settings_json,
        }
    }

    fn pipelining(&self) -> bool {
        parse(&std::fs::read_to_string(&self.lanes_toml).unwrap())
            .unwrap()
            .pipeline
            .enabled
    }

    fn toggle(&self) {
        let text = std::fs::read_to_string(&self.lanes_toml).unwrap();
        let edited = set_pipeline_enabled(&text, !self.pipelining()).unwrap();
        std::fs::write(&self.lanes_toml, edited).unwrap();
    }

    fn effective(&self) -> EffectiveLines {
        EffectiveLines {
            project: PROJECT.to_string(),
            pipeline: self.pipelining(),
            ..Default::default()
        }
    }
}

/// Draws the pipelining row the way the editor does: read the project, build the row, draw its
/// body; it draws again when the registered rows are refreshed.
struct Harness {
    read: Rc<dyn Fn(&App) -> Option<EffectiveLines>>,
    shown: PipelineRow,
    draws: usize,
    _refresh: gpui::Subscription,
}

impl Render for Harness {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.shown = pipeline_row((self.read)(cx).as_ref());
        self.draws += 1;
        div().child(pipeline_body(&self.shown))
    }
}

fn open<'a>(
    fixture: Option<&Rc<Fixture>>,
    cx: &'a mut TestAppContext,
) -> (WindowHandle<Harness>, &'a mut VisualTestContext) {
    let reader = fixture.cloned();
    let read: Rc<dyn Fn(&App) -> Option<EffectiveLines>> =
        Rc::new(move |_| reader.as_ref().map(|fixture| fixture.effective()));
    cx.update(|cx| {
        workspace::AppState::test(cx);
        register_with(read.clone(), cx);
        if let Some(fixture) = fixture {
            let fixture = fixture.clone();
            cx.on_action(move |_: &TogglePipelining, _| fixture.toggle());
        }
    });
    let window = cx.add_window(|_, cx| Harness {
        read,
        shown: PipelineRow::NoProject,
        draws: 0,
        _refresh: cx.observe_global::<ExtraRows>(|_, cx| cx.notify()),
    });
    let cx = VisualTestContext::from_window(window.into(), cx).into_mut();
    draw(cx);
    (window, cx)
}

fn draw(cx: &mut VisualTestContext) {
    cx.update(|window, cx| window.draw(cx).clear());
}

fn shown(window: &WindowHandle<Harness>, cx: &mut VisualTestContext) -> PipelineRow {
    window
        .read_with(cx, |harness, _| harness.shown.clone())
        .unwrap()
}

fn label(row: PipelineRow) -> &'static str {
    match row {
        PipelineRow::Switch { label, .. } => label,
        PipelineRow::NoProject => panic!("no button"),
    }
}

fn press(cx: &mut VisualTestContext) {
    let bounds = cx
        .debug_bounds(BUTTON_SELECTOR)
        .expect("the button is drawn");
    cx.simulate_click(bounds.origin + point(px(8.), px(8.)), Modifiers::none());
    cx.run_until_parked();
    draw(cx);
}

#[gpui::test]
fn the_button_label_follows_the_projects_state(cx: &mut TestAppContext) {
    let off = Fixture::new();
    assert_eq!(label(pipeline_row(Some(&off.effective()))), "Turn On");
    off.toggle();
    assert_eq!(label(pipeline_row(Some(&off.effective()))), "Turn Off");

    let on = Rc::new(on_fixture());
    let (window, cx) = open(Some(&on), cx);
    assert_eq!(label(shown(&window, cx)), "Turn Off");
    assert!(cx.debug_bounds(BUTTON_SELECTOR).is_some());
}

fn on_fixture() -> Fixture {
    let fixture = Fixture::new();
    fixture.toggle();
    fixture
}

#[gpui::test]
fn pressing_the_button_toggles_lanes_toml_and_the_label(cx: &mut TestAppContext) {
    let fixture = Rc::new(Fixture::new());
    let (window, cx) = open(Some(&fixture), cx);
    assert_eq!(label(shown(&window, cx)), "Turn On");
    assert!(!fixture.pipelining());

    press(cx);
    assert!(fixture.pipelining());
    assert_eq!(label(shown(&window, cx)), "Turn Off");

    press(cx);
    assert!(!fixture.pipelining());
    assert_eq!(label(shown(&window, cx)), "Turn On");
}

#[gpui::test]
fn with_no_project_the_row_says_none_is_open_and_has_no_button(cx: &mut TestAppContext) {
    let (window, cx) = open(None, cx);
    assert_eq!(shown(&window, cx), PipelineRow::NoProject);
    assert!(cx.debug_bounds(BUTTON_SELECTOR).is_none());
    assert_eq!(NO_PROJECT_TEXT, "Focused project: none open");
    let registered = cx.update(|_, cx| cx.global::<ExtraRows>().rows(cx));
    assert_eq!(registered[0].label, NO_PROJECT_TEXT);
    for section in [Section::Pools, Section::Queues, Section::Triggers] {
        assert_eq!(effective_texts(section, None), [NO_PROJECT_TEXT]);
    }
}

#[gpui::test]
fn the_effective_lines_show_under_each_section(cx: &mut TestAppContext) {
    let effective = EffectiveLines {
        project: PROJECT.to_string(),
        pools: vec!["build: max hold 1h (definition)".to_string()],
        queues: Vec::new(),
        triggers: vec!["nightly: fires daily".to_string()],
        ..Default::default()
    };
    let all = rows(Some(effective.clone()));
    let anchors: Vec<_> = all.iter().map(|row| row.anchor).collect();
    assert_eq!(
        anchors,
        [
            PIPELINING_ANCHOR,
            POOLS_ANCHOR,
            QUEUES_ANCHOR,
            TRIGGERS_ANCHOR
        ]
    );
    let places: Vec<_> = all.iter().map(|row| row.placement.clone()).collect();
    assert_eq!(
        places,
        [
            Placement::AfterRow("lanes.pipelining"),
            Placement::AfterRow("pools.enabled"),
            Placement::AfterRow("queues.max_attempts"),
            Placement::AfterRow("triggers.keep_host_alive"),
        ]
    );
    let header = "Effective for project demo (read-only here; its definitions set them):";
    assert_eq!(
        effective_texts(Section::Pools, Some(&effective)),
        [header, "build: max hold 1h (definition)"]
    );
    assert_eq!(
        effective_texts(Section::Queues, Some(&effective)),
        [header, QUEUES_NOTHING]
    );
    assert_eq!(
        effective_texts(Section::Triggers, Some(&effective)),
        [header, "nightly: fires daily"]
    );
    assert_eq!(
        effective_texts(Section::Pools, Some(&EffectiveLines::default()))[1],
        POOLS_NOTHING
    );
    assert_eq!(
        effective_texts(Section::Triggers, Some(&EffectiveLines::default()))[1],
        TRIGGERS_NOTHING
    );

    // The registered source draws the same rows through the editor's registry.
    let fixture = Rc::new(Fixture::new());
    let (_window, cx) = open(Some(&fixture), cx);
    let registered = cx.update(|_, cx| cx.global::<ExtraRows>().rows(cx));
    let anchors: Vec<_> = registered.iter().map(|row| row.anchor).collect();
    assert_eq!(
        anchors,
        [
            PIPELINING_ANCHOR,
            POOLS_ANCHOR,
            QUEUES_ANCHOR,
            TRIGGERS_ANCHOR
        ]
    );
}

#[gpui::test]
fn the_rows_leave_the_settings_file_unchanged(cx: &mut TestAppContext) {
    let fixture = Rc::new(Fixture::new());
    let (_window, cx) = open(Some(&fixture), cx);
    press(cx);
    press(cx);
    cx.update(|_, cx| {
        let _ = cx.global::<ExtraRows>().rows(cx);
    });
    assert_eq!(
        std::fs::read_to_string(&fixture.settings_json).unwrap(),
        SETTINGS
    );
}
