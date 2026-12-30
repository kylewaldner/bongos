//! The environment a git child gets. An [`EnvPolicy`] names the variables removed from the
//! inherited environment, the prefixes whose inherited variables are removed, and the variables
//! set. There is no public constructor: a caller picks one of the named policies, each of which
//! holds the floor (every variable that points git at another repository, index, object store,
//! namespace or configuration), so none can drop it.

use std::ffi::OsString;

/// The variables every policy removes: each would make git work on another repository, index,
/// object store, namespace or configuration than the one it is pointed at.
pub const FLOOR: [&str; 9] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_NAMESPACE",
];

/// The prefixes every policy removes from the inherited environment: the numbered configuration
/// entries `GIT_CONFIG_COUNT` counts.
pub const FLOOR_PREFIXES: [&str; 2] = ["GIT_CONFIG_KEY_", "GIT_CONFIG_VALUE_"];

/// What a git child inherits: the variables removed, the prefixes removed from the inherited
/// names, and the variables set.
#[derive(Debug, PartialEq, Eq)]
pub struct EnvPolicy {
    name: &'static str,
    removed: &'static [&'static str],
    removed_prefixes: &'static [&'static str],
    sets: &'static [(&'static str, &'static str)],
}

/// The variables that redirect git or change how it reads objects and pathspecs, as the project
/// repository runner removes them.
const REPOSITORY_REMOVED: &[&str] = &[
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

/// The confined runner's list: the repository list without `GIT_NO_REPLACE_OBJECTS`, plus the
/// external diff variables.
const CONFINED_REMOVED: &[&str] = &[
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

/// The extension installer's list: the askpass helpers, the floor and the fetch protections.
const EXTENSIONS_REMOVED: &[&str] = &[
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

/// The review object store's list.
const REVIEW_OBJECTS_REMOVED: &[&str] = &[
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

impl EnvPolicy {
    /// The project repository runner's: no terminal prompt, and replacement refs ignored so an
    /// object always reads as what its id names.
    pub const REPOSITORY: EnvPolicy = EnvPolicy {
        name: "REPOSITORY",
        removed: REPOSITORY_REMOVED,
        removed_prefixes: &FLOOR_PREFIXES,
        sets: &[
            ("GIT_TERMINAL_PROMPT", "0"),
            ("GIT_NO_REPLACE_OBJECTS", "1"),
        ],
    };

    /// The repository list with replacement refs ignored, for sites that set no prompt policy.
    pub const PLAIN: EnvPolicy = EnvPolicy {
        name: "PLAIN",
        removed: REPOSITORY_REMOVED,
        removed_prefixes: &FLOOR_PREFIXES,
        sets: &[("GIT_NO_REPLACE_OBJECTS", "1")],
    };

    /// The confined runner's. Its cleaned `PATH` and `-c` protections stay with it.
    pub const CONFINED: EnvPolicy = EnvPolicy {
        name: "CONFINED",
        removed: CONFINED_REMOVED,
        removed_prefixes: &FLOOR_PREFIXES,
        sets: &[
            ("GIT_TERMINAL_PROMPT", "0"),
            ("GIT_NO_REPLACE_OBJECTS", "1"),
        ],
    };

    /// The extension installer's: no prompt and no interactive credential manager. It does not
    /// set `GIT_NO_REPLACE_OBJECTS`; its ssh command and `-c` options stay with it.
    pub const EXTENSIONS: EnvPolicy = EnvPolicy {
        name: "EXTENSIONS",
        removed: EXTENSIONS_REMOVED,
        removed_prefixes: &FLOOR_PREFIXES,
        sets: &[("GIT_TERMINAL_PROMPT", "0"), ("GCM_INTERACTIVE", "never")],
    };

    /// The review object store's: no prompt and askpass helpers that answer nothing. It removes
    /// an inherited `GIT_NO_REPLACE_OBJECTS` and sets none; its `-c` options stay with it.
    pub const REVIEW_OBJECTS: EnvPolicy = EnvPolicy {
        name: "REVIEW_OBJECTS",
        removed: REVIEW_OBJECTS_REMOVED,
        removed_prefixes: &FLOOR_PREFIXES,
        sets: &[
            ("GIT_TERMINAL_PROMPT", "0"),
            ("GIT_ASKPASS", "true"),
            ("SSH_ASKPASS", "true"),
            ("SSH_ASKPASS_REQUIRE", "force"),
        ],
    };

    /// Every named policy.
    pub const ALL: [&'static EnvPolicy; 5] = [
        &Self::REPOSITORY,
        &Self::PLAIN,
        &Self::CONFINED,
        &Self::EXTENSIONS,
        &Self::REVIEW_OBJECTS,
    ];

    /// The policy's name, as its constant is called.
    pub fn name(&self) -> &'static str {
        self.name
    }

    /// The variables removed from the inherited environment.
    pub fn removed(&self) -> &'static [&'static str] {
        self.removed
    }

    /// The prefixes whose inherited variables are removed.
    pub fn removed_prefixes(&self) -> &'static [&'static str] {
        self.removed_prefixes
    }

    /// The variables set, after the removals.
    pub fn sets(&self) -> &'static [(&'static str, &'static str)] {
        self.sets
    }

    /// The inherited names among `names` that carry one of the removed prefixes.
    pub fn prefixed_names(&self, names: impl IntoIterator<Item = OsString>) -> Vec<OsString> {
        names
            .into_iter()
            .filter(|name| {
                name.to_str().is_some_and(|name| {
                    self.removed_prefixes
                        .iter()
                        .any(|prefix| name.starts_with(prefix))
                })
            })
            .collect()
    }

    /// Applies the policy to `command`: the removals, then the removals by prefix over the names
    /// this process inherited, then the sets. A caller's own variables go on after this, so they
    /// win.
    pub fn apply(&self, command: &mut util::command::Command) {
        for name in self.removed {
            command.env_remove(name);
        }
        for name in self.prefixed_names(std::env::vars_os().map(|(name, _)| name)) {
            command.env_remove(name);
        }
        for (name, value) in self.sets {
            command.env(name, value);
        }
    }
}
