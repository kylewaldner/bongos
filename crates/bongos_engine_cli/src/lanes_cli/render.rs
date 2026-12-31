//! The plain-text and JSON rendering of the answers the lanes words print.

use std::fmt::Write as _;

use serde_json::Value;

use super::*;

pub(super) fn render_lane_reply(verb: &str, reply: Value, as_json: bool) -> Result<String, String> {
    if verb == "status" {
        let doc = reply
            .get("status")
            .cloned()
            .ok_or_else(|| "the engine host sent no lanes status".to_string())?;
        if doc.get("schema").and_then(Value::as_str) != Some(STATUS_SCHEMA) {
            return Err(format!(
                "the engine host's lanes status is not {STATUS_SCHEMA}; use the same bongos version as the host"
            ));
        }
        return Ok(if as_json {
            serde_json::to_string_pretty(&doc).map_err(|error| error.to_string())?
        } else {
            render_status(&doc)
        });
    }
    if as_json {
        // The picker's document, as the read mode prints it with no writer.
        let doc = match verb {
            "dry-run" | "pick" => reply.get("pick").unwrap_or(&reply),
            _ => &reply,
        };
        return serde_json::to_string_pretty(doc).map_err(|error| error.to_string());
    }
    message_of(&reply)
}

/// The text or JSON of the document `found` of the answer of a listing command; a document that
/// is missing or names another schema comes from a host of another version.
pub(super) fn render_document(
    doc: Doc,
    found: Option<&Value>,
    as_json: bool,
) -> Result<String, String> {
    let schema = doc.schema();
    let document = found.ok_or_else(|| {
        format!(
            "the engine host sent no {schema} document; use the same bongos version as the host"
        )
    })?;
    if document.get("schema").and_then(Value::as_str) != Some(schema) {
        return Err(format!(
            "the engine host's document is not {schema}; use the same bongos version as the host"
        ));
    }
    if as_json {
        serde_json::to_string_pretty(document).map_err(|error| error.to_string())
    } else {
        Ok(doc.render(document))
    }
}

/// Runs the read mode `args` (its name first) that prints a listing's document with no writer.
pub(super) fn read_document(
    env: &dyn Env,
    project: &ProjectRef,
    args: &[String],
    doc: Option<Doc>,
    as_json: bool,
) -> Outcome {
    let output = match env.read_mode(project, args) {
        Ok(output) => output,
        Err(text) => return Outcome::fail(ExitClass::Refused, text),
    };
    let Some(doc) = doc.filter(|_| output.code == EXIT_DONE) else {
        return Outcome {
            code: output.code,
            stdout: output.stdout,
            stderr: output.stderr,
        };
    };
    let parsed: Result<Value, _> = serde_json::from_str(&output.stdout);
    let rendered = match parsed {
        Ok(document) => render_document(doc, Some(&document), as_json),
        Err(error) => Err(format!("reading the read mode's document: {error}")),
    };
    match rendered {
        Ok(text) => Outcome {
            code: EXIT_DONE,
            stdout: line(text),
            stderr: output.stderr,
        },
        Err(text) => Outcome::fail(ExitClass::Protocol, text),
    }
}

pub(super) fn text_of<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

/// The plain text of a `pools-status 1` document.
pub fn render_pools(doc: &Value) -> String {
    let mut out = String::new();
    let pools = doc["pools"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    if pools.is_empty() {
        return "no pools".to_string();
    }
    for pool in pools {
        let holds = pool["holds"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let waiters = pool["waiters"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        writeln!(
            out,
            "{} ({}, {}, size {}): {} held, {} waiting",
            text_of(pool, "name").unwrap_or("?"),
            text_of(pool, "scope").unwrap_or("?"),
            text_of(pool, "kind").unwrap_or("?"),
            pool["size"].as_u64().unwrap_or(0),
            holds.len(),
            waiters.len(),
        )
        .ok();
        for hold in holds {
            writeln!(
                out,
                "  held {}  {}",
                text_of(hold, "id").unwrap_or("?"),
                text_of(hold, "holder").unwrap_or("?"),
            )
            .ok();
        }
        for waiter in waiters {
            writeln!(
                out,
                "  waiting {}  {}",
                waiter["position"].as_u64().unwrap_or(0),
                text_of(waiter, "holder").unwrap_or("?"),
            )
            .ok();
        }
    }
    out.trim_end().to_string()
}

/// The plain text of a `queue-items 1` document.
pub fn render_queue_items(doc: &Value) -> String {
    let mut out = String::new();
    let items = doc["items"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    if items.is_empty() {
        return "no items".to_string();
    }
    for item in items {
        let fields: Vec<String> = item["fields"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(name, value)| format!("{name}={}", value.as_str().unwrap_or_default()))
            .collect();
        let mut row = format!(
            "{}  {}  attempts {}",
            text_of(item, "ref").unwrap_or("?"),
            text_of(item, "state").unwrap_or("?"),
            item["attempts"].as_u64().unwrap_or(0),
        );
        if let Some(run) = item["claim"].get("run").and_then(Value::as_str) {
            write!(row, "  run {run}").ok();
        }
        if !fields.is_empty() {
            write!(row, "  {}", fields.join(" ")).ok();
        }
        if let Some(why) = item["ended"].get("why").and_then(Value::as_str) {
            write!(row, "  ({why})").ok();
        }
        // What the links make the item wait on or hold back, when the writer says.
        if let Some(reasons) = text_of(item, "text") {
            write!(row, "  {reasons}").ok();
        }
        writeln!(out, "{row}").ok();
    }
    out.trim_end().to_string()
}

/// The plain text of a `triggers 1` document.
pub fn render_triggers(doc: &Value) -> String {
    let mut out = String::new();
    let triggers = doc["triggers"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    if triggers.is_empty() {
        return "no triggers".to_string();
    }
    for trigger in triggers {
        let mut row = format!(
            "{}  {}",
            text_of(trigger, "name").unwrap_or("?"),
            text_of(&trigger["on"], "kind").unwrap_or("?"),
        );
        if let Some(next) = text_of(trigger, "next_slot") {
            write!(row, "  next {next}").ok();
        }
        if trigger["firing"].as_bool() == Some(true) {
            write!(row, "  firing now").ok();
        }
        match text_of(trigger, "last_result") {
            Some(result) => {
                write!(row, "  last: {result}").ok();
                if let Some(fired) = text_of(trigger, "last_fired") {
                    write!(row, " at {fired}").ok();
                }
            }
            None => {
                write!(row, "  never fired").ok();
            }
        }
        writeln!(out, "{row}").ok();
    }
    out.trim_end().to_string()
}

/// The plain-text status of a `lanes-status 1` document.
pub fn render_status(doc: &Value) -> String {
    let mut out = String::new();
    let header = &doc["header"];
    let count = |key: &str| header[key].as_u64().unwrap_or(0);
    writeln!(
        out,
        "lanes: {} (dispatcher {}): {} running, {} idle, {} waiting, {} paused, {} stopped, {} halted",
        count("lanes"),
        header["dispatcher"].as_str().unwrap_or("unknown"),
        count("running"),
        count("idle"),
        count("waiting"),
        count("paused"),
        count("stopped"),
        count("halted"),
    )
    .ok();
    if let Some(split) = doc.get("master_split") {
        let _ = split;
        writeln!(
            out,
            "master is split: every landing waits until a person runs project: resolve split"
        )
        .ok();
    }
    for lane in doc["lanes"].as_array().into_iter().flatten() {
        let text = |key: &str| lane[key].as_str();
        let mut row = format!(
            "{}  {}",
            text("id").unwrap_or("?"),
            text("state").unwrap_or("?")
        );
        if let Some(task) = text("task") {
            write!(row, "  {task}").ok();
            if let Some(goal) = text("goal") {
                write!(row, " ({goal})").ok();
            }
        }
        if let Some(run) = text("run") {
            write!(row, "  run {run}").ok();
            if let Some(workflow) = text("workflow") {
                write!(row, " of {workflow}").ok();
            }
            if let Some(lifecycle) = text("run_lifecycle") {
                write!(row, " ({lifecycle})").ok();
            }
        }
        if let Some(reason) = text("reason") {
            write!(row, "  {reason}").ok();
        }
        write!(
            row,
            "  {} jobs done",
            lane["jobs_done"].as_u64().unwrap_or(0)
        )
        .ok();
        writeln!(out, "{row}").ok();
    }
    for wait in doc["fix_waits"].as_array().into_iter().flatten() {
        if let Some(wait) = wait.as_str() {
            writeln!(out, "fix {wait}").ok();
        }
    }
    out.trim_end().to_string()
}
