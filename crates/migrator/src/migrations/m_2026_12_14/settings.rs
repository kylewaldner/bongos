use anyhow::Result;
use serde_json::{Map, Value};

use crate::migrations::migrate_settings;

const LANES_KEY: &str = "lanes";
const OLD_KEY: &str = "desktop_notifications";
const NOTIFICATIONS_KEY: &str = "notifications";
const LANE_GATES_KEY: &str = "lane_gates";
const ENABLED_KEY: &str = "enabled";

/// Moves `lanes.desktop_notifications` into the `notifications` settings: the old value becomes
/// `notifications.lane_gates`, and a true value also turns the `notifications.enabled` master
/// switch on. A value already in `notifications` is kept.
pub fn move_desktop_notifications_to_notifications(value: &mut Value) -> Result<()> {
    migrate_settings(value, &mut migrate_object)
}

fn migrate_object(object: &mut Map<String, Value>) -> Result<()> {
    let Some(lanes) = object.get_mut(LANES_KEY).and_then(|v| v.as_object_mut()) else {
        return Ok(());
    };
    let Some(old_value) = lanes.remove(OLD_KEY) else {
        return Ok(());
    };
    if lanes.is_empty() {
        object.remove(LANES_KEY);
    }

    let Some(old_value) = old_value.as_bool() else {
        return Ok(());
    };

    let notifications = object
        .entry(NOTIFICATIONS_KEY)
        .or_insert_with(|| Value::Object(Map::new()));
    let Some(notifications) = notifications.as_object_mut() else {
        return Ok(());
    };
    if old_value && !notifications.contains_key(ENABLED_KEY) {
        notifications.insert(ENABLED_KEY.to_string(), Value::Bool(true));
    }
    if !notifications.contains_key(LANE_GATES_KEY) {
        notifications.insert(LANE_GATES_KEY.to_string(), Value::Bool(old_value));
    }
    Ok(())
}
