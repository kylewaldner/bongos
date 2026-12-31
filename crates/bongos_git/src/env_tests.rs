use crate::env::{EnvPolicy, FLOOR, FLOOR_PREFIXES};
use crate::{GitCommand, run_blocking};

/// `bongos_project_repo/src/git.rs`'s `REDIRECTING_VARIABLES`, copied.
const PROJECT_REPO_LIST: [&str; 19] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_INDEX_FILE",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_NAMESPACE",
    "GIT_PREFIX",
    "GIT_ATTR_SOURCE",
    "GIT_SHALLOW_FILE",
    "GIT_GRAFT_FILE",
    "GIT_REPLACE_REF_BASE",
    "GIT_NO_REPLACE_OBJECTS",
    "GIT_LITERAL_PATHSPECS",
    "GIT_GLOB_PATHSPECS",
    "GIT_NOGLOB_PATHSPECS",
    "GIT_ICASE_PATHSPECS",
];

/// `bongos_confine/src/safe_git.rs`'s `REDIRECTING_VARIABLES`, copied.
const SAFE_GIT_LIST: [&str; 20] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_INDEX_FILE",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_NAMESPACE",
    "GIT_PREFIX",
    "GIT_ATTR_SOURCE",
    "GIT_SHALLOW_FILE",
    "GIT_GRAFT_FILE",
    "GIT_REPLACE_REF_BASE",
    "GIT_EXTERNAL_DIFF",
    "GIT_DIFF_OPTS",
    "GIT_LITERAL_PATHSPECS",
    "GIT_GLOB_PATHSPECS",
    "GIT_NOGLOB_PATHSPECS",
    "GIT_ICASE_PATHSPECS",
];

/// `bongos_extensions/src/git.rs`'s `git_env_for` removals, copied.
const EXTENSIONS_LIST: [&str; 15] = [
    "GIT_ASKPASS",
    "SSH_ASKPASS",
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_NAMESPACE",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_ALLOW_PROTOCOL",
    "GIT_SHALLOW_FILE",
    "GIT_REPLACE_REF_BASE",
    "GIT_CEILING_DIRECTORIES",
];

/// `bongos_review/src/objects.rs`'s `inherited_git_vars` fixed names, copied.
const REVIEW_LIST: [&str; 16] = [
    "GIT_NO_LAZY_FETCH",
    "GIT_REPLACE_REF_BASE",
    "GIT_NO_REPLACE_OBJECTS",
    "GIT_GRAFT_FILE",
    "GIT_SHALLOW_FILE",
    "GIT_QUARANTINE_PATH",
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_NAMESPACE",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_COMMON_DIR",
    "GIT_PREFIX",
];

#[test]
fn each_policy_holds_the_floor_and_equals_its_source_list() {
    let expected: [(&EnvPolicy, &[&str], &[(&str, &str)]); 5] = [
        (
            &EnvPolicy::REPOSITORY,
            &PROJECT_REPO_LIST,
            &[
                ("GIT_TERMINAL_PROMPT", "0"),
                ("GIT_NO_REPLACE_OBJECTS", "1"),
            ],
        ),
        (
            &EnvPolicy::PLAIN,
            &PROJECT_REPO_LIST,
            &[("GIT_NO_REPLACE_OBJECTS", "1")],
        ),
        (
            &EnvPolicy::CONFINED,
            &SAFE_GIT_LIST,
            &[
                ("GIT_TERMINAL_PROMPT", "0"),
                ("GIT_NO_REPLACE_OBJECTS", "1"),
            ],
        ),
        (
            &EnvPolicy::EXTENSIONS,
            &EXTENSIONS_LIST,
            &[("GIT_TERMINAL_PROMPT", "0"), ("GCM_INTERACTIVE", "never")],
        ),
        (
            &EnvPolicy::REVIEW_OBJECTS,
            &REVIEW_LIST,
            &[
                ("GIT_TERMINAL_PROMPT", "0"),
                ("GIT_ASKPASS", "true"),
                ("SSH_ASKPASS", "true"),
                ("SSH_ASKPASS_REQUIRE", "force"),
            ],
        ),
    ];
    assert_eq!(EnvPolicy::ALL.len(), expected.len());
    for ((policy, removed, sets), listed) in expected.into_iter().zip(EnvPolicy::ALL) {
        assert_eq!(policy, listed);
        assert_eq!(policy.removed(), removed, "{}", policy.name());
        assert_eq!(policy.sets(), sets, "{}", policy.name());
        assert_eq!(
            policy.removed_prefixes(),
            FLOOR_PREFIXES,
            "{}",
            policy.name()
        );
        for name in FLOOR {
            assert!(
                policy.removed().contains(&name),
                "{} lacks {name}",
                policy.name()
            );
        }
    }
    let names = [
        "GIT_CONFIG_KEY_0",
        "GIT_CONFIG_VALUE_12",
        "GIT_CONFIG",
        "PATH",
    ];
    assert_eq!(
        EnvPolicy::PLAIN.prefixed_names(names.map(std::ffi::OsString::from)),
        ["GIT_CONFIG_KEY_0", "GIT_CONFIG_VALUE_12"].map(std::ffi::OsString::from)
    );
}

/// The environment `env` prints when run through `command`.
#[cfg(unix)]
pub(crate) fn child_environment(command: &GitCommand) -> Vec<(String, String)> {
    let output = run_blocking(command.output()).unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect()
}

#[cfg(unix)]
#[test]
fn a_caller_variable_survives_every_policy() {
    for policy in EnvPolicy::ALL {
        let mut command = GitCommand::new("env", policy);
        command
            .env("GIT_INDEX_FILE", "/caller/index")
            .env("GIT_CONFIG_KEY_0", "caller.key")
            .env("GIT_TERMINAL_PROMPT", "caller");
        let environment = child_environment(&command);
        for (name, value) in [
            ("GIT_INDEX_FILE", "/caller/index"),
            ("GIT_CONFIG_KEY_0", "caller.key"),
            ("GIT_TERMINAL_PROMPT", "caller"),
        ] {
            assert!(
                environment.contains(&(name.to_string(), value.to_string())),
                "{}: {name} lost: {environment:?}",
                policy.name()
            );
        }
    }
}
