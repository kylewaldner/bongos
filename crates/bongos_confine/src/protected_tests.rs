use std::{
    fs,
    path::{Path, PathBuf},
};

use sandbox::SandboxNetPolicy;

use crate::{
    ConfineError, Confinement, HostGit, JobDeclaration, JobKind, JobTree, RULE, TreeAccess,
    TreeGit, annotate,
    protected::{self, OverlapReason, ProtectedKind, ProtectedLocation, ProtectedLocations},
};

fn base() -> (tempfile::TempDir, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(temp.path()).unwrap();
    (temp, base)
}

fn dir(base: &Path, relative: &str) -> PathBuf {
    let path = base.join(relative);
    fs::create_dir_all(&path).unwrap();
    path
}

fn declaration(
    scratch: PathBuf,
    trees: Vec<JobTree>,
    declared_dirs: Vec<PathBuf>,
) -> JobDeclaration {
    JobDeclaration {
        kind: JobKind::Program,
        trees,
        scratch,
        declared_dirs,
        extra_writable: Vec::new(),
        network: SandboxNetPolicy::Blocked,
    }
}

fn location(path: PathBuf, kind: ProtectedKind) -> ProtectedLocation {
    ProtectedLocation { path, kind }
}

fn plan_declaring(
    scratch: PathBuf,
    declared: PathBuf,
    protected: &[ProtectedLocation],
) -> Result<Confinement, ConfineError> {
    Confinement::plan_with_protected(
        &declaration(scratch, Vec::new(), vec![declared]),
        &HostGit::default(),
        protected,
    )
}

#[test]
fn refuses_a_declared_dir_equal_to_containing_or_inside_run_state() {
    let (_temp, base) = base();
    let scratch = dir(&base, "scratch");
    let state = dir(&base, "data/state");
    let protected = [location(state.clone(), ProtectedKind::RunState)];

    for declared in [
        state.clone(),
        base.join("data"),
        dir(&base, "data/state/inner"),
    ] {
        let error = plan_declaring(scratch.clone(), declared.clone(), &protected).unwrap_err();
        assert_eq!(
            error,
            ConfineError::ProtectedLocation {
                path: declared.clone(),
                kind: ProtectedKind::RunState,
                protected: state.clone(),
            }
        );
        assert_eq!(
            error.to_string(),
            format!(
                "the writable path {} overlaps the run-state database {}",
                declared.display(),
                state.display()
            )
        );
    }

    // A sibling of the protected location is fine.
    let sibling = dir(&base, "data/other");
    assert!(plan_declaring(scratch, sibling, &protected).is_ok());
}

#[test]
fn refuses_a_writable_master_repository_and_hosts_directory() {
    let (_temp, base) = base();
    let scratch = dir(&base, "scratch");
    let master = dir(&base, "master");
    let hosts = dir(&base, "run/hosts");
    let socket = hosts.join("engine.sock");
    let protected = [
        location(master.clone(), ProtectedKind::Master),
        location(socket.clone(), ProtectedKind::HostSocket),
    ];

    let error = Confinement::plan_with_protected(
        &declaration(
            scratch.clone(),
            vec![JobTree {
                path: master.clone(),
                access: TreeAccess::Writable,
                git: TreeGit::None,
            }],
            Vec::new(),
        ),
        &HostGit::default(),
        &protected,
    )
    .unwrap_err();
    assert_eq!(
        error.to_string(),
        format!(
            "the writable path {} overlaps the master repository {}",
            master.display(),
            master.display()
        )
    );

    let error = plan_declaring(scratch, hosts.clone(), &protected).unwrap_err();
    assert_eq!(
        error,
        ConfineError::ProtectedLocation {
            path: hosts.clone(),
            kind: ProtectedKind::HostSocket,
            protected: socket.clone(),
        }
    );
    assert_eq!(
        error.to_string(),
        format!(
            "the writable path {} overlaps the engine host socket {}",
            hosts.display(),
            socket.display()
        )
    );
}

#[cfg(unix)]
#[test]
fn refuses_a_symlink_into_a_protected_location_after_canonicalizing() {
    let (_temp, base) = base();
    let scratch = dir(&base, "scratch");
    let keys = dir(&base, "keys");
    let inner = dir(&base, "keys/inner");
    let protected = [location(keys.clone(), ProtectedKind::Approvals)];

    // A declared directory that is a symlink into the protected location.
    let link = base.join("link");
    std::os::unix::fs::symlink(&inner, &link).unwrap();
    let error = plan_declaring(scratch.clone(), link, &protected).unwrap_err();
    assert_eq!(
        error,
        ConfineError::ProtectedLocation {
            path: inner,
            kind: ProtectedKind::Approvals,
            protected: keys.clone(),
        }
    );

    // A protected location given through a symlink.
    let keys_link = base.join("keys-link");
    std::os::unix::fs::symlink(&keys, &keys_link).unwrap();
    let protected = [location(keys_link.clone(), ProtectedKind::Approvals)];
    let error = plan_declaring(scratch, keys.clone(), &protected).unwrap_err();
    assert_eq!(
        error.to_string(),
        format!(
            "the writable path {} overlaps the approval keys {}",
            keys.display(),
            keys_link.display()
        )
    );
}

#[test]
fn annotates_a_refusal_under_each_protected_location_with_its_rule() {
    let protected = [
        location(PathBuf::from("/data/state"), ProtectedKind::RunState),
        location(PathBuf::from("/data/master"), ProtectedKind::Master),
        location(PathBuf::from("/run/hosts"), ProtectedKind::HostSocket),
        location(PathBuf::from("/data/keys"), ProtectedKind::Approvals),
    ];
    let roots = vec![PathBuf::from("/work/tree")];
    let annotate = |line: &str| annotate::refusal_with_protected(line, &roots, &protected);

    assert_eq!(
        annotate("sqlite: /data/state/run.db: Read-only file system").as_deref(),
        Some("bongos: writing run state from a job is refused: /data/state/run.db")
    );
    assert_eq!(
        annotate("touch: cannot touch '/data/master/x': Permission denied").as_deref(),
        Some("bongos: writing the master repository from a job is refused: /data/master/x")
    );
    assert_eq!(
        annotate("cp: '/data/keys/k': Operation not permitted").as_deref(),
        Some("bongos: writing approval keys from a job is refused: /data/keys/k")
    );
    for line in [
        "nc: /run/hosts/engine.sock: No such file or directory",
        "connect '/run/hosts/engine.sock': Connection refused",
        "sh: /run/hosts/engine.sock: Permission denied",
    ] {
        assert_eq!(
            annotate(line).as_deref(),
            Some(
                "bongos: talking to the engine host from a job is refused: /run/hosts/engine.sock"
            ),
            "{line}"
        );
    }

    // A missing path is only a refusal for the engine host.
    assert_eq!(
        annotate("cat: '/data/master/x': No such file or directory"),
        None
    );
    // Outside every protected location the general rule applies.
    assert_eq!(
        annotate("sh: /etc/x: Read-only file system"),
        Some(format!("bongos: {RULE}: /etc/x"))
    );
    assert_eq!(annotate("sh: /work/tree/x: Permission denied"), None);
}

#[test]
fn an_empty_protected_list_changes_nothing() {
    let (_temp, base) = base();
    let scratch = dir(&base, "scratch");
    let tree = dir(&base, "tree");
    let declared = dir(&base, "lane");
    let accepted = declaration(
        scratch.clone(),
        vec![JobTree {
            path: tree,
            access: TreeAccess::Writable,
            git: TreeGit::None,
        }],
        vec![declared],
    );
    let refused = declaration(scratch, Vec::new(), vec![PathBuf::from("relative")]);
    let host = HostGit::default();

    let before = Confinement::plan(&accepted, &host).unwrap();
    let after = Confinement::plan_with_protected(&accepted, &host, &[]).unwrap();
    assert_eq!(after.writable_roots(), before.writable_roots());
    assert_eq!(after.masks(), before.masks());
    assert_eq!(after.exclusions(), before.exclusions());
    assert_eq!(after.sandbox_policy(), before.sandbox_policy());

    assert_eq!(
        Confinement::plan_with_protected(&refused, &host, &[]).unwrap_err(),
        Confinement::plan(&refused, &host).unwrap_err()
    );

    let line = "sh: /etc/x: Read-only file system";
    let roots = vec![PathBuf::from("/work")];
    assert_eq!(
        annotate::refusal_with_protected(line, &roots, &[]),
        annotate::refusal(line, &roots)
    );
}

#[test]
fn refuses_an_unresolvable_protected_path_as_given() {
    let (_temp, base) = base();
    let scratch = dir(&base, "scratch");
    let lane = dir(&base, "lane");

    // Missing: compared as given, inside the declared directory.
    let missing = lane.join("gone/run.db");
    let protected = [location(missing.clone(), ProtectedKind::RunState)];
    let error = plan_declaring(scratch.clone(), lane.clone(), &protected).unwrap_err();
    assert_eq!(
        error,
        ConfineError::ProtectedLocation {
            path: lane.clone(),
            kind: ProtectedKind::RunState,
            protected: missing,
        }
    );

    // Resolved, `lane/../gone/run.db` lies outside the lane; as given it lies inside it.
    let as_given = lane.join("../gone/run.db");
    let protected = [location(as_given.clone(), ProtectedKind::RunState)];
    let error = plan_declaring(scratch, lane.clone(), &protected).unwrap_err();
    assert_eq!(
        error,
        ConfineError::ProtectedLocation {
            path: lane,
            kind: ProtectedKind::RunState,
            protected: as_given,
        }
    );
}

fn found(
    dirs: &[PathBuf],
    locations: &[ProtectedLocation],
) -> Vec<(PathBuf, ProtectedKind, OverlapReason)> {
    protected::overlaps(dirs, locations)
        .into_iter()
        .map(|overlap| (overlap.dir, overlap.kind, overlap.reason))
        .collect()
}

#[test]
fn overlaps_reports_a_dir_equal_to_run_state() {
    let (_temp, base) = base();
    let state = dir(&base, "data/state");
    let locations = [location(state.clone(), ProtectedKind::RunState)];
    let result = protected::overlaps(std::slice::from_ref(&state), &locations);
    assert_eq!(result.len(), 1);
    assert_eq!(
        result[0].to_string(),
        format!(
            "the directory {} overlaps the run-state database {}",
            state.display(),
            state.display()
        )
    );
}

#[test]
fn overlaps_reports_a_parent_of_the_master_repository() {
    let (_temp, base) = base();
    let master = dir(&base, "work/master");
    let locations = [location(master, ProtectedKind::Master)];
    assert_eq!(
        found(&[base.join("work")], &locations),
        vec![(
            base.join("work"),
            ProtectedKind::Master,
            OverlapReason::Overlaps
        )]
    );
}

#[cfg(unix)]
#[test]
fn overlaps_reports_a_symlink_into_the_hosts_directory() {
    let (_temp, base) = base();
    let hosts = dir(&base, "run/hosts");
    let link = base.join("link");
    std::os::unix::fs::symlink(&hosts, &link).unwrap();
    let locations = [location(
        hosts.join("engine.sock"),
        ProtectedKind::HostSocket,
    )];
    assert_eq!(
        found(std::slice::from_ref(&link), &locations),
        vec![(link, ProtectedKind::HostSocket, OverlapReason::Overlaps)]
    );
}

#[test]
fn overlaps_passes_a_harmless_directory() {
    let (_temp, base) = base();
    let state = dir(&base, "data/state");
    let other = dir(&base, "data/other");
    let locations = [location(state, ProtectedKind::RunState)];
    assert!(protected::overlaps(&[other], &locations).is_empty());
}

#[test]
fn overlaps_reports_an_unresolvable_dir() {
    let (_temp, base) = base();
    let state = dir(&base, "data/state");
    let locations = [location(state.clone(), ProtectedKind::RunState)];
    let relative = PathBuf::from("some/relative/dir");
    let result = protected::overlaps(std::slice::from_ref(&relative), &locations);
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].reason, OverlapReason::Unresolvable);
    assert_eq!(
        result[0].to_string(),
        format!(
            "the directory some/relative/dir is relative or cannot be resolved, so it may overlap the run-state database {}",
            state.display()
        )
    );
}

#[test]
fn overlaps_of_empty_input_is_empty() {
    let (_temp, base) = base();
    let locations = [location(base.clone(), ProtectedKind::Master)];
    assert!(protected::overlaps(&[], &locations).is_empty());
    assert!(protected::overlaps(&[base, PathBuf::from("relative")], &[]).is_empty());
}

#[test]
fn overlaps_compares_a_relative_protected_path_as_given_only() {
    let (_temp, base) = base();
    let outside = dir(&base, "outside");
    let locations = [location(
        PathBuf::from("rel/state"),
        ProtectedKind::RunState,
    )];
    // Relative against relative, as given.
    assert_eq!(
        found(&[PathBuf::from("rel")], &locations),
        vec![(
            PathBuf::from("rel"),
            ProtectedKind::RunState,
            OverlapReason::Overlaps
        )]
    );
    // An absolute directory is never matched to it, even when it exists under the working directory.
    assert!(protected::overlaps(&[outside], &locations).is_empty());
}

#[cfg(unix)]
#[test]
fn overlaps_resolves_a_missing_protected_path_under_a_symlinked_ancestor() {
    let (_temp, base) = base();
    let real = dir(&base, "real");
    let link = base.join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let locations = [location(link.join("gone/run.db"), ProtectedKind::RunState)];
    assert_eq!(
        found(&[real.join("gone")], &locations),
        vec![(
            real.join("gone"),
            ProtectedKind::RunState,
            OverlapReason::Overlaps
        )]
    );
}

#[test]
fn overlaps_resolves_a_missing_protected_path_ending_in_dotdot() {
    let (_temp, base) = base();
    let lane = dir(&base, "lane");
    // `lane/gone/..` is `lane` once resolved; as given it is outside `sibling`.
    let locations = [location(lane.join("gone/.."), ProtectedKind::RunState)];
    assert_eq!(
        found(std::slice::from_ref(&lane), &locations),
        vec![(lane, ProtectedKind::RunState, OverlapReason::Overlaps)]
    );
    let sibling = dir(&base, "sibling");
    assert!(protected::overlaps(&[sibling], &locations).is_empty());
}

fn locations_of(paths: &[&str]) -> Vec<ProtectedLocation> {
    paths
        .iter()
        .zip([
            ProtectedKind::RunState,
            ProtectedKind::Master,
            ProtectedKind::Approvals,
        ])
        .map(|(path, kind)| location(PathBuf::from(path), kind))
        .collect()
}

#[test]
fn a_fresh_handle_has_no_protected_locations() {
    assert!(ProtectedLocations::default().current().is_empty());
}

#[test]
fn protected_locations_round_trip_in_order() {
    let handle = ProtectedLocations::default();
    let wanted = locations_of(&["/b/run", "/a/master", "/c/keys"]);
    let shared = handle.clone();
    handle.set(wanted.clone());
    assert_eq!(handle.current(), wanted);
    assert_eq!(shared.current(), wanted, "a clone shares the list");
    handle.set(Vec::new());
    assert!(handle.current().is_empty());
}

#[test]
fn two_handles_do_not_share_protected_locations() {
    let first = ProtectedLocations::default();
    let second = ProtectedLocations::default();
    first.set(locations_of(&["/b/run", "/a/master"]));
    assert_eq!(first.current().len(), 2);
    assert!(second.current().is_empty());
}
