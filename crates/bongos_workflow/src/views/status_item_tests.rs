use gpui::TestAppContext;

use super::*;

fn summary(needing: usize, running: &[&str]) -> Summary {
    Summary {
        needing,
        running: running.iter().map(|name| name.to_string()).collect(),
    }
}

#[test]
fn tone_is_muted_until_a_run_needs_the_user() {
    assert_eq!(summary(0, &[]).tone(), StatusTone::Muted);
    assert_eq!(summary(0, &["build"]).tone(), StatusTone::Muted);
    assert_eq!(summary(1, &[]).tone(), StatusTone::Warning);
    assert_eq!(summary(2, &["build"]).tone(), StatusTone::Warning);
}

#[test]
fn the_words_are_unchanged() {
    assert_eq!(summary(0, &[]).text(), None);
    assert_eq!(
        summary(2, &["build", "test"]).text().as_deref(),
        Some("Workflows: 2 need you; running build, test")
    );
    assert_eq!(
        summary(0, &["build"]).text().as_deref(),
        Some("Workflows: running build")
    );
}

#[gpui::test]
fn the_item_is_hidden_while_there_are_no_runs(cx: &mut TestAppContext) {
    let (status, cx) = cx.add_window_view(|_, cx| WorkflowStatus::new(cx));
    assert_eq!(status.read_with(cx, |status, cx| status.text(cx)), None);
    assert!(!status.read_with(cx, |status, cx| status.is_shown(cx)));
}
