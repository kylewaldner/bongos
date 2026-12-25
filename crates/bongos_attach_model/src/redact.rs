use serde_json::{Map, Value};

const REDACTED: &str = "[redacted]";

/// The form of a tool result that is safe to write to a log: image data is replaced by the
/// size and window of the shot and any `token` is replaced by `[redacted]`.
pub fn redact_for_log(_tool: &str, result: &Value) -> Value {
    if let Some(shot) = screenshot_summary(result) {
        return shot;
    }
    redact_value(result)
}

fn is_image(value: &Value) -> bool {
    value.get("type").and_then(Value::as_str) == Some("image")
}

fn content_items(value: &Value) -> Option<&Vec<Value>> {
    match value {
        Value::Array(items) => Some(items),
        Value::Object(map) => map.get("content").and_then(Value::as_array),
        _ => None,
    }
}

fn screenshot_summary(result: &Value) -> Option<Value> {
    let items = content_items(result)?;
    if !items.iter().any(is_image) {
        return None;
    }
    let meta = items
        .iter()
        .filter(|item| item.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|item| item.get("text").and_then(Value::as_str))
        .find_map(|text| serde_json::from_str::<Value>(text).ok());
    let mut out = Map::new();
    for key in ["window", "width", "height"] {
        if let Some(value) = meta.as_ref().and_then(|meta| meta.get(key)) {
            out.insert(key.to_string(), value.clone());
        }
    }
    Some(Value::Object(out))
}

fn redact_value(value: &Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.iter().map(redact_value).collect()),
        Value::Object(map) => {
            if is_image(value)
                || map
                    .get("data")
                    .is_some_and(|_| map.contains_key("mimeType"))
            {
                let mut out = Map::new();
                out.insert("type".to_string(), Value::String("image".to_string()));
                return Value::Object(out);
            }
            Value::Object(
                map.iter()
                    .map(|(key, item)| {
                        if key == "token" {
                            (key.clone(), Value::String(REDACTED.to_string()))
                        } else {
                            (key.clone(), redact_value(item))
                        }
                    })
                    .collect(),
            )
        }
        other => other.clone(),
    }
}
