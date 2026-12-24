//! Static provenance for bongos: its own version and the Zed release it was forked from.
//! Nothing here is compared with anything remote.

/// Wire-format version of the engine host protocol, shared by the CLI and the app's engine
/// host. Bump it on every change to the engine host's wire format. Dev builds embed no commit
/// sha, so this is what lets them still detect a stale CLI.
///
/// 2: a window's approval carries the person's signed line, and the host computes the
/// statement it signs.
pub const ENGINE_HOST_PROTOCOL: u32 = 2;
/// This crate's own manifest version, kept equal to `crates/bongos/Cargo.toml` by bump-version
/// and checked by a test. A release build overrides what is reported through
/// `BONGOS_RELEASE_VERSION`; this stays what a dev build is based on. The app's `AppVersion` is
/// loaded from it too.
pub const COMMITTED: &str = env!("CARGO_PKG_VERSION");
/// The Zed tag bongos was forked from.
pub const ZED_TAG: &str = "v1.9.0";
/// The full Zed commit bongos was forked from.
pub const ZED_COMMIT: &str = "ced90fc636c4ede05402befc38a63bae7fd741bd";

/// The first seven characters of [`ZED_COMMIT`].
pub fn zed_commit_short() -> &'static str {
    &ZED_COMMIT[..7]
}

include!("release_version_rule.rs");

/// Whether this binary is a release build or a local dev build.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Build {
    Release,
    Dev,
}

/// The release version baked in at build time, when one was given and is not empty.
fn baked_release() -> Option<&'static str> {
    option_env!("BONGOS_RELEASE_VERSION").filter(|value| !value.is_empty())
}

fn release_of(release: Option<&str>) -> Option<&str> {
    release.filter(|value| !value.is_empty())
}

fn build_for(release: Option<&str>) -> Build {
    if release_of(release).is_some() {
        Build::Release
    } else {
        Build::Dev
    }
}

fn version_for(release: Option<&str>) -> &str {
    release_of(release).unwrap_or(COMMITTED)
}

/// `0.4.7` for a release, `<committed>-dev (dev build)` otherwise. Never a bare number for a
/// dev build.
fn label_for(release: Option<&str>) -> String {
    match release_of(release) {
        Some(release) => release.to_string(),
        None => format!("{COMMITTED}-dev (dev build)"),
    }
}

fn version_line_for(program: &str, release: Option<&str>) -> String {
    format!("{program} {}", label_for(release))
}

fn user_agent_for(os: &str, arch: &str, release: Option<&str>) -> String {
    let label = match release_of(release) {
        Some(release) => release.to_string(),
        None => format!("{COMMITTED}-dev"),
    };
    format!("bongos/{label} ({os}; {arch})")
}

/// Whether this is a release build.
pub fn build() -> Build {
    build_for(baked_release())
}

/// The version to report: the release version, else [`COMMITTED`].
pub fn version() -> &'static str {
    version_for(baked_release())
}

/// The version as shown to people, with a dev marking on a dev build.
pub fn label() -> String {
    label_for(baked_release())
}

/// The first line of `--version`: `<program> <label>`.
pub fn version_line(program: &str) -> String {
    version_line_for(program, baked_release())
}

/// Where bongos was forked from, the second line of `--version`.
pub fn fork_line() -> String {
    format!("forked from Zed {ZED_TAG} ({})", zed_commit_short())
}

/// The HTTP user agent, `bongos/<version> (<os>; <arch>)`, without the dev parenthesis.
pub fn user_agent(os: &str, arch: &str) -> String {
    user_agent_for(os, arch, baked_release())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn origin_field(origin: &str, key: &str) -> String {
        origin
            .lines()
            .find_map(|line| line.strip_prefix(key))
            .unwrap_or_else(|| panic!("ORIGIN.md has no `{key}` line"))
            .trim()
            .to_string()
    }

    #[test]
    fn release_label_and_line() {
        assert_eq!(label_for(Some("0.4.7")), "0.4.7");
        assert_eq!(
            version_line_for("bongos-headless", Some("0.4.7")),
            "bongos-headless 0.4.7"
        );
        assert_eq!(build_for(Some("0.4.7")), Build::Release);
        assert_eq!(version_for(Some("0.4.7")), "0.4.7");
    }

    #[test]
    fn unset_or_empty_is_a_dev_build() {
        for release in [None, Some("")] {
            assert_eq!(label_for(release), format!("{COMMITTED}-dev (dev build)"));
            assert_eq!(
                version_line_for("bongos-headless", release),
                format!("bongos-headless {COMMITTED}-dev (dev build)")
            );
            assert_eq!(build_for(release), Build::Dev);
            assert_eq!(version_for(release), COMMITTED);
        }
    }

    #[test]
    fn user_agent_format() {
        assert_eq!(
            user_agent_for("linux", "x86_64", Some("0.4.7")),
            "bongos/0.4.7 (linux; x86_64)"
        );
        assert_eq!(
            user_agent_for("linux", "x86_64", None),
            format!("bongos/{COMMITTED}-dev (linux; x86_64)")
        );
    }

    #[test]
    fn fork_line_format() {
        assert_eq!(fork_line(), "forked from Zed v1.9.0 (ced90fc)");
    }

    #[test]
    fn release_version_rule_table() {
        for ok in [
            None,
            Some(""),
            Some("0.4.7"),
            Some("10.20.300"),
            Some("0.0.0"),
        ] {
            assert_eq!(check_release_version(ok), Ok(()), "{ok:?}");
        }
        for bad in [
            "v0.4.7",
            "0.4",
            "0.4.7-rc1",
            "0.4.7.1",
            "a.b.c",
            "0..1",
            " 0.4.7",
            "-1.0.0",
            "01.2.3",
            "1.02.3",
            "1.2.03",
            "00.0.0",
        ] {
            assert_eq!(
                check_release_version(Some(bad)),
                Err(format!("BONGOS_RELEASE_VERSION must be X.Y.Z, got `{bad}`")),
                "{bad}"
            );
        }
    }

    #[test]
    fn committed_matches_the_app_manifest() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../bongos/Cargo.toml");
        let manifest = std::fs::read_to_string(path).expect("crates/bongos/Cargo.toml readable");
        let version = manifest
            .lines()
            .find_map(|line| line.strip_prefix("version = "))
            .expect("the manifest has a version line")
            .trim()
            .trim_matches('"');
        assert_eq!(COMMITTED, version);
    }

    #[test]
    fn constants_match_origin_md() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../ORIGIN.md");
        let origin = std::fs::read_to_string(path).expect("ORIGIN.md should be readable");
        assert_eq!(origin_field(&origin, "Zed tag:"), ZED_TAG);
        assert_eq!(origin_field(&origin, "Zed commit:"), ZED_COMMIT);
    }
}
