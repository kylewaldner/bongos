use schemars::JsonSchema;
use serde::Serialize;
use serde_json::Value;
use settings_content::ui_meta::{ChoicesFrom, ValueKind};

use crate::{SettingMeta, SettingPath};

#[derive(Serialize, JsonSchema)]
struct Sample {
    #[schemars(extend(
        "x-section" = "Sound",
        "x-label" = "Output device",
        "x-kind" = "name",
        "x-choices-from" = "fonts",
        "x-restart" = true,
        "x-hidden" = "set by the audio panel",
        "x-follows" = "ui.font"
    ))]
    everything: Option<String>,
}

#[test]
fn from_schema_reads_every_keyword() {
    let schema = serde_json::to_value(schemars::schema_for!(Sample)).unwrap();
    let field: &Value = &schema["properties"]["everything"];
    let meta = SettingMeta::from_schema(field).unwrap();
    assert_eq!(
        meta,
        SettingMeta {
            section: Some("Sound".into()),
            label: Some("Output device".into()),
            kind: Some(ValueKind::Name),
            choices_from: Some(ChoicesFrom::Fonts),
            restart: true,
            hidden: Some("set by the audio panel".into()),
            follows: Some(SettingPath::keys(&["ui", "font"])),
        }
    );
}

#[test]
fn unknown_keyword_and_empty_hidden_are_errors() {
    assert!(SettingMeta::from_schema(&serde_json::json!({ "x-bogus": 1 })).is_err());
    assert!(SettingMeta::from_schema(&serde_json::json!({ "x-hidden": "  " })).is_err());
}

#[test]
fn a_dotted_key_stays_one_segment() {
    let one = SettingPath::keys(&["experimental.output_audio_device"]);
    let two = SettingPath::keys(&["experimental", "output_audio_device"]);
    assert_eq!(one.0.len(), 1);
    assert_ne!(one, two);
}
