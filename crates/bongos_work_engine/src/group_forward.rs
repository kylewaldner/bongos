//! Group run record commands as they travel from a window that does not hold the project's state
//! writer to the process that does.
//!
//! A client sends a [`GroupRequest`] as a `groups` extension command; the writer answers it with
//! [`serve`] on the project's [`GroupStore`]. Records cross as their TOML bodies, as the stores
//! hold them (a TOML datetime does not survive a JSON value). A process that gave the writer up
//! registers a [`GroupForwarder`] for the project with [`GroupForwarders::set`]; none registered
//! means this process reads and writes the records itself.

use std::collections::BTreeMap;
use std::sync::Arc;

use anyhow::{Context as _, Result};
use bongos_work_model::groups::{GroupOp, GroupRecord, GroupRefusal};
use futures::future::BoxFuture;
use gpui::{App, Global};
use serde::{Deserialize, Serialize};

use crate::group_store::{GroupStore, parse_record, record_body};

/// The namespace of the host command.
pub const GROUPS_NAMESPACE: &str = "groups";

/// What a client asks of the records of one group.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "call", rename_all = "kebab-case")]
pub enum GroupCall {
    /// The record.
    Read,
    /// Applies `op` to the record as the writer finds it.
    Apply { op: GroupOp },
}

/// A command for the records of the group `group` of the project `project`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupRequest {
    pub project: String,
    pub group: String,
    #[serde(flatten)]
    pub call: GroupCall,
}

/// The writer's answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GroupReply {
    /// The record, as its TOML body.
    Record { body: String },
    /// What an op did: the record it wrote (or found), or why it was refused.
    Applied {
        result: Result<String, GroupRefusal>,
    },
}

impl GroupReply {
    pub fn to_value(&self) -> Result<serde_json::Value> {
        serde_json::to_value(self).context("serializing a groups reply")
    }

    pub fn from_value(value: serde_json::Value) -> Result<Self> {
        serde_json::from_value(value).context("reading a groups reply")
    }

    /// The record of a [`GroupReply::Record`] answer.
    pub fn into_record(self) -> Result<GroupRecord> {
        match self {
            GroupReply::Record { body } => parse_record(&body),
            GroupReply::Applied { .. } => anyhow::bail!("the host answered a read with a write"),
        }
    }

    /// The transition of a [`GroupReply::Applied`] answer.
    pub fn into_transition(self) -> Result<bongos_work_model::groups::Transition> {
        match self {
            GroupReply::Applied { result } => match result {
                Ok(body) => Ok(Ok(parse_record(&body)?)),
                Err(refusal) => Ok(Err(refusal)),
            },
            GroupReply::Record { .. } => anyhow::bail!("the host answered a write with a read"),
        }
    }
}

/// Answers `call` on the record of `group` in `store`, in the process that holds the writer.
pub async fn serve(store: &GroupStore, group: &str, call: GroupCall) -> Result<GroupReply> {
    match call {
        GroupCall::Read => Ok(GroupReply::Record {
            body: record_body(&store.read(group).await?)?,
        }),
        GroupCall::Apply { op } => {
            let result = match store.apply(group, |record| op.decide(record)).await? {
                Ok(record) => Ok(record_body(&record)?),
                Err(refusal) => Err(refusal),
            };
            Ok(GroupReply::Applied { result })
        }
    }
}

/// Sends a request payload to the process that holds the writer.
pub type GroupForwarder =
    Arc<dyn Fn(serde_json::Value) -> BoxFuture<'static, Result<serde_json::Value>> + Send + Sync>;

/// The forwarders of the projects whose writer is in another process, by project id.
#[derive(Default)]
pub struct GroupForwarders(BTreeMap<String, GroupForwarder>);

impl Global for GroupForwarders {}

impl GroupForwarders {
    /// From now on this process does not hold the writer of `project`.
    pub fn set(project: &str, forwarder: GroupForwarder, cx: &mut App) {
        cx.default_global::<Self>()
            .0
            .insert(project.to_string(), forwarder);
    }

    /// This process holds the writer of `project` again.
    pub fn clear(project: &str, cx: &mut App) {
        cx.default_global::<Self>().0.remove(project);
    }

    /// The forwarder of `project`; `None` while this process holds its writer.
    pub fn get(project: &str, cx: &App) -> Option<GroupForwarder> {
        cx.try_global::<Self>()?.0.get(project).cloned()
    }
}

#[cfg(test)]
#[path = "group_forward_tests.rs"]
mod tests;
