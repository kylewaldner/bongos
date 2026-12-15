use serde::{Deserialize, Serialize};

/// What a session saves about one buffer so it can be restored.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RestoreRecord {
    /// A file buffer.
    File {
        /// Path of the file.
        path: String,
        /// Cursor position as a byte offset.
        cursor_offset: usize,
        /// Unsaved text, when the buffer was modified.
        unsaved_text: Option<String>,
    },
    /// A scratch buffer.
    Scratch {
        /// The scratch buffer's name.
        name: String,
    },
    /// A prompt buffer backed by a file.
    Prompt {
        /// Path of the prompt file.
        path: String,
        /// Cursor position as a byte offset.
        cursor_offset: usize,
        /// Unsaved text, when the buffer was modified.
        unsaved_text: Option<String>,
    },
    /// A terminal buffer.
    Terminal {
        /// Working directory, when known.
        cwd: Option<String>,
    },
    /// A chat buffer.
    Chat {
        /// Identifies the chat.
        chat_id: String,
    },
    /// Any other kind of item, with its own payload.
    Item {
        /// The item kind. Stored as `item_kind` because `kind` is the tag.
        #[serde(rename = "item_kind")]
        kind: String,
        /// Kind specific data.
        payload: serde_json::Value,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restore_record_round_trips_every_variant() {
        let records = vec![
            RestoreRecord::File {
                path: "/a/b.kt".into(),
                cursor_offset: 12,
                unsaved_text: Some("x".into()),
            },
            RestoreRecord::File {
                path: "/a/c.kt".into(),
                cursor_offset: 0,
                unsaved_text: None,
            },
            RestoreRecord::Scratch {
                name: "*scratch*".into(),
            },
            RestoreRecord::Prompt {
                path: "/p.md".into(),
                cursor_offset: 3,
                unsaved_text: None,
            },
            RestoreRecord::Terminal {
                cwd: Some("/tmp".into()),
            },
            RestoreRecord::Terminal { cwd: None },
            RestoreRecord::Chat {
                chat_id: "c1".into(),
            },
            RestoreRecord::Item {
                kind: "k".into(),
                payload: serde_json::json!({"a": [1, 2]}),
            },
        ];
        for record in records {
            let text = serde_json::to_string(&record).expect("serialize");
            let back: RestoreRecord = serde_json::from_str(&text).expect("deserialize");
            assert_eq!(back, record);
        }
        let text =
            serde_json::to_string(&RestoreRecord::Scratch { name: "n".into() }).expect("serialize");
        assert_eq!(text, r#"{"kind":"scratch","name":"n"}"#);
    }
}
