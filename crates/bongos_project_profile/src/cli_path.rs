//! Finds the `bongos` command that a scheduled trigger runs: the one that ships with this app.
//! On Linux it is `../bin/bongos` of a bundle, or `cli` beside a development binary; on macOS
//! it is the bundle's auxiliary executable `cli`, which sits in the same folder as the app's
//! own binary. A candidate counts only when it is a regular executable file that is not the
//! app itself.

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use gpui::App;

pub const CANNOT_FIND: &str = "cannot find the bongos command next to this app";

pub fn init(_cx: &mut App) {}

/// The command beside the running app.
pub fn resolve() -> Result<PathBuf> {
    resolve_from(&std::env::current_exe()?)
}

/// The command beside the app binary `exe`.
pub fn resolve_from(exe: &Path) -> Result<PathBuf> {
    pick(exe, &candidates(exe, cfg!(target_os = "macos")))
}

/// Where the command may be, in order of preference.
pub fn candidates(exe: &Path, macos: bool) -> Vec<PathBuf> {
    let Some(directory) = exe.parent() else {
        return Vec::new();
    };
    if macos {
        // `path_for_auxiliary_executable("cli")` looks in the folder of the app's binary.
        vec![directory.join("cli")]
    } else {
        vec![directory.join("../bin/bongos"), directory.join("cli")]
    }
}

/// The first candidate that is a regular executable file other than `exe`, canonicalized.
pub fn pick(exe: &Path, candidates: &[PathBuf]) -> Result<PathBuf> {
    let own = exe.canonicalize().ok();
    for candidate in candidates {
        let Ok(path) = candidate.canonicalize() else {
            continue;
        };
        if own.as_ref() != Some(&path) && is_executable_file(&path) {
            return Ok(path);
        }
    }
    bail!(CANNOT_FIND)
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    fn write(path: &Path, mode: u32) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn finds_the_bundled_command_and_the_one_beside_a_development_binary() {
        let temp = tempfile::TempDir::new().unwrap();
        let bundle = temp.path().join("bundle");
        write(&bundle.join("libexec/bongos-editor"), 0o755);
        write(&bundle.join("bin/bongos"), 0o755);
        let found = resolve_from(&bundle.join("libexec/bongos-editor")).unwrap();
        assert_eq!(found, bundle.join("bin/bongos").canonicalize().unwrap());

        let development = temp.path().join("target");
        write(&development.join("bongos"), 0o755);
        write(&development.join("cli"), 0o755);
        let found = resolve_from(&development.join("bongos")).unwrap();
        assert_eq!(found, development.join("cli").canonicalize().unwrap());
    }

    #[test]
    fn refuses_the_app_itself_and_files_that_are_not_executable() {
        let temp = tempfile::TempDir::new().unwrap();
        let exe = temp.path().join("bin/app");
        write(&exe, 0o755);
        // `cli` is the app (through a link): refused.
        std::os::unix::fs::symlink(&exe, temp.path().join("bin/cli")).unwrap();
        let error = resolve_from(&exe).unwrap_err();
        assert_eq!(error.to_string(), CANNOT_FIND);
        // A plain file without the executable bit and a directory are refused too.
        std::fs::remove_file(temp.path().join("bin/cli")).unwrap();
        write(&temp.path().join("bin/cli"), 0o644);
        assert!(resolve_from(&exe).is_err());
        std::fs::remove_file(temp.path().join("bin/cli")).unwrap();
        std::fs::create_dir(temp.path().join("bin/cli")).unwrap();
        assert!(resolve_from(&exe).is_err());
    }

    #[test]
    fn macos_looks_only_beside_the_binary() {
        let exe = Path::new("/Applications/Bongos.app/Contents/MacOS/bongos");
        assert_eq!(
            candidates(exe, true),
            [PathBuf::from("/Applications/Bongos.app/Contents/MacOS/cli")]
        );
    }
}
