use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use bongos_notify_model::{Notification, NotificationSink, Target, Undelivered};

use crate::bus::{BusSignal, HintValue, NotificationsBus, NotifyRequest};

/// How many notification ids stay mapped to their targets.
pub const ID_CAPACITY: usize = 64;

const DEFAULT_ACTION: &str = "default";

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Escapes `&`, `<` and `>` for daemons that render body markup.
pub fn escape_markup(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

struct Inner {
    capabilities: Mutex<Option<Vec<String>>>,
    targets: Mutex<VecDeque<(u32, Target)>>,
    on_click: Arc<dyn Fn(Target) + Send + Sync>,
}

impl Inner {
    fn remember(&self, id: u32, target: Target) {
        let mut targets = lock(&self.targets);
        targets.retain(|(known, _)| *known != id);
        if targets.len() >= ID_CAPACITY {
            targets.pop_front();
        }
        targets.push_back((id, target));
    }

    fn handle(&self, signal: BusSignal) {
        match signal {
            BusSignal::ActionInvoked { id, key } => {
                if key != DEFAULT_ACTION {
                    return;
                }
                let target = lock(&self.targets)
                    .iter()
                    .find(|(known, _)| *known == id)
                    .map(|(_, target)| target.clone());
                if let Some(target) = target {
                    (self.on_click)(target);
                }
            }
            BusSignal::Closed { id } => lock(&self.targets).retain(|(known, _)| *known != id),
        }
    }
}

/// Delivers through the freedesktop notification service and reports clicks.
pub struct DbusSink<B: NotificationsBus> {
    bus: B,
    inner: Arc<Inner>,
}

impl<B: NotificationsBus> DbusSink<B> {
    pub fn new(bus: B, on_click: Arc<dyn Fn(Target) + Send + Sync>) -> Self {
        let inner = Arc::new(Inner {
            capabilities: Mutex::new(None),
            targets: Mutex::new(VecDeque::new()),
            on_click,
        });
        let weak: Weak<Inner> = Arc::downgrade(&inner);
        bus.subscribe(Arc::new(move |signal| {
            if let Some(inner) = weak.upgrade() {
                inner.handle(signal);
            }
        }));
        Self { bus, inner }
    }

    fn capabilities(&self) -> Result<Vec<String>, Undelivered> {
        if let Some(known) = lock(&self.inner.capabilities).clone() {
            return Ok(known);
        }
        let fetched = self.bus.capabilities()?;
        *lock(&self.inner.capabilities) = Some(fetched.clone());
        Ok(fetched)
    }
}

impl<B: NotificationsBus> NotificationSink for DbusSink<B> {
    fn deliver(&self, n: &Notification) -> Result<(), Undelivered> {
        let capabilities = self.capabilities()?;
        let has = |name: &str| capabilities.iter().any(|c| c == name);
        let body = if has("body-markup") {
            escape_markup(n.body())
        } else {
            n.body().to_string()
        };
        let actions = if has("actions") && n.target().is_some() {
            vec![DEFAULT_ACTION.to_string(), "Open".to_string()]
        } else {
            Vec::new()
        };
        let sound = if n.sound() {
            (
                "sound-name".to_string(),
                HintValue::Str("message-new-instant".to_string()),
            )
        } else {
            ("suppress-sound".to_string(), HintValue::Bool(true))
        };
        let request = NotifyRequest {
            app_name: "bongos".to_string(),
            replaces_id: 0,
            app_icon: "bongos".to_string(),
            summary: n.title().to_string(),
            body,
            actions,
            hints: vec![
                sound,
                (
                    "desktop-entry".to_string(),
                    HintValue::Str("bongos".to_string()),
                ),
            ],
            expire_timeout: -1,
        };
        let id = self.bus.notify(request)?;
        if let Some(target) = n.target() {
            self.inner.remember(id, target.clone());
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "dbus_sink_tests.rs"]
mod tests;
