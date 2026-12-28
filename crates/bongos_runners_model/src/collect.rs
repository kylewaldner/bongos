//! Turns the raw facts into the runs the chart draws: one row per run, filtered by the window
//! and the keep time, with stale and skewed hosted rows marked.

use std::collections::BTreeMap;

use crate::input::{Inputs, JobFact, LaneFact};
use crate::model::{ChartRun, RunKey};
use crate::settings::ChartSettings;
use crate::state::RunSystem;

/// How many seconds after the last read of the remote a live hosted run counts as stale.
pub const DEFAULT_STALE_AFTER_SECONDS: i64 = 120;

const MINUTE_MS: i64 = 60_000;

/// The skew in seconds: how far the newest commit is ahead of the last read of the remote.
pub fn skew_seconds(inputs: &Inputs) -> Option<i64> {
    Some((inputs.newest_commit? - inputs.remote_read_at?) / 1000)
}

/// Collects the runs to draw at `now`, with the default staleness threshold.
pub fn collect(inputs: &Inputs, settings: &ChartSettings, now: i64) -> Vec<ChartRun> {
    collect_with(inputs, settings, now, DEFAULT_STALE_AFTER_SECONDS)
}

/// Collects the runs to draw at `now`. A live hosted run whose remote was last read more than
/// `stale_after_seconds` ago is stale and ends at the read time.
pub fn collect_with(
    inputs: &Inputs,
    settings: &ChartSettings,
    now: i64,
    stale_after_seconds: i64,
) -> Vec<ChartRun> {
    let mut rows: BTreeMap<RunKey, ChartRun> = BTreeMap::new();
    collect_local(inputs, now, &mut rows);
    collect_hosted(inputs, now, &mut rows);

    let window_start = now - i64::from(settings.window_minutes) * MINUTE_MS;
    let keep_ms = i64::from(settings.keep_finished_minutes) * MINUTE_MS;
    let skewed = skew_seconds(inputs)
        .is_some_and(|seconds| seconds * 1000 > i64::from(settings.skew_tolerance_seconds) * 1000);

    let mut runs = Vec::new();
    for mut run in rows.into_values() {
        if let Some(end) = run.end {
            if end < window_start || keep_ms == 0 || now - end > keep_ms {
                continue;
            }
            run.dimmed = true;
        } else if run.system == RunSystem::Github && run.state.is_live() {
            if let Some(at) = inputs.remote_read_at {
                if now - at > stale_after_seconds * 1000 {
                    run.stale = true;
                    run.end = Some(at);
                }
            }
        }
        if run.system == RunSystem::Github {
            run.skewed = skewed;
        }
        runs.push(run);
    }
    runs.sort_by(|a, b| (a.start, &a.key).cmp(&(b.start, &b.key)));
    runs
}

fn blank(key: RunKey, system: RunSystem, lane: String, start: i64) -> ChartRun {
    ChartRun {
        key,
        system,
        lane,
        engine: None,
        task: None,
        step: None,
        state: crate::state::RunState::Running,
        start,
        end: None,
        run_id: None,
        run_url: None,
        stale: false,
        dimmed: false,
        skewed: false,
    }
}

fn collect_local(inputs: &Inputs, now: i64, rows: &mut BTreeMap<RunKey, ChartRun>) {
    let local_lanes: Vec<&LaneFact> = inputs
        .lanes
        .iter()
        .filter(|lane| lane.run_url.is_none())
        .collect();
    for job in &inputs.local_jobs {
        let lane = local_lanes
            .iter()
            .find(|lane| lane.run_id.as_deref() == Some(job.run.as_str()));
        let key = RunKey::Local(job.run.clone());
        let mut run = blank(key.clone(), RunSystem::Local, job.lane.clone(), job.started);
        run.end = job.ended;
        run.task = job
            .task
            .clone()
            .or_else(|| lane.and_then(|l| l.task.clone()));
        run.step = lane.and_then(|l| l.phase.clone());
        run.run_id = Some(job.run.clone());
        run.state = match lane {
            Some(lane) => lane.state,
            None => inputs
                .run_states
                .get(&job.run)
                .copied()
                .unwrap_or(job.state),
        };
        rows.insert(key, run);
    }
    for lane in local_lanes {
        let Some(run_id) = lane.run_id.clone().or_else(|| Some(lane.id.clone())) else {
            continue;
        };
        let key = RunKey::Local(run_id.clone());
        if rows.contains_key(&key) || !lane.state.is_live() {
            continue;
        }
        let mut run = blank(
            key.clone(),
            RunSystem::Local,
            lane.id.clone(),
            lane.started.unwrap_or(now),
        );
        run.task = lane.task.clone();
        run.step = lane.phase.clone();
        run.state = lane.state;
        run.run_id = Some(run_id);
        rows.insert(key, run);
    }
}

fn hosted_key(job: &JobFact) -> Option<RunKey> {
    if let Some(url) = &job.run_url {
        return Some(RunKey::Url(url.clone()));
    }
    let engine = job.engine.as_ref()?;
    engine.starts_with("hosted-").then(|| RunKey::Engine {
        engine: engine.clone(),
        run: job.run.clone(),
    })
}

fn collect_hosted(inputs: &Inputs, now: i64, rows: &mut BTreeMap<RunKey, ChartRun>) {
    for job in inputs
        .remote_jobs
        .iter()
        .filter(|job| job.system == RunSystem::Github)
    {
        let Some(key) = hosted_key(job) else { continue };
        let lane = job.run_url.as_ref().and_then(|url| {
            inputs
                .lanes
                .iter()
                .find(|lane| lane.run_url.as_ref() == Some(url))
        });
        let mut run = blank(
            key.clone(),
            RunSystem::Github,
            job.lane.clone(),
            job.started,
        );
        run.end = job.ended;
        run.engine = job.engine.clone();
        run.task = job
            .task
            .clone()
            .or_else(|| lane.and_then(|l| l.task.clone()));
        run.step = lane.and_then(|l| l.phase.clone());
        run.run_id = Some(job.run.clone());
        run.run_url = job.run_url.clone();
        run.state = match lane {
            Some(lane) if job.ended.is_none() => lane.state,
            _ => job.state,
        };
        // A hosted run's job writes a row for the whole run (no task) beside the row of each
        // task's workflow run; all carry the run's link. The row of a task is the one charted.
        // The row of the whole run still says when the run ended, which a task's row may not.
        match rows.get_mut(&key) {
            Some(row) if run.task.is_none() && row.task.is_some() => {
                if row.end.is_none() && run.end.is_some() {
                    row.end = run.end;
                    row.state = run.state;
                }
                continue;
            }
            Some(row) if run.task.is_some() && row.task.is_none() => {
                if run.end.is_none() && row.end.is_some() {
                    run.end = row.end;
                    run.state = row.state;
                }
            }
            _ => {}
        }
        rows.insert(key, run);
    }
    for lane in &inputs.lanes {
        let Some(url) = &lane.run_url else { continue };
        let key = RunKey::Url(url.clone());
        if rows.contains_key(&key) || !lane.state.is_live() {
            continue;
        }
        let mut run = blank(
            key.clone(),
            RunSystem::Github,
            lane.id.clone(),
            lane.started.unwrap_or(now),
        );
        run.task = lane.task.clone();
        run.step = lane.phase.clone();
        run.state = lane.state;
        run.run_id = lane.run_id.clone();
        run.run_url = Some(url.clone());
        rows.insert(key, run);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::RunState;

    const NOW: i64 = 1_000_000_000_000;

    fn minutes_ago(n: i64) -> i64 {
        NOW - n * MINUTE_MS
    }

    fn settings() -> ChartSettings {
        ChartSettings::DEFAULT
    }

    fn local_job(run: &str, started: i64, ended: Option<i64>, state: RunState) -> JobFact {
        JobFact {
            run: run.to_string(),
            lane: "lane-a".to_string(),
            task: Some("task-1".to_string()),
            started,
            ended,
            state,
            ..JobFact::default()
        }
    }

    fn hosted_job(
        run: &str,
        url: Option<&str>,
        engine: &str,
        started: i64,
        ended: Option<i64>,
    ) -> JobFact {
        JobFact {
            run: run.to_string(),
            lane: "lane-h".to_string(),
            started,
            ended,
            state: if ended.is_some() {
                RunState::Finished
            } else {
                RunState::Running
            },
            system: RunSystem::Github,
            engine: Some(engine.to_string()),
            run_url: url.map(str::to_string),
            ..JobFact::default()
        }
    }

    fn hosted_lane(url: &str) -> LaneFact {
        LaneFact {
            id: "lane-h".to_string(),
            run_url: Some(url.to_string()),
            started: Some(minutes_ago(10)),
            ..LaneFact::default()
        }
    }

    #[test]
    fn local_ledger_and_lane_make_one_row_with_lane_state() {
        let inputs = Inputs {
            local_jobs: vec![local_job("r1", minutes_ago(10), None, RunState::Finished)],
            lanes: vec![LaneFact {
                id: "lane-a".to_string(),
                state: RunState::Hold,
                run_id: Some("r1".to_string()),
                ..LaneFact::default()
            }],
            ..Inputs::default()
        };
        let runs = collect(&inputs, &settings(), NOW);
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].key, RunKey::Local("r1".to_string()));
        assert_eq!(runs[0].state, RunState::Hold);
        assert_eq!(runs[0].start, minutes_ago(10));
        assert_eq!(runs[0].task.as_deref(), Some("task-1"));
    }

    #[test]
    fn running_lane_without_ledger_row_is_a_row() {
        let inputs = Inputs {
            lanes: vec![LaneFact {
                id: "lane-a".to_string(),
                run_id: Some("r9".to_string()),
                started: Some(minutes_ago(3)),
                ..LaneFact::default()
            }],
            ..Inputs::default()
        };
        let runs = collect(&inputs, &settings(), NOW);
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].key, RunKey::Local("r9".to_string()));
        assert_eq!(runs[0].start, minutes_ago(3));
    }

    #[test]
    fn run_states_override_uncovered_local_runs_only() {
        let mut inputs = Inputs {
            local_jobs: vec![local_job(
                "r1",
                minutes_ago(10),
                Some(minutes_ago(5)),
                RunState::Finished,
            )],
            ..Inputs::default()
        };
        inputs.run_states.insert("r1".to_string(), RunState::Failed);
        assert_eq!(
            collect(&inputs, &settings(), NOW)[0].state,
            RunState::Failed
        );
        inputs.lanes.push(LaneFact {
            run_id: Some("r1".to_string()),
            state: RunState::Running,
            ..LaneFact::default()
        });
        assert_eq!(
            collect(&inputs, &settings(), NOW)[0].state,
            RunState::Running
        );
    }

    #[test]
    fn hosted_claim_and_mirrored_row_make_one_row_with_ledger_end() {
        let url = "https://example.test/run/1";
        let inputs = Inputs {
            lanes: vec![hosted_lane(url)],
            remote_jobs: vec![hosted_job(
                "h1",
                Some(url),
                "hosted-x",
                minutes_ago(10),
                Some(minutes_ago(2)),
            )],
            remote_read_at: Some(NOW),
            ..Inputs::default()
        };
        let runs = collect(&inputs, &settings(), NOW);
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].key, RunKey::Url(url.to_string()));
        assert_eq!(runs[0].end, Some(minutes_ago(2)));
        assert_eq!(runs[0].state, RunState::Finished);
    }

    #[test]
    fn a_hosted_runs_row_with_a_task_wins_over_its_taskless_row_in_any_order() {
        let url = "https://example.test/run/3";
        let mut whole = hosted_job("whole", Some(url), "hosted-x", minutes_ago(10), None);
        whole.lane = String::new();
        let mut of_task = hosted_job("task", Some(url), "hosted-x", minutes_ago(10), None);
        of_task.task = Some("task-1".to_string());
        for jobs in [vec![whole.clone(), of_task.clone()], vec![of_task, whole]] {
            let inputs = Inputs {
                remote_jobs: jobs,
                remote_read_at: Some(NOW),
                ..Inputs::default()
            };
            let runs = collect(&inputs, &settings(), NOW);
            assert_eq!(runs.len(), 1);
            assert_eq!(runs[0].task.as_deref(), Some("task-1"));
            assert_eq!(runs[0].run_id.as_deref(), Some("task"));
        }
    }

    #[test]
    fn a_taskless_row_that_ended_gives_its_end_to_the_row_of_a_task_in_any_order() {
        let url = "https://example.test/run/4";
        let ended = minutes_ago(2);
        let mut whole = hosted_job("whole", Some(url), "hosted-x", minutes_ago(10), Some(ended));
        whole.lane = String::new();
        let mut of_task = hosted_job("task", Some(url), "hosted-x", minutes_ago(10), None);
        of_task.task = Some("task-1".to_string());
        for jobs in [vec![whole.clone(), of_task.clone()], vec![of_task, whole]] {
            let inputs = Inputs {
                remote_jobs: jobs,
                remote_read_at: Some(NOW),
                ..Inputs::default()
            };
            let runs = collect(&inputs, &settings(), NOW);
            assert_eq!(runs.len(), 1);
            assert_eq!(runs[0].run_id.as_deref(), Some("task"));
            assert_eq!(runs[0].end, Some(ended));
            assert_eq!(runs[0].state, RunState::Finished);
        }
    }

    #[test]
    fn finished_hosted_lane_without_ledger_row_yields_no_row() {
        let mut lane = hosted_lane("https://example.test/run/9");
        lane.state = RunState::Finished;
        let inputs = Inputs {
            lanes: vec![lane],
            remote_read_at: Some(NOW),
            ..Inputs::default()
        };
        assert!(collect(&inputs, &settings(), NOW).is_empty());
    }

    #[test]
    fn hosted_job_without_url_is_keyed_by_engine_and_run() {
        let inputs = Inputs {
            remote_jobs: vec![hosted_job("h2", None, "hosted-x", minutes_ago(10), None)],
            remote_read_at: Some(NOW),
            ..Inputs::default()
        };
        let runs = collect(&inputs, &settings(), NOW);
        assert_eq!(runs.len(), 1);
        assert_eq!(
            runs[0].key,
            RunKey::Engine {
                engine: "hosted-x".to_string(),
                run: "h2".to_string()
            }
        );
    }

    #[test]
    fn keep_and_window_filters() {
        let inputs = Inputs {
            local_jobs: vec![
                local_job(
                    "old",
                    minutes_ago(100),
                    Some(minutes_ago(40)),
                    RunState::Finished,
                ),
                local_job(
                    "young",
                    minutes_ago(100),
                    Some(minutes_ago(10)),
                    RunState::Finished,
                ),
                local_job("live", minutes_ago(300), None, RunState::Running),
                local_job(
                    "outside",
                    minutes_ago(400),
                    Some(minutes_ago(200)),
                    RunState::Finished,
                ),
            ],
            ..Inputs::default()
        };
        let mut wide = settings();
        wide.keep_finished_minutes = 1000;
        let runs = collect(&inputs, &wide, NOW);
        let ids: Vec<_> = runs.iter().map(|r| r.run_id.clone().unwrap()).collect();
        assert_eq!(ids, ["live", "old", "young"]);

        let runs = collect(&inputs, &settings(), NOW);
        let ids: Vec<_> = runs.iter().map(|r| r.run_id.clone().unwrap()).collect();
        assert_eq!(ids, ["live", "young"]);
        assert!(!runs[0].dimmed);
        assert!(runs[1].dimmed);

        let mut none = settings();
        none.keep_finished_minutes = 0;
        let runs = collect(&inputs, &none, NOW);
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].run_id.as_deref(), Some("live"));
    }

    #[test]
    fn stale_read_ends_hosted_running_bars_only() {
        let url = "https://example.test/run/1";
        let inputs = Inputs {
            lanes: vec![hosted_lane(url)],
            local_jobs: vec![local_job("r1", minutes_ago(10), None, RunState::Running)],
            remote_read_at: Some(minutes_ago(5)),
            ..Inputs::default()
        };
        let runs = collect(&inputs, &settings(), NOW);
        let hosted = runs.iter().find(|r| r.system == RunSystem::Github).unwrap();
        let local = runs.iter().find(|r| r.system == RunSystem::Local).unwrap();
        assert!(hosted.stale);
        assert_eq!(hosted.end, Some(minutes_ago(5)));
        assert_eq!(hosted.start, minutes_ago(10));
        assert!(!local.stale);
        assert_eq!(local.end, None);

        let fresh = Inputs {
            remote_read_at: Some(NOW - 30_000),
            ..inputs
        };
        let runs = collect(&fresh, &settings(), NOW);
        assert!(runs.iter().all(|r| !r.stale && r.end.is_none()));
    }

    #[test]
    fn skew_marks_hosted_rows_above_tolerance_only() {
        let url = "https://example.test/run/1";
        let mut inputs = Inputs {
            lanes: vec![hosted_lane(url)],
            local_jobs: vec![local_job("r1", minutes_ago(10), None, RunState::Running)],
            remote_read_at: Some(NOW),
            newest_commit: Some(NOW + 6_000),
            ..Inputs::default()
        };
        assert_eq!(skew_seconds(&inputs), Some(6));
        let runs = collect(&inputs, &settings(), NOW);
        let hosted = runs.iter().find(|r| r.system == RunSystem::Github).unwrap();
        assert!(hosted.skewed);
        assert_eq!(hosted.start, minutes_ago(10));
        assert!(
            runs.iter()
                .filter(|r| r.system == RunSystem::Local)
                .all(|r| !r.skewed)
        );

        inputs.newest_commit = Some(NOW + 5_000);
        assert!(collect(&inputs, &settings(), NOW).iter().all(|r| !r.skewed));
        inputs.newest_commit = None;
        assert_eq!(skew_seconds(&inputs), None);
    }

    #[test]
    fn no_hosted_facts_gives_only_local_rows() {
        let inputs = Inputs {
            local_jobs: vec![local_job("r1", minutes_ago(10), None, RunState::Running)],
            remote_read_at: Some(minutes_ago(30)),
            newest_commit: Some(NOW),
            ..Inputs::default()
        };
        let runs = collect(&inputs, &settings(), NOW);
        assert_eq!(runs.len(), 1);
        assert!(!runs[0].stale && !runs[0].skewed);
        assert_eq!(runs[0].system, RunSystem::Local);
    }
}
