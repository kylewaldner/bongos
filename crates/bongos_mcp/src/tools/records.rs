//! `record_append` and `record_read`: a workflow step appends to and reads the project's record
//! logs through the engine, the way its `record-append` and `record-read` built-ins do.
//!
//! The arguments are checked as the built-ins check theirs, and a refusal reads as the built-in's.
//! The dispatcher offers the tools only to a step while `workflows.records` is on; a handler
//! still refuses a session that is not a step, and the engine refuses "records are off" with the
//! setting off or no sink. The engine is reached through a [`RecordKeeper`]: the app's
//! [`WorkflowEngine`] global unless the host was given another.

use std::rc::Rc;

use bongos_mcp_model::{RecordAppendInput, RecordReadInput, SessionKind, parse_input};
use bongos_project_repo_model::records::{LogName, Query, RecordLine};
use bongos_workflow::WorkflowEngine;
use bongos_workflow::builtin_records::{
    lines_value, name_error_text, read_error_text, refusal_text,
};
use bongos_workflow::project_writes::{RecordReceipt, RecordRefusal};
use chrono::{DateTime, Utc};
use gpui::App;
use serde_json::{Value, json};

use super::{CallOutcome, ToolHost, WriteCall};

/// Where a step's record appends and reads go.
pub trait RecordKeeper {
    fn append(
        &self,
        id: String,
        name: String,
        fields: Value,
        cx: &mut App,
    ) -> gpui::Task<Result<RecordReceipt, RecordRefusal>>;

    fn read(
        &self,
        name: LogName,
        query: Query,
        now: DateTime<Utc>,
        cx: &mut App,
    ) -> gpui::Task<Result<Vec<RecordLine>, String>>;
}

impl RecordKeeper for WorkflowEngine {
    fn append(
        &self,
        id: String,
        name: String,
        fields: Value,
        cx: &mut App,
    ) -> gpui::Task<Result<RecordReceipt, RecordRefusal>> {
        self.append_record(id, name, fields, cx)
    }

    fn read(
        &self,
        name: LogName,
        query: Query,
        now: DateTime<Utc>,
        cx: &mut App,
    ) -> gpui::Task<Result<Vec<RecordLine>, String>> {
        let engine = self.clone();
        cx.spawn(async move |cx| engine.read_records(&name, query, now, cx).await)
    }
}

/// The keeper a step's call goes through; refuses a session that is not a step.
fn keeper(
    host: &ToolHost,
    call: &WriteCall,
    tool: &str,
    cx: &mut gpui::Context<ToolHost>,
) -> Result<Rc<dyn RecordKeeper>, String> {
    if !matches!(call.identity.kind, SessionKind::Step { .. }) {
        return Err(format!("{tool} is for workflow steps"));
    }
    Ok(match host.record_keeper() {
        Some(keeper) => keeper,
        None => Rc::new(
            cx.try_global::<WorkflowEngine>()
                .cloned()
                .ok_or_else(|| "workflows are not running".to_string())?,
        ),
    })
}

fn refuse(message: String) -> gpui::Task<CallOutcome> {
    gpui::Task::ready(CallOutcome::plain(Err(message)))
}

/// `record_append`: appends one line to a record log.
pub fn record_append(
    host: &mut ToolHost,
    call: WriteCall,
    cx: &mut gpui::Context<ToolHost>,
) -> gpui::Task<CallOutcome> {
    let prepared = (|| -> Result<_, String> {
        let input: RecordAppendInput = parse_input(call.input.clone())?;
        Ok((keeper(host, &call, "record_append", cx)?, input))
    })();
    let (keeper, input) = match prepared {
        Ok(prepared) => prepared,
        Err(message) => return refuse(message),
    };
    let id = uuid::Uuid::new_v4().to_string();
    let appending = keeper.append(id, input.name.clone(), Value::Object(input.fields), cx);
    cx.spawn(async move |_, cx| {
        let result = match appending.await {
            Ok(receipt) => Ok(json!({ "seq": receipt.seq, "at": receipt.at })),
            Err(refusal) => Err(cx.update(|cx| refusal_text(&input.name, &refusal, cx))),
        };
        CallOutcome::plain(result)
    })
}

/// `record_read`: reads lines of a record log.
pub fn record_read(
    host: &mut ToolHost,
    call: WriteCall,
    cx: &mut gpui::Context<ToolHost>,
) -> gpui::Task<CallOutcome> {
    let prepared = (|| -> Result<_, String> {
        let input: RecordReadInput = parse_input(call.input.clone())?;
        let keeper = keeper(host, &call, "record_read", cx)?;
        let query = match (input.last, input.since) {
            (Some(_), Some(_)) => {
                return Err("record_read takes at most one of `last` and `since`".to_string());
            }
            (Some(n), None) => Query::last(n)?,
            (None, Some(since)) => Query::Since(
                DateTime::parse_from_rfc3339(since.trim())
                    .map_err(|error| format!("`since` must be an RFC 3339 time: {error}"))?
                    .with_timezone(&Utc),
            ),
            (None, None) => Query::default(),
        };
        Ok((keeper, input.name, query))
    })();
    let (keeper, name, query) = match prepared {
        Ok(prepared) => prepared,
        Err(message) => return refuse(message),
    };
    let log = match LogName::parse(&name) {
        Ok(log) => log,
        Err(error) => {
            let text = name_error_text(&name, &error.to_string(), cx);
            return refuse(text);
        }
    };
    let reading = keeper.read(log, query, Utc::now(), cx);
    cx.spawn(async move |_, cx| {
        let result = match reading.await {
            Ok(lines) => Ok(json!({ "records": lines_value(&lines), "count": lines.len() })),
            Err(error) => Err(cx.update(|cx| read_error_text(&name, error, cx))),
        };
        CallOutcome::plain(result)
    })
}
