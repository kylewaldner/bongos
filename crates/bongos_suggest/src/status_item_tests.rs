use std::collections::BTreeMap;
use std::rc::Rc;

use bongos_diagram::DiagramSuggestionSettings;
use bongos_diagram::suggest::update_suggest_status;
use bongos_suggest_model::types::SuggestRequest;
use fs::FakeFs;
use gpui::{AppContext as _, TestAppContext};
use http_client::FakeHttpClient;

use super::*;
use crate::process::fake::{FakeHost, FakeTimer};
use crate::session::{ClaudeProgram, Gate, SessionConfig, gate_from};
use crate::{SessionParts, install};

#[test]
fn label_shows_each_state() {
    assert_eq!(label(&SuggestStatus::default()), None);

    let fetching = SuggestStatus {
        fetching: true,
        ..Default::default()
    };
    assert_eq!(label(&fetching).as_deref(), Some("suggesting"));

    let origin = |origin| SuggestStatus {
        origin: Some(origin),
        ..Default::default()
    };
    assert_eq!(
        label(&origin(CandidateOrigin::References)).as_deref(),
        Some("sugg: refs")
    );
    assert_eq!(
        label(&origin(CandidateOrigin::ModelOnly)).as_deref(),
        Some("sugg: model")
    );
    assert_eq!(label(&origin(CandidateOrigin::CallHierarchy)), None);

    let paused = SuggestStatus {
        paused: true,
        ..Default::default()
    };
    assert_eq!(label(&paused).as_deref(), Some("paused"));

    let cap = SuggestStatus {
        calls: 300,
        call_cap: 300,
        spend_usd: 0.42,
        ..Default::default()
    };
    assert_eq!(label(&cap).as_deref(), Some("cap reached  $0.42"));

    let spend = SuggestStatus {
        calls: 3,
        call_cap: 300,
        spend_usd: 0.4249,
        ..Default::default()
    };
    assert_eq!(label(&spend).as_deref(), Some("$0.42"));

    let login = SuggestStatus {
        login_missing: true,
        note: Some("log in".into()),
        ..Default::default()
    };
    assert_eq!(label(&login).as_deref(), Some("no Claude login"));

    let failed = SuggestStatus {
        note: Some("Diagram suggestion failed: the process exited".into()),
        ..Default::default()
    };
    assert_eq!(
        label(&failed).as_deref(),
        Some("Diagram suggestion failed: the process exited")
    );
}

fn install_session(gate: Gate, cx: &mut TestAppContext) -> FakeHost {
    let host = FakeHost::new();
    let parts = SessionParts {
        host: Rc::new(host.clone()),
        timer: Rc::new(FakeTimer::new()),
        gate,
    };
    let fs = FakeFs::new(cx.executor());
    let settings = DiagramSuggestionSettings {
        enabled: true,
        call_cap: 300,
        model: "claude-haiku-5-5".into(),
        local_endpoint: None,
        idle_ms: 600,
        turns_per_process: 30,
        silence_after: 5,
        silence_min_accepted: 1,
    };
    let config = SessionConfig {
        model: settings.model.clone(),
        turns_per_process: 30,
        call_cap: 300,
        idle_shutdown: crate::session::IDLE_SHUTDOWN,
        request_log: None,
        cwd: None,
    };
    cx.update(|cx| {
        install(
            &settings,
            config,
            fs,
            FakeHttpClient::with_404_response(),
            parts,
            cx,
        )
    });
    host
}

fn found() -> Gate {
    Rc::new(|_| {
        Ok(ClaudeProgram {
            program: "/opt/claude".into(),
            env: BTreeMap::new(),
        })
    })
}

#[gpui::test]
fn item_is_hidden_until_suggestions_are_on(cx: &mut TestAppContext) {
    let item = cx.update(|cx| cx.new(SuggestStatusItem::new));
    cx.update(|cx| update_suggest_status(cx, |status| status.paused = true));
    assert_eq!(item.read_with(cx, |item, cx| item.text(cx)), None);
    install_session(found(), cx);
    assert_eq!(
        item.read_with(cx, |item, cx| item.text(cx)).as_deref(),
        Some("paused")
    );
}

#[gpui::test]
fn item_follows_the_status(cx: &mut TestAppContext) {
    install_session(found(), cx);
    let item = cx.update(|cx| cx.new(SuggestStatusItem::new));
    let text = |cx: &mut TestAppContext| item.read_with(cx, |item, cx| item.text(cx));
    assert_eq!(text(cx), None);

    cx.update(|cx| update_suggest_status(cx, |status| status.fetching = true));
    assert_eq!(text(cx).as_deref(), Some("suggesting"));

    cx.update(|cx| {
        update_suggest_status(cx, |status| {
            status.fetching = false;
            status.origin = Some(CandidateOrigin::References);
            status.paused = true;
            status.calls = 300;
            status.call_cap = 300;
            status.spend_usd = 0.42;
        })
    });
    assert_eq!(
        text(cx).as_deref(),
        Some("sugg: refs  paused  cap reached  $0.42")
    );
}

#[gpui::test]
fn item_is_shown_only_while_it_has_text(cx: &mut TestAppContext) {
    install_session(found(), cx);
    let item = cx.update(|cx| cx.new(SuggestStatusItem::new));
    let shown = |cx: &mut TestAppContext| item.read_with(cx, |item, cx| item.is_shown(cx));
    assert!(!shown(cx));
    cx.update(|cx| update_suggest_status(cx, |status| status.fetching = true));
    assert!(shown(cx));
}

#[gpui::test]
async fn no_login_shows_exactly_one_note(cx: &mut TestAppContext) {
    let gate: Gate = Rc::new(|_| Err(gate_from(None, None, "claude").unwrap_err()));
    let host = install_session(gate, cx);
    let item = cx.update(|cx| cx.new(SuggestStatusItem::new));
    for view in 1..=3 {
        let task = cx.update(|cx| {
            cx.global::<GlobalSuggester>().0.clone().suggest(
                SuggestRequest {
                    prompt: "p".into(),
                    model: None,
                    view: Some(view),
                },
                cx,
            )
        });
        assert!(task.await.is_err());
    }
    assert_eq!(host.spawned(), 0);
    let text = item.read_with(cx, |item, cx| item.text(cx));
    assert_eq!(text.as_deref(), Some("no Claude login"));
}
