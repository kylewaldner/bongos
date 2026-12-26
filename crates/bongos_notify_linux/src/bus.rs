use std::sync::Arc;

use bongos_notify_model::Undelivered;

/// A hint value in a `Notify` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HintValue {
    Str(String),
    Bool(bool),
}

/// The arguments of one `Notify` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotifyRequest {
    pub app_name: String,
    pub replaces_id: u32,
    pub app_icon: String,
    pub summary: String,
    pub body: String,
    /// Alternating action key and label.
    pub actions: Vec<String>,
    pub hints: Vec<(String, HintValue)>,
    pub expire_timeout: i32,
}

/// A signal from the notification service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BusSignal {
    ActionInvoked { id: u32, key: String },
    Closed { id: u32 },
}

/// The slice of the notification service the sink needs.
pub trait NotificationsBus: Send + Sync {
    /// Shows a notification and returns its id.
    fn notify(&self, req: NotifyRequest) -> Result<u32, Undelivered>;

    fn capabilities(&self) -> Result<Vec<String>, Undelivered>;

    /// Calls `handler` for every signal, from any thread, until the bus is
    /// dropped. The handler must not keep the bus alive.
    fn subscribe(&self, handler: Arc<dyn Fn(BusSignal) + Send + Sync>);
}
