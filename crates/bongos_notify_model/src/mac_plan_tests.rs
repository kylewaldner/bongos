use super::*;

use MacPath::*;

#[test]
fn unbundled_uses_script_fallback() {
    let plan = mac_plan(false, MacPermission::Authorized, true);
    assert!(!plan.request_authorization);
    assert_eq!(plan.paths, [Osascript, Log]);
    assert_eq!(plan.reason, Some(Undelivered::NotBundled.reason()));
}

#[test]
fn not_determined_requests_authorization() {
    let plan = mac_plan(true, MacPermission::NotDetermined, true);
    assert!(plan.request_authorization);
    assert_eq!(plan.paths, [NotificationCenter, Osascript, Log]);
    assert_eq!(plan.reason, None);
}

#[test]
fn denied_skips_notification_center() {
    let plan = mac_plan(true, MacPermission::Denied, true);
    assert!(!plan.request_authorization);
    assert_eq!(plan.paths, [Osascript, Log]);
    assert_eq!(plan.reason, Some(Undelivered::PermissionDenied.reason()));
}

#[test]
fn authorized_and_provisional_use_notification_center() {
    for permission in [MacPermission::Authorized, MacPermission::Provisional] {
        let plan = mac_plan(true, permission, true);
        assert_eq!(plan.paths, [NotificationCenter, Osascript, Log]);
        assert_eq!(plan.reason, None);
        assert!(!plan.request_authorization);
    }
}

#[test]
fn no_osascript_drops_it() {
    assert_eq!(
        mac_plan(true, MacPermission::Authorized, false).paths,
        [NotificationCenter, Log]
    );
    assert_eq!(mac_plan(false, MacPermission::Denied, false).paths, [Log]);
}
