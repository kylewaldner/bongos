//! The local backend: the same prompt as the Claude session, posted to an Ollama-style endpoint.
//!
//! Each request is one `POST <endpoint>` with the Ollama `/api/generate` JSON shape and
//! `"stream": false`: `{ "model", "system", "prompt", "stream": false, "format": "json" }`. The
//! answer is `{ "response": "<text>" }`, and the text goes through [`parse_reply`]. Every call
//! counts toward the call cap at zero spend. The request runs inside the returned task, so
//! dropping the task drops the HTTP future and aborts the call.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use anyhow::{Context as _, Result, anyhow};
use bongos_diagram::suggest::{Suggester, update_suggest_status};
use bongos_suggest_model::accept::CallBudget;
use bongos_suggest_model::prompt::{SYSTEM_PROMPT, parse_reply};
use bongos_suggest_model::types::{SuggestReply, SuggestRequest};
use futures::AsyncReadExt as _;
use gpui::{App, Task};
use http_client::{AsyncBody, HttpClient};
use serde::Deserialize;
use serde_json::json;

/// Diagram suggestions from a local model behind an Ollama-style HTTP endpoint.
pub struct LocalSuggester {
    client: Arc<dyn HttpClient>,
    endpoint: String,
    model: String,
    budget: Rc<RefCell<CallBudget>>,
}

#[derive(Deserialize)]
struct GenerateReply {
    response: String,
}

impl LocalSuggester {
    /// A suggester posting to `endpoint` (the full generate URL), using `model` when a request
    /// names none, and allowing `call_cap` calls.
    pub fn new(
        client: Arc<dyn HttpClient>,
        endpoint: impl Into<String>,
        model: impl Into<String>,
        call_cap: u32,
    ) -> Self {
        Self {
            client,
            endpoint: endpoint.into(),
            model: model.into(),
            budget: Rc::new(RefCell::new(CallBudget::new(call_cap))),
        }
    }

    /// The calls made so far; every one has zero spend.
    pub fn budget(&self) -> CallBudget {
        self.budget.borrow().clone()
    }
}

impl Suggester for LocalSuggester {
    fn suggest(&self, req: SuggestRequest, cx: &mut App) -> Task<Result<SuggestReply>> {
        let refused = {
            let mut budget = self.budget.borrow_mut();
            if budget.cap_reached() {
                Some(budget.cap())
            } else {
                // Counted when sent, so a cancelled or failed call still counts.
                budget.record_call(0.0);
                None
            }
        };
        let snapshot = self.budget();
        update_suggest_status(cx, |status| snapshot.fill_status(status));
        if let Some(cap) = refused {
            return Task::ready(Err(anyhow!(
                "diagram suggestions reached their call cap of {cap} (diagram.suggestions.call_cap)"
            )));
        }
        let model = req.model.unwrap_or_else(|| self.model.clone());
        let body = json!({
            "model": model,
            "system": SYSTEM_PROMPT,
            "prompt": req.prompt,
            "stream": false,
            "format": "json",
        })
        .to_string();
        let client = self.client.clone();
        let endpoint = self.endpoint.clone();
        cx.foreground_executor().spawn(async move {
            let mut response = client
                .post_json(&endpoint, AsyncBody::from(body))
                .await
                .context("the local suggestion endpoint could not be reached")?;
            let mut text = String::new();
            response
                .body_mut()
                .read_to_string(&mut text)
                .await
                .context("could not read the local suggestion reply")?;
            if !response.status().is_success() {
                return Err(anyhow!(
                    "the local suggestion endpoint answered {}",
                    response.status()
                ));
            }
            let reply: GenerateReply = serde_json::from_str(&text)
                .context("the local suggestion endpoint's answer is not an Ollama reply")?;
            parse_reply(&reply.response)
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use gpui::TestAppContext;
    use http_client::{FakeHttpClient, Response};

    use super::*;

    const ONE: &str = r#"{"proposals":[{"op":{"op":"set_kind","id":"a","kind":"db"}}]}"#;

    fn request() -> SuggestRequest {
        SuggestRequest {
            prompt: "p".into(),
            model: None,
            view: None,
        }
    }

    fn suggester(client: Arc<http_client::HttpClientWithUrl>, cap: u32) -> LocalSuggester {
        LocalSuggester::new(client, "http://local.test/api/generate", "m", cap)
    }

    #[gpui::test]
    async fn local_reply_parses_into_proposals(cx: &mut TestAppContext) {
        let client = FakeHttpClient::create(|_| async {
            let body = json!({ "response": ONE }).to_string();
            Ok(Response::builder().status(200).body(body.into()).unwrap())
        });
        let local = suggester(client, 5);
        let reply = cx.update(|cx| local.suggest(request(), cx)).await.unwrap();
        assert_eq!(reply.proposals.len(), 1);
        assert_eq!(local.budget().calls(), 1);
        assert_eq!(local.budget().spend_usd(), 0.0);
    }

    #[gpui::test]
    async fn local_http_error_fails_the_request(cx: &mut TestAppContext) {
        let client = FakeHttpClient::create(|_| async {
            Ok(Response::builder().status(500).body("boom".into()).unwrap())
        });
        let local = suggester(client, 5);
        let result = cx.update(|cx| local.suggest(request(), cx)).await;
        assert!(result.is_err());
        assert_eq!(local.budget().calls(), 1);
    }

    #[gpui::test]
    async fn local_call_cap_refuses(cx: &mut TestAppContext) {
        let client = FakeHttpClient::with_200_response();
        let local = suggester(client, 0);
        let result = cx.update(|cx| local.suggest(request(), cx)).await;
        assert!(result.is_err());
        assert_eq!(local.budget().calls(), 0);
    }

    #[gpui::test]
    async fn local_calls_are_published_to_the_status(cx: &mut TestAppContext) {
        let client = FakeHttpClient::create(|_| async {
            let body = json!({ "response": ONE }).to_string();
            Ok(Response::builder().status(200).body(body.into()).unwrap())
        });
        let local = suggester(client, 2);
        for expected in 1..=2 {
            cx.update(|cx| local.suggest(request(), cx)).await.unwrap();
            let status = cx.update(|cx| bongos_diagram::suggest::suggest_status(cx));
            assert_eq!(status.calls, expected);
            assert_eq!(status.call_cap, 2);
            assert_eq!(status.spend_usd, 0.0);
        }
        let refused = cx.update(|cx| local.suggest(request(), cx)).await;
        assert!(refused.is_err());
        let status = cx.update(|cx| bongos_diagram::suggest::suggest_status(cx));
        assert_eq!(status.calls, 2);
        assert_eq!(status.calls, status.call_cap);
    }

    struct SetOnDrop(Arc<AtomicBool>);

    impl Drop for SetOnDrop {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    #[gpui::test]
    async fn local_dropping_the_task_aborts_the_call(cx: &mut TestAppContext) {
        let started = Arc::new(AtomicBool::new(false));
        let dropped = Arc::new(AtomicBool::new(false));
        let client = FakeHttpClient::create({
            let started = started.clone();
            let dropped = dropped.clone();
            move |_| {
                let started = started.clone();
                let guard = SetOnDrop(dropped.clone());
                async move {
                    let _guard = guard;
                    started.store(true, Ordering::SeqCst);
                    futures::future::pending::<()>().await;
                    unreachable!()
                }
            }
        });
        let local = suggester(client, 5);
        let task = cx.update(|cx| local.suggest(request(), cx));
        cx.run_until_parked();
        assert!(started.load(Ordering::SeqCst));
        assert!(!dropped.load(Ordering::SeqCst));
        drop(task);
        cx.run_until_parked();
        assert!(dropped.load(Ordering::SeqCst));
        assert_eq!(local.budget().calls(), 1);
    }
}
