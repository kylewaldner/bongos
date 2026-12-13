//! Reading a result out of what an agent ended with: lenient extraction here, strict checking by
//! [`crate::schema::validate`] afterwards.

use std::fmt;

use serde_json::Value;

/// Why no result could be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtractError {
    /// No structured output and no fenced block that holds a result.
    NoResult,
    /// The last fenced `json` block is not JSON.
    NotJson(String),
}

impl fmt::Display for ExtractError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ExtractError::NoResult => {
                formatter.write_str("the agent returned no structured result")
            }
            ExtractError::NotJson(error) => {
                write!(formatter, "the last fenced json block is not JSON: {error}")
            }
        }
    }
}

impl std::error::Error for ExtractError {}

/// The result of an agent: the runner's structured output when it has one, else the last fenced
/// block tagged `json` in `final_text`, else the last fenced block that parses as a JSON object.
/// Prose is never read for one.
pub fn extract(structured: Option<&Value>, final_text: &str) -> Result<Value, ExtractError> {
    if let Some(value) = structured.filter(|value| !value.is_null()) {
        return Ok(value.clone());
    }
    let blocks = fenced_blocks(final_text);
    if let Some((_, body)) = blocks
        .iter()
        .rev()
        .find(|(info, _)| info.eq_ignore_ascii_case("json"))
    {
        return serde_json::from_str(body.trim())
            .map_err(|error| ExtractError::NotJson(error.to_string()));
    }
    blocks
        .iter()
        .rev()
        .filter_map(|(_, body)| serde_json::from_str::<Value>(body.trim()).ok())
        .find(Value::is_object)
        .ok_or(ExtractError::NoResult)
}

/// The closed fenced blocks of `text` in order, each as its info string and body. A fence is a
/// line of three or more backticks, indented by at most three spaces; it closes at a line of at
/// least as many backticks and nothing else.
fn fenced_blocks(text: &str) -> Vec<(String, String)> {
    let mut blocks = Vec::new();
    let mut open: Option<(usize, String, Vec<&str>)> = None;
    for line in text.lines() {
        let trimmed = line.trim_start_matches(' ');
        let indent = line.len() - trimmed.len();
        let ticks = trimmed.chars().take_while(|c| *c == '`').count();
        let fence = indent <= 3 && ticks >= 3;
        match &mut open {
            None if fence => {
                let info = trimmed[ticks..].trim();
                if !info.contains('`') {
                    open = Some((ticks, info.to_string(), Vec::new()));
                }
            }
            Some((width, _, _))
                if fence && ticks >= *width && trimmed[ticks..].trim().is_empty() =>
            {
                if let Some((_, info, body)) = open.take() {
                    blocks.push((info, body.join("\n")));
                }
            }
            Some((_, _, body)) => body.push(line),
            None => {}
        }
    }
    blocks
}
