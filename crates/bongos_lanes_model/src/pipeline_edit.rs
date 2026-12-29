//! The one-line edit of a project's lane table that the settings page makes: `enabled` under
//! `[pipeline]`. Everything else in the file (other keys, comments, order) is kept.

use toml_edit::{DocumentMut, value};

/// `text` with `[pipeline] enabled` set to `enabled`: the table is added at the end when it is
/// missing, and the key when the table lacks it. `Err` is the parse problem of `text`.
pub fn set_pipeline_enabled(text: &str, enabled: bool) -> Result<String, String> {
    let mut document: DocumentMut = text.parse().map_err(|error| format!("{error}"))?;
    let Some(item) = document.get_mut("pipeline") else {
        // Appended as text: the document model would put a trailing comment after the table.
        let separator = match text {
            "" => "",
            text if text.ends_with("\n\n") => "",
            text if text.ends_with('\n') => "\n",
            _ => "\n\n",
        };
        return Ok(format!(
            "{text}{separator}[pipeline]\nenabled = {enabled}\n"
        ));
    };
    let table = item
        .as_table_like_mut()
        .ok_or_else(|| "pipeline must be a table".to_string())?;
    match table.get_mut("enabled") {
        // Assign through the existing value so its trailing comment stays.
        Some(item) if item.is_value() => {
            let decor = item.as_value().map(|existing| existing.decor().clone());
            let mut replaced = value(enabled);
            if let (Some(decor), Some(new)) = (decor, replaced.as_value_mut()) {
                *new.decor_mut() = decor;
            }
            *item = replaced;
        }
        _ => {
            table.insert("enabled", value(enabled));
        }
    }
    Ok(document.to_string())
}

#[cfg(test)]
mod tests {
    use super::set_pipeline_enabled;
    use crate::parse;

    #[test]
    fn adds_the_table_when_it_is_missing() {
        let text = "schema = 1\n\n# the kinds\n";
        let edited = set_pipeline_enabled(text, true).unwrap();
        assert_eq!(edited, format!("{text}\n[pipeline]\nenabled = true\n"));
        assert!(parse(&edited).unwrap().pipeline.enabled);
    }

    #[test]
    fn adds_the_key_to_a_table_without_it() {
        let text = "schema = 1\n[pipeline]\nremote_poll_seconds = 30\n";
        let edited = set_pipeline_enabled(text, true).unwrap();
        let table = parse(&edited).unwrap();
        assert!(table.pipeline.enabled);
        assert_eq!(table.pipeline.remote_poll_seconds, 30);
    }

    #[test]
    fn flips_a_false_key_and_keeps_comments() {
        let text = "# top\nschema = 1\n[pipeline]\n# why\nenabled = false # for now\nremote_poll_seconds = 30\n";
        let edited = set_pipeline_enabled(text, true).unwrap();
        assert_eq!(
            edited,
            "# top\nschema = 1\n[pipeline]\n# why\nenabled = true # for now\nremote_poll_seconds = 30\n"
        );
        let off = set_pipeline_enabled(&edited, false).unwrap();
        assert!(!parse(&off).unwrap().pipeline.enabled);
    }

    #[test]
    fn refuses_text_that_does_not_parse() {
        assert!(set_pipeline_enabled("schema = [", true).is_err());
    }
}
