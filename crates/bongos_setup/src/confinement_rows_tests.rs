use std::cell::Cell;
use std::io;
use std::path::Path;
use std::rc::Rc;

use bongos_confine::{Platform, SandboxAvailability};
use bongos_settings_editor::extras::ExtraInfo;
use bongos_settings_editor::{ExtraPlace, ExtraRows, view_model_with_extras};
use gpui::{BorrowAppContext as _, TestAppContext};
use serde_json::json;
use settings::SettingsStore;

use crate::confinement_rows::{
    DUMP_FILE, FIRST_ROW, Switches, TestAvailability, Text, dump_into, register, write_dump,
};

const AGENT_NOTE: &str = "Agent steps are not confined (confinement.agent_steps is off)";
const CHECKS_NOTE: &str = "Task checks are not confined (confinement.task_checks is off)";
const CAVEAT: &str = "weaker (unconfined agents can reach the key)";

/// The rows registered over the default settings, with the sandbox probe answered by `available`.
fn open(available: SandboxAvailability, cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        cx.set_global(TestAvailability(available));
        register(cx);
    });
}

fn set_availability(available: SandboxAvailability, cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_global(TestAvailability(available)));
}

/// Sets the two switches in the user settings; `None` leaves a switch out.
fn set_switches(agent_steps: Option<bool>, task_checks: Option<bool>, cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                let confinement = content.confinement.get_or_insert_default();
                confinement.agent_steps = agent_steps;
                confinement.task_checks = task_checks;
            });
        });
    });
}

fn labels(cx: &mut TestAppContext) -> Vec<String> {
    cx.update(|cx| {
        cx.global::<ExtraRows>()
            .rows(cx)
            .iter()
            .map(|row| row.label.to_string())
            .collect()
    })
}

fn dump_lines(dir: &Path, cx: &mut TestAppContext) -> Vec<String> {
    cx.update(|cx| dump_into(dir, cx))
        .expect("the dump is written");
    std::fs::read_to_string(dir.join(DUMP_FILE))
        .expect("the dump file exists")
        .lines()
        .map(str::to_string)
        .collect()
}

fn files_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[gpui::test]
fn the_rows_show_after_the_first_confinement_row(cx: &mut TestAppContext) {
    open(SandboxAvailability::Available, cx);
    let infos: Vec<ExtraInfo> = cx.update(|cx| {
        cx.global::<ExtraRows>()
            .rows(cx)
            .iter()
            .map(|row| ExtraInfo {
                anchor: row.anchor,
                placement: row.placement.clone(),
                label: row.label.to_string(),
            })
            .collect()
    });
    // The schema lists the two switches in the order the settings struct declares them.
    let schema = json!({
        "type": "object",
        "properties": {
            "confinement": {
                "type": "object",
                "properties": {
                    "agent_steps": {
                        "type": "boolean", "x-label": "Confine agent steps", "x-section": "Work"
                    },
                    "task_checks": {
                        "type": "boolean", "x-label": "Confine task checks", "x-section": "Work"
                    }
                }
            }
        }
    });
    let model = view_model_with_extras(&schema, &json!({}), &Default::default(), &infos);
    assert_eq!(model.sections[0].rows[0].path.to_string(), FIRST_ROW);
    assert_eq!(
        model.sections[0].rows[1].path.to_string(),
        "confinement.task_checks"
    );
    // Defaults: agent steps off, task checks on. The promise, the platform statement, the agent
    // steps note and the caveat.
    assert!(model.extras.len() >= 4, "{:?}", model.extras);
    for extra in &model.extras {
        assert_eq!(extra.place, ExtraPlace::AfterRow(0, 0), "{}", extra.anchor);
    }
    assert_eq!(
        model.extras[0].label,
        bongos_confine::promise(Platform::current(), SandboxAvailability::Available).title
    );
    let labels: Vec<&str> = model.extras.iter().map(|e| e.label.as_str()).collect();
    assert!(labels.contains(&AGENT_NOTE), "{labels:?}");
}

#[gpui::test]
fn the_switch_off_notes_follow_both_switches(cx: &mut TestAppContext) {
    open(SandboxAvailability::Available, cx);
    // No `confinement` settings: the defaults' text, agent steps off and task checks on.
    let shown = labels(cx);
    assert!(shown.iter().any(|label| label == AGENT_NOTE), "{shown:?}");
    assert!(!shown.iter().any(|label| label == CHECKS_NOTE), "{shown:?}");

    let redrawn = Rc::new(Cell::new(0));
    cx.update(|cx| {
        let redrawn = redrawn.clone();
        cx.observe_global::<ExtraRows>(move |_| redrawn.set(redrawn.get() + 1))
            .detach();
    });
    for (agent_steps, task_checks) in [(true, true), (false, false), (true, false), (false, true)] {
        let before = redrawn.get();
        set_switches(Some(agent_steps), Some(task_checks), cx);
        cx.run_until_parked();
        let shown = labels(cx);
        assert_eq!(
            shown.iter().any(|label| label == AGENT_NOTE),
            !agent_steps,
            "agent steps {agent_steps}: {shown:?}"
        );
        assert_eq!(
            shown.iter().any(|label| label == CHECKS_NOTE),
            !task_checks,
            "task checks {task_checks}: {shown:?}"
        );
        assert!(
            redrawn.get() > before,
            "the editors redraw after ({agent_steps}, {task_checks})"
        );
    }

    // A change to another setting does not redraw them.
    let before = redrawn.get();
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.settings_editor.get_or_insert_default().enabled = Some(true)
            });
        });
    });
    cx.run_until_parked();
    assert_eq!(redrawn.get(), before);
}

#[gpui::test]
fn the_caveat_shows_while_agent_steps_are_on_and_off(cx: &mut TestAppContext) {
    open(SandboxAvailability::Available, cx);
    // Chat agents are never confined, so the caveat holds whatever the agent steps switch says.
    for agent_steps in [true, false] {
        set_switches(Some(agent_steps), Some(true), cx);
        cx.run_until_parked();
        let shown = labels(cx);
        assert_eq!(
            shown.last().map(String::as_str),
            Some(CAVEAT),
            "agent steps {agent_steps}: {shown:?}"
        );
    }
    // The statement about agent steps goes with the switch; the caveat stays.
    set_switches(Some(true), Some(true), cx);
    cx.run_until_parked();
    assert_eq!(labels(cx).iter().filter(|l| *l == CAVEAT).count(), 1);
}

#[gpui::test]
fn the_windowless_dump_writes_every_line_body_and_caveat_and_two_switch_lines(
    cx: &mut TestAppContext,
) {
    open(SandboxAvailability::Available, cx);
    let dir = tempfile::tempdir().unwrap();
    let rows = labels(cx);
    let lines = dump_lines(dir.path(), cx);
    assert_eq!(lines[0], "confinement section");
    for label in &rows {
        assert!(
            lines.contains(&format!("line: {label}")),
            "no line for {label}: {lines:?}"
        );
    }
    let promise = bongos_confine::promise(Platform::current(), SandboxAvailability::Available);
    assert_eq!(
        lines
            .iter()
            .filter(|line| line.starts_with("body: "))
            .count(),
        1
    );
    assert!(lines.contains(&format!("body: {}", promise.body)));
    assert!(lines.contains(&format!("approval caveat: {CAVEAT}")));
    let switches: Vec<&String> = lines
        .iter()
        .filter(|line| line.starts_with("switch: "))
        .collect();
    assert_eq!(
        switches,
        ["switch: Confine Agent Steps", "switch: Confine Task Checks"]
    );
    assert!(lines.contains(&"confinement.agent_steps: false".to_string()));
    assert!(lines.contains(&"confinement.task_checks: true".to_string()));
    assert_eq!(
        files_in(dir.path()),
        [DUMP_FILE],
        "no temporary file is left"
    );
}

#[gpui::test]
fn the_dumps_other_lines_equal_the_rows_text(cx: &mut TestAppContext) {
    open(SandboxAvailability::Available, cx);
    for available in [
        SandboxAvailability::Available,
        SandboxAvailability::Unavailable,
    ] {
        set_availability(available, cx);
        for (agent_steps, task_checks) in [(false, true), (true, false)] {
            set_switches(Some(agent_steps), Some(task_checks), cx);
            cx.run_until_parked();
            let dir = tempfile::tempdir().unwrap();
            let lines = dump_lines(dir.path(), cx);
            let rows = labels(cx);
            let from_dump: Vec<&str> = lines
                .iter()
                .filter_map(|line| line.strip_prefix("line: "))
                .collect();
            assert_eq!(
                from_dump, rows,
                "{available:?} ({agent_steps}, {task_checks})"
            );
            let promise = bongos_confine::promise(Platform::current(), available);
            assert_eq!(rows[0], promise.title);
            assert!(lines.contains(&format!("body: {}", promise.body)));
            assert!(lines.contains(&format!("confinement.agent_steps: {agent_steps}")));
            assert!(lines.contains(&format!("confinement.task_checks: {task_checks}")));
            // The lines are the same text the pure builder gives.
            let text = Text::new(
                Switches {
                    agent_steps,
                    task_checks,
                },
                Platform::current(),
                available,
            );
            assert_eq!(text.titles(), rows);
        }
    }
    // With the sandbox unavailable the promise says so.
    assert_eq!(labels(cx)[0], "Jobs are not confined");
}

#[gpui::test]
fn a_failed_write_leaves_no_partial_file_and_no_temporary_file(_cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let dump = dir.path().join(DUMP_FILE);
    std::fs::write(&dump, "old\n").unwrap();

    // The new file is written and then the write fails before it replaces the old one.
    let failed = write_dump(dir.path(), "new\n", || {
        assert_eq!(
            files_in(dir.path()).len(),
            2,
            "the temporary file holds the new text"
        );
        Err(io::Error::other("the disk is full"))
    });
    assert!(failed.is_err());
    assert_eq!(std::fs::read_to_string(&dump).unwrap(), "old\n");
    assert_eq!(files_in(dir.path()), [DUMP_FILE]);

    // A rename that fails (the target is a directory) removes its temporary file too.
    let other = tempfile::tempdir().unwrap();
    std::fs::create_dir(other.path().join(DUMP_FILE)).unwrap();
    assert!(write_dump(other.path(), "new\n", || Ok(())).is_err());
    assert_eq!(files_in(other.path()), [DUMP_FILE]);

    // Dumps at the same time each rename a whole file: one runs inside the other's write.
    write_dump(dir.path(), "outer\n", || {
        write_dump(dir.path(), "inner\n", || Ok(()))?;
        assert_eq!(std::fs::read_to_string(&dump).unwrap(), "inner\n");
        Ok(())
    })
    .unwrap();
    assert_eq!(std::fs::read_to_string(&dump).unwrap(), "outer\n");
    assert_eq!(files_in(dir.path()), [DUMP_FILE]);
}
