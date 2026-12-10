use std::collections::BTreeMap;

use crate::manifest::{
    ActionKind, Entry, EntryState, FileRecord, Manifest, PathState, TimerRecord,
};
use crate::uninstall::{
    ADOPTED, Disposition, LOGGED_OUT_NEEDED, Step, UninstallMachine, plan, report, size_text,
};

fn manifest(entries: Vec<Entry>) -> Manifest {
    let mut manifest = Manifest {
        schema: 1,
        ..Manifest::default()
    };
    for entry in entries {
        manifest.put(entry);
    }
    manifest
}

fn entry(id: &str, kind: ActionKind, state: EntryState) -> Entry {
    Entry::new(id, kind, state, "2030-01-02T03:04:05Z")
}

#[test]
fn timers_stop_first_and_the_rest_runs_in_reverse_order_deepest_directory_first() {
    let mut dirs = entry("dirs", ActionKind::MakeDirectory, EntryState::Done);
    dirs.created = vec!["/m/a".to_string(), "/m/a/b".to_string()];
    let mut conf = entry("conf", ActionKind::WriteFile, EntryState::Done);
    conf.file = Some(FileRecord {
        path: "/m/a/b/conf".to_string(),
        sha256: "aa".to_string(),
        original: None,
    });
    let mut timer = entry("timer", ActionKind::InstallTimer, EntryState::Done);
    timer.timer = Some(TimerRecord {
        timer: "nightly".to_string(),
        deactivate: vec![vec!["stop".to_string(), "it".to_string()]],
        ..TimerRecord::default()
    });
    let manifest = manifest(vec![dirs, conf, timer]);
    let machine = UninstallMachine {
        paths: BTreeMap::from([
            ("/m/a".to_string(), PathState::Directory { empty: false }),
            ("/m/a/b".to_string(), PathState::Directory { empty: false }),
            (
                "/m/a/b/conf".to_string(),
                PathState::File {
                    sha256: "aa".to_string(),
                },
            ),
        ]),
        children: BTreeMap::from([
            ("/m/a".to_string(), vec!["/m/a/b".to_string()]),
            ("/m/a/b".to_string(), vec!["/m/a/b/conf".to_string()]),
        ]),
        ..UninstallMachine::default()
    };
    let lines = plan(&manifest, &machine);
    let steps: Vec<&Step> = lines.iter().map(|line| &line.step).collect();
    assert_eq!(
        steps,
        [
            &Step::Deactivate {
                commands: vec![vec!["stop".to_string(), "it".to_string()]]
            },
            &Step::RemoveFile {
                path: "/m/a/b/conf".to_string(),
                sha256: "aa".to_string(),
                original: None
            },
            &Step::RemoveDirectory {
                path: "/m/a/b".to_string()
            },
            &Step::RemoveDirectory {
                path: "/m/a".to_string()
            },
        ]
    );
    assert_eq!(report(&lines), "Removed 3, kept 0, not reversed 0");
}

#[test]
fn adopted_entries_and_other_data_are_kept_and_logged_out_running_stays_when_needed() {
    let mut adopted = entry("old", ActionKind::MakeDirectory, EntryState::Adopted);
    adopted.created = vec!["/m/old".to_string()];
    let mut data = entry("data", ActionKind::MakeDirectory, EntryState::Done);
    data.created = vec!["/m/data".to_string()];
    let mut timer = entry("timer", ActionKind::InstallTimer, EntryState::Done);
    timer.timer = Some(TimerRecord {
        timer: "nightly".to_string(),
        logged_out: true,
        logged_out_enabled_by_us: true,
        logged_out_disable: vec!["off".to_string()],
        ..TimerRecord::default()
    });
    let manifest = manifest(vec![adopted, data, timer]);
    let machine = UninstallMachine {
        paths: BTreeMap::from([
            ("/m/old".to_string(), PathState::Directory { empty: true }),
            ("/m/data".to_string(), PathState::Directory { empty: false }),
        ]),
        children: BTreeMap::from([("/m/data".to_string(), vec!["/m/data/x".to_string()])]),
        sizes: BTreeMap::from([("/m/data".to_string(), 12 << 30)]),
        other_logged_out: true,
    };
    let lines = plan(&manifest, &machine);
    let kept: Vec<String> = lines
        .iter()
        .filter_map(|line| match &line.disposition {
            Disposition::Keep { why } => Some(why.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        kept,
        [
            "it holds 12 GB the project profile did not create".to_string(),
            ADOPTED.to_string(),
            LOGGED_OUT_NEEDED.to_string(),
        ]
    );
    assert!(
        lines
            .iter()
            .all(|line| !matches!(line.step, Step::DisableLoggedOut { .. }))
    );

    let alone = UninstallMachine {
        other_logged_out: false,
        ..machine
    };
    let lines = plan(&manifest, &alone);
    assert_eq!(
        lines.last().map(|line| &line.step),
        Some(&Step::DisableLoggedOut {
            command: vec!["off".to_string()]
        })
    );
}

#[test]
fn sizes_read_as_a_person_says_them() {
    assert_eq!(size_text(1), "1 byte");
    assert_eq!(size_text(512), "512 bytes");
    assert_eq!(size_text(2048), "2.0 KB");
    assert_eq!(size_text(12 << 30), "12 GB");
}
