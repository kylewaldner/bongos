//! `bongos records list <name> [--last N] [--since T] [--json]`: the records of one log, read
//! from the project's `main` with no writer. The word hands its arguments to the read mode
//! `records` (the app binary serves it); this module parses them and renders the answer.
//!
//! One line per record: `<seq>  <at>  <fields JSON>`. `--json` prints an array of the records
//! instead. An unknown or empty log prints nothing (`[]` with `--json`) and exits 0. A bad log
//! name or a bad argument is a usage error, exit 2.
//!
//! `--since` takes an RFC 3339 time or an age (`90m`, `36h`, `7d`) back from now.

use clap::Subcommand;

use super::Command;

pub use bongos_engine_protocol::records_list::{ListArgs, MODE, parse_list, render};

#[derive(Subcommand, Debug)]
pub(super) enum RecordsWord {
    /// The records of a log, oldest first: sequence number, time and fields.
    List {
        /// The log, like `deploys`.
        name: String,
        /// Only the newest N records (1 to 200; 20 when neither `--last` nor `--since` is given).
        #[arg(long, value_name = "N")]
        last: Option<usize>,
        /// Only the records at or after a time: RFC 3339 or an age like `7d`.
        #[arg(long, value_name = "time")]
        since: Option<String>,
        /// Print the records as a JSON array.
        #[arg(long)]
        json: bool,
    },
}

impl RecordsWord {
    /// The read command: the mode, the verb and the arguments as written.
    pub(super) fn command(&self) -> Command {
        let RecordsWord::List {
            name,
            last,
            since,
            json,
        } = self;
        let mut args = vec![MODE.to_string(), "list".to_string(), name.clone()];
        if let Some(last) = last {
            args.extend(["--last".to_string(), last.to_string()]);
        }
        if let Some(since) = since {
            args.extend(["--since".to_string(), since.clone()]);
        }
        if *json {
            args.push("--json".to_string());
        }
        Command::Read(args)
    }
}
