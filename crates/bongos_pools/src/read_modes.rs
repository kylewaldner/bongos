//! The read modes of `bongos queue list`, `bongos trigger list` and `bongos pool status` for a
//! project whose writer no process holds: `bongos --engine-host <id> --read <mode>` opens the
//! project's store for reading only, so nothing starts and nothing is written. Each mode prints
//! the same document the writer's command answers with (`queue-items 1`, `triggers 1`,
//! `pools-status 1`), which the command line renders; they show the state as of the last write of
//! the process that held the writer, and a trigger's next slot is not told.
//!
//! - `queues [--queue <name>] [--state <state>]`
//! - `triggers`: the triggers of the verified commit with their records.
//! - `pools`: the project's pools and, when the machine store has a file, the machine's.

use std::collections::BTreeMap;

use anyhow::{Context as _, Result, anyhow, bail};
use bongos_engine_host::{ReadModes, ReadProject};
use bongos_pools_model::{PoolTable, QUEUES_NAMESPACE, parse_triggers};
use bongos_project_repo::{Git, StateReader};
use bongos_project_repo_model::layout::DEFINITIONS_DIR;
use gpui::{App, AppContext as _, Task};
use settings::Settings as _;

use crate::host_commands::{
    POOLS_OFF, check_state, item_reasons, pools_doc, queue_items_doc_with, triggers_doc,
};
use crate::machine_store::{LockWait, MACHINE_FILE, MachineStore, machine_store_dir};
use crate::project_store::read_project_table;
use crate::queues::{RemoteQueues, read_all_items};
use crate::store::StoreContext;
use crate::triggers::{TriggerRecord, read_all_records};
use crate::{PoolsSettings, QueuesSettings, TRIGGERS_FILE};

/// Serves the read modes `queues`, `triggers` and `pools`.
pub fn register(cx: &mut App) {
    ReadModes::register_async("queues", queues_mode, cx);
    ReadModes::register_async("triggers", triggers_mode, cx);
    ReadModes::register("pools", pools_mode, cx);
}

fn enabled(cx: &App) -> Result<()> {
    if PoolsSettings::try_get(cx).is_some_and(|settings| settings.enabled) {
        Ok(())
    } else {
        bail!(POOLS_OFF)
    }
}

fn project(cx: &App) -> Result<String> {
    ReadProject::get(cx)
        .map(|location| location.id)
        .context("no project is open for this read")
}

#[derive(Debug, Default, PartialEq, Eq)]
struct QueueArgs {
    queue: Option<String>,
    state: Option<String>,
}

fn parse_queue_args(args: &[String]) -> Result<QueueArgs> {
    let mut parsed = QueueArgs::default();
    let mut words = args.iter();
    while let Some(word) = words.next() {
        let slot = match word.as_str() {
            "--queue" => &mut parsed.queue,
            "--state" => &mut parsed.state,
            other => bail!("unknown argument {other}"),
        };
        *slot = Some(
            words
                .next()
                .with_context(|| format!("{word} needs a value"))?
                .clone(),
        );
    }
    Ok(parsed)
}

fn no_args(args: &[String]) -> Result<()> {
    match args.first() {
        Some(other) => bail!("unknown argument {other}"),
        None => Ok(()),
    }
}

fn queues_mode(args: &[String], reader: &StateReader, cx: &mut App) -> Task<Result<String>> {
    let prepared = (|| {
        enabled(cx)?;
        let args = parse_queue_args(args)?;
        check_state(args.state.as_deref())?;
        let items = reader.read(|read| read_all_items(&read.kv(QUEUES_NAMESPACE)))?;
        let location = ReadProject::get(cx).context("no project is open for this read")?;
        let links = QueuesSettings::try_get(cx).is_some_and(|settings| settings.links);
        // The retry rounds of the remote authority's repair rule, while retries are on.
        let retry_rounds = cx
            .try_global::<RemoteQueues>()
            .and_then(|remotes| remotes.get(&location.id))
            .and_then(|store| store.retry_rounds());
        Ok((args, items, location, links, retry_rounds))
    })();
    let (args, items, location, links, retry_rounds) = match prepared {
        Ok(prepared) => prepared,
        Err(error) => return Task::ready(Err(error)),
    };
    cx.background_spawn(async move {
        // With links on, what the items wait on and hold back, over the graph the lanes load; when
        // none can be loaded the items are listed without reasons.
        let reasons = if links {
            match bongos_lanes::read_modes::load(&location, 0).await {
                Ok(loaded) => Some(item_reasons(&loaded.graph, &items)),
                Err(error) => {
                    log::warn!("queue list: no task graph for the links: {error:#}");
                    None
                }
            }
        } else {
            None
        };
        let doc = queue_items_doc_with(
            &location.id,
            &items,
            args.queue.as_deref(),
            args.state.as_deref(),
            reasons.as_ref(),
            &chrono::Local,
            retry_rounds,
        )?;
        Ok(serde_json::to_string_pretty(&doc)?)
    })
}

fn pools_mode(args: &[String], reader: &StateReader, cx: &mut App) -> Result<String> {
    enabled(cx)?;
    no_args(args)?;
    let (project_table, _) = reader.read(read_project_table)?;
    let machine = machine_table(cx)?;
    let doc = pools_doc(&project(cx)?, &project_table, &machine);
    Ok(serde_json::to_string_pretty(&doc)?)
}

/// The machine's pools as `machine.toml` has them; none when the machine has no store yet.
fn machine_table(cx: &App) -> Result<PoolTable> {
    let dir = machine_store_dir(PoolsSettings::get_global(cx));
    if !dir.join(MACHINE_FILE).exists() {
        return Ok(PoolTable::default());
    }
    let context = StoreContext::this_process().context("this process's start time is unknown")?;
    Ok(MachineStore::open(dir, context, LockWait::once())?
        .read_file()?
        .table)
}

fn triggers_mode(args: &[String], reader: &StateReader, cx: &mut App) -> Task<Result<String>> {
    let prepared = (|| {
        enabled(cx)?;
        no_args(args)?;
        let location = ReadProject::get(cx).context("no project is open for this read")?;
        let records: BTreeMap<String, TriggerRecord> =
            reader.read(read_all_records)?.into_iter().collect();
        let verified = reader.read(|read| read.verified_commit())?;
        Ok((location, records, verified))
    })();
    let (location, records, verified) = match prepared {
        Ok(prepared) => prepared,
        Err(error) => return Task::ready(Err(error)),
    };
    cx.spawn(async move |_| {
        let text = match verified {
            Some(commit) => {
                let git = Git::locate().map_err(|error| anyhow!("{error}"))?;
                let path = format!("{DEFINITIONS_DIR}/{TRIGGERS_FILE}");
                let repository = &location.repository;
                let listed = git
                    .run(
                        repository,
                        &["ls-tree", "--name-only", &commit, "--", &path],
                    )
                    .await?;
                if listed.trim().is_empty() {
                    String::new()
                } else {
                    git.run(repository, &["show", &format!("{commit}:{path}")])
                        .await?
                }
            }
            None => String::new(),
        };
        let decls = parse_triggers(&text)
            .map(|parsed| parsed.decls)
            .unwrap_or_default();
        let doc = triggers_doc(&location.id, &decls, &records, &|_| None);
        Ok(serde_json::to_string_pretty(&doc)?)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_arguments_are_a_queue_and_a_state() {
        let words =
            |text: &str| -> Vec<String> { text.split_whitespace().map(str::to_string).collect() };
        assert_eq!(
            parse_queue_args(&words("--queue fixes --state open")).unwrap(),
            QueueArgs {
                queue: Some("fixes".to_string()),
                state: Some("open".to_string()),
            }
        );
        assert_eq!(parse_queue_args(&[]).unwrap(), QueueArgs::default());
        assert!(parse_queue_args(&words("--queue")).is_err());
        assert!(parse_queue_args(&words("--bogus x")).is_err());
        assert!(no_args(&words("--json")).is_err());
    }
}
