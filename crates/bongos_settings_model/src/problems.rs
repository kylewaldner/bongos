//! Values in a settings file that the settings schema rejects.

use jsonschema::error::ValidationErrorKind as Kind;
use serde_json::Value;

use crate::{PathSegment, Problem, ProblemKind, SettingPath};

/// The problems of `base` against `schema`, sorted by path, one per path. A file that does not
/// parse, or a schema that does not compile, has no problems listed here.
///
/// An unknown key (`additionalProperties`, `unevaluatedProperties`) is reported at the key
/// itself. `type` is a wrong type; `enum`, `const`, and a `oneOf` or `anyOf` with a branch that
/// failed only on `enum` or `const` are not a choice; `minimum`, `maximum`, their exclusive forms
/// and `multipleOf` are out of range; any other `oneOf` or `anyOf` is a wrong type. Other
/// keywords (`required`, string length, patterns and the like) are not listed. When one value
/// fails several keywords, the wrong type wins, then the bad choice.
pub fn problems(base: &str, schema: &Value) -> Vec<Problem> {
    let Ok(root) = serde_json_lenient::from_str::<Value>(base) else {
        return Vec::new();
    };
    let Ok(validator) = jsonschema::validator_for(schema) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for error in validator.iter_errors(&root) {
        let parent = setting_path(&root, error.instance_path().as_str());
        match error.kind() {
            Kind::AdditionalProperties { unexpected }
            | Kind::UnevaluatedProperties { unexpected } => {
                for name in unexpected {
                    let mut path = parent.clone();
                    path.push(PathSegment::Key(name.clone()));
                    let raw = error.instance().get(name.as_str()).map(raw_text);
                    found.push(Problem {
                        path,
                        kind: ProblemKind::UnknownKey,
                        raw: raw.unwrap_or_default(),
                    });
                }
            }
            kind => {
                if let Some(kind) = problem_kind(kind) {
                    found.push(Problem {
                        path: parent,
                        kind,
                        raw: raw_text(error.instance()),
                    });
                }
            }
        }
    }
    found.sort_by(|a, b| a.path.cmp(&b.path).then(rank(a.kind).cmp(&rank(b.kind))));
    found.dedup_by(|a, b| a.path == b.path);
    found
}

fn problem_kind(kind: &Kind) -> Option<ProblemKind> {
    match kind {
        Kind::Type { .. } => Some(ProblemKind::WrongType),
        Kind::Enum { .. } | Kind::Constant { .. } => Some(ProblemKind::NotAChoice),
        Kind::Minimum { .. }
        | Kind::Maximum { .. }
        | Kind::ExclusiveMinimum { .. }
        | Kind::ExclusiveMaximum { .. }
        | Kind::MultipleOf { .. } => Some(ProblemKind::OutOfRange),
        Kind::OneOfNotValid { context } | Kind::AnyOf { context } => {
            let only_choices = |branch: &Vec<jsonschema::ValidationError<'static>>| {
                !branch.is_empty()
                    && branch.iter().all(|error| {
                        matches!(error.kind(), Kind::Enum { .. } | Kind::Constant { .. })
                    })
            };
            if context.iter().any(only_choices) {
                Some(ProblemKind::NotAChoice)
            } else {
                Some(ProblemKind::WrongType)
            }
        }
        _ => None,
    }
}

fn rank(kind: ProblemKind) -> u8 {
    match kind {
        ProblemKind::WrongType => 0,
        ProblemKind::NotAChoice => 1,
        ProblemKind::OutOfRange => 2,
        ProblemKind::UnknownKey => 3,
    }
}

fn raw_text(value: &Value) -> String {
    serde_json::to_string(value).unwrap_or_default()
}

/// The setting path of a JSON pointer into `root`. A step into a list is an item, whatever its
/// index; every other step is a key.
fn setting_path(root: &Value, pointer: &str) -> SettingPath {
    let mut path = SettingPath::default();
    let mut value = Some(root);
    for token in pointer.split('/').skip(1) {
        let token = token.replace("~1", "/").replace("~0", "~");
        match value {
            Some(Value::Array(items)) => {
                value = token
                    .parse::<usize>()
                    .ok()
                    .and_then(|index| items.get(index));
                path.push(PathSegment::Item);
            }
            Some(Value::Object(map)) => {
                value = map.get(&token);
                path.push(PathSegment::Key(token));
            }
            _ => {
                value = None;
                path.push(PathSegment::Key(token));
            }
        }
    }
    path
}
