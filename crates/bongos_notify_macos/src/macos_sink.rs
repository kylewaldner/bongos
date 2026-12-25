use std::sync::Mutex;

use bongos_notify_model::{
    MacPath, MacPermission, Notification, NotificationSink, Undelivered, mac_plan,
};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;

use crate::center;
pub use crate::delegate::ClickCallback;
use crate::delegate::NotificationDelegate;
use crate::user_info::user_info_url;

/// Delivers through `UNUserNotificationCenter`. The chain owns the script and
/// log fallbacks, so every failure here is an `Err`.
pub struct MacosSink {
    /// Whether this process has already asked for permission.
    asked: Mutex<Option<bool>>,
    // Kept alive because the center holds its delegate weakly.
    _delegate: Retained<NotificationDelegate>,
}

// SAFETY: the delegate is only retained and released from this struct, never
// messaged, and its `on_click` callback is `Send + Sync`.
unsafe impl Send for MacosSink {}
unsafe impl Sync for MacosSink {}

impl MacosSink {
    /// `on_click` runs, on an arbitrary thread, with the target of a clicked
    /// notification.
    pub fn new(on_click: ClickCallback) -> Self {
        let delegate = NotificationDelegate::new(on_click);
        if center::is_bundled()
            && let Some(center) = center::current_center()
        {
            center::set_delegate(&center, &delegate);
        }
        MacosSink {
            asked: Mutex::new(None),
            _delegate: delegate,
        }
    }

    /// Ask once per process; later calls reuse the first answer.
    fn authorize(&self, center: &AnyObject) -> bool {
        let mut asked = self.asked.lock().unwrap_or_else(|e| e.into_inner());
        *asked.get_or_insert_with(|| center::request_authorization(center).unwrap_or(false))
    }
}

impl NotificationSink for MacosSink {
    /// Blocks, up to the wait bounds, on the center's completion handlers, so
    /// call it off the main thread.
    fn deliver(&self, n: &Notification) -> Result<(), Undelivered> {
        if !center::is_bundled() {
            return Err(Undelivered::NotBundled);
        }
        let center = center::current_center()
            .ok_or_else(|| Undelivered::Failed("Notification Center is unavailable".into()))?;
        let permission = center::permission(&center).unwrap_or(MacPermission::NotDetermined);
        let plan = mac_plan(true, permission, false);
        if plan.request_authorization && !self.authorize(&center) {
            return Err(Undelivered::PermissionDenied);
        }
        if !plan.paths.contains(&MacPath::NotificationCenter) {
            return Err(Undelivered::PermissionDenied);
        }
        let user_info = n.target().map(user_info_url).unwrap_or_default();
        center::add_request(&center, n.title(), n.body(), n.sound(), &user_info)
            .map_err(Undelivered::Failed)
    }
}
