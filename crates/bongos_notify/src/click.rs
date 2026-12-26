//! What a clicked desktop notification runs: this app with the target's URL, or the system's
//! opener when the app cannot be started.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use bongos_notify_model::{CommandRunner, Target};

/// The system's URL opener.
pub const fn system_opener() -> &'static str {
    if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    }
}

/// The command a click runs first, `[exe, url]`, and the one it falls back to, `[opener, url]`.
pub fn click_commands(exe: &Path, opener: &str, url: &str) -> [Vec<String>; 2] {
    [
        vec![exe.to_string_lossy().into_owned(), url.to_string()],
        vec![opener.to_string(), url.to_string()],
    ]
}

/// A click on a notification for `target`: runs the app with the target's URL, and the system
/// opener when that fails. Returns whether either ran.
pub fn host_click(
    runner: &Arc<dyn CommandRunner>,
    exe: &Path,
    opener: &str,
    target: &Target,
) -> bool {
    let [primary, fallback] = click_commands(exe, opener, &target.url());
    run(runner.as_ref(), &primary).is_ok() || run(runner.as_ref(), &fallback).is_ok()
}

fn run(
    runner: &dyn CommandRunner,
    command: &[String],
) -> Result<(), bongos_notify_model::CommandError> {
    let (program, args) = command.split_first().expect("a command has a program");
    runner.spawn_detached(program, args)
}

/// The binary a click starts. The headless host cannot show a window, so beside it a GUI binary
/// is looked for; with none found the system opener is used.
pub fn gui_binary(exe: &Path, opener: &str, exists: impl Fn(&Path) -> bool) -> PathBuf {
    let headless = exe
        .file_stem()
        .is_some_and(|stem| stem == "bongos-headless");
    if !headless {
        return exe.to_path_buf();
    }
    let sibling = exe.with_file_name(format!("bongos{}", std::env::consts::EXE_SUFFIX));
    if exists(&sibling) {
        sibling
    } else {
        PathBuf::from(opener)
    }
}

#[cfg(test)]
#[path = "click_tests.rs"]
mod tests;
