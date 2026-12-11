//! The request file handed to the publish skill and the result file it writes back.
//!
//! Pure data and validation: the result is trusted only after its nonce, schema,
//! action and url have all been checked against the request that started the run.

use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Url;

/// The lowest skill version whose results are accepted.
pub const MIN_SKILL_VERSION: u32 = 1;

/// The text of the publish skill, installed for the user.
pub const SKILL_MD: &str = include_str!("../skill/publish-diagram/SKILL.md");

const SCHEMA: u32 = 1;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum RequestMode {
    Create,
    Update { url: String },
    Delete { url: String },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PublishRequest {
    pub schema: u32,
    pub nonce: String,
    pub mode: RequestMode,
    /// Path of the HTML file to publish.
    pub html: String,
    /// Path the skill writes its result to.
    pub result: String,
    /// When the run started, in seconds since the Unix epoch; a later run that finds the job
    /// without a result tells its age by it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started: Option<u64>,
    /// The task the diagram belongs to; a later run adopts the result only for the same task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    /// The diagram's slug; a later run adopts the result only for the same diagram.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
}

/// The message that starts the skill for a request file.
pub fn request_line(path: impl AsRef<Path>) -> String {
    format!(
        "Use the publish-diagram skill with the request file {}.",
        path.as_ref().display()
    )
}

/// Which urls are accepted: https only, with one of these hosts.
#[derive(Clone, Debug, PartialEq)]
pub struct UrlPolicy {
    pub hosts: Vec<String>,
}

impl Default for UrlPolicy {
    fn default() -> Self {
        Self {
            hosts: vec!["claude.ai".to_string()],
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum SkillOutcome {
    Created { url: String },
    Updated { url: String },
    Deleted { url: String },
    Failed { reason: String },
}

#[derive(Clone, Debug, PartialEq)]
pub enum ResultError {
    /// The result file does not exist. Never returned by `parse`; the caller
    /// reports it when it finds no file.
    Missing,
    Empty,
    Malformed,
    Schema,
    Nonce,
    SkillTooOld {
        found: u32,
        needed: u32,
    },
    NoUrl,
    NotHttps,
    HostNotAllowed,
    ActionMismatch,
    UrlChanged,
}

impl std::fmt::Display for ResultError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Missing => write!(f, "the skill wrote no result file"),
            Self::Empty => write!(f, "the result file is empty"),
            Self::Malformed => write!(f, "the result file is not valid"),
            Self::Schema => write!(f, "the result file has an unknown schema"),
            Self::Nonce => write!(f, "the result file belongs to another run"),
            Self::SkillTooOld { found, needed } => write!(
                f,
                "the installed skill is version {found}, version {needed} is needed"
            ),
            Self::NoUrl => write!(f, "the result has no url"),
            Self::NotHttps => write!(f, "the result url is not an https url"),
            Self::HostNotAllowed => write!(f, "the result url is on a host that is not allowed"),
            Self::ActionMismatch => write!(f, "the result action does not match the request"),
            Self::UrlChanged => write!(f, "the result url differs from the recorded url"),
        }
    }
}

impl std::error::Error for ResultError {}

/// Validates the bytes of a result file against the request that started the run.
pub fn parse(
    bytes: &[u8],
    request: &PublishRequest,
    policy: &UrlPolicy,
) -> Result<SkillOutcome, ResultError> {
    if bytes.is_empty() {
        return Err(ResultError::Empty);
    }
    let value: Value = serde_json::from_slice(bytes).map_err(|_| ResultError::Malformed)?;
    let object = value.as_object().ok_or(ResultError::Malformed)?;

    let number = |key: &str| -> Result<Option<u64>, ResultError> {
        match object.get(key) {
            None => Ok(None),
            Some(v) => v.as_u64().map(Some).ok_or(ResultError::Malformed),
        }
    };
    let text = |key: &str| -> Result<Option<&str>, ResultError> {
        match object.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(v) => v.as_str().map(Some).ok_or(ResultError::Malformed),
        }
    };

    if text("nonce")? != Some(request.nonce.as_str()) {
        return Err(ResultError::Nonce);
    }
    if number("schema")? != Some(u64::from(SCHEMA)) {
        return Err(ResultError::Schema);
    }
    let found = number("skill_version")?.unwrap_or(0);
    let found = u32::try_from(found).unwrap_or(u32::MAX);
    if found < MIN_SKILL_VERSION {
        return Err(ResultError::SkillTooOld {
            found,
            needed: MIN_SKILL_VERSION,
        });
    }

    match text("status")? {
        Some("error") => {
            let reason = text("reason")?.unwrap_or("the skill reported an error");
            return Ok(SkillOutcome::Failed {
                reason: reason.to_string(),
            });
        }
        Some("ok") => {}
        _ => return Err(ResultError::Malformed),
    }

    let expected = match request.mode {
        RequestMode::Create => "created",
        RequestMode::Update { .. } => "updated",
        RequestMode::Delete { .. } => "deleted",
    };
    if text("action")? != Some(expected) {
        return Err(ResultError::ActionMismatch);
    }

    let url = text("url")?.ok_or(ResultError::NoUrl)?;
    check_url(url, policy)?;
    match &request.mode {
        RequestMode::Create => Ok(SkillOutcome::Created {
            url: url.to_string(),
        }),
        RequestMode::Update { url: recorded } => {
            if url != recorded {
                return Err(ResultError::UrlChanged);
            }
            Ok(SkillOutcome::Updated {
                url: url.to_string(),
            })
        }
        RequestMode::Delete { url: recorded } => {
            if url != recorded {
                return Err(ResultError::UrlChanged);
            }
            Ok(SkillOutcome::Deleted {
                url: recorded.clone(),
            })
        }
    }
}

fn check_url(url: &str, policy: &UrlPolicy) -> Result<(), ResultError> {
    let parsed = Url::parse(url).map_err(|_| ResultError::NotHttps)?;
    // Only the canonical form passes: no padding, odd case, or dropped default port.
    if parsed.as_str() != url {
        return Err(ResultError::NotHttps);
    }
    if parsed.scheme() != "https" {
        return Err(ResultError::NotHttps);
    }
    if !parsed.username().is_empty() || parsed.password().is_some() || parsed.port().is_some() {
        return Err(ResultError::HostNotAllowed);
    }
    let host = parsed.host_str().ok_or(ResultError::HostNotAllowed)?;
    if policy.hosts.iter().any(|h| h.eq_ignore_ascii_case(host)) {
        Ok(())
    } else {
        Err(ResultError::HostNotAllowed)
    }
}

/// Reads `version: N` from the leading YAML front matter of a skill file.
pub fn skill_version(text: &str) -> Option<u32> {
    let mut lines = text.lines();
    if lines.next()?.trim_end() != "---" {
        return None;
    }
    for line in lines {
        let line = line.trim_end();
        if line == "---" {
            return None;
        }
        if let Some(rest) = line.strip_prefix("version:") {
            return rest.trim().parse().ok();
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(mode: RequestMode) -> PublishRequest {
        PublishRequest {
            schema: 1,
            nonce: "n1".into(),
            mode,
            html: "/t/a.html".into(),
            result: "/t/r.json".into(),
            started: None,
            task: None,
            slug: None,
        }
    }

    fn ok(action: &str, url: &str) -> String {
        format!(
            r#"{{"schema":1,"skill_version":1,"nonce":"n1","status":"ok","action":"{action}","url":"{url}"}}"#
        )
    }

    fn run(text: &str, mode: RequestMode) -> Result<SkillOutcome, ResultError> {
        parse(text.as_bytes(), &request(mode), &UrlPolicy::default())
    }

    fn update() -> RequestMode {
        RequestMode::Update {
            url: "https://claude.ai/a/1".into(),
        }
    }

    #[test]
    fn created_and_updated_parse() {
        assert_eq!(
            run(&ok("created", "https://claude.ai/a/1"), RequestMode::Create),
            Ok(SkillOutcome::Created {
                url: "https://claude.ai/a/1".into()
            })
        );
        assert_eq!(
            run(&ok("updated", "https://claude.ai/a/1"), update()),
            Ok(SkillOutcome::Updated {
                url: "https://claude.ai/a/1".into()
            })
        );
    }

    #[test]
    fn deleted_parses_for_delete() {
        let mode = RequestMode::Delete {
            url: "https://claude.ai/a/1".into(),
        };
        assert_eq!(
            run(&ok("deleted", "https://claude.ai/a/1"), mode),
            Ok(SkillOutcome::Deleted {
                url: "https://claude.ai/a/1".into()
            })
        );
    }

    #[test]
    fn bad_results() {
        let create = || RequestMode::Create;
        assert_eq!(run("", create()), Err(ResultError::Empty));
        assert_eq!(
            run(r#"{"schema":1,"non"#, create()),
            Err(ResultError::Malformed)
        );
        assert_eq!(
            run(
                &ok("created", "https://claude.ai/a").replace("\"n1\"", "\"n2\""),
                create()
            ),
            Err(ResultError::Nonce)
        );
        assert_eq!(
            run(
                r#"{"schema":1,"skill_version":1,"nonce":"n1","status":"ok","action":"created"}"#,
                create()
            ),
            Err(ResultError::NoUrl)
        );
        assert_eq!(
            run(&ok("created", "http://claude.ai/a"), create()),
            Err(ResultError::NotHttps)
        );
        assert_eq!(
            run(&ok("created", "https://example.com/a"), create()),
            Err(ResultError::HostNotAllowed)
        );
        assert_eq!(
            run(&ok("created", "https://u@claude.ai/a"), create()),
            Err(ResultError::HostNotAllowed)
        );
        assert_eq!(
            run(&ok("deleted", "https://claude.ai/a"), create()),
            Err(ResultError::ActionMismatch)
        );
        assert_eq!(
            run(&ok("updated", "https://claude.ai/other"), update()),
            Err(ResultError::UrlChanged)
        );
        assert_eq!(
            run(
                &ok("created", "https://claude.ai/a").replace("\"schema\":1", "\"schema\":2"),
                create()
            ),
            Err(ResultError::Schema)
        );
        assert_eq!(
            run(
                &ok("created", "https://claude.ai/a")
                    .replace("\"skill_version\":1", "\"skill_version\":0"),
                create()
            ),
            Err(ResultError::SkillTooOld {
                found: 0,
                needed: 1
            })
        );
    }

    #[test]
    fn host_case_is_not_canonical() {
        assert_eq!(
            run(&ok("created", "https://CLAUDE.ai/a"), RequestMode::Create),
            Err(ResultError::NotHttps)
        );
    }

    #[test]
    fn hostile_urls_are_rejected() {
        let create = |u: &str| run(&ok("created", u), RequestMode::Create);
        // A non-default port is a host problem; the default port is not canonical.
        assert_eq!(
            create("https://claude.ai:8443/a"),
            Err(ResultError::HostNotAllowed)
        );
        assert_eq!(
            create("https://claude.ai:443/a"),
            Err(ResultError::NotHttps)
        );
        assert_eq!(
            create("https://u:p@claude.ai/a"),
            Err(ResultError::HostNotAllowed)
        );
        assert_eq!(
            create("https://claude.ai.evil.com/a"),
            Err(ResultError::HostNotAllowed)
        );
        assert_eq!(
            create("https://evil.com/claude.ai"),
            Err(ResultError::HostNotAllowed)
        );
        assert_eq!(
            create("https://evil.com/?claude.ai"),
            Err(ResultError::HostNotAllowed)
        );
        assert_eq!(
            create("https://claude.ai./a"),
            Err(ResultError::HostNotAllowed)
        );
        assert_eq!(create("ftp://claude.ai/a"), Err(ResultError::NotHttps));
        assert_eq!(create("javascript:alert(1)"), Err(ResultError::NotHttps));
        assert_eq!(create("data:text/html,hi"), Err(ResultError::NotHttps));
        for odd in [
            " https://claude.ai/a",
            "\\thttps://claude.ai/a",
            "https://claude.ai/a ",
            "https:claude.ai/a",
            "HTTPS://claude.ai/a",
            "https://claude.ai",
        ] {
            assert_eq!(create(odd), Err(ResultError::NotHttps), "{odd:?}");
        }
    }

    #[test]
    fn mode_and_shape_mismatches() {
        let mode = || RequestMode::Delete {
            url: "https://claude.ai/a/1".into(),
        };
        assert_eq!(
            run(&ok("deleted", "https://claude.ai/a/2"), mode()),
            Err(ResultError::UrlChanged)
        );
        assert_eq!(
            run(&ok("created", "https://claude.ai/a/1"), update()),
            Err(ResultError::ActionMismatch)
        );
        for text in ["[]", "1", "\"x\"", "null"] {
            assert_eq!(run(text, RequestMode::Create), Err(ResultError::Malformed));
        }
        let base = ok("created", "https://claude.ai/a");
        assert_eq!(
            run(&base.replace("\"ok\"", "\"weird\""), RequestMode::Create),
            Err(ResultError::Malformed)
        );
        let err_no_reason = r#"{"schema":1,"skill_version":1,"nonce":"n1","status":"error"}"#;
        assert_eq!(
            run(err_no_reason, RequestMode::Create),
            Ok(SkillOutcome::Failed {
                reason: "the skill reported an error".into()
            })
        );
        assert_eq!(
            run(
                &base.replace("\"https://claude.ai/a\"", "5"),
                RequestMode::Create
            ),
            Err(ResultError::Malformed)
        );
        assert_eq!(
            run(&base.replace("\"n1\"", "5"), RequestMode::Create),
            Err(ResultError::Malformed)
        );
        // Another run's file is a nonce error even when its schema differs.
        assert_eq!(
            run(
                &base
                    .replace("\"n1\"", "\"old\"")
                    .replace("\"schema\":1", "\"schema\":9"),
                RequestMode::Create
            ),
            Err(ResultError::Nonce)
        );
    }

    #[test]
    fn error_status_fails_and_stale_nonce_wins() {
        let err =
            r#"{"schema":1,"skill_version":1,"nonce":"n1","status":"error","reason":"no login"}"#;
        assert_eq!(
            run(err, RequestMode::Create),
            Ok(SkillOutcome::Failed {
                reason: "no login".into()
            })
        );
        assert_eq!(
            run(&err.replace("n1", "old"), RequestMode::Create),
            Err(ResultError::Nonce)
        );
    }

    #[test]
    fn skill_version_reads_front_matter() {
        assert_eq!(skill_version(SKILL_MD), Some(MIN_SKILL_VERSION));
        assert_eq!(skill_version("---\nname: x\nversion: 7\n---\n"), Some(7));
        assert_eq!(skill_version("version: 3\n"), None);
        assert_eq!(skill_version("---\nname: x\n---\nversion: 3\n"), None);
        assert_eq!(skill_version("---\nversion: abc\n---\n"), None);
        assert_eq!(skill_version(""), None);
    }

    #[test]
    fn request_round_trips() {
        let req = request(update());
        let json = serde_json::to_string(&req).unwrap();
        assert!(json.contains(r#""kind":"update""#));
        assert_eq!(serde_json::from_str::<PublishRequest>(&json).unwrap(), req);
        assert_eq!(
            serde_json::to_string(&RequestMode::Create).unwrap(),
            r#"{"kind":"create"}"#
        );
        assert_eq!(
            request_line("/t/req.json"),
            "Use the publish-diagram skill with the request file /t/req.json."
        );
    }
}
