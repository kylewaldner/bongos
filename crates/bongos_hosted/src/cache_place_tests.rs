use std::collections::BTreeMap;
use std::path::Path;

use bongos_hosted_model::cache_paths::{CACHE_MARKER, Refusal, Roots};

use crate::cache_place::*;
use crate::cache_words::{KeyRequest, KeyedCacheRequest, RepositoryFailure};

/// A temporary machine: a home, a workspace and a folder outside both.
struct Machine {
    dir: tempfile::TempDir,
}

impl Machine {
    fn new() -> Machine {
        let dir = tempfile::tempdir().unwrap();
        for folder in ["home", "work", "outside", "temp", "mnt"] {
            std::fs::create_dir(dir.path().join(folder)).unwrap();
        }
        Machine { dir }
    }

    fn path(&self, relative: &str) -> std::path::PathBuf {
        self.dir.path().join(relative)
    }

    fn text(&self, relative: &str) -> String {
        self.path(relative).display().to_string()
    }

    fn roots(&self) -> Roots {
        Roots {
            home: self.text("home"),
            workspace: Some(self.text("work")),
            ..Roots::default()
        }
    }
}

fn paths(paths: &[&str]) -> Vec<String> {
    paths.iter().map(|path| path.to_string()).collect()
}

#[test]
fn a_missing_nested_path_is_created() {
    let machine = Machine::new();
    let placement = place(
        &paths(&["{home}/.cache/tool/registry", "~/.npm"]),
        &machine.roots(),
        &StdFs,
    );
    assert!(placement.all_placed(), "{placement:?}");
    assert_eq!(placement.placed.len(), 2);
    assert!(machine.path("home/.cache/tool/registry").is_dir());
    assert!(machine.path("home/.npm").is_dir());
}

#[test]
fn an_existing_path_is_kept_with_what_it_holds() {
    let machine = Machine::new();
    std::fs::create_dir_all(machine.path("home/.cargo/registry")).unwrap();
    std::fs::write(machine.path("home/.cargo/registry/index"), "kept").unwrap();
    let placement = place(
        &paths(&["{home}/.cargo/registry"]),
        &machine.roots(),
        &StdFs,
    );
    assert!(placement.all_placed(), "{placement:?}");
    assert_eq!(
        std::fs::read_to_string(machine.path("home/.cargo/registry/index")).unwrap(),
        "kept"
    );
}

#[test]
fn an_absolute_path_outside_the_roots_is_refused_and_not_created() {
    let machine = Machine::new();
    let target = machine.text("outside/made");
    let placement = place(std::slice::from_ref(&target), &machine.roots(), &StdFs);
    assert_eq!(
        placement.refused,
        vec![(
            target,
            Reason::Confine(Refusal::OutsideRoots { roots: vec![] })
        )]
    );
    assert!(!machine.path("outside/made").exists());
}

#[test]
fn a_parent_component_is_refused_and_not_followed() {
    let machine = Machine::new();
    let placement = place(
        &paths(&["{home}/../outside/made"]),
        &machine.roots(),
        &StdFs,
    );
    assert_eq!(
        placement.refused,
        vec![(
            "{home}/../outside/made".to_string(),
            Reason::Confine(Refusal::ParentComponent)
        )]
    );
    assert!(!machine.path("outside/made").exists());
}

#[cfg(unix)]
#[test]
fn a_symlink_out_of_the_roots_is_refused_and_nothing_is_created_outside() {
    let machine = Machine::new();
    std::os::unix::fs::symlink(machine.path("outside"), machine.path("home/link")).unwrap();
    let placement = place(&paths(&["{home}/link/deep/er"]), &machine.roots(), &StdFs);
    assert_eq!(placement.refused.len(), 1, "{placement:?}");
    assert!(matches!(placement.refused[0].1, Reason::SymlinkOut { .. }));
    assert!(placement.refused[0].1.to_string().contains("symlink"));
    assert_eq!(
        std::fs::read_dir(machine.path("outside")).unwrap().count(),
        0
    );
}

#[cfg(unix)]
#[test]
fn a_symlink_inside_the_roots_is_allowed() {
    let machine = Machine::new();
    std::fs::create_dir(machine.path("work/real")).unwrap();
    std::os::unix::fs::symlink(machine.path("work/real"), machine.path("home/link")).unwrap();
    let placement = place(&paths(&["{home}/link/deep"]), &machine.roots(), &StdFs);
    assert!(placement.all_placed(), "{placement:?}");
    assert!(machine.path("work/real/deep").is_dir());
}

fn request(paths: Vec<String>) -> KeyRequest {
    KeyRequest {
        profile: "ci".to_string(),
        warm: Err(RepositoryFailure::NoWarmRepository {
            profile: "ci".to_string(),
        }),
        caches: vec![KeyedCacheRequest {
            name: "cargo".to_string(),
            paths,
            ..KeyedCacheRequest::default()
        }],
        quota_bytes: 0,
        write_roots: None,
    }
}

fn written(machine: &Machine, request: &KeyRequest) -> (String, Vec<String>) {
    let env_vars = BTreeMap::from([
        ("HOME".to_string(), machine.text("home")),
        ("RUNNER_WORKSPACE".to_string(), machine.text("work")),
        ("GITHUB_OUTPUT".to_string(), machine.text("output")),
    ]);
    let env = |name: &str| env_vars.get(name).cloned();
    let mut lines = Vec::new();
    let code = run_cache_place(request, 0, &env, &StdFs, &mut |line| {
        lines.push(line.to_string())
    });
    assert_eq!(code, 0);
    let output = std::fs::read_to_string(Path::new(&machine.text("output"))).unwrap_or_default();
    (output, lines)
}

#[test]
fn placed_is_written_only_when_every_path_was_placed() {
    let machine = Machine::new();
    let all = request(paths(&["{home}/.a", "!{home}/.a/skip", "{home}/.b"]));
    let (output, lines) = written(&machine, &all);
    assert_eq!(output, "placed=true\n");
    assert!(lines.is_empty(), "{lines:?}");

    let machine = Machine::new();
    let target = machine.text("outside/x");
    let one_bad = request(vec!["{home}/.a".to_string(), target.clone()]);
    let (output, lines) = written(&machine, &one_bad);
    assert_eq!(output, "");
    assert_eq!(
        lines,
        vec![format!(
            "cache `cargo`: path `{target}` refused: {}",
            Refusal::OutsideRoots { roots: vec![] }
        )]
    );
    // The path before the refused one was still made; it is reused next run.
    assert!(machine.path("home/.a").is_dir());
}

#[test]
fn the_arguments_need_a_profile_and_an_index() {
    let args = |text: &str| -> Vec<String> { text.split_whitespace().map(String::from).collect() };
    assert_eq!(
        parse_args(&args("--profile ci --index 2")).unwrap(),
        ("ci".to_string(), 2)
    );
    assert!(
        parse_args(&args("--profile ci"))
            .unwrap_err()
            .contains("--index")
    );
    assert!(
        parse_args(&args("--index 1"))
            .unwrap_err()
            .contains("--profile")
    );
    assert!(parse_args(&args("--profile ci --index x")).is_err());
}

/// A fake file system: directories, files and symlinks by path, with switches for the failures.
#[derive(Default)]
struct FakeFs {
    nodes: std::cell::RefCell<BTreeMap<String, Kind>>,
    links: BTreeMap<String, String>,
    fail_mkdir: bool,
    /// On the first `create_dir`, plant a symlink here and answer AlreadyExists.
    plant: std::cell::RefCell<Option<String>>,
    /// Every folder `create_dir` made, in order.
    created: std::cell::RefCell<Vec<String>>,
    /// Whether a marker write fails.
    fail_marker: std::cell::Cell<bool>,
    /// On the first emptiness check, this folder becomes a symlink.
    swap_on_check: std::cell::RefCell<Option<String>>,
}

impl FakeFs {
    fn with(dirs: &[&str]) -> FakeFs {
        let fs = FakeFs::default();
        for dir in dirs {
            fs.nodes
                .borrow_mut()
                .insert(dir.to_string(), Kind::Directory);
        }
        fs
    }
}

impl Fs for FakeFs {
    fn symlink_metadata(&self, path: &Path) -> std::io::Result<Kind> {
        self.nodes
            .borrow()
            .get(&path.display().to_string())
            .copied()
            .ok_or_else(|| std::io::ErrorKind::NotFound.into())
    }

    fn create_dir(&self, path: &Path) -> std::io::Result<()> {
        if self.fail_mkdir {
            return Err(std::io::Error::other("read-only"));
        }
        if let Some(planted) = self.plant.borrow_mut().take() {
            self.nodes.borrow_mut().insert(planted, Kind::Symlink);
            return Err(std::io::ErrorKind::AlreadyExists.into());
        }
        self.nodes
            .borrow_mut()
            .insert(path.display().to_string(), Kind::Directory);
        self.created.borrow_mut().push(path.display().to_string());
        Ok(())
    }

    fn is_empty_dir(&self, path: &Path) -> std::io::Result<bool> {
        let text = path.display().to_string();
        if self.swap_on_check.borrow().as_deref() == Some(text.as_str()) {
            self.swap_on_check.borrow_mut().take();
            self.nodes.borrow_mut().insert(text.clone(), Kind::Symlink);
        }
        let inside = format!("{text}/");
        Ok(!self
            .nodes
            .borrow()
            .keys()
            .any(|node| node.starts_with(&inside)))
    }

    fn write_marker(&self, path: &Path) -> std::io::Result<()> {
        if self.fail_marker.get() {
            return Err(std::io::Error::other("disk full"));
        }
        let marker = path.join(CACHE_MARKER).display().to_string();
        if self.nodes.borrow().contains_key(&marker) {
            return Err(std::io::ErrorKind::AlreadyExists.into());
        }
        self.nodes.borrow_mut().insert(marker, Kind::File);
        Ok(())
    }

    fn canonicalize(&self, path: &Path) -> std::io::Result<std::path::PathBuf> {
        let text = path.display().to_string();
        match self.links.get(&text) {
            Some(target) => Ok(target.into()),
            None if self.nodes.borrow().get(&text) == Some(&Kind::Symlink) => {
                Err(std::io::ErrorKind::NotFound.into())
            }
            None => Ok(path.to_path_buf()),
        }
    }
}

fn fake_roots() -> Roots {
    Roots {
        home: "/h".to_string(),
        workspace: Some("/w".to_string()),
        ..Roots::default()
    }
}

#[test]
fn a_failed_mkdir_is_not_placed_and_marks_nothing() {
    let mut fs = FakeFs::with(&["/h"]);
    fs.fail_mkdir = true;
    let placement = place(&paths(&["{home}/.a"]), &fake_roots(), &fs);
    assert!(placement.placed.is_empty());
    assert!(matches!(placement.refused[0].1, Reason::Failed { .. }));
}

#[test]
fn a_dangling_symlink_is_refused() {
    let fs = FakeFs::with(&["/h"]);
    fs.nodes
        .borrow_mut()
        .insert("/h/link".to_string(), Kind::Symlink);
    let placement = place(&paths(&["{home}/link/x"]), &fake_roots(), &fs);
    assert!(matches!(placement.refused[0].1, Reason::SymlinkOut { .. }));
}

#[test]
fn a_symlink_planted_before_create_dir_is_refused() {
    let fs = FakeFs::with(&["/h"]);
    *fs.plant.borrow_mut() = Some("/h/.a".to_string());
    let placement = place(&paths(&["{home}/.a"]), &fake_roots(), &fs);
    assert!(matches!(
        placement.refused[0].1,
        Reason::NotDirectory { .. }
    ));
}

#[test]
fn a_file_in_a_middle_component_is_refused() {
    let fs = FakeFs::with(&["/h"]);
    fs.nodes.borrow_mut().insert("/h/f".to_string(), Kind::File);
    let placement = place(&paths(&["{home}/f/x"]), &fake_roots(), &fs);
    assert!(matches!(
        placement.refused[0].1,
        Reason::NotDirectory { .. }
    ));
}

#[test]
fn a_relative_path_is_placed_under_the_clone_base() {
    let fs = FakeFs::with(&["/h", "/w", "/w/repo", "/w/repo/repo"]);
    let placement = place_in(
        &paths(&["target"]),
        &fake_roots(),
        Some("/w//repo/./repo"),
        &fs,
    );
    assert!(placement.all_placed(), "{placement:?}");
    assert_eq!(
        fs.symlink_metadata(Path::new("/w/repo/repo/target"))
            .unwrap(),
        Kind::Directory
    );
    let outside = place_in(&paths(&["target"]), &fake_roots(), Some("/elsewhere"), &fs);
    assert_eq!(
        outside.refused[0].1,
        Reason::Confine(Refusal::OutsideRoots { roots: vec![] })
    );
}

#[test]
fn an_empty_list_is_not_placed() {
    for list in [vec![], paths(&["!{home}/x"])] {
        let machine = Machine::new();
        let (output, lines) = written(&machine, &request(list));
        assert_eq!(output, "");
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].contains("lists no paths"));
    }
}

#[test]
fn a_base_with_a_parent_component_is_refused_and_nothing_is_created() {
    let machine = Machine::new();
    let base = format!("{}/../outside", machine.text("work"));
    let placement = place_in(&paths(&["made"]), &machine.roots(), Some(&base), &StdFs);
    assert_eq!(
        placement.refused[0].1,
        Reason::Confine(Refusal::ParentComponent)
    );
    assert!(!machine.path("outside/made").exists());
}

#[test]
fn the_walk_refuses_a_parent_component_on_its_own() {
    let fs = FakeFs::with(&["/h", "/w"]);
    let roots = Roots {
        home: "/h".to_string(),
        workspace: Some("/w".to_string()),
        ..Roots::default()
    };
    // An absolute path whose text lies under a root but holds `..` creates nothing.
    let placement = place(&paths(&["/w/a/../../etc"]), &roots, &fs);
    assert_eq!(
        placement.refused[0].1,
        Reason::Confine(Refusal::ParentComponent)
    );
    assert!(fs.symlink_metadata(Path::new("/w/a")).is_err());
}

#[test]
fn a_root_with_a_parent_component_is_dropped() {
    let roots = Roots {
        home: "/h/../etc".to_string(),
        workspace: Some("/w".to_string()),
        ..Roots::default()
    };
    assert_eq!(roots.all(), vec!["/w".to_string()]);
}

#[test]
fn run_cache_place_puts_a_relative_path_under_the_github_workspace() {
    let machine = Machine::new();
    std::fs::create_dir(machine.path("work/clone")).unwrap();
    let env_vars = BTreeMap::from([
        ("HOME".to_string(), machine.text("home")),
        ("RUNNER_WORKSPACE".to_string(), machine.text("work")),
        ("GITHUB_WORKSPACE".to_string(), machine.text("work/clone")),
        ("GITHUB_OUTPUT".to_string(), machine.text("output")),
    ]);
    let env = |name: &str| env_vars.get(name).cloned();
    let mut lines = Vec::new();
    let code = run_cache_place(&request(paths(&["target"])), 0, &env, &StdFs, &mut |line| {
        lines.push(line.to_string())
    });
    assert_eq!(code, 0);
    assert!(lines.is_empty(), "{lines:?}");
    assert!(machine.path("work/clone/target").is_dir());
    assert_eq!(
        std::fs::read_to_string(machine.path("output")).unwrap(),
        "placed=true\n"
    );
}

#[test]
fn a_root_of_slash_is_not_a_root() {
    let roots = Roots {
        home: "/".to_string(),
        workspace: Some("//w/./".to_string()),
        ..Roots::default()
    };
    assert_eq!(roots.all(), vec!["/w".to_string()]);
}

// ---- paths outside the home (the cache limits on) ----

impl Machine {
    /// The roots with the cache limits on: `temp` is `RUNNER_TEMP`, `mnt` a write root.
    fn roots_outside(&self) -> Roots {
        Roots {
            temp: Some(self.text("temp")),
            extra: vec![self.text("mnt")],
            ..self.roots()
        }
    }
}

fn fake_roots_outside() -> Roots {
    Roots {
        temp: Some("/t".to_string()),
        extra: vec!["/mnt/data".to_string()],
        ..fake_roots()
    }
}

#[test]
fn a_path_under_a_write_root_is_created_with_the_marker() {
    let machine = Machine::new();
    std::fs::create_dir(machine.path("mnt/empty")).unwrap();
    let placement = place(
        &paths(&[
            &machine.text("mnt/target/debug"),
            &machine.text("temp/gradle"),
            &machine.text("mnt/empty"),
            "{home}/.cargo",
        ]),
        &machine.roots_outside(),
        &StdFs,
    );
    assert!(placement.all_placed(), "{placement:?}");
    // The path itself is claimed; a folder above it and a home path are not.
    assert!(
        machine
            .path("mnt/target/debug")
            .join(CACHE_MARKER)
            .is_file()
    );
    assert!(!machine.path("mnt/target").join(CACHE_MARKER).exists());
    assert!(machine.path("temp/gradle").join(CACHE_MARKER).is_file());
    // An existing empty folder is claimed.
    assert!(machine.path("mnt/empty").join(CACHE_MARKER).is_file());
    assert!(!machine.path("home/.cargo").join(CACHE_MARKER).exists());

    // The calling half reads `RUNNER_TEMP` and the write roots only when the request names them.
    let mut on = request(vec![machine.text("mnt/deps")]);
    on.write_roots = Some(vec![machine.text("mnt")]);
    let (output, lines) = written(&machine, &on);
    assert_eq!(output, "placed=true\n");
    assert!(lines.is_empty(), "{lines:?}");
    assert!(machine.path("mnt/deps").join(CACHE_MARKER).is_file());
    let machine = Machine::new();
    let (output, _) = written(&machine, &request(vec![machine.text("mnt/deps")]));
    assert_eq!(output, "");
    assert!(!machine.path("mnt/deps").exists());
}

#[test]
fn a_non_empty_unmarked_folder_under_a_write_root_is_refused() {
    let machine = Machine::new();
    std::fs::create_dir(machine.path("mnt/data")).unwrap();
    std::fs::write(machine.path("mnt/data/notes.txt"), "mine").unwrap();
    std::fs::write(machine.path("mnt/file"), "mine").unwrap();
    let data = machine.text("mnt/data");
    let file = machine.text("mnt/file");
    let placement = place(
        &[data.clone(), file.clone()],
        &machine.roots_outside(),
        &StdFs,
    );
    assert_eq!(
        placement.refused,
        vec![
            (data.clone(), Reason::NotACache { path: data }),
            (file.clone(), Reason::NotACache { path: file }),
        ]
    );
    assert!(placement.refused[0].1.to_string().contains(CACHE_MARKER));
    assert!(!machine.path("mnt/data").join(CACHE_MARKER).exists());
    assert_eq!(
        std::fs::read_to_string(machine.path("mnt/data/notes.txt")).unwrap(),
        "mine"
    );
    assert_eq!(
        std::fs::read_to_string(machine.path("mnt/file")).unwrap(),
        "mine"
    );
}

#[test]
fn a_write_root_or_the_temporary_folder_itself_is_refused_and_not_marked() {
    let machine = Machine::new();
    let mnt = machine.text("mnt");
    let temp = machine.text("temp");
    let given = [mnt.clone(), format!("{temp}/./"), format!("{mnt}/")];
    let placement = place(&given, &machine.roots_outside(), &StdFs);
    assert_eq!(
        placement.refused,
        vec![
            (given[0].clone(), Reason::NotACache { path: mnt.clone() }),
            (given[1].clone(), Reason::NotACache { path: temp }),
            (given[2].clone(), Reason::NotACache { path: mnt }),
        ]
    );
    assert!(placement.placed.is_empty());
    assert!(!machine.path("mnt").join(CACHE_MARKER).exists());
    assert!(!machine.path("temp").join(CACHE_MARKER).exists());
    // The home itself is not claimed, so it is placed as before.
    let home = place(&[machine.text("home")], &machine.roots_outside(), &StdFs);
    assert!(home.all_placed(), "{home:?}");
    assert!(!machine.path("home").join(CACHE_MARKER).exists());
}

#[test]
fn a_marked_folder_under_a_write_root_is_reused() {
    let machine = Machine::new();
    std::fs::create_dir(machine.path("mnt/target")).unwrap();
    std::fs::write(machine.path("mnt/target").join(CACHE_MARKER), "").unwrap();
    std::fs::write(machine.path("mnt/target/built"), "kept").unwrap();
    let placement = place(
        &paths(&[&machine.text("mnt/target")]),
        &machine.roots_outside(),
        &StdFs,
    );
    assert!(placement.all_placed(), "{placement:?}");
    assert_eq!(
        std::fs::read_to_string(machine.path("mnt/target/built")).unwrap(),
        "kept"
    );
    // A marker name that is a folder is no marker.
    let fs = FakeFs::with(&[
        "/h",
        "/w",
        "/mnt/data",
        "/mnt/data/x",
        "/mnt/data/x/.bongos-cache",
    ]);
    let placement = place(&paths(&["/mnt/data/x"]), &fake_roots_outside(), &fs);
    assert!(matches!(placement.refused[0].1, Reason::NotACache { .. }));
}

#[cfg(unix)]
#[test]
fn a_symlink_out_of_a_write_root_is_refused() {
    let machine = Machine::new();
    std::os::unix::fs::symlink(machine.path("outside"), machine.path("mnt/link")).unwrap();
    let link = machine.text("mnt/link");
    let deeper = machine.text("mnt/link/deep");
    let placement = place(&[link.clone(), deeper], &machine.roots_outside(), &StdFs);
    assert_eq!(
        placement.refused[0],
        (link.clone(), Reason::NotACache { path: link })
    );
    assert!(matches!(placement.refused[1].1, Reason::SymlinkOut { .. }));
    assert_eq!(
        std::fs::read_dir(machine.path("outside")).unwrap().count(),
        0
    );

    // An empty folder that becomes a symlink between the checks is refused and not marked.
    let fs = FakeFs::with(&["/h", "/w", "/mnt/data", "/mnt/data/x"]);
    *fs.swap_on_check.borrow_mut() = Some("/mnt/data/x".to_string());
    let placement = place(&paths(&["/mnt/data/x"]), &fake_roots_outside(), &fs);
    assert!(matches!(placement.refused[0].1, Reason::NotACache { .. }));
    assert!(
        fs.symlink_metadata(Path::new("/mnt/data/x/.bongos-cache"))
            .is_err()
    );
}

#[test]
fn nothing_is_made_above_a_write_root() {
    let fs = FakeFs::with(&["/h", "/w", "/mnt/data"]);
    let roots = fake_roots_outside();
    let placement = place(
        &paths(&["/mnt/data/a/b", "/mnt/other/x", "/mnt"]),
        &roots,
        &fs,
    );
    assert_eq!(placement.placed, ["/mnt/data/a/b"]);
    assert_eq!(
        *fs.created.borrow(),
        ["/mnt/data/a".to_string(), "/mnt/data/a/b".to_string()]
    );
    let outside = Reason::Confine(Refusal::OutsideRoots {
        roots: vec!["/t".to_string(), "/mnt/data".to_string()],
    });
    assert_eq!(
        placement.refused,
        vec![
            ("/mnt/other/x".to_string(), outside.clone()),
            ("/mnt".to_string(), outside.clone()),
        ]
    );
    assert!(
        outside.to_string().contains("`/t`, `/mnt/data`"),
        "{outside}"
    );
}

#[test]
fn a_missing_write_root_is_refused() {
    let fs = FakeFs::with(&["/h", "/w"]);
    let placement = place(
        &paths(&["/mnt/data/target", "/t/gradle"]),
        &fake_roots_outside(),
        &fs,
    );
    assert_eq!(
        placement.refused,
        vec![
            (
                "/mnt/data/target".to_string(),
                Reason::RootMissing {
                    root: "/mnt/data".to_string()
                }
            ),
            (
                "/t/gradle".to_string(),
                Reason::RootMissing {
                    root: "/t".to_string()
                }
            ),
        ]
    );
    assert!(fs.created.borrow().is_empty());
}

#[test]
fn a_failed_place_under_a_write_root_skips_the_restore_and_builds_cold() {
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("output");
    let env_vars = BTreeMap::from([
        ("HOME".to_string(), "/h".to_string()),
        ("RUNNER_WORKSPACE".to_string(), "/w".to_string()),
        ("RUNNER_TEMP".to_string(), "/t".to_string()),
        ("GITHUB_OUTPUT".to_string(), output.display().to_string()),
    ]);
    let env = |name: &str| env_vars.get(name).cloned();
    let mut on = request(paths(&["/mnt/data/target"]));
    on.write_roots = Some(vec!["/mnt/data".to_string()]);
    let run = |fs: &FakeFs| {
        let mut lines = Vec::new();
        let code = run_cache_place(&on, 0, &env, fs, &mut |line| lines.push(line.to_string()));
        assert_eq!(code, 0);
        let written = std::fs::read_to_string(&output).unwrap_or_default();
        (written, lines)
    };

    // A refused `create_dir`: not placed, so no `placed=true` and the restore is skipped.
    let mut refusing = FakeFs::with(&["/h", "/w", "/mnt/data"]);
    refusing.fail_mkdir = true;
    let (written, lines) = run(&refusing);
    assert_eq!(written, "");
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(
        lines[0].contains("could not be made: read-only"),
        "{lines:?}"
    );

    // A failed marker write: the folder is made but not placed; the next run claims it.
    let fs = FakeFs::with(&["/h", "/w", "/mnt/data"]);
    fs.fail_marker.set(true);
    let (written, lines) = run(&fs);
    assert_eq!(written, "");
    assert!(lines[0].contains("disk full"), "{lines:?}");
    assert_eq!(
        fs.symlink_metadata(Path::new("/mnt/data/target")).unwrap(),
        Kind::Directory
    );
    fs.fail_marker.set(false);
    let (written, lines) = run(&fs);
    assert_eq!(written, "placed=true\n");
    assert!(lines.is_empty(), "{lines:?}");
    assert_eq!(
        fs.symlink_metadata(Path::new("/mnt/data/target/.bongos-cache"))
            .unwrap(),
        Kind::File
    );
}
