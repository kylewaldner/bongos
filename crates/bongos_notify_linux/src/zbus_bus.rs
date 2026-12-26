use std::collections::HashMap;
use std::sync::Arc;

use bongos_notify_model::Undelivered;
use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::Value;

use crate::bus::{BusSignal, HintValue, NotificationsBus, NotifyRequest};

const DESTINATION: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";
const INTERFACE: &str = "org.freedesktop.Notifications";

/// Maps a D-Bus error name and message to why delivery failed.
pub fn classify_method_error(name: &str, message: Option<&str>) -> Undelivered {
    match name {
        "org.freedesktop.DBus.Error.ServiceUnknown"
        | "org.freedesktop.DBus.Error.NameHasNoOwner" => Undelivered::NoDaemon,
        _ => Undelivered::Failed(match message {
            Some(message) => format!("{name}: {message}"),
            None => name.to_string(),
        }),
    }
}

fn map_error(error: zbus::Error) -> Undelivered {
    match &error {
        zbus::Error::MethodError(name, message, _) => {
            classify_method_error(name.as_str(), message.as_deref())
        }
        zbus::Error::FDO(fdo) => match **fdo {
            zbus::fdo::Error::ServiceUnknown(_) | zbus::fdo::Error::NameHasNoOwner(_) => {
                Undelivered::NoDaemon
            }
            _ => Undelivered::Failed(error.to_string()),
        },
        _ => Undelivered::Failed(error.to_string()),
    }
}

/// The notification service on the session bus.
pub struct ZbusBus {
    proxy: Proxy<'static>,
}

impl ZbusBus {
    pub fn connect() -> Result<Self, Undelivered> {
        let connection = Connection::session().map_err(|_| Undelivered::NoSessionBus)?;
        let proxy = Proxy::new(&connection, DESTINATION, PATH, INTERFACE).map_err(map_error)?;
        Ok(Self { proxy })
    }
}

impl NotificationsBus for ZbusBus {
    fn notify(&self, req: NotifyRequest) -> Result<u32, Undelivered> {
        let hints: HashMap<&str, Value<'_>> = req
            .hints
            .iter()
            .map(|(key, value)| {
                let value = match value {
                    HintValue::Str(text) => Value::from(text.as_str()),
                    HintValue::Bool(flag) => Value::from(*flag),
                };
                (key.as_str(), value)
            })
            .collect();
        let actions: Vec<&str> = req.actions.iter().map(String::as_str).collect();
        let reply = self
            .proxy
            .call_method(
                "Notify",
                &(
                    req.app_name.as_str(),
                    req.replaces_id,
                    req.app_icon.as_str(),
                    req.summary.as_str(),
                    req.body.as_str(),
                    actions,
                    hints,
                    req.expire_timeout,
                ),
            )
            .map_err(map_error)?;
        reply
            .body()
            .deserialize::<u32>()
            .map_err(|error| Undelivered::Failed(error.to_string()))
    }

    fn capabilities(&self) -> Result<Vec<String>, Undelivered> {
        self.proxy.call("GetCapabilities", &()).map_err(map_error)
    }

    fn subscribe(&self, handler: Arc<dyn Fn(BusSignal) + Send + Sync>) {
        let signals = match self.proxy.receive_all_signals() {
            Ok(signals) => signals,
            Err(error) => {
                log::warn!("notification signals unavailable: {error}");
                return;
            }
        };
        let spawned = std::thread::Builder::new()
            .name("notify-signals".to_string())
            .spawn(move || {
                for message in signals {
                    let header = message.header();
                    let member = header.member().map(|member| member.as_str());
                    let body = message.body();
                    let signal = match member {
                        Some("ActionInvoked") => body
                            .deserialize::<(u32, String)>()
                            .ok()
                            .map(|(id, key)| BusSignal::ActionInvoked { id, key }),
                        Some("NotificationClosed") => body
                            .deserialize::<(u32, u32)>()
                            .ok()
                            .map(|(id, _reason)| BusSignal::Closed { id }),
                        _ => None,
                    };
                    if let Some(signal) = signal {
                        handler(signal);
                    }
                }
            });
        if let Err(error) = spawned {
            log::warn!("could not start the notification signal thread: {error}");
        }
    }
}

#[cfg(test)]
#[path = "zbus_bus_tests.rs"]
mod tests;
