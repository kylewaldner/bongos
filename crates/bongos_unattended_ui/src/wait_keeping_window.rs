//! The window half of wait keeping: a toast in the first window with a workspace, else a desktop
//! notification.

use gpui::App;
use workspace::notifications::NotificationId;
use workspace::{MultiWorkspace, Toast};

/// A toast in the first window with a workspace, else a desktop notification.
pub fn notify(title: &str, body: &str, cx: &mut App) {
    struct WaitNotice;
    let message = format!("{title}: {body}");
    let shown = cx
        .windows()
        .into_iter()
        .filter_map(|window| window.downcast::<MultiWorkspace>())
        .any(|handle| {
            handle
                .update(cx, |multi_workspace, _, cx| {
                    multi_workspace.workspace().update(cx, |workspace, cx| {
                        workspace.show_toast(
                            Toast::new(NotificationId::unique::<WaitNotice>(), message.clone()),
                            cx,
                        )
                    })
                })
                .is_ok()
        });
    if !shown {
        bongos_lanes::notify::desktop(title, body);
    }
}
