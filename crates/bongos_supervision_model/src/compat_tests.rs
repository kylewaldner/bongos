use crate::FileSet;
use crate::compat::*;

/// One changed file: its path, its master text and its changed text (`None` when absent).
type Edit<'a> = (&'a str, Option<&'a str>, Option<&'a str>);

fn run(edits: &[Edit], unchanged: &[(&str, &str)], decl: &Declaration, mark: Mark) -> ChangeKind {
    let mut master = FileSet::new(unchanged.iter().copied());
    let mut change = master.clone();
    for (path, old, new) in edits {
        if let Some(old) = old {
            master.insert(*path, *old);
        }
        if let Some(new) = new {
            change.insert(*path, *new);
        }
    }
    let files: Vec<String> = edits.iter().map(|edit| edit.0.to_string()).collect();
    classify(&files, &master, &change, decl, mark)
}

fn kind(edits: &[Edit], decl: &Declaration, mark: Mark) -> Kind {
    run(edits, &[], decl, mark).kind
}

fn changed(path: &str) -> Edit<'_> {
    (path, Some("old"), Some("new"))
}

fn live(globs: &[&str]) -> Declaration {
    Declaration {
        live: globs.iter().map(|glob| glob.to_string()).collect(),
        ..Declaration::default()
    }
}

const TASK: &str = "goal = \"ship it\"\n\n[checks]\nlint = true\n";
const TASK_NEW_GOAL: &str = "goal = \"ship it well\"\n\n[checks]\nlint = true\n";
const TASK_NEW_CHECKS: &str = "goal = \"ship it\"\n\n[checks]\nlint = false\n";

#[test]
fn a_task_goal_change_is_outside_and_a_checks_change_is_pinned() {
    let none = Declaration::default();
    for path in ["task.toml", "tasks/a/tasks/b/task.toml"] {
        let goal = [(path, Some(TASK), Some(TASK_NEW_GOAL))];
        assert_eq!(kind(&goal, &none, Mark::None), Kind::Outside);
        let reformatted = [(
            path,
            Some(TASK),
            Some("goal='ship it'\n[checks]\n  lint=true # pinned\n"),
        )];
        assert_eq!(kind(&reformatted, &none, Mark::None), Kind::Outside);

        let checks = [(path, Some(TASK), Some(TASK_NEW_CHECKS))];
        assert_eq!(kind(&checks, &none, Mark::None), Kind::StopFirst);
        assert_eq!(
            kind(
                &checks,
                &live(&["task.toml", "tasks/**/task.toml"]),
                Mark::None
            ),
            Kind::Live
        );
        assert_eq!(kind(&checks, &none, Mark::Safe), Kind::Marked);
        let broken = [(path, Some(TASK), Some("goal = "))];
        assert_eq!(kind(&broken, &none, Mark::None), Kind::StopFirst);
    }
    assert_eq!(
        kind(
            &[changed("checks/lint.toml")],
            &Declaration::default(),
            Mark::None
        ),
        Kind::StopFirst
    );
    assert_eq!(
        kind(
            &[changed("checks/lint.toml")],
            &live(&["checks/**"]),
            Mark::None
        ),
        Kind::Live
    );
}

#[test]
fn never_safe_paths_win_over_a_safe_mark_and_a_live_declaration() {
    let dispatcher = "schema = 1\nname = \"lanes\"\ndispatcher = true\n";
    let unchanged = [("workflows/lanes/workflow.toml", dispatcher)];
    let decl = Declaration {
        live: vec!["**".into()],
        shared: vec!["shared/**".into()],
        ..Declaration::default()
    };
    for path in [
        "lanes/one/state.toml",
        "queues/fixes.toml",
        "pools/gpu.toml",
        "shared/cache.toml",
        "workflows/lanes/prompts/pick.md",
    ] {
        let result = run(
            &[changed(path), changed("plan.md")],
            &unchanged,
            &decl,
            Mark::Safe,
        );
        assert_eq!(result.kind, Kind::StopFirst, "{path}");
        let never_safe = result.never_safe.unwrap_or_default();
        assert!(never_safe.starts_with(&format!("{path} (")), "{never_safe}");
    }

    // The dispatcher's folder is found in the change tree too.
    let added = run(
        &[
            ("workflows/new/workflow.toml", None, Some(dispatcher)),
            changed("workflows/new/notes.md"),
        ],
        &[],
        &decl,
        Mark::Safe,
    );
    assert!(added.never_safe.is_some());

    // Another workflow is not never safe.
    let other = run(
        &[changed("workflows/build/prompt.md")],
        &unchanged,
        &decl,
        Mark::Safe,
    );
    assert_eq!(other.never_safe, None);
    assert_eq!(other.kind, Kind::Live);
}

#[test]
fn undeclared_paths_are_stop_first() {
    let none = Declaration::default();
    for path in ["src/foo.rs", "workflows/build/prompts/x.md"] {
        let result = run(&[changed(path)], &[], &none, Mark::None);
        assert_eq!(result.kind, Kind::StopFirst);
        assert_eq!(result.per_file[0].class, PathClass::StopFirst);
        assert_eq!(result.never_safe, None);
    }
}

#[test]
fn declared_globs_give_their_class() {
    let decl = Declaration {
        live: vec!["workflows/**".into()],
        stop_first: vec!["workflows/build/scripts/**".into()],
        shared: Vec::new(),
    };
    assert_eq!(
        kind(
            &[changed("workflows/build/prompts/x.md")],
            &decl,
            Mark::None
        ),
        Kind::Live
    );
    assert_eq!(
        kind(
            &[changed("workflows/build/scripts/run.sh")],
            &decl,
            Mark::None
        ),
        Kind::StopFirst
    );
    assert_eq!(
        kind(
            &[changed("workflows/build/scripts/run.sh")],
            &decl,
            Mark::Safe
        ),
        Kind::Marked
    );
    assert_eq!(
        kind(
            &[changed("workflows/build/prompts/x.md")],
            &decl,
            Mark::NeedsEveryLaneStopped
        ),
        Kind::StopFirst
    );
}

#[test]
fn outside_and_live_files_combine() {
    let outside = [
        changed("project.toml"),
        changed("plan.md"),
        changed("documents/intro.md"),
        changed("tasks/a/documents/spec.md"),
        changed("tasks/a/notes.md"),
        changed("watchers/ci.toml"),
        changed("supervision/compatibility.toml"),
        changed("healing/notes/build.md"),
    ];
    let decl = live(&["workflows/**"]);
    let all_outside = run(&outside, &[], &decl, Mark::None);
    assert_eq!(all_outside.kind, Kind::Outside);
    assert!(
        all_outside
            .per_file
            .iter()
            .all(|file| file.class == PathClass::Outside)
    );

    let mut mixed = outside.to_vec();
    mixed.push(changed("workflows/build/prompts/x.md"));
    assert_eq!(kind(&mixed, &decl, Mark::None), Kind::Live);
    assert_eq!(kind(&[], &decl, Mark::None), Kind::Outside);
}

const PROFILE: &str = "schema = 1\nname = \"desk\"\n\n[drives.fast]\nmount = \"/a\"\n\n\
                       [links.config]\npath = \"a\"\ntarget = \"b\"\n\n[lanes.build]\ncount = 2\n";

fn profile_kind(new: &str) -> (Kind, PathClass) {
    let path = "profiles/desk/profile.toml";
    let result = run(
        &[(path, Some(PROFILE), Some(new))],
        &[],
        &Declaration::default(),
        Mark::None,
    );
    (result.kind, result.per_file[0].class.clone())
}

#[test]
fn profile_changes_classify_per_value() {
    assert_eq!(
        profile_kind(&PROFILE.replace("count = 2", "count = 3")),
        (Kind::Live, PathClass::Live)
    );
    assert_eq!(
        profile_kind(&PROFILE.replace("\"/a\"", "\"/b\"")),
        (Kind::StopFirst, PathClass::StopFirst)
    );
    assert_eq!(
        profile_kind(&PROFILE.replace("target = \"b\"", "target = \"c\"")),
        (Kind::Outside, PathClass::Outside)
    );
    assert_eq!(
        profile_kind(
            &PROFILE
                .replace("count = 2", "count = 3")
                .replace("\"/a\"", "\"/b\"")
        ),
        (Kind::StopFirst, PathClass::StopFirst)
    );
    assert_eq!(
        profile_kind("schema = 1\nname = "),
        (Kind::StopFirst, PathClass::StopFirst)
    );
    assert_eq!(profile_kind(PROFILE), (Kind::Outside, PathClass::Outside));

    let added = run(
        &[("profiles/new/profile.toml", None, Some(PROFILE))],
        &[],
        &Declaration::default(),
        Mark::None,
    );
    assert_eq!(added.kind, Kind::StopFirst);
}

#[test]
fn declaration_parsing() {
    let parsed = Declaration::parse(
        "live = [\"workflows/**\"]\nstop_first = [\"workflows/*/scripts/**\"]\nshared = [\"cache/**\"]\n",
    );
    assert_eq!(
        parsed,
        Ok(Declaration {
            live: vec!["workflows/**".into()],
            stop_first: vec!["workflows/*/scripts/**".into()],
            shared: vec!["cache/**".into()],
        })
    );
    assert_eq!(Declaration::parse(""), Ok(Declaration::default()));
    assert!(matches!(
        Declaration::parse("live = [\"a/[\"]"),
        Err(CompatError::BadGlob { .. })
    ));
    assert_eq!(
        Declaration::parse("rolling = []"),
        Err(CompatError::UnknownKey("rolling".into()))
    );
    assert_eq!(
        Declaration::parse("live = \"a\""),
        Err(CompatError::NotStrings("live".into()))
    );
    assert_eq!(
        Declaration::parse("live = [1]"),
        Err(CompatError::NotStrings("live".into()))
    );
    assert!(matches!(
        Declaration::parse("live = ["),
        Err(CompatError::Parse(_))
    ));
}
