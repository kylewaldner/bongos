//! The platform a hosted runner runs on: what the generator needs to know to install and run the
//! headless binary there.

/// The platform of a runner label.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Platform {
    #[default]
    LinuxX86_64,
}

impl Platform {
    /// The platform part of the release archive name
    /// (`bongos-headless-<version>-<suffix>.tar.gz`).
    pub fn archive_suffix(self) -> &'static str {
        match self {
            Platform::LinuxX86_64 => "linux-x86_64",
        }
    }

    /// The platform of a runner label. Every label is Linux x86-64 today.
    pub fn from_label(label: &str) -> Platform {
        let _ = label;
        Platform::LinuxX86_64
    }
}
