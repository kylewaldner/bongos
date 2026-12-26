//! The commands an attached agent may run. Only the names in [`ALLOWED`] run, and only when
//! [`forbidden`] does not classify them as a command that decides, approves or changes trust,
//! credentials, confinement or settings.

use std::collections::HashSet;

/// The action names an attached agent may run, sorted by byte order with no duplicates.
pub const ALLOWED: &[&str] = &[
    "buffer_search::Deploy",
    "editor::Cancel",
    "file_finder::Toggle",
    "menu::Cancel",
    "outline_panel::Toggle",
    "pane::ActivateNextItem",
    "pane::ActivatePreviousItem",
    "pane::DeploySearch",
    "pane::SplitDown",
    "pane::SplitRight",
    "project_panel::Toggle",
    "tab_switcher::Toggle",
    "terminal::Toggle",
    "workspace::ActivateNextPane",
    "workspace::Open",
];

/// Why an action name can never be on the attach allowlist.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Class {
    /// Approving or rejecting a change.
    Approve,
    /// Signing.
    Sign,
    /// Enrolling a device, key or approver.
    Enroll,
    /// Retiring a device, key or approver.
    Retire,
    /// Showing or changing who approves.
    Approvers,
    /// Pairing a device.
    Pairing,
    /// Granting or revoking a grant.
    Grants,
    /// Trusting a project, worktree or peer.
    Trust,
    /// Decisions taken while nobody watches.
    UnattendedDecisions,
    /// Confirmations of a profile, an install or a change.
    ProfileConfirmations,
    /// Keys and tokens.
    KeysAndTokens,
    /// Confinement and the sandbox.
    ConfinementAndSandbox,
    /// MCP settings.
    McpSettings,
    /// Agent attach itself.
    Attach,
    /// Settings editors.
    SettingsEditors,
}

/// Word stems that mark a forbidden command, checked in order against each word of a name, so
/// `approver` must come before `approv`.
const WORD_STEMS: &[(&str, Class)] = &[
    ("approver", Class::Approvers),
    ("approv", Class::Approve),
    ("sign", Class::Sign),
    ("enrol", Class::Enroll),
    ("retir", Class::Retire),
    ("pairing", Class::Pairing),
    ("grant", Class::Grants),
    ("trust", Class::Trust),
    ("unattend", Class::UnattendedDecisions),
    ("confirm", Class::ProfileConfirmations),
    ("key", Class::KeysAndTokens),
    ("token", Class::KeysAndTokens),
    ("confin", Class::ConfinementAndSandbox),
    ("sandbox", Class::ConfinementAndSandbox),
];

/// Prefixes stripped from a word before matching a stem, so `Untrusted` and `AutoApprove` written
/// as one word still match.
const WORD_PREFIXES: &[&str] = &["un", "dis", "re", "auto", "pre"];

/// Namespaces whose every action is forbidden.
const NAMESPACES: &[(&str, Class)] = &[
    ("approvals", Class::Approve),
    ("mcp", Class::McpSettings),
    ("attach", Class::Attach),
    ("settings_ui", Class::SettingsEditors),
    ("settings_editor", Class::SettingsEditors),
    ("keymap_editor", Class::SettingsEditors),
];

/// Classifies an action name an attached agent must never run, by its namespace (the part before
/// the last `::`) and by the words of the whole name, compared case-insensitively. Returns `None`
/// for a name in no forbidden class.
pub fn forbidden(name: &str) -> Option<Class> {
    let (namespace, identifier) = match name.rfind("::") {
        Some(index) => (&name[..index], &name[index + 2..]),
        None => ("", name),
    };
    for segment in namespace.split("::") {
        let segment = segment.to_ascii_lowercase();
        if let Some((_, class)) = NAMESPACES.iter().find(|(ns, _)| *ns == segment) {
            return Some(*class);
        }
    }
    if identifier.to_ascii_lowercase().starts_with("opensettings") {
        return Some(Class::SettingsEditors);
    }
    words(name).into_iter().find_map(|word| word_class(&word))
}

/// Whether an attached agent may run the action `name`: it is on [`ALLOWED`] and in no forbidden
/// class.
pub fn is_allowed(name: &str) -> bool {
    ALLOWED.binary_search(&name).is_ok() && forbidden(name).is_none()
}

/// The text an attached agent gets back when it asks to run `name` and may not.
pub fn refusal(name: &str) -> String {
    format!("{name} is not on the attach allowlist")
}

/// The allowed names that are registered on this build, in [`ALLOWED`] order. An allowed name
/// this build does not register is left out.
pub fn runnable<'a>(registered: impl IntoIterator<Item = &'a str>) -> Vec<&'static str> {
    let registered: HashSet<&str> = registered.into_iter().collect();
    ALLOWED
        .iter()
        .copied()
        .filter(|name| registered.contains(name) && is_allowed(name))
        .collect()
}

/// Checks that `name` is allowed and registered on this build, returning its allowlist entry, or
/// the [`refusal`] text when it may not run.
pub fn check_runnable<'a>(
    name: &str,
    registered: impl IntoIterator<Item = &'a str>,
) -> Result<&'static str, String> {
    let entry = ALLOWED
        .binary_search(&name)
        .ok()
        .map(|index| ALLOWED[index])
        .filter(|entry| is_allowed(entry));
    match entry {
        Some(entry) if registered.into_iter().any(|r| r == entry) => Ok(entry),
        _ => Err(refusal(name)),
    }
}

fn word_class(word: &str) -> Option<Class> {
    let stem_class = |word: &str| {
        WORD_STEMS
            .iter()
            .find(|(stem, _)| word.starts_with(stem))
            .map(|(_, class)| *class)
    };
    stem_class(word).or_else(|| {
        WORD_PREFIXES
            .iter()
            .filter_map(|prefix| word.strip_prefix(prefix))
            .find_map(stem_class)
    })
}

/// Splits a name into lowercase words at every non-alphanumeric character, at a lowercase or digit
/// to uppercase change, at the last capital of a run of capitals followed by a lowercase letter
/// (`MCPSettings` is `mcp` and `settings`), and between letters and digits.
fn words(name: &str) -> Vec<String> {
    let chars: Vec<char> = name.chars().collect();
    let mut words = Vec::new();
    let mut current = String::new();
    for (index, &ch) in chars.iter().enumerate() {
        if !ch.is_alphanumeric() {
            if !current.is_empty() {
                words.push(std::mem::take(&mut current));
            }
            continue;
        }
        if let Some(&previous) = index.checked_sub(1).and_then(|i| chars.get(i)) {
            let next = chars.get(index + 1).copied();
            let boundary = previous.is_alphanumeric()
                && ((ch.is_uppercase() && (previous.is_lowercase() || previous.is_numeric()))
                    || (ch.is_uppercase()
                        && previous.is_uppercase()
                        && next.is_some_and(|next| next.is_lowercase()))
                    || (ch.is_numeric() != previous.is_numeric()));
            if boundary && !current.is_empty() {
                words.push(std::mem::take(&mut current));
            }
        }
        current.extend(ch.to_lowercase());
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowed_is_sorted_and_unique() {
        assert!(!ALLOWED.is_empty());
        for pair in ALLOWED.windows(2) {
            assert!(
                pair[0] < pair[1],
                "{} must sort before {}",
                pair[0],
                pair[1]
            );
        }
    }

    #[test]
    fn no_allowed_name_is_forbidden() {
        for name in ALLOWED {
            assert_eq!(forbidden(name), None, "{name}");
            assert!(is_allowed(name), "{name}");
        }
    }

    #[test]
    fn words_split_on_case_underscores_and_digits() {
        assert_eq!(words("pane::SplitDown"), ["pane", "split", "down"]);
        assert_eq!(
            words("settings_ui::MCPSettings"),
            ["settings", "ui", "mcp", "settings"]
        );
        assert_eq!(words("x::approve_change"), ["x", "approve", "change"]);
        assert_eq!(words("x::Key2Fa"), ["x", "key", "2", "fa"]);
        assert!(words("").is_empty());
    }

    #[test]
    fn every_class_has_a_forbidden_name() {
        let table: &[(&str, Class)] = &[
            ("approvals::Approve", Class::Approve),
            ("approvals::Show", Class::Approve),
            ("bongos::approvals::Show", Class::Approve),
            ("workspace::ApproveChange", Class::Approve),
            ("x::OpenApprovals", Class::Approve),
            ("x::autoapprove", Class::Approve),
            ("x::SignChange", Class::Sign),
            ("x::ToggleSigning", Class::Sign),
            ("x::Unsigned", Class::Sign),
            ("x::EnrollKey", Class::Enroll),
            ("x::RetireKey", Class::Retire),
            ("x::ShowApprovers", Class::Approvers),
            ("x::PairingStart", Class::Pairing),
            ("x::GrantApproval", Class::Grants),
            ("x::RevokeGrants", Class::Grants),
            ("x::TrustProject", Class::Trust),
            ("x::ShowTrusted", Class::Trust),
            ("x::MarkUntrusted", Class::Trust),
            ("x::UnattendedDecide", Class::UnattendedDecisions),
            ("x::ConfirmInstall", Class::ProfileConfirmations),
            ("x::ProfileConfirmation", Class::ProfileConfirmations),
            ("x::CopyToken", Class::KeysAndTokens),
            ("x::ShowKeys", Class::KeysAndTokens),
            ("x::ConfineProject", Class::ConfinementAndSandbox),
            ("x::SandboxToggle", Class::ConfinementAndSandbox),
            ("mcp::Restart", Class::McpSettings),
            ("MCP::Restart", Class::McpSettings),
            ("attach::Start", Class::Attach),
            ("settings_ui::Open", Class::SettingsEditors),
            ("settings_editor::Open", Class::SettingsEditors),
            ("keymap_editor::EditBinding", Class::SettingsEditors),
            ("bongos::OpenSettings", Class::SettingsEditors),
            ("bongos::OpenSettingsFile", Class::SettingsEditors),
            ("agent::OpenSettings", Class::SettingsEditors),
        ];
        for (name, class) in table {
            assert_eq!(forbidden(name), Some(*class), "{name}");
            assert!(!is_allowed(name), "{name}");
        }
        for class in [
            Class::Approve,
            Class::Sign,
            Class::Enroll,
            Class::Retire,
            Class::Approvers,
            Class::Pairing,
            Class::Grants,
            Class::Trust,
            Class::UnattendedDecisions,
            Class::ProfileConfirmations,
            Class::KeysAndTokens,
            Class::ConfinementAndSandbox,
            Class::McpSettings,
            Class::Attach,
            Class::SettingsEditors,
        ] {
            assert!(table.iter().any(|(_, c)| *c == class), "{class:?}");
        }
    }

    #[test]
    fn whole_word_parts_do_not_misfire() {
        for name in [
            "x::Design",
            "x::AssignReviewer",
            "x::Monkey",
            "x::Repair",
            "editor::Cancel",
            "workspace::Open",
        ] {
            assert_eq!(forbidden(name), None, "{name}");
        }
    }

    #[test]
    fn unlisted_names_are_refused_with_the_exact_text() {
        for name in [
            "agent::OpenSettings",
            "",
            "editor::cancel",
            "editor::Cancel ",
        ] {
            assert!(!is_allowed(name), "{name:?}");
        }
        assert_eq!(
            refusal("editor::Paste"),
            "editor::Paste is not on the attach allowlist"
        );
        assert_eq!(
            check_runnable("editor::Paste", ["editor::Paste"]),
            Err("editor::Paste is not on the attach allowlist".to_string())
        );
    }

    #[test]
    fn an_allowed_but_unregistered_name_is_omitted_and_refused() {
        let registered: Vec<&str> = ALLOWED
            .iter()
            .copied()
            .filter(|name| *name != "terminal::Toggle")
            .chain(["editor::Paste", "approvals::Approve"])
            .collect();
        let names = runnable(registered.iter().copied());
        assert_eq!(names.len(), ALLOWED.len() - 1);
        assert!(!names.contains(&"terminal::Toggle"));
        assert!(!names.contains(&"editor::Paste"));
        assert!(!names.contains(&"approvals::Approve"));
        assert_eq!(
            check_runnable("terminal::Toggle", registered.iter().copied()),
            Err(refusal("terminal::Toggle"))
        );
        assert_eq!(
            check_runnable("editor::Paste", registered.iter().copied()),
            Err(refusal("editor::Paste"))
        );
        assert_eq!(
            check_runnable("approvals::Approve", registered.iter().copied()),
            Err(refusal("approvals::Approve"))
        );
        assert_eq!(
            check_runnable("workspace::Open", registered.iter().copied()),
            Ok("workspace::Open")
        );
        assert!(runnable(std::iter::empty()).is_empty());
    }
}
