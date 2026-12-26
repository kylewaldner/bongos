//! The notification center delegate that turns a click into a `Target`.

use std::sync::Arc;

use block2::DynBlock;
use bongos_notify_model::Target;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol};
use objc2::{AllocAnyThread, DefinedClass, define_class, msg_send};
use objc2_foundation::NSString;

use crate::user_info::URL_KEY;

pub type ClickCallback = Arc<dyn Fn(Target) + Send + Sync>;

pub struct DelegateIvars {
    on_click: ClickCallback,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "BongosNotificationDelegate"]
    #[ivars = DelegateIvars]
    pub struct NotificationDelegate;

    unsafe impl NSObjectProtocol for NotificationDelegate {}

    impl NotificationDelegate {
        #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
        fn did_receive(
            &self,
            _center: &AnyObject,
            response: &AnyObject,
            handler: &DynBlock<dyn Fn()>,
        ) {
            if let Some(target) = target_of(response) {
                (self.ivars().on_click)(target);
            }
            handler.call(());
        }

        #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
        fn will_present(
            &self,
            _center: &AnyObject,
            _notification: &AnyObject,
            handler: &DynBlock<dyn Fn(usize)>,
        ) {
            // Banner and sound while the app is in the foreground.
            handler.call(((1 << 1) | (1 << 4),));
        }
    }
);

impl NotificationDelegate {
    pub fn new(on_click: ClickCallback) -> Retained<Self> {
        let this = Self::alloc().set_ivars(DelegateIvars { on_click });
        unsafe { msg_send![super(this), init] }
    }
}

/// Read `response.notification.request.content.userInfo["url"]`.
fn target_of(response: &AnyObject) -> Option<Target> {
    unsafe {
        let notification: Option<Retained<AnyObject>> = msg_send![response, notification];
        let request: Option<Retained<AnyObject>> = msg_send![&*notification?, request];
        let content: Option<Retained<AnyObject>> = msg_send![&*request?, content];
        let user_info: Option<Retained<AnyObject>> = msg_send![&*content?, userInfo];
        let key = NSString::from_str(URL_KEY);
        let value: Option<Retained<AnyObject>> = msg_send![&*user_info?, objectForKey: &*key];
        let value = Retained::cast_unchecked::<NSString>(value?);
        Target::from_url(&value.to_string())
    }
}
