use crate::platform::Platform;

/// Everything a job writes lives under this directory, outside the workspace and `$HOME`.
pub const HOSTED_ROOT: &str = "/tmp/bongos-hosted";
pub const APP_DIR: &str = "/tmp/bongos-hosted/headless";
pub const PROJECT_DIR: &str = "/tmp/bongos-hosted/project";
pub const DATA_DIR: &str = "/tmp/bongos-hosted/data";
pub const HEADLESS: &str = "/tmp/bongos-hosted/headless/bin/bongos-headless";

/// The shell of a runner: the commands and paths a job's scripts use on its platform. This is the
/// one place that spells them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunnerShell(pub Platform);

impl RunnerShell {
    pub fn platform(self) -> Platform {
        self.0
    }

    /// Checks the sums in `list` and nothing else.
    pub fn sha256_check(self, list: &str) -> String {
        format!("sha256sum --check --strict {list}")
    }

    /// The line of one file: its sum and name. `file` is already quoted for the shell.
    pub fn sha256_file(self, file: &str) -> String {
        format!("sha256sum -- {file}")
    }

    /// The sum of the standard input.
    pub fn sha256_of_stdin(self) -> &'static str {
        "sha256sum"
    }

    /// Makes a temporary directory and prints its path.
    pub fn mktemp_dir(self) -> &'static str {
        "mktemp -d"
    }

    pub fn hosted_root(self) -> &'static str {
        HOSTED_ROOT
    }

    pub fn app_dir(self) -> &'static str {
        APP_DIR
    }

    pub fn project_dir(self) -> &'static str {
        PROJECT_DIR
    }

    pub fn data_dir(self) -> &'static str {
        DATA_DIR
    }

    pub fn headless(self) -> &'static str {
        HEADLESS
    }
}

#[cfg(test)]
#[path = "shell_tests.rs"]
mod tests;
