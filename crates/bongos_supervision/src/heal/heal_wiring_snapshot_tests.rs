//! The snapshots the main thread publishes for the seams: whole for every reader, and empty
//! before the first publish.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gpui::TestAppContext;

use super::*;
use crate::heal::heal_seams::HealBoundsSource as _;
use crate::heal::heal_starter::{HealProject as _, HealRouting as _};

/// The settings snapshot of generation `n`: every field is derived from `n`.
fn settings_of(n: u32) -> SettingsSnapshot {
    SettingsSnapshot {
        supervision_on: n % 2 == 0,
        watch_interval: Some(Duration::from_secs(u64::from(n))),
        roll: Some(crate::supervision_settings::RollSettings {
            canary_jobs: n,
            automatic: n % 2 == 0,
        }),
        max_fix_rounds: Some(n),
        ..SettingsSnapshot::default()
    }
}

/// The projects snapshot of generation `n`: every field is derived from `n`.
fn projects_of(n: u32) -> ProjectsSnapshot {
    ProjectsSnapshot {
        routing: (0..n % 4).map(|i| (format!("{n}-{i}"), None)).collect(),
        routing_path: Some(n.to_string()),
        inbox_root: Some(PathBuf::from(n.to_string())),
        ..ProjectsSnapshot::default()
    }
}

/// The generation a loaded settings snapshot is of, asserting its fields all agree on it.
fn settings_generation(seen: &SettingsSnapshot) -> u32 {
    let Some(n) = seen.max_fix_rounds else {
        assert!(seen.watch_interval.is_none() && seen.roll.is_none() && !seen.supervision_on);
        return 0;
    };
    assert_eq!(seen.supervision_on, n % 2 == 0);
    assert_eq!(seen.watch_interval, Some(Duration::from_secs(u64::from(n))));
    let roll = seen.roll.as_ref().expect("a published roll");
    assert_eq!((roll.canary_jobs, roll.automatic), (n, n % 2 == 0));
    n
}

/// The generation a loaded projects snapshot is of, asserting its fields all agree on it.
fn projects_generation(seen: &ProjectsSnapshot) -> u32 {
    let Some(path) = &seen.routing_path else {
        assert!(seen.inbox_root.is_none() && seen.routing.is_empty());
        return 0;
    };
    let n: u32 = path.parse().unwrap();
    assert_eq!(seen.inbox_root, Some(PathBuf::from(path)));
    let routing: Vec<&String> = seen.routing.keys().collect();
    let expected: Vec<String> = (0..n % 4).map(|i| format!("{n}-{i}")).collect();
    assert_eq!(routing, expected.iter().collect::<Vec<_>>());
    n
}

#[test]
fn a_reader_racing_the_publisher_sees_each_snapshot_whole() {
    const ROUNDS: u32 = 5_000;
    let settings = Arc::new(Published::<SettingsSnapshot>::default());
    let projects = Arc::new(Published::<ProjectsSnapshot>::default());
    let stop = Arc::new(AtomicBool::new(false));
    let readers: Vec<_> = (0..4)
        .map(|_| {
            let (settings, projects, stop) = (settings.clone(), projects.clone(), stop.clone());
            std::thread::spawn(move || {
                let (mut last_settings, mut last_projects) = (0, 0);
                loop {
                    let done = stop.load(Ordering::Acquire);
                    let seen_settings = settings_generation(&settings.load());
                    let seen_projects = projects_generation(&projects.load());
                    assert!(seen_settings >= last_settings);
                    assert!(seen_projects >= last_projects);
                    (last_settings, last_projects) = (seen_settings, seen_projects);
                    if done {
                        return (last_settings, last_projects);
                    }
                }
            })
        })
        .collect();
    for n in 1..=ROUNDS {
        settings.publish(settings_of(n));
        projects.publish(projects_of(n));
    }
    stop.store(true, Ordering::Release);
    for reader in readers {
        assert_eq!(reader.join().unwrap(), (ROUNDS, ROUNDS));
    }
}

#[gpui::test]
fn before_the_first_publish_the_seams_answer_as_an_empty_read(cx: &mut TestAppContext) {
    let context = cx.update(HealContext::global);
    let settings = context.settings();
    assert!(!settings.supervision_on);
    assert_eq!(settings.app_heal, AppHeal::default());
    assert_eq!(settings.watch_interval, None);
    assert_eq!(settings.thresholds, None);
    assert_eq!(settings.estimate_params, None);
    assert_eq!(settings.roll, None);
    assert_eq!(settings.max_fix_rounds, None);
    let projects = context.projects();
    assert!(projects.repos.is_empty());
    assert!(projects.engine.is_none());
    assert!(projects.needs.is_none());
    assert!(projects.routing.is_empty());
    assert_eq!(projects.routing_path, None);
    assert!(projects.unattended.is_empty());
    assert_eq!(projects.inbox_root, None);

    assert!(context.repo("ghost").is_none());
    assert!(context.engine().is_none());
    assert!(!context.supervision_on());
    assert_eq!(context.inbox_root(), None);
    assert_eq!(
        context.roll_settings(),
        crate::supervision_settings::RollSettings {
            canary_jobs: 1,
            automatic: true,
        }
    );
    assert_eq!(context.timer_interval(), TIMER_MAX);
    let project = ContextProject(context.clone());
    assert_eq!(project.table("ghost"), None);
    assert_eq!(
        project.unattended("ghost"),
        bongos_workflow::ProjectUnattended::FALLBACK
    );
    assert_eq!(project.max_fix_rounds("ghost"), None);
    let bounds = DefinitionBounds(context.clone());
    let expected = bounds::effective(None, "build", &ProjectHeal::default(), &AppHeal::default());
    assert_eq!(bounds.effective("ghost", "build"), expected);
}
