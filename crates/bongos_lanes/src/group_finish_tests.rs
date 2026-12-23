use std::sync::Mutex;

use anyhow::{Result, anyhow};
use bongos_lanes_model::TaskId;
use bongos_workflow::StartRequest;
use futures::FutureExt as _;
use futures::future::LocalBoxFuture;

use super::{FinishHost, FinishStart, start_finish};
use crate::group_job_request;

struct FakeHost {
    /// No dispatcher runs here and the records are local.
    direct: bool,
    request: Option<StartRequest>,
    request_fails: bool,
    start_fails: bool,
    record_fails: bool,
    calls: Mutex<Vec<String>>,
}

impl Default for FakeHost {
    fn default() -> Self {
        Self {
            direct: true,
            request: None,
            request_fails: false,
            start_fails: false,
            record_fails: false,
            calls: Mutex::default(),
        }
    }
}

impl FinishHost for FakeHost {
    fn direct(&self, group: &str) -> LocalBoxFuture<'_, Result<bool>> {
        self.calls.lock().unwrap().push(format!("direct {group}"));
        let direct = self.direct;
        async move { Ok(direct) }.boxed_local()
    }

    fn request(&self, group: &str) -> LocalBoxFuture<'_, Result<Option<StartRequest>>> {
        self.calls.lock().unwrap().push(format!("request {group}"));
        let answer = if self.request_fails {
            Err(anyhow!("a child is open"))
        } else {
            Ok(self.request.clone())
        };
        async move { answer }.boxed_local()
    }

    fn start(&self, request: StartRequest) -> LocalBoxFuture<'_, Result<String>> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("start {}", request.workflow.unwrap_or_default()));
        let answer = if self.start_fails {
            Err(anyhow!("refused"))
        } else {
            Ok("run-1".to_string())
        };
        async move { answer }.boxed_local()
    }

    fn started(&self, group: &str, run: &str) -> LocalBoxFuture<'_, Result<()>> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("started {group} {run}"));
        let answer = if self.record_fails {
            Err(anyhow!("no store"))
        } else {
            Ok(())
        };
        async move { answer }.boxed_local()
    }
}

fn request() -> StartRequest {
    group_job_request(&TaskId::new("g1"), "finish-flow", "/repo".into(), "group/x")
}

#[gpui::test]
async fn a_finish_is_started_and_recorded(_cx: &mut gpui::TestAppContext) {
    let host = FakeHost {
        request: Some(request()),
        ..Default::default()
    };
    assert!(matches!(
        start_finish(&host, "g1").await.unwrap(),
        FinishStart::Started
    ));
    assert_eq!(
        *host.calls.lock().unwrap(),
        [
            "direct g1",
            "request g1",
            "start finish-flow",
            "started g1 run-1"
        ]
    );
}

#[gpui::test]
async fn a_dispatcher_here_or_remote_records_leave_the_request_for_the_lanes(
    _cx: &mut gpui::TestAppContext,
) {
    let host = FakeHost {
        direct: false,
        request: Some(request()),
        ..Default::default()
    };
    assert!(matches!(
        start_finish(&host, "g1").await.unwrap(),
        FinishStart::Left
    ));
    assert_eq!(*host.calls.lock().unwrap(), ["direct g1"]);
}

#[gpui::test]
async fn a_group_with_no_finish_workflow_starts_nothing(_cx: &mut gpui::TestAppContext) {
    let host = FakeHost::default();
    assert!(matches!(
        start_finish(&host, "g1").await.unwrap(),
        FinishStart::Left
    ));
    assert_eq!(*host.calls.lock().unwrap(), ["direct g1", "request g1"]);
}

#[gpui::test]
async fn a_refused_request_or_start_is_an_error_and_records_nothing(
    _cx: &mut gpui::TestAppContext,
) {
    let host = FakeHost {
        request_fails: true,
        ..Default::default()
    };
    assert!(start_finish(&host, "g1").await.is_err());
    let host = FakeHost {
        request: Some(request()),
        start_fails: true,
        ..Default::default()
    };
    assert!(start_finish(&host, "g1").await.is_err());
    assert_eq!(
        *host.calls.lock().unwrap(),
        ["direct g1", "request g1", "start finish-flow"]
    );
}

#[gpui::test]
async fn a_started_run_whose_record_is_not_written_is_reported(_cx: &mut gpui::TestAppContext) {
    let host = FakeHost {
        request: Some(request()),
        record_fails: true,
        ..Default::default()
    };
    match start_finish(&host, "g1").await.unwrap() {
        FinishStart::Unrecorded { run, error } => {
            assert_eq!(run, "run-1");
            assert_eq!(error.to_string(), "no store");
        }
        other => panic!("expected an unrecorded start, got {other:?}"),
    }
}
