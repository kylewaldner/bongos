//! The texts appended to an agent's system file to explain the engine-owned result fields: one
//! for an unattended run, one for an attended run, and one about `bongos_prerequisite` that is
//! appended only while `unattended_runs.enabled` is on. A project replaces any with
//! `unattended/<name>.md` in its definitions directory.

use std::fs;
use std::path::Path;

use bongos_workflow::dispatch::UnattendedTexts;

/// The shipped text of an unattended run.
pub const UNATTENDED_TEXT: &str = include_str!("../assets/unattended.md");
/// The shipped text of an attended run.
pub const ATTENDED_TEXT: &str = include_str!("../assets/attended.md");
/// The shipped text about `bongos_prerequisite`.
pub const PREREQUISITE_TEXT: &str = include_str!("../assets/prerequisite.md");

/// The folder of a definitions directory that holds replacement texts.
pub const OVERRIDE_DIR: &str = "unattended";

/// The texts for a project whose definitions directory is `definitions`: each shipped text, or the
/// project's `unattended/<name>.md` when that file exists and is not empty.
pub fn texts(definitions: &Path) -> UnattendedTexts {
    let pick = |name: &str, shipped: &str| {
        fs::read_to_string(definitions.join(OVERRIDE_DIR).join(format!("{name}.md")))
            .ok()
            .filter(|text| !text.trim().is_empty())
            .unwrap_or_else(|| shipped.to_string())
    };
    UnattendedTexts {
        unattended: pick("unattended", UNATTENDED_TEXT),
        attended: pick("attended", ATTENDED_TEXT),
        prerequisite: pick("prerequisite", PREREQUISITE_TEXT),
    }
}

/// The shipped texts, with no project replacement.
pub fn shipped() -> UnattendedTexts {
    UnattendedTexts {
        unattended: UNATTENDED_TEXT.to_string(),
        attended: ATTENDED_TEXT.to_string(),
        prerequisite: PREREQUISITE_TEXT.to_string(),
    }
}
