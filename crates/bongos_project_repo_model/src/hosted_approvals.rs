//! The unattended-approvals setting of a hosted project: `[approvals] unattended` in
//! `definitions/github/github.toml`, read fail-closed. Anything that is not a plain `true`
//! leaves it off, and a value or text that cannot be read says why.

/// The start of the line a hosted run records when it approved a question by itself.
pub const UNATTENDED_LINE: &str = "approved automatically: unattended approvals";

/// The line recording an automatic approval under the settings file at `commit`, which is
/// shortened to its first 8 characters.
pub fn unattended_line(commit: &str) -> String {
    let short: String = commit.chars().take(8).collect();
    format!("{UNATTENDED_LINE} (definitions/github/github.toml at {short})")
}

/// Whether unattended approvals are on, and why a setting that was written could not be read.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Unattended {
    pub on: bool,
    pub problem: Option<String>,
}

impl Unattended {
    fn off_because(problem: String) -> Self {
        Self {
            on: false,
            problem: Some(problem),
        }
    }
}

/// Reads `[approvals] unattended` from the text of the hosted settings file (`None` when the
/// file does not exist). Off, with no problem, when the file, the table or the key is absent;
/// off, with a problem, when the text is not TOML or the value is not a boolean.
pub fn unattended_approvals(github_toml: Option<&str>) -> Unattended {
    let Some(text) = github_toml else {
        return Unattended::default();
    };
    let document: toml::Table = match text.parse() {
        Ok(document) => document,
        Err(error) => {
            return Unattended::off_because(format!(
                "definitions/github/github.toml is not valid TOML: {}",
                error.message()
            ));
        }
    };
    let Some(approvals) = document.get("approvals") else {
        return Unattended::default();
    };
    let Some(table) = approvals.as_table() else {
        return Unattended::off_because("[approvals] must be a table".to_string());
    };
    match table.get("unattended") {
        None => Unattended::default(),
        Some(toml::Value::Boolean(on)) => Unattended {
            on: *on,
            problem: None,
        },
        Some(_) => {
            Unattended::off_because("approvals.unattended must be true or false".to_string())
        }
    }
}
