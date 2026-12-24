//! `bongos records list <name> [--last N] [--since T] [--json]`: the records of one log, read
//! from the project's `main` with no writer. The word hands its arguments to the read mode
//! `records` (the app binary serves it); this module parses them and renders the answer.
//!
//! One line per record: `<seq>  <at>  <fields JSON>`. `--json` prints an array of the records
//! instead. An unknown or empty log prints nothing (`[]` with `--json`) and exits 0. A bad log
//! name or a bad argument is a usage error, exit 2.
//!
//! `--since` takes an RFC 3339 time or an age (`90m`, `36h`, `7d`) back from now.

use bongos_project_repo_model::records::{LogName, Query, RecordLine};
use chrono::{DateTime, Duration, SecondsFormat, Utc};
use clap::Subcommand;
use serde_json::{Value, json};

use super::Command;

/// The name of the read mode that serves the word.
pub const MODE: &str = "records";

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

/// What `records list` asks for.
#[derive(Debug, PartialEq)]
pub struct ListArgs {
    pub name: LogName,
    pub query: Query,
    pub json: bool,
}

/// Parses the arguments after `list`: the log name, then `--last N`, `--since T` and `--json`.
/// `now` is the time an age in `--since` counts back from. An `Err` is a usage error (exit 2).
pub fn parse_list(args: &[String], now: DateTime<Utc>) -> Result<ListArgs, String> {
    let mut words = args.iter();
    let name = words.next().ok_or("name a log: records list <name>")?;
    let name = LogName::parse(name)?;
    let mut last = None;
    let mut since = None;
    let mut json = false;
    while let Some(word) = words.next() {
        match word.as_str() {
            "--json" => json = true,
            "--last" => {
                let value = words.next().ok_or("--last needs a number")?;
                let n = value
                    .parse::<usize>()
                    .map_err(|_| format!("{value:?} is not a number of records"))?;
                last = Some(Query::last(n)?);
            }
            "--since" => {
                let value = words.next().ok_or("--since needs a time")?;
                since = Some(Query::Since(parse_since(value, now)?));
            }
            other => return Err(format!("unknown argument {other}")),
        }
    }
    let query = match (last, since) {
        (Some(_), Some(_)) => return Err("give --last or --since, not both".to_string()),
        (Some(query), None) | (None, Some(query)) => query,
        (None, None) => Query::default(),
    };
    Ok(ListArgs { name, query, json })
}

/// An RFC 3339 time, or an age back from `now`.
fn parse_since(text: &str, now: DateTime<Utc>) -> Result<DateTime<Utc>, String> {
    if let Ok(time) = DateTime::parse_from_rfc3339(text) {
        return Ok(time.with_timezone(&Utc));
    }
    let bad = || format!("{text:?} is neither a time nor an age like 7d");
    let split = text.len().saturating_sub(1);
    if !text.is_char_boundary(split) {
        return Err(bad());
    }
    let (number, unit) = text.split_at(split);
    let number: i64 = number.parse().map_err(|_| bad())?;
    let age = match unit {
        "m" => Duration::minutes(number),
        "h" => Duration::hours(number),
        "d" => Duration::days(number),
        _ => return Err(bad()),
    };
    now.checked_sub_signed(age).ok_or_else(bad)
}

/// The output for `records`: nothing for no records, else one line each (or a JSON array).
pub fn render(records: &[RecordLine], as_json: bool) -> String {
    if as_json {
        let array: Vec<Value> = records
            .iter()
            .map(|record| {
                json!({
                    "seq": record.seq,
                    "at": record.at.to_rfc3339_opts(SecondsFormat::Secs, true),
                    "id": record.id,
                    "fields": record.fields,
                })
            })
            .collect();
        return format!("{}\n", Value::Array(array));
    }
    records
        .iter()
        .map(|record| {
            format!(
                "{}  {}  {}\n",
                record.seq,
                record.at.to_rfc3339_opts(SecondsFormat::Secs, true),
                Value::Object(record.fields.clone()),
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use bongos_project_repo_model::records::select;
    use chrono::TimeZone as _;
    use serde_json::Map;

    use super::*;

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 3, 10, 12, 0, 0).unwrap()
    }

    fn args(words: &[&str]) -> Vec<String> {
        words.iter().map(|word| word.to_string()).collect()
    }

    fn fixture() -> Vec<RecordLine> {
        (1..=4u64)
            .map(|seq| {
                let mut fields = Map::new();
                fields.insert("n".to_string(), json!(seq));
                RecordLine {
                    seq,
                    at: now() - Duration::days(5 - seq as i64),
                    id: format!("id-{seq}"),
                    fields,
                }
            })
            .collect()
    }

    /// What the word prints for `words` over the fixture, as the read mode does.
    fn listed(words: &[&str]) -> Result<String, String> {
        let parsed = parse_list(&args(words), now())?;
        let selected = select(&fixture(), parsed.query, 90, now());
        Ok(render(&selected, parsed.json))
    }

    #[test]
    fn a_list_prints_a_line_per_record() {
        let out = listed(&["deploys", "--last", "200"]).unwrap();
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines.len(), 4);
        assert_eq!(lines[0], "1  2026-03-06T12:00:00Z  {\"n\":1}");
        assert_eq!(lines[3], "4  2026-03-09T12:00:00Z  {\"n\":4}");
    }

    #[test]
    fn last_keeps_the_newest_records() {
        let out = listed(&["deploys", "--last", "2"]).unwrap();
        assert_eq!(out.lines().count(), 2);
        assert!(out.starts_with("3  "));
        let json = listed(&["deploys", "--last", "1", "--json"]).unwrap();
        let array: Value = serde_json::from_str(&json).unwrap();
        assert_eq!(array[0]["seq"], 4);
        assert_eq!(array.as_array().unwrap().len(), 1);
    }

    #[test]
    fn since_takes_a_time_or_an_age() {
        let by_time = listed(&["deploys", "--since", "2026-03-08T12:00:00Z"]).unwrap();
        assert_eq!(by_time.lines().count(), 2);
        assert!(by_time.starts_with("3  "));
        assert_eq!(by_time, listed(&["deploys", "--since", "2d"]).unwrap());
        assert!(parse_list(&args(&["deploys", "--since", "soon"]), now()).is_err());
    }

    #[test]
    fn an_unknown_or_empty_log_prints_nothing() {
        let parsed = parse_list(&args(&["no-such-log"]), now()).unwrap();
        assert_eq!(render(&[], parsed.json), "");
        assert_eq!(render(&[], true), "[]\n");
    }

    #[test]
    fn a_bad_name_or_argument_is_a_usage_error() {
        let error = parse_list(&args(&["Bad_Name"]), now()).unwrap_err();
        assert!(error.contains("invalid log name"), "{error}");
        assert!(parse_list(&args(&["deploys", "--last", "0"]), now()).is_err());
        assert!(parse_list(&args(&["deploys", "--last", "2", "--since", "1d"]), now()).is_err());
        assert!(parse_list(&[], now()).is_err());
    }
}
