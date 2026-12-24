//! The read mode `records`: `bongos records list <name> [--last N] [--since T] [--json]`, read
//! from the project's `main` through the project's repository with no writer and no window
//! (`bongos --engine-host <id> --read records list ...`). The arguments are parsed and the answer
//! rendered by `bongos_engine_cli::lanes_cli::records_cli`; a usage error exits 2.

use anyhow::{Context as _, Result, anyhow};
use bongos_engine_cli::lanes_cli::records_cli::{ListArgs, MODE, parse_list, render};
use bongos_project_repo::{Git, ProjectRepo, StateReader};
use bongos_workflow::documents_source::RepoDocumentsSource;
use bongos_workflow::records_read::read;
use chrono::Utc;
use gpui::{App, Task};

use crate::{ReadExit, ReadModes, ReadProject};

/// The exit code of a usage error.
const USAGE: i32 = 2;

/// Serves the read mode `records`.
pub fn register(cx: &mut App) {
    ReadModes::register_async(MODE, records_mode, cx);
}

fn usage(message: impl Into<String>) -> anyhow::Error {
    anyhow::Error::new(ReadExit::message(USAGE, message))
}

fn records_mode(args: &[String], _reader: &StateReader, cx: &mut App) -> Task<Result<String>> {
    let now = Utc::now();
    let prepared = (|| {
        let Some((verb, rest)) = args.split_first() else {
            return Err(usage("records needs a verb: list"));
        };
        if verb != "list" {
            return Err(usage(format!("unknown records word {verb}; try list")));
        }
        let parsed = parse_list(rest, now).map_err(usage)?;
        let location = ReadProject::get(cx).context("no project is open for this read")?;
        let git = Git::locate().map_err(|error| anyhow!("{error}"))?;
        Ok((parsed, ProjectRepo::new(location, git)))
    })();
    let (ListArgs { name, query, json }, repo) = match prepared {
        Ok(prepared) => prepared,
        Err(error) => return Task::ready(Err(error)),
    };
    cx.spawn(async move |cx| {
        let source = RepoDocumentsSource::new(repo);
        let records = read(&source, &name, query, now, cx)
            .await
            .map_err(|error| anyhow!(error))?;
        Ok(render(&records, json))
    })
}
