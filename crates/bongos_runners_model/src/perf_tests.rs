use std::time::{Duration, Instant};

use crate::{ChartRun, RunKey, RunState, RunSystem, ViewState, layout};

const NOW: i64 = 1_767_268_800_000;

fn runs() -> Vec<ChartRun> {
    (0..500)
        .map(|index| {
            let hosted = index % 3 == 0;
            let start = NOW - (index % 120) * 30_000;
            ChartRun {
                key: if hosted {
                    RunKey::Url(format!("https://example.test/{index}"))
                } else {
                    RunKey::Local(format!("run-{index}"))
                },
                system: if hosted {
                    RunSystem::Github
                } else {
                    RunSystem::Local
                },
                lane: format!("lane-{}", index % 50),
                engine: None,
                task: Some(format!("task-{}", index % 20)),
                step: Some(format!("step-{}", index % 7)),
                state: if index % 4 == 0 {
                    RunState::Running
                } else {
                    RunState::Finished
                },
                start,
                end: (index % 4 != 0).then_some(start + 600_000),
                run_id: None,
                run_url: None,
                stale: false,
                dimmed: false,
                skewed: false,
            }
        })
        .collect()
}

#[test]
fn laying_out_50_lanes_and_500_runs_is_fast() {
    let runs = runs();
    let view = ViewState::new(120);
    let budget = if cfg!(debug_assertions) {
        Duration::from_millis(200)
    } else {
        Duration::from_millis(20)
    };
    let best = (0..5)
        .map(|_| {
            let started = Instant::now();
            let page = layout(&runs, &view, 120, NOW);
            assert!(page.lines.len() > 500);
            started.elapsed()
        })
        .min()
        .unwrap_or(Duration::MAX);
    assert!(best < budget, "layout took {best:?}, budget {budget:?}");
}
