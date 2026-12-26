//! Raw `UNUserNotificationCenter` calls, sent as Objective-C messages so the
//! crate needs no framework bindings. This crate links the framework itself.

use std::sync::mpsc;
use std::time::Duration;

use block2::RcBlock;
use bongos_notify_model::MacPermission;
use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool};
use objc2_foundation::{NSBundle, NSString};

// Nothing else links the framework, and without it the class lookup fails.
#[link(name = "UserNotifications", kind = "framework")]
unsafe extern "C" {}

/// How long to wait for a completion handler before giving up.
const WAIT: Duration = Duration::from_secs(10);

/// `UNAuthorizationOptionSound | UNAuthorizationOptionAlert`.
const AUTH_OPTIONS: usize = (1 << 1) | (1 << 2);

/// True when the main bundle has a bundle identifier.
pub fn is_bundled() -> bool {
    NSBundle::mainBundle()
        .bundleIdentifier()
        .is_some_and(|id| !id.to_string().is_empty())
}

pub fn ns_string(s: &str) -> Retained<NSString> {
    NSString::from_str(s)
}

pub fn current_center() -> Option<Retained<AnyObject>> {
    let class = AnyClass::get(c"UNUserNotificationCenter")?;
    unsafe { msg_send![class, currentNotificationCenter] }
}

pub fn permission(center: &AnyObject) -> Option<MacPermission> {
    let (tx, rx) = mpsc::channel::<isize>();
    let block = RcBlock::new(move |settings: *mut AnyObject| {
        if settings.is_null() {
            return;
        }
        let status: isize = unsafe { msg_send![&*settings, authorizationStatus] };
        tx.send(status).ok();
    });
    unsafe {
        let _: () = msg_send![center, getNotificationSettingsWithCompletionHandler: &*block];
    }
    let status = rx.recv_timeout(WAIT).ok()?;
    Some(match status {
        1 => MacPermission::Denied,
        2 => MacPermission::Authorized,
        3 | 4 => MacPermission::Provisional,
        _ => MacPermission::NotDetermined,
    })
}

/// Ask for alert and sound permission. `Some(true)` when granted.
pub fn request_authorization(center: &AnyObject) -> Option<bool> {
    let (tx, rx) = mpsc::channel::<bool>();
    let block = RcBlock::new(move |granted: Bool, _error: *mut AnyObject| {
        tx.send(granted.as_bool()).ok();
    });
    unsafe {
        let _: () = msg_send![
            center,
            requestAuthorizationWithOptions: AUTH_OPTIONS,
            completionHandler: &*block
        ];
    }
    rx.recv_timeout(WAIT).ok()
}

pub fn set_delegate(center: &AnyObject, delegate: &AnyObject) {
    unsafe {
        let _: () = msg_send![center, setDelegate: delegate];
    }
}

/// Add a request with a fresh identifier and no trigger. `Err` carries the
/// system's error text.
pub fn add_request(
    center: &AnyObject,
    title: &str,
    body: &str,
    sound: bool,
    user_info: &[(&str, String)],
) -> Result<(), String> {
    let content_class = AnyClass::get(c"UNMutableNotificationContent")
        .ok_or_else(|| "UserNotifications is unavailable".to_string())?;
    let request_class = AnyClass::get(c"UNNotificationRequest")
        .ok_or_else(|| "UserNotifications is unavailable".to_string())?;
    let uuid_class = AnyClass::get(c"NSUUID").ok_or_else(|| "NSUUID is unavailable".to_string())?;
    let sound_class = AnyClass::get(c"UNNotificationSound");
    let dict_class = AnyClass::get(c"NSMutableDictionary")
        .ok_or_else(|| "NSDictionary is unavailable".to_string())?;

    unsafe {
        let content: Retained<AnyObject> = msg_send![content_class, new];
        let title = ns_string(title);
        let body = ns_string(body);
        let _: () = msg_send![&*content, setTitle: &*title];
        let _: () = msg_send![&*content, setBody: &*body];
        if sound && let Some(sound_class) = sound_class {
            let default_sound: Option<Retained<AnyObject>> = msg_send![sound_class, defaultSound];
            if let Some(default_sound) = default_sound {
                let _: () = msg_send![&*content, setSound: &*default_sound];
            }
        }
        if !user_info.is_empty() {
            let dict: Retained<AnyObject> = msg_send![dict_class, new];
            for (key, value) in user_info {
                let key = ns_string(key);
                let value = ns_string(value);
                let _: () = msg_send![&*dict, setObject: &*value, forKey: &*key];
            }
            let _: () = msg_send![&*content, setUserInfo: &*dict];
        }

        let uuid: Retained<AnyObject> = msg_send![uuid_class, UUID];
        let identifier: Retained<NSString> = msg_send![&*uuid, UUIDString];
        let trigger: *const AnyObject = std::ptr::null();
        let request: Retained<AnyObject> = msg_send![
            request_class,
            requestWithIdentifier: &*identifier,
            content: &*content,
            trigger: trigger
        ];

        let (tx, rx) = mpsc::channel::<Option<String>>();
        let block = RcBlock::new(move |error: *mut AnyObject| {
            let message = if error.is_null() {
                None
            } else {
                let description: Option<Retained<NSString>> =
                    msg_send![&*error, localizedDescription];
                Some(description.map(|d| d.to_string()).unwrap_or_default())
            };
            tx.send(message).ok();
        });
        let _: () = msg_send![
            center,
            addNotificationRequest: &*request,
            withCompletionHandler: &*block
        ];
        match rx.recv_timeout(WAIT) {
            Ok(None) => Ok(()),
            Ok(Some(message)) => Err(message),
            Err(_) => Err("timed out waiting for Notification Center".to_string()),
        }
    }
}
