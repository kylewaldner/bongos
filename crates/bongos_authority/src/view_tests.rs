use std::sync::Arc;

use anyhow::Result;
use bongos_project_repo::{Adoption, RefreshReport};
use bongos_project_repo_model::PersonAtKeyboard;
use bongos_project_repo_model::authority::{EngineId, RecordKey};
use bongos_workflow_model::Attention;
use futures::executor::block_on;
use futures::future::BoxFuture;
use parking_lot::Mutex;

use crate::flip::{CONFIRM_NEEDS_A_PERSON, FlipNeedsYou};
use crate::view::{
    AttentionSink, ConfirmButton, EngineRow, FlipState, NOTHING_TO_REFRESH, ViewSystem, age,
    collect, confirm_flip, post_needs_you, refresh_text, render,
};

const COMMIT: &str = "0123456789abcdef";
const NOW: u64 = 10_000;

struct Fake {
    system: &'static str,
    flip: FlipState,
    engines: Vec<EngineRow>,
    confirmed: Arc<Mutex<Vec<String>>>,
}

impl Fake {
    fn github(flip: FlipState) -> Self {
        Fake {
            system: "github",
            flip,
            engines: vec![
                EngineRow {
                    engine: "laptop".into(),
                    last_write: Some(NOW - 300),
                },
                EngineRow {
                    engine: "server".into(),
                    last_write: None,
                },
            ],
            confirmed: Arc::default(),
        }
    }
}

impl ViewSystem for Fake {
    fn system(&self) -> String {
        self.system.to_string()
    }
    fn handoff(&self) -> u64 {
        3
    }
    fn remote(&self) -> Option<String> {
        (self.system == "github").then(|| "origin".to_string())
    }
    fn sentence(&self) -> String {
        "State lives on the remote.".to_string()
    }
    fn flip(&self) -> FlipState {
        self.flip.clone()
    }
    fn engines(&self) -> BoxFuture<'static, Result<Vec<EngineRow>, String>> {
        let engines = self.engines.clone();
        Box::pin(async move { Ok(engines) })
    }
    fn refresh(&self) -> BoxFuture<'static, Result<RefreshReport, String>> {
        Box::pin(async { Ok(RefreshReport::default()) })
    }
    fn confirm_flip(
        &self,
        _person: PersonAtKeyboard,
        commit: String,
    ) -> BoxFuture<'static, Result<Adoption>> {
        self.confirmed.lock().push(commit);
        Box::pin(async { Ok(Adoption::Unchanged) })
    }
}

fn stopped() -> FlipState {
    FlipState::Stopped(FlipNeedsYou {
        project_id: "project-1".into(),
        commit: COMMIT.into(),
        message: "a flip stops writes".into(),
        action: "confirm it or revert it".into(),
    })
}

#[test]
fn the_view_lists_system_handoff_remote_engines_and_sentence() {
    let fake = Fake::github(FlipState::Clear);
    let rows = render(&block_on(collect(&fake)), NOW);
    assert_eq!(
        rows.rows,
        vec![
            "System: github",
            "Handoff: 3",
            "Remote: origin",
            "Engines:",
            "  laptop: last wrote 5m ago",
            "  server: last write unknown",
            "State lives on the remote.",
        ]
    );
    assert_eq!(rows.confirm, None);
}

#[test]
fn a_stopped_flip_shows_a_confirm_button() {
    let fake = Fake::github(stopped());
    let rows = render(&block_on(collect(&fake)), NOW);
    assert_eq!(
        rows.confirm,
        Some(ConfirmButton {
            commit: COMMIT.into(),
            label: "Confirm the handoff of main commit 0123456".into(),
        })
    );
    assert!(
        rows.text()
            .contains("Writes are stopped: a flip stops writes")
    );
    assert!(
        rows.text()
            .ends_with("[Confirm the handoff of main commit 0123456]\n")
    );
}

#[test]
fn a_pending_first_check_says_so() {
    let fake = Fake::github(FlipState::Pending);
    let rows = render(&block_on(collect(&fake)), NOW);
    assert!(rows.text().contains("Checking the remote main"));
    assert_eq!(rows.confirm, None);
}

#[test]
fn engines_that_cannot_be_listed_say_why() {
    let mut facts = block_on(collect(&Fake::github(FlipState::Clear)));
    facts.engines = Err("unreachable".into());
    assert!(
        render(&facts, NOW)
            .text()
            .contains("Engines: cannot be listed (unreachable)")
    );
}

#[test]
fn ages_are_short() {
    assert_eq!(age(100, 70), "30s ago");
    assert_eq!(age(7200, 0), "2h ago");
    assert_eq!(age(200_000, 0), "2d ago");
}

#[test]
fn refresh_under_a_remote_says_what_changed() {
    let engine = EngineId::new("laptop").unwrap();
    let report = RefreshReport {
        changed: vec![RecordKey::Meta, RecordKey::Ledger(engine)],
        at: Some(NOW),
    };
    let text = refresh_text("github", &Ok(report));
    assert!(
        text.starts_with("Refreshed from the remote: 2 changed ("),
        "{text}"
    );
    assert!(text.contains("ledger/laptop"), "{text}");
    assert_eq!(
        refresh_text("github", &Ok(RefreshReport::default())),
        "Refreshed from the remote: nothing changed"
    );
    assert_eq!(
        refresh_text("github", &Err("down".into())),
        "Refresh from remote failed: down"
    );
}

#[test]
fn refresh_under_local_authority_has_nothing_to_do() {
    assert_eq!(
        refresh_text("local", &Ok(RefreshReport::default())),
        "nothing to refresh under local authority"
    );
    assert_eq!(
        NOTHING_TO_REFRESH,
        "nothing to refresh under local authority"
    );
}

#[test]
fn the_confirm_button_confirms_the_flip_it_names() {
    let fake = Fake::github(stopped());
    let rows = render(&block_on(collect(&fake)), NOW);
    let button = rows.confirm.unwrap();
    let adoption = block_on(confirm_flip(&fake, PersonAtKeyboard::for_test(), &button));
    assert!(matches!(adoption, Ok(Adoption::Unchanged)));
    assert_eq!(*fake.confirmed.lock(), vec![COMMIT.to_string()]);
}

#[test]
fn the_confirm_button_refuses_an_agent_and_confirms_nothing() {
    let fake = Fake::github(stopped());
    let button = render(&block_on(collect(&fake)), NOW).confirm.unwrap();
    let refused = block_on(confirm_flip(
        &fake,
        PersonAtKeyboard::for_test_refused(),
        &button,
    ));
    let error = format!(
        "{:#}",
        refused.expect_err("an agent's press confirms nothing")
    );
    assert!(error.contains(CONFIRM_NEEDS_A_PERSON), "{error}");
    assert!(fake.confirmed.lock().is_empty(), "nothing was recorded");

    // A person's press on the same button still confirms.
    let adoption = block_on(confirm_flip(&fake, PersonAtKeyboard::for_test(), &button));
    assert!(matches!(adoption, Ok(Adoption::Unchanged)));
    assert_eq!(*fake.confirmed.lock(), vec![COMMIT.to_string()]);
}

#[derive(Default)]
struct Posted(Mutex<Vec<(String, Attention)>>);

impl AttentionSink for Posted {
    fn post(&self, project_id: &str, attention: Attention) {
        self.0.lock().push((project_id.to_string(), attention));
    }
}

#[test]
fn needs_you_posts_a_waiting_on_you_item() {
    let sink = Posted::default();
    assert!(post_needs_you(&Fake::github(stopped()), "project-1", &sink));
    let posted = sink.0.lock();
    assert_eq!(posted.len(), 1);
    assert_eq!(posted[0].0, "project-1");
    let Attention::WaitingOnYou(text) = &posted[0].1 else {
        panic!("not a waiting-on-you item");
    };
    assert!(text.contains("a flip stops writes") && text.contains("confirm it or revert it"));
}

#[test]
fn no_stopped_flip_posts_nothing() {
    let sink = Posted::default();
    assert!(!post_needs_you(&Fake::github(FlipState::Clear), "p", &sink));
    assert!(!post_needs_you(
        &Fake::github(FlipState::Pending),
        "p",
        &sink
    ));
    assert!(sink.0.lock().is_empty());
}
