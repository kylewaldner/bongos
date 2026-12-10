//! The text of the `heal` state exporter: the heal log rows as one tab-separated file per month
//! (`heal/log-<YYYY-MM>.tsv`, the month of the row's `at`) and the healer lines as
//! `heal/lines.tsv`. Pure functions; the exporter in the supervision crate reads and writes the
//! rows.
//!
//! A field escapes backslash, tab, newline and carriage return as `\\`, `\t`, `\n` and `\r`, so
//! a row is always one line of tab-separated fields.

use crate::heal::{HealLine, HealLogRow, LOG_PREFIX};
use crate::snapshot::Timestamp;

/// The folder of the snapshot the exporter owns.
pub const EXPORT_FOLDER: &str = "heal";
/// The file of the healer lines, inside [`EXPORT_FOLDER`].
pub const LINES_FILE: &str = "lines.tsv";

const LOG_HEADER: &str = "key\tat\trun\tworkflow\tfailure_key\taction\tclass\tcause\tcost_usd\toutcome\tchange_id\tcommit\tuntested\tfix_rounds\treview_rounds\trecurring";
const LINES_HEADER: &str =
    "workflow\tgeneration\tassigned_at\tnotes_lines\tcontext_peak\tlast_heal";

/// `YYYY-MM` of a Unix-millisecond time, in UTC.
pub fn month_of(at: Timestamp) -> String {
    let days = at.div_euclid(86_400_000);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}")
}

/// The snapshot path of the log file of `month`.
pub fn log_file_name(month: &str) -> String {
    format!("{EXPORT_FOLDER}/log-{month}.tsv")
}

/// Whether `path` is a log file of the snapshot.
pub fn is_log_file(path: &str) -> bool {
    path.strip_prefix(EXPORT_FOLDER)
        .and_then(|rest| rest.strip_prefix("/log-"))
        .is_some_and(|rest| rest.ends_with(".tsv"))
}

/// The snapshot path of the healer lines.
pub fn lines_file_name() -> String {
    format!("{EXPORT_FOLDER}/{LINES_FILE}")
}

fn escape(field: &str) -> String {
    let mut out = String::with_capacity(field.len());
    for c in field.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c => out.push(c),
        }
    }
    out
}

fn unescape(field: &str) -> Result<String, String> {
    let mut out = String::with_capacity(field.len());
    let mut chars = field.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('\\') => out.push('\\'),
            Some('t') => out.push('\t'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            other => return Err(format!("bad escape \\{}", other.unwrap_or(' '))),
        }
    }
    Ok(out)
}

fn row(fields: &[String]) -> String {
    let escaped: Vec<String> = fields.iter().map(|field| escape(field)).collect();
    escaped.join("\t")
}

fn fields_of(line: &str, count: usize, what: &str) -> Result<Vec<String>, String> {
    let fields: Vec<&str> = line.split('\t').collect();
    if fields.len() != count {
        return Err(format!(
            "{what}: expected {count} fields, found {}",
            fields.len()
        ));
    }
    fields.into_iter().map(unescape).collect()
}

fn number<T: std::str::FromStr>(field: &str, name: &str) -> Result<T, String> {
    field
        .parse()
        .map_err(|_| format!("{name} `{field}` is not a number"))
}

fn flag(field: &str, name: &str) -> Result<bool, String> {
    match field {
        "1" => Ok(true),
        "0" => Ok(false),
        _ => Err(format!("{name} `{field}` is not 0 or 1")),
    }
}

/// The log files of `rows` (row key `log/<n>` and row): one `(path, text)` per month, ordered by
/// month, rows ordered by `at` then key.
pub fn log_files(rows: &[(String, HealLogRow)]) -> Vec<(String, String)> {
    let mut sorted: Vec<&(String, HealLogRow)> = rows.iter().collect();
    sorted.sort_by(|a, b| (a.1.at, &a.0).cmp(&(b.1.at, &b.0)));
    let mut files: Vec<(String, String)> = Vec::new();
    for (key, log) in sorted {
        let path = log_file_name(&month_of(log.at));
        if files.last().is_none_or(|(last, _)| *last != path) {
            files.push((path, format!("{LOG_HEADER}\n")));
        }
        let line = row(&[
            key.clone(),
            log.at.to_string(),
            log.run.clone(),
            log.workflow.clone(),
            log.key.clone(),
            log.action.clone(),
            log.class.clone(),
            log.cause.clone(),
            log.cost_usd.to_string(),
            log.outcome.clone(),
            log.change_id.clone().unwrap_or_default(),
            log.commit.clone().unwrap_or_default(),
            u8::from(log.untested).to_string(),
            log.fix_rounds.to_string(),
            log.review_rounds.to_string(),
            u8::from(log.recurring).to_string(),
        ]);
        if let Some((_, text)) = files.last_mut() {
            text.push_str(&line);
            text.push('\n');
        }
    }
    files
}

/// The rows of one log file, with their `log/<n>` keys.
pub fn parse_log(text: &str) -> Result<Vec<(String, HealLogRow)>, String> {
    let mut lines = text.lines();
    if lines.next() != Some(LOG_HEADER) {
        return Err("the heal log file does not start with its header".to_string());
    }
    let mut rows = Vec::new();
    for line in lines.filter(|line| !line.is_empty()) {
        let f = fields_of(line, 16, "heal log row")?;
        if !f[0].starts_with(LOG_PREFIX) {
            return Err(format!("`{}` is not a heal log key", f[0]));
        }
        let optional = |value: &String| (!value.is_empty()).then(|| value.clone());
        rows.push((
            f[0].clone(),
            HealLogRow {
                at: number(&f[1], "at")?,
                run: f[2].clone(),
                workflow: f[3].clone(),
                key: f[4].clone(),
                action: f[5].clone(),
                class: f[6].clone(),
                cause: f[7].clone(),
                cost_usd: number(&f[8], "cost_usd")?,
                outcome: f[9].clone(),
                change_id: optional(&f[10]),
                commit: optional(&f[11]),
                untested: flag(&f[12], "untested")?,
                fix_rounds: number(&f[13], "fix_rounds")?,
                review_rounds: number(&f[14], "review_rounds")?,
                recurring: flag(&f[15], "recurring")?,
                heal_id: None,
            },
        ));
    }
    Ok(rows)
}

/// The healer lines file of `lines` (workflow and line); `None` when there are none.
pub fn lines_text(lines: &[(String, HealLine)]) -> Option<String> {
    if lines.is_empty() {
        return None;
    }
    let mut sorted: Vec<&(String, HealLine)> = lines.iter().collect();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    let mut text = format!("{LINES_HEADER}\n");
    for (workflow, line) in sorted {
        text.push_str(&row(&[
            workflow.clone(),
            line.generation.to_string(),
            line.assigned_at.to_string(),
            line.notes_lines.to_string(),
            line.context_peak.to_string(),
            line.last_heal.map(|at| at.to_string()).unwrap_or_default(),
        ]));
        text.push('\n');
    }
    Some(text)
}

/// The healer lines of a lines file, by workflow.
pub fn parse_lines(text: &str) -> Result<Vec<(String, HealLine)>, String> {
    let mut lines = text.lines();
    if lines.next() != Some(LINES_HEADER) {
        return Err("the healer lines file does not start with its header".to_string());
    }
    let mut out = Vec::new();
    for line in lines.filter(|line| !line.is_empty()) {
        let f = fields_of(line, 6, "healer line")?;
        out.push((
            f[0].clone(),
            HealLine {
                generation: number(&f[1], "generation")?,
                assigned_at: number(&f[2], "assigned_at")?,
                notes_lines: number(&f[3], "notes_lines")?,
                context_peak: number(&f[4], "context_peak")?,
                last_heal: if f[5].is_empty() {
                    None
                } else {
                    Some(number(&f[5], "last_heal")?)
                },
            },
        ));
    }
    Ok(out)
}
