use std::collections::BTreeMap;

use bongos_diagram::suggest::{
    GlobalCandidateSource, GlobalContextSource, GlobalSuggester, GlobalTitleSource, suggest_status,
};
use bongos_suggest_model::types::SuggestRequest;
use fs::FakeFs;
use gpui::TestAppContext;
use http_client::FakeHttpClient;

use super::*;
use crate::process::fake::{FakeHost, FakeTimer};
use crate::session::ClaudeProgram;

fn settings(local_endpoint: Option<&str>) -> DiagramSuggestionSettings {
    DiagramSuggestionSettings {
        enabled: true,
        call_cap: 300,
        model: "claude-haiku-5-5".into(),
        local_endpoint: local_endpoint.map(str::to_string),
        idle_ms: 600,
        turns_per_process: 30,
        silence_after: 5,
        silence_min_accepted: 1,
    }
}

fn config() -> SessionConfig {
    SessionConfig {
        model: "claude-haiku-5-5".into(),
        turns_per_process: 30,
        call_cap: 300,
        idle_shutdown: crate::session::IDLE_SHUTDOWN,
        request_log: None,
        cwd: None,
    }
}

fn parts(host: &FakeHost, timer: &FakeTimer) -> SessionParts {
    SessionParts {
        host: Rc::new(host.clone()),
        timer: Rc::new(timer.clone()),
        gate: Rc::new(|_| {
            Ok(ClaudeProgram {
                program: "/opt/claude".into(),
                env: BTreeMap::new(),
            })
        }),
    }
}

#[gpui::test]
async fn init_with_a_fake_process_registers_one_session(cx: &mut TestAppContext) {
    let host = FakeHost::new();
    let timer = FakeTimer::new();
    let fs = FakeFs::new(cx.executor());
    let sessions = cx.update(|cx| {
        install(
            &settings(None),
            config(),
            fs,
            FakeHttpClient::with_404_response(),
            parts(&host, &timer),
            cx,
        )
    });
    assert_eq!(sessions, 1);
    cx.update(|cx| {
        assert!(cx.has_global::<GlobalSuggester>());
        assert!(cx.has_global::<GlobalCandidateSource>());
        assert!(cx.has_global::<GlobalContextSource>());
        assert!(cx.has_global::<GlobalTitleSource>());
    });
    // Nothing starts until the first request, and two requests share the one process.
    assert_eq!(host.spawned(), 0);
    for view in [1, 2] {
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
        cx.run_until_parked();
        host.last().reply_last(0.01 * view as f64);
        cx.run_until_parked();
        assert!(task.await.is_ok());
    }
    assert_eq!(host.spawned(), 1);
    assert_eq!(cx.update(|cx| suggest_status(cx)).calls, 2);
}

#[gpui::test]
async fn a_local_endpoint_creates_no_session(cx: &mut TestAppContext) {
    let host = FakeHost::new();
    let timer = FakeTimer::new();
    let fs = FakeFs::new(cx.executor());
    let sessions = cx.update(|cx| {
        install(
            &settings(Some("http://localhost:11434/api/generate")),
            config(),
            fs,
            FakeHttpClient::with_404_response(),
            parts(&host, &timer),
            cx,
        )
    });
    assert_eq!(sessions, 0);
    assert!(cx.update(|cx| cx.has_global::<GlobalSuggester>()));
    assert_eq!(host.spawned(), 0);
}
