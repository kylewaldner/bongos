//! `kotlin: show jdk`: the server runtime line and the per-worktree report. Which JDK imports a
//! Gradle project (decision D11) is decided in `bongos_jdk`, re-exported here.

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

pub use bongos_jdk::{
    Detection, Jdk, JdkChoice, JdkInputs, KOTLIN_JDK_HOME, MenuEntry, NO_JDK_REASON, POM_SOURCE,
    SET_JDK_HOME_LABEL, ServerJdk, ServerJdkChoice, Toolchain, default_candidate_patterns, detect,
    find_declared_java, find_maven_java, find_toolchain, import_section, java_report,
    java_sections, major_version, release_version, server_jdk, server_section, set_jdk_home_entry,
};
use gpui::App;
use settings::{KotlinServerKind, Settings as _, SettingsLocation, WorktreeId};
use util::rel_path::RelPath;

use crate::{
    KotlinDirs, KotlinSettings,
    installed::{server_name, version_dir},
    manifest::{Manifest, current_platform},
    resolve::resolve,
};

/// The server runtime line of `kotlin: show jdk`: the `runtime` entry of `servers.toml` inside the
/// installed server, else `JAVA_HOME`.
pub fn server_runtime(
    server: KotlinServerKind,
    install_root: &Path,
    manifest: Option<&Manifest>,
    java_home: Option<&OsString>,
) -> String {
    let runtime = manifest
        .zip(current_platform())
        .and_then(|(manifest, platform)| manifest.entry(server, platform).ok())
        .and_then(|entry| {
            let runtime = entry.runtime.as_ref()?;
            Some(version_dir(install_root, server, &entry.version).join(runtime))
        });
    match (runtime, java_home) {
        (Some(path), _) => format!("{} (bundled with {})", path.display(), server_name(server)),
        (None, Some(java_home)) if !java_home.is_empty() => {
            format!("{} (JAVA_HOME)", PathBuf::from(java_home).display())
        }
        _ => "unknown (no runtime in servers.toml and JAVA_HOME is not set)".into(),
    }
}

/// What `kotlin: show jdk` needs for one worktree.
#[derive(Clone, Debug)]
pub struct JdkQuery {
    pub inputs: JdkInputs,
    pub server: KotlinServerKind,
    pub install_root: PathBuf,
}

/// The detection inputs of a worktree: its `kotlin.jdk_home` setting (project over profile over
/// user) and the process environment. Reads settings, so call it on the main thread; run
/// [`detect`] anywhere.
pub fn inputs(root: &Path, worktree_id: WorktreeId, cx: &App) -> JdkInputs {
    let setting = KotlinSettings::get(
        Some(SettingsLocation {
            worktree_id,
            path: RelPath::empty(),
        }),
        cx,
    )
    .jdk_home
    .clone();
    JdkInputs::from_environment(root, setting)
}

/// Reads the settings for a worktree on the main thread; run [`JdkQuery::report`] anywhere.
pub fn query(root: &Path, worktree_id: WorktreeId, dirs: &KotlinDirs, cx: &App) -> JdkQuery {
    let server = cx
        .try_global::<crate::KotlinRegistry>()
        .and_then(|registry| registry.manager(root))
        .and_then(|manager| manager.read(cx).worktree(worktree_id).map(|w| w.effective))
        .unwrap_or_else(|| resolve(&dirs.state_dir, root, worktree_id, cx).server);
    JdkQuery {
        inputs: inputs(root, worktree_id, cx),
        server,
        install_root: dirs.install_root.clone(),
    }
}

impl JdkQuery {
    pub fn detect(&self) -> Detection {
        detect(&self.inputs)
    }

    /// The text of one worktree's section of the "Kotlin JDK" buffer.
    pub fn report(&self, manifest: Option<&Manifest>) -> String {
        let detection = self.detect();
        let mut text = format!("{}\n", self.inputs.root.display());
        text.push_str(&import_section(&detection));
        text.push_str(&format!(
            "Server runtime ({}): {}\n",
            server_name(self.server),
            server_runtime(
                self.server,
                &self.install_root,
                manifest,
                self.inputs.java_home.as_ref(),
            )
        ));
        for note in &detection.notes {
            text.push_str(&format!("Note: {note}\n"));
        }
        text
    }
}

/// The whole "Kotlin JDK" buffer for the given worktrees.
pub fn report(queries: &[JdkQuery], manifest: Option<&Manifest>) -> String {
    if queries.is_empty() {
        return "No Kotlin project is open.\n".into();
    }
    queries
        .iter()
        .map(|query| query.report(manifest))
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn write(root: &Path, relative: &str, text: &str) {
        let path = root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn jdk(root: &Path, relative: &str, version: &str) -> PathBuf {
        write(
            root,
            &format!("{relative}/release"),
            &format!("IMPLEMENTOR=\"x\"\nJAVA_VERSION=\"{version}\"\nOS_NAME=\"Linux\"\n"),
        );
        root.join(relative)
    }

    struct Tree {
        dir: tempfile::TempDir,
    }

    impl Tree {
        fn new() -> Self {
            Self {
                dir: tempfile::tempdir().unwrap(),
            }
        }

        fn path(&self) -> &Path {
            self.dir.path()
        }

        fn project(&self) -> PathBuf {
            let project = self.path().join("project");
            fs::create_dir_all(&project).unwrap();
            project
        }

        fn inputs(&self) -> JdkInputs {
            let project = self.project();
            JdkInputs {
                setting: None,
                setting_name: KOTLIN_JDK_HOME,
                project_settings: Some(project.join(".bongos/settings.json")),
                root: project,
                java_home: None,
                candidates: vec![
                    format!("{}/home/.sdkman/candidates/java/*", self.path().display()),
                    format!("{}/usr/lib/jvm/*", self.path().display()),
                ],
            }
        }
    }

    #[test]
    fn test_unmet_toolchain_failure_is_the_failed_status_text() {
        let detection = Detection {
            choice: JdkChoice::Unmet(Toolchain {
                version: 21,
                source: "build.gradle.kts".into(),
            }),
            toolchain: None,
            notes: Vec::new(),
        };
        assert_eq!(
            crate::ServerStatus::Failed {
                reason: detection.failure_reason().unwrap()
            }
            .log_text(),
            "failed: no JDK for Gradle import (toolchain 21)"
        );
    }

    #[test]
    fn test_server_runtime_line() {
        let manifest = Manifest::embedded();
        let root = Path::new("/data/kotlin");
        let line = server_runtime(KotlinServerKind::KotlinLsp, root, Some(&manifest), None);
        if current_platform().is_some() {
            assert!(line.starts_with("/data/kotlin/kotlin-lsp/"), "{line}");
            assert!(line.contains("jbr"), "{line}");
            assert!(line.ends_with("(bundled with kotlin-lsp)"), "{line}");
        }
        let java_home = OsString::from("/opt/jdk");
        let line = server_runtime(KotlinServerKind::KotlinLsp, root, None, Some(&java_home));
        assert_eq!(line, "/opt/jdk (JAVA_HOME)");
        assert!(
            server_runtime(KotlinServerKind::KotlinLsp, root, None, None).starts_with("unknown")
        );
    }

    #[test]
    fn test_report_text() {
        let tree = Tree::new();
        let inputs = tree.inputs();
        write(
            &inputs.root,
            "build.gradle.kts",
            "kotlin { jvmToolchain(21) }",
        );
        jdk(tree.path(), "usr/lib/jvm/java-21", "21.0.2");
        let query = JdkQuery {
            inputs,
            server: KotlinServerKind::KotlinLsp,
            install_root: tree.path().join("kotlin"),
        };
        let text = report(&[query], Some(&Manifest::embedded()));
        assert!(text.contains("Version: 21.0.2"), "{text}");
        assert!(
            text.contains("Reason: toolchain 21 in build.gradle.kts"),
            "{text}"
        );
        assert!(text.contains("Server runtime (kotlin-lsp):"), "{text}");
        assert_eq!(report(&[], None), "No Kotlin project is open.\n");
    }
}
