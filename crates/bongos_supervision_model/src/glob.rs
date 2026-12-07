//! Path globs shared by the protected section and the compatibility classes. `*` stays inside
//! one path segment, `**` crosses directories.

use globset::{GlobBuilder, GlobSet, GlobSetBuilder};

/// A compiled list of globs.
#[derive(Debug, Clone)]
pub(crate) struct Globs(GlobSet);

impl Globs {
    /// Compiles every glob, or names the first one that is invalid with the reason.
    pub(crate) fn new<S: AsRef<str>>(globs: &[S]) -> Result<Self, (String, String)> {
        let mut builder = GlobSetBuilder::new();
        for glob in globs {
            let glob = glob.as_ref();
            let compiled = GlobBuilder::new(glob)
                .literal_separator(true)
                .build()
                .map_err(|error| (glob.to_string(), error.kind().to_string()))?;
            builder.add(compiled);
        }
        builder
            .build()
            .map(Globs)
            .map_err(|error| (String::new(), error.to_string()))
    }

    /// Compiles the globs that are valid and skips the others; for built-in lists, which are
    /// checked by the tests.
    pub(crate) fn lossy<S: AsRef<str>>(globs: &[S]) -> Self {
        let valid: Vec<&str> = globs
            .iter()
            .map(AsRef::as_ref)
            .filter(|glob| Self::new(&[*glob]).is_ok())
            .collect();
        Self::new(&valid).unwrap_or_else(|_| Self(GlobSet::empty()))
    }

    pub(crate) fn is_match(&self, path: &str) -> bool {
        self.0.is_match(path)
    }
}

/// Parses TOML text as a document.
pub(crate) fn parse_toml(text: &str) -> Result<toml::Value, String> {
    toml::from_str::<toml::Table>(text)
        .map(toml::Value::Table)
        .map_err(|error| error.message().to_string())
}
