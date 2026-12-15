use std::fmt;

use serde::{Deserialize, Serialize};

/// The name of a buffer's major mode, such as `keymap-editor-mode`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ModeName(String);

impl ModeName {
    /// Wraps an already formed mode name.
    pub fn new(name: impl Into<String>) -> Self {
        Self(name.into())
    }

    /// The name as a string slice.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Derives a mode name from a Rust type path: takes the last `::` segment,
    /// drops generic arguments, converts CamelCase to kebab-case and appends
    /// `-mode`. `editor::KeymapEditor` becomes `keymap-editor-mode`.
    pub fn from_type_name(path: &str) -> Self {
        let without_generics = path.split('<').next().unwrap_or(path);
        let segment = without_generics
            .rsplit("::")
            .next()
            .unwrap_or(without_generics)
            .trim();
        let chars: Vec<char> = segment.chars().collect();
        let mut out = String::new();
        for (i, &c) in chars.iter().enumerate() {
            if c.is_uppercase() && i > 0 {
                let prev = chars[i - 1];
                let next_lower = chars.get(i + 1).is_some_and(|n| n.is_lowercase());
                if prev.is_lowercase()
                    || prev.is_ascii_digit()
                    || (prev.is_uppercase() && next_lower)
                {
                    out.push('-');
                }
            }
            out.extend(c.to_lowercase());
        }
        out.push_str("-mode");
        Self(out)
    }
}

impl fmt::Display for ModeName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_type_name_converts_keymap_editor() {
        assert_eq!(
            ModeName::from_type_name("editor::KeymapEditor").as_str(),
            "keymap-editor-mode"
        );
    }

    #[test]
    fn from_type_name_handles_acronyms_and_generics() {
        assert_eq!(
            ModeName::from_type_name("HTMLView").as_str(),
            "html-view-mode"
        );
        assert_eq!(
            ModeName::from_type_name("a::b::Foo<Bar>").as_str(),
            "foo-mode"
        );
        assert_eq!(
            ModeName::from_type_name("Terminal").to_string(),
            "terminal-mode"
        );
    }
}
