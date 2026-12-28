//! Tests of what a click on a hosted-lane notification opens.

use bongos_notify::Target;
use gpui::TestAppContext;

use crate::clear_pause::Source as PauseSource;
use crate::clear_pause_tests::{Fake as PauseFake, paused};
use crate::notify::{TestSources, open_hosted_need};
use crate::release::Source as ReleaseSource;
use crate::release_tests::{Fake as ReleaseFake, opened, three_held, window};

fn click(key: &str, cx: &mut gpui::VisualTestContext) -> bool {
    let target = Target::HostedNeed(key.to_string());
    let opened = cx.cx.update(|cx| open_hosted_need(&target, cx));
    cx.run_until_parked();
    opened
}

#[gpui::test]
async fn a_needs_you_notification_opens_the_release_confirmation_of_its_task(
    cx: &mut TestAppContext,
) {
    let (_workspace, cx) = window(cx).await;
    let fake = ReleaseFake::new(Ok(three_held()));
    cx.update(|_, cx| {
        cx.set_global(TestSources {
            release: Some(fake.clone() as ReleaseSource),
            clear_pause: None,
        })
    });
    assert!(click("needs-you/t-c", cx));
    let (question, _) = cx.pending_prompt().expect("the confirmation");
    assert_eq!(question, "Release task t-c?");
    assert!(fake.released().is_empty(), "the click wrote nothing");
    assert!(opened(cx).is_empty());
    // Unknown keys open nothing.
    assert!(!click("something-else/t-c", cx));
}

#[gpui::test]
async fn a_pause_over_limit_notification_opens_the_clear_pause_confirmation(
    cx: &mut TestAppContext,
) {
    let (_workspace, cx) = window(cx).await;
    let fake = PauseFake::new(Ok(paused(90, 30, Some("the quota is spent"))));
    cx.update(|_, cx| {
        cx.set_global(TestSources {
            release: None,
            clear_pause: Some(fake.clone() as PauseSource),
        })
    });
    assert!(click("dispatch-held/pause-over-limit", cx));
    let (question, _) = cx.pending_prompt().expect("the confirmation");
    assert_eq!(question, "Clear the pause?");
    assert!(fake.cleared().is_empty(), "the click wrote nothing");
}
