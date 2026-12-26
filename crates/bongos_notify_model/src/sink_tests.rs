use super::*;

fn all_variants() -> Vec<Undelivered> {
    vec![
        Undelivered::Off,
        Undelivered::NoSessionBus,
        Undelivered::NoDaemon,
        Undelivered::PermissionDenied,
        Undelivered::NotBundled,
        Undelivered::CommandMissing,
        Undelivered::Failed("boom".to_string()),
        Undelivered::Failed("first\nsecond\r\nthird".to_string()),
        Undelivered::Failed("tab\there\u{7}bell".to_string()),
        Undelivered::Failed(String::new()),
    ]
}

#[test]
fn reasons_are_single_plain_lines() {
    for variant in all_variants() {
        let reason = variant.reason();
        assert!(!reason.is_empty());
        assert!(
            !reason.chars().any(|c| c.is_control()),
            "control char in {reason:?}"
        );
        assert_eq!(variant.to_string(), reason);
    }
}

#[test]
fn reason_texts() {
    assert_eq!(
        Undelivered::Off.reason(),
        "Notifications are off (notifications.enabled)"
    );
    assert_eq!(
        Undelivered::NoSessionBus.reason(),
        "No desktop session bus is running"
    );
    assert_eq!(
        Undelivered::NoDaemon.reason(),
        "No notification service is running"
    );
    assert_eq!(
        Undelivered::PermissionDenied.reason(),
        "Notifications for bongos are off in System Settings"
    );
    assert_eq!(
        Undelivered::NotBundled.reason(),
        "This build is not an app bundle, so notifications use the script fallback"
    );
    assert_eq!(
        Undelivered::CommandMissing.reason(),
        "The notification command is not installed"
    );
}

#[test]
fn failed_reason_keeps_first_line_only() {
    assert_eq!(
        Undelivered::Failed("first\nsecond".to_string()).reason(),
        "Delivery failed: first"
    );
    assert_eq!(
        Undelivered::Failed("tab\there".to_string()).reason(),
        "Delivery failed: tab here"
    );
    assert_eq!(
        Undelivered::Failed("\n  \nsecond\u{7}".to_string()).reason(),
        "Delivery failed: second"
    );
    assert_eq!(
        Undelivered::Failed(" \t\u{7}".to_string()).reason(),
        "Delivery failed"
    );
    assert_eq!(
        Undelivered::Failed(String::new()).reason(),
        "Delivery failed"
    );
}

#[test]
fn failed_reason_drops_invisible_characters() {
    let reason = Undelivered::Failed("bad\u{202E}thing\u{2028}here".to_string()).reason();
    assert_eq!(reason, "Delivery failed: badthinghere");
}
