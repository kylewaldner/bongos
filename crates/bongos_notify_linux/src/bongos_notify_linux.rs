//! Desktop notifications over the freedesktop `org.freedesktop.Notifications`
//! D-Bus service. Empty on platforms without it.
#![cfg(any(target_os = "linux", target_os = "freebsd"))]

mod bus;
mod dbus_sink;
mod zbus_bus;

pub use bus::{BusSignal, HintValue, NotificationsBus, NotifyRequest};
pub use dbus_sink::{DbusSink, ID_CAPACITY, escape_markup};
pub use zbus_bus::{ZbusBus, classify_method_error};
