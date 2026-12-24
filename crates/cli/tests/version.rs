//! `bongos --version` answers even where no editor sits next to the command line.

// The test is about the real command-line binary, so it runs it as a process.
#![allow(clippy::disallowed_methods)]

use std::path::PathBuf;
use std::process::Command;

#[test]
fn version_prints_without_an_editor_next_to_it() {
    // A directory of this run alone, holding a copy of the command line and nothing else.
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "cli-version-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(dir.join("home")).unwrap();
    let cli = dir.join("bongos");
    std::fs::copy(env!("CARGO_BIN_EXE_cli"), &cli).unwrap();

    let output = Command::new(&cli)
        .arg("--version")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir.join("home"))
        .output()
        .unwrap();
    std::fs::remove_dir_all(&dir).ok();

    assert!(
        output.status.success(),
        "--version failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        format!(
            "{}\n{}\n",
            bongos_version::version_line("bongos"),
            bongos_version::fork_line()
        )
    );
}
