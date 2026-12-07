//! The read mode `ledger`: `bongos ledger jobs [--since <time>] [--json]`, `bongos ledger waits
//! [--json]`, `bongos ledger decisions [--json]` and `bongos ledger throughput [--json]`, read
//! through the project's reader with no writer and no window (`bongos --engine-host <id> --read
//! ledger ...`). It shows the state as of the last write of the process that held the writer.
//!
//! `throughput` takes `--hours <n>` for a window of the last n hours instead of the time since
//! the last dispatcher start.
//!
//! `--since` takes an RFC 3339 time or an age (`90m`, `36h`, `7d`) back from now.

use anyhow::{Context as _, Result, bail};
use bongos_engine_host::ReadModes;
use bongos_project_repo::StateReader;
use bongos_unattended_model::decisions::Decision;
use bongos_unattended_model::waiting::render;
use chrono::{DateTime, Duration, Utc};
use gpui::App;
use serde_json::json;
use settings::Settings as _;

use crate::decisions::read_all;
use crate::ledger::{jobs_in, throughput_in, waits_in};
use crate::waiting::{pending_first, waiting_in};
use bongos_unattended_model::throughput::Window;

/// What a `ledger` read says while unattended runs are off.
pub const OFF: &str = "unattended runs are off (unattended_runs.enabled)";

/// Serves the read mode `ledger`.
pub fn register(cx: &mut App) {
    ReadModes::register("ledger", ledger_mode, cx);
}

fn ledger_mode(args: &[String], reader: &StateReader, cx: &mut App) -> Result<String> {
    if !crate::is_enabled(cx) {
        bail!(OFF);
    }
    let kinds = crate::UnattendedRunsSettings::try_get(cx)
        .map(|settings| settings.ledger_throughput_kinds.clone())
        .unwrap_or_default();
    run_counting(args, reader, Utc::now(), &kinds)
}

/// Runs the `ledger` words `args` against `reader`, `now` being the time for `--since`.
pub fn run(args: &[String], reader: &StateReader, now: DateTime<Utc>) -> Result<String> {
    run_counting(args, reader, now, &[])
}

/// [`run`] with the work kinds the throughput report counts (`ledger.throughput_kinds`).
pub fn run_counting(
    args: &[String],
    reader: &StateReader,
    now: DateTime<Utc>,
    kinds: &[String],
) -> Result<String> {
    let Some((word, rest)) = args.split_first() else {
        bail!("ledger needs jobs, waits, decisions or throughput");
    };
    let mut json = false;
    let mut since = None;
    let mut hours = None;
    let mut words = rest.iter();
    while let Some(arg) = words.next() {
        match arg.as_str() {
            "--json" => json = true,
            "--since" if word.as_str() == "jobs" => {
                let value = words.next().context("--since needs a time")?;
                since = Some(parse_since(value, now)?);
            }
            "--hours" if word.as_str() == "throughput" => {
                let value = words.next().context("--hours needs a number")?;
                hours = Some(
                    value
                        .parse::<i64>()
                        .with_context(|| format!("{value:?} is not a number of hours"))?,
                );
            }
            other => bail!("unknown argument {other}"),
        }
    }
    match word.as_str() {
        "jobs" => jobs(reader, since, json),
        "waits" => waits(reader, now, json),
        "decisions" => decisions(reader, json),
        "throughput" => throughput(reader, hours, kinds, now, json),
        other => bail!("unknown ledger word {other}; try jobs, waits, decisions or throughput"),
    }
}

/// An RFC 3339 time, or an age back from `now`.
pub fn parse_since(text: &str, now: DateTime<Utc>) -> Result<DateTime<Utc>> {
    if let Ok(time) = DateTime::parse_from_rfc3339(text) {
        return Ok(time.with_timezone(&Utc));
    }
    let split = text.len().saturating_sub(1);
    let (number, unit) = text.split_at(split);
    let number: i64 = number
        .parse()
        .with_context(|| format!("{text:?} is neither a time nor an age like 7d"))?;
    let age = match unit {
        "m" => Duration::minutes(number),
        "h" => Duration::hours(number),
        "d" => Duration::days(number),
        _ => bail!("{text:?} is neither a time nor an age like 7d"),
    };
    Ok(now - age)
}

fn pretty(value: &serde_json::Value) -> Result<String> {
    Ok(serde_json::to_string_pretty(value)?)
}

fn jobs(reader: &StateReader, since: Option<DateTime<Utc>>, as_json: bool) -> Result<String> {
    let jobs = reader.read(|read| jobs_in(read, since))?;
    if as_json {
        return pretty(&json!({ "schema": "ledger-jobs 1", "jobs": jobs }));
    }
    if jobs.is_empty() {
        return Ok("no jobs\n".to_string());
    }
    let mut out = String::new();
    for job in &jobs {
        out.push_str(&format!(
            "{}  {}  {}  {}  {}  ${:.2}  {} turns  {:.0} min active  {:.0} min waiting\n",
            job.started,
            job.run,
            job.workflow,
            if job.goal.is_empty() {
                &job.subject
            } else {
                &job.goal
            },
            job.outcome.label(),
            job.cost_usd,
            job.turns,
            job.minutes_active,
            job.minutes_waiting,
        ));
        if let Some(failure) = &job.failure {
            out.truncate(out.trim_end().len());
            out.push_str(&format!("  {}\n", failure.reason));
        }
    }
    Ok(out)
}

fn waits(reader: &StateReader, now: DateTime<Utc>, as_json: bool) -> Result<String> {
    let (rows, history) = reader.read(|read| Ok((waiting_in(read)?, waits_in(read, None)?)))?;
    if as_json {
        return pretty(&json!({ "schema": "ledger-waits 1", "waiting": rows, "waits": history }));
    }
    Ok(render(&rows, now))
}

fn decisions(reader: &StateReader, as_json: bool) -> Result<String> {
    let decisions: Vec<Decision> = pending_first(reader.read(read_all)?);
    if as_json {
        return pretty(&json!({
            "schema": "ledger-decisions 1",
            "decisions": decisions.iter().map(|decision| json!({
                "id": decision.id,
                "question": decision.question,
                "default": decision.default,
                "options": decision.options,
                "run": decision.run,
                "task": decision.task,
                "at": decision.at,
                "status": decision.status.label(),
            })).collect::<Vec<_>>(),
        }));
    }
    if decisions.is_empty() {
        return Ok("no decisions\n".to_string());
    }
    let mut out = String::new();
    for decision in &decisions {
        out.push_str(&format!(
            "{}  {}  {} -> {}\n",
            decision.id,
            decision.status.label(),
            decision.question.trim(),
            decision.default.trim()
        ));
    }
    Ok(out)
}

fn throughput(
    reader: &StateReader,
    hours: Option<i64>,
    kinds: &[String],
    now: DateTime<Utc>,
    as_json: bool,
) -> Result<String> {
    let window = hours.map(|hours| Window::last_hours(hours, now));
    let report = reader.read(|read| throughput_in(read, window, kinds, now))?;
    if as_json {
        return pretty(&json!({ "schema": "ledger-throughput 1", "report": report }));
    }
    Ok(report.render())
}
