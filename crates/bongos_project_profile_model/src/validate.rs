//! Per-folder validation of a `profile.toml` (the first layer): the schema, tokens, names,
//! script paths and the secret-literal rule. Every problem names file and line. The settings
//! that vary (which project keys a profile may override, the secret patterns) arrive as
//! arguments; nothing here reads a setting.

use std::collections::{BTreeMap, BTreeSet};

use bongos_project_repo_model::checks::compile_secret_patterns;

use crate::format::{Install, Profile, ProfileProblem};
use crate::secret_paths::reached_secret;
use crate::tokens::{TokenScope, expand};

/// Variable names whose parts match one of these may not hold a literal.
pub const DEFAULT_SECRET_NAME_PATTERNS: [&str; 4] = ["token", "secret", "password", "key"];

/// Text patterns no literal may match.
pub const DEFAULT_SECRET_PATTERNS: [&str; 6] = [
    "AKIA[0-9A-Z]{16}",
    "gh[pousr]_[A-Za-z0-9]{36}",
    "-----BEGIN [A-Z ]*PRIVATE KEY-----",
    "xox[abprs]-[A-Za-z0-9-]{10,}",
    "sk-ant-[A-Za-z0-9_-]{20,}",
    "sk-[A-Za-z0-9]{32,}",
];

/// The arguments `validate` needs from the caller's settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rules {
    /// The project keys a profile's `[settings]` may override.
    pub overridable_keys: Vec<String>,
    /// Regular expressions no literal may match.
    pub secret_patterns: Vec<String>,
    /// Names, matched against a variable name split at `_`, `-` and `.`, case-insensitive.
    pub secret_name_patterns: Vec<String>,
}

impl Rules {
    /// The rules with the built-in secret patterns and name patterns, as the per-folder layer
    /// (which sees no settings) uses them.
    pub fn with_defaults(overridable_keys: Vec<String>) -> Self {
        Self {
            overridable_keys,
            secret_patterns: DEFAULT_SECRET_PATTERNS.map(str::to_string).to_vec(),
            secret_name_patterns: DEFAULT_SECRET_NAME_PATTERNS.map(str::to_string).to_vec(),
        }
    }
}

/// Whether `name` looks like the name of a secret: one of its parts (split at `_`, `-`, `.`)
/// equals a pattern. `API_KEY` matches `key`; `MONKEY` does not.
pub fn is_secret_name(name: &str, patterns: &[String]) -> bool {
    name.split(['_', '-', '.']).any(|part| {
        patterns
            .iter()
            .any(|pattern| part.eq_ignore_ascii_case(pattern))
    })
}

/// Whether `id` is an install action id, `[a-z0-9-]+`. Ids name files beside the manifest
/// (`originals/<id>`, `undo/<id>`, `output/<id>.log`), so nothing else is ever used as one.
pub fn is_action_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Problems with files of the profile folder that do not belong there. `paths` are relative to
/// the profile folder (`workflow.toml`, `workflows/x/workflow.toml`). They are warnings: the
/// files are ignored.
pub fn ignored_files(file: &str, paths: &[&str]) -> Vec<ProfileProblem> {
    paths
        .iter()
        .filter(|path| {
            let name = path.rsplit('/').next().unwrap_or(path);
            name == "workflow.toml" || path.starts_with("workflows/") || **path == "workflows"
        })
        .map(|path| {
            ProfileProblem::warning(
                file,
                1,
                format!("{path} is ignored: workflows do not belong in a project profile"),
            )
        })
        .collect()
}

/// Validates a parsed profile. `file` is the name problems carry.
pub fn validate(file: &str, profile: &Profile, rules: &Rules) -> Vec<ProfileProblem> {
    let mut check = Check {
        file,
        profile,
        rules,
        problems: Vec::new(),
    };
    check.run();
    check
        .problems
        .sort_by(|a, b| a.line.cmp(&b.line).then_with(|| a.reason.cmp(&b.reason)));
    check.problems
}

struct Check<'a> {
    file: &'a str,
    profile: &'a Profile,
    rules: &'a Rules,
    problems: Vec<ProfileProblem>,
}

impl Check<'_> {
    fn error(&mut self, path: &str, reason: impl Into<String>) {
        let line = self.profile.lines.of(path);
        self.problems
            .push(ProfileProblem::error(self.file, line, reason));
    }

    fn run(&mut self) {
        let profile = self.profile;
        if profile.name.trim().is_empty() {
            self.error("name", "name is empty");
        }
        if let Some(os) = &profile.expects.os
            && !["linux", "macos"].contains(&os.as_str())
        {
            self.error(
                "expects.os",
                format!("expects.os `{os}` is not linux or macos"),
            );
        }
        let scope = self.base_scope();
        self.tokens_and_refs(&scope);
        self.names_and_paths();
        self.secrets();
        self.timers();
        self.settings();
        self.install();
        self.runner();
        self.cache();
    }

    /// Each runner label is one to 64 ASCII alphanumerics, `-`, `_` or `.`; a repeat is refused.
    fn runner(&mut self) {
        let profile = self.profile;
        let mut seen: Vec<&str> = Vec::new();
        for (position, label) in profile.runner.labels.iter().enumerate() {
            let at = format!("runner.labels.{position}");
            if !crate::format::is_runner_label(label) {
                self.error(
                    &at,
                    format!(
                        "runner label `{label}` is not 1 to 64 ASCII letters, digits, `-`, `_` or `.`"
                    ),
                );
            } else if seen.contains(&label.as_str()) {
                self.error(&at, format!("runner label `{label}` is listed twice"));
            } else {
                seen.push(label);
            }
        }
    }

    /// `[runner.settings]` holds only the sections of `RUNNER_SETTABLE`; `[[cache]]` names are
    /// unique, and its paths, key files, key variables and `save` are well formed.
    fn cache(&mut self) {
        let profile = self.profile;
        for key in profile.runner.settings.keys() {
            if !crate::format::RUNNER_SETTABLE.contains(&key.as_str()) {
                self.error(
                    &format!("runner.settings.{key}"),
                    format!(
                        "runner setting section `{key}` is not allowed; a runner sets only {}",
                        crate::format::RUNNER_SETTABLE.join(", ")
                    ),
                );
            }
        }
        let scope = self.base_scope();
        let mut names: BTreeSet<&str> = BTreeSet::new();
        for (position, cache) in profile.cache.iter().enumerate() {
            let at = format!("cache.{position}");
            if cache.name.is_empty() {
                self.error(&at, "cache name is empty");
            } else if !is_action_id(&cache.name) || cache.name.len() > 64 {
                self.error(
                    &at,
                    format!("cache name `{}` is not 1 to 64 of [a-z0-9-]", cache.name),
                );
            } else if !names.insert(cache.name.as_str()) {
                self.error(&at, format!("cache `{}` is declared twice", cache.name));
            }
            if cache.paths.is_empty() {
                self.error(&at, format!("cache `{}` has no paths", cache.name));
            }
            for (index, path) in cache.paths.iter().enumerate() {
                if path.trim().is_empty() {
                    self.error(&format!("{at}.paths.{index}"), "cache path is empty");
                } else {
                    self.token(&format!("{at}.paths.{index}"), path, &scope);
                    if let Some(secret) = reached_secret(profile, &scope, path) {
                        let keyed = !cache.key_files.is_empty()
                            || !cache.key_files_in.is_empty()
                            || !cache.key_env.is_empty();
                        let fix = if keyed {
                            ""
                        } else {
                            "; cache `{home}/.cargo/registry` and `{home}/.cargo/git` instead"
                        };
                        self.error(
                            &format!("{at}.paths.{index}"),
                            format!(
                                "cache `{}` path `{path}` reaches the secrets path `{secret}`; a cache is not scrubbed{fix}",
                                cache.name
                            ),
                        );
                    }
                }
            }
            for (index, file) in cache.key_files.iter().enumerate() {
                if let Some(why) = path_leaves_folder(file) {
                    self.error(
                        &format!("{at}.key_files.{index}"),
                        format!("`{file}` {why}"),
                    );
                }
            }
            let mut seen: BTreeSet<&str> = BTreeSet::new();
            for (index, name) in cache.key_env.iter().enumerate() {
                let at = format!("{at}.key_env.{index}");
                let valid = name
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                    && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
                if !valid {
                    self.error(&at, format!("key_env `{name}` is not a variable name"));
                } else if is_secret_name(name, &self.rules.secret_name_patterns) {
                    self.error(
                        &at,
                        format!(
                            "key_env `{name}` looks like a secret and may not enter a cache key"
                        ),
                    );
                } else if !seen.insert(name.as_str()) {
                    self.error(&at, format!("key_env `{name}` is listed twice"));
                }
            }
            if let crate::format::CacheSave::Kinds(kinds) = &cache.save {
                if kinds.is_empty() {
                    self.error(
                        &format!("{at}.save"),
                        "save lists no lane kind; use \"never\" to save nowhere",
                    );
                }
                let mut seen: BTreeSet<&str> = BTreeSet::new();
                for kind in kinds {
                    if kind.trim().is_empty() {
                        self.error(&format!("{at}.save"), "save names an empty lane kind");
                    } else if !seen.insert(kind.as_str()) {
                        self.error(&format!("{at}.save"), format!("save lists `{kind}` twice"));
                    }
                }
            }
            if cache.max_bytes == Some(0) {
                self.error(
                    &format!("{at}.max_bytes"),
                    format!(
                        "cache `{}` max_bytes is 0; it must be at least 1",
                        cache.name
                    ),
                );
            }
            for (index, command) in cache.key_toolchain.iter().enumerate() {
                if command.trim().is_empty() {
                    self.error(
                        &format!("{at}.key_toolchain.{index}"),
                        format!("cache `{}` key_toolchain command is empty", cache.name),
                    );
                }
            }
            // The size walk of the cache limits does not expand a glob: such a path counts 0 bytes
            // and would pass the cap unmeasured. The validator does not know the cache limits
            // setting, so it refuses a glob only in a cache that uses the surfaces added for those
            // limits, `max_bytes` or `key_toolchain`; a cache that only has `key_files_in` keeps
            // working with a glob, as it did before.
            let measured = cache.max_bytes.is_some() || !cache.key_toolchain.is_empty();
            if measured {
                for (index, path) in cache.paths.iter().enumerate() {
                    if path.contains(['*', '?', '[']) {
                        self.error(
                            &format!("{at}.paths.{index}"),
                            format!(
                                "cache `{}` path `{path}` is a glob; the cache limits measure plain folders and files, so name them",
                                cache.name
                            ),
                        );
                    }
                }
            }
            self.keyed_cache(&at, cache);
        }
        let keyed = profile.cache.iter().any(|c| !c.key_files_in.is_empty());
        match &profile.warm {
            Some(warm) => {
                if !keyed {
                    self.error(
                        "warm",
                        "[warm] is unused: no cache has key_files_in; remove it",
                    );
                }
                // Absent means the default of 24 hours.
                if !matches!(warm.every_hours, None | Some(1..=144)) {
                    self.error("warm.every_hours", "warm every_hours is not 1 to 144");
                }
                if warm.run.trim().is_empty() {
                    self.error("warm.run", "warm run is empty");
                }
                self.warm_install(warm);
                for name in warm.env.keys() {
                    if is_secret_name(name, &self.rules.secret_name_patterns) {
                        self.error(
                            &format!("warm.env.{name}"),
                            format!(
                                "warm env `{name}` looks like a secret and may not be set here"
                            ),
                        );
                    }
                }
            }
            None if keyed => self.error(
                "cache",
                "a cache has key_files_in but the profile has no [warm] table",
            ),
            None => {}
        }
        if (keyed || profile.warm.is_some())
            && (!is_action_id(&profile.name) || profile.name.len() > 64)
        {
            self.error(
                "name",
                format!(
                    "profile name `{}` is not 1 to 64 of [a-z0-9-]; a keyed cache or [warm] needs that",
                    profile.name
                ),
            );
        }
    }

    /// The rules of a keyed cache (one with `key_files_in`) and of the fields only it uses.
    fn keyed_cache(&mut self, at: &str, cache: &crate::format::Cache) {
        let name = &cache.name;
        if cache.key_files_in.is_empty() {
            for (field, set) in [
                ("restore_prefixes", !cache.restore_prefixes.is_empty()),
                ("keep", cache.keep.is_some()),
                ("budget", cache.budget.is_some()),
            ] {
                if set {
                    self.error(
                        &format!("{at}.{field}"),
                        format!(
                            "cache `{name}` sets `{field}`, which only a cache with key_files_in uses"
                        ),
                    );
                }
            }
            // Only a keyed cache's save is capped and its key mixes in the toolchain, so on any
            // other cache these would be ignored without a word.
            for (field, set) in [
                ("max_bytes", cache.max_bytes.is_some()),
                ("key_toolchain", !cache.key_toolchain.is_empty()),
            ] {
                if set {
                    self.error(
                        &format!("{at}.{field}"),
                        format!(
                            "cache `{name}` sets `{field}`, which needs a keyed cache (one with key_files_in)"
                        ),
                    );
                }
            }
            if cache.writer.is_some() {
                self.error(
                    &format!("{at}.writer"),
                    format!("cache `{name}` has writer but no key_files_in; a writer belongs to a keyed cache"),
                );
            }
            return;
        }
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        for (index, file) in cache.key_files_in.iter().enumerate() {
            let here = format!("{at}.key_files_in.{index}");
            if let Some(why) = path_leaves_folder(file) {
                self.error(&here, format!("`{file}` {why}"));
            } else if !seen.insert(file.as_str()) {
                self.error(&here, format!("key_files_in lists `{file}` twice"));
            }
        }
        match cache.writer.as_deref() {
            None => self.error(
                &format!("{at}.key_files_in"),
                format!("cache `{name}` has key_files_in but no writer; set writer = \"warm\""),
            ),
            Some("warm") => {}
            Some(other) => self.error(
                &format!("{at}.writer"),
                format!(
                    "cache `{name}` writer `{other}` is refused: only the warm job may write a keyed cache"
                ),
            ),
        }
        if cache.writer.is_some() && cache.save != crate::format::CacheSave::Never {
            self.error(
                &format!("{at}.writer"),
                format!("cache `{name}` sets both writer and save; a keyed cache is written by the warm job only"),
            );
        }
        if !cache.key_files.is_empty() {
            self.error(
                &format!("{at}.key_files"),
                format!("cache `{name}` is keyed by key_files_in; key_files would key it twice"),
            );
        }
        if !cache.key_env.is_empty() {
            self.error(
                &format!("{at}.key_env"),
                format!(
                    "cache `{name}` is keyed by key_files_in; key_env would give the dispatcher, lane and warm jobs different keys"
                ),
            );
        }
        for (index, prefix) in cache.restore_prefixes.iter().enumerate() {
            let body = prefix.strip_prefix("{cache}").unwrap_or(prefix);
            let valid = (1..=200).contains(&prefix.len())
                && body
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
            if !valid {
                self.error(
                    &format!("{at}.restore_prefixes.{index}"),
                    format!(
                        "cache `{name}` restore prefix `{prefix}` is not 1 to 200 of [A-Za-z0-9._-] (`{{cache}}` only at the start)"
                    ),
                );
            }
        }
        if let Some(keep) = cache.keep
            && !(1..=10).contains(&keep)
        {
            self.error(
                &format!("{at}.keep"),
                format!("cache `{name}` keep {keep} is not 1 to 10"),
            );
        }
    }

    fn base_scope(&self) -> TokenScope {
        let profile = self.profile;
        TokenScope {
            // A stand-in that only has to be absolute: validation never reads it.
            home: "/validation-home".to_string(),
            project: "000000000000".to_string(),
            profile: "profile".to_string(),
            host: "host".to_string(),
            lane: None,
            lane_index: None,
            drives: profile
                .drives
                .iter()
                .map(|(name, drive)| (name.clone(), drive.mount.clone()))
                .collect(),
            locations: profile
                .locations
                .named
                .iter()
                .map(|(name, location)| (name.clone(), location.path.clone()))
                .collect(),
            values: profile
                .values
                .iter()
                .map(|(name, value)| (name.clone(), value_text(value)))
                .collect(),
        }
    }

    fn token(&mut self, path: &str, text: &str, scope: &TokenScope) {
        if let Err(error) = expand(text, scope) {
            self.error(path, error.to_string());
        }
    }

    /// Every token of every string that takes tokens, and the names the profile refers to.
    fn tokens_and_refs(&mut self, plain: &TokenScope) {
        let profile = self.profile;
        let mut lane = plain.clone();
        lane.lane = Some("lane".to_string());
        lane.lane_index = Some(0);

        for (name, drive) in &profile.drives {
            self.token(&format!("drives.{name}.mount"), &drive.mount, plain);
        }
        for (name, link) in &profile.links {
            self.token(&format!("links.{name}.path"), &link.path, plain);
            self.token(&format!("links.{name}.target"), &link.target, plain);
        }
        for (name, location) in &profile.locations.named {
            self.token(&format!("locations.{name}"), &location.path, plain);
            self.drive_ref(&format!("locations.{name}"), location.drive.as_deref());
        }
        for (position, group) in profile.locations.separate.iter().enumerate() {
            for name in group {
                if !profile.locations.named.contains_key(name) {
                    self.error(
                        &format!("locations.separate.{position}"),
                        format!("separate names location `{name}`, which is not declared"),
                    );
                }
            }
        }
        for (kind, section) in &profile.lanes {
            let mut patterns = BTreeSet::new();
            for (position, binding) in section.lane.iter().enumerate() {
                let at = format!("lanes.{kind}.lane.{position}");
                if !patterns.insert(binding.pattern.as_str()) {
                    self.error(
                        &at,
                        format!("lane kind `{kind}` binds `{}` twice", binding.pattern),
                    );
                }
                self.token(&format!("{at}.match"), &binding.pattern, &lane);
                self.drive_ref(&at, binding.drive.as_deref());
                for (dir, location) in binding.dirs.iter().chain(&binding.trees) {
                    self.token(&format!("{at}.dirs.{dir}"), &location.path, &lane);
                    self.drive_ref(&format!("{at}.dirs.{dir}"), location.drive.as_deref());
                }
                for (name, value) in &binding.env {
                    self.token(&format!("{at}.env.{name}"), value, &lane);
                }
            }
        }
        for (position, variable) in profile.variable.iter().enumerate() {
            let at = format!("variable.{position}");
            let scope = if variable.scope.starts_with("lane:") {
                &lane
            } else {
                plain
            };
            for text in variable
                .value
                .iter()
                .chain(variable.path_add.iter().flatten())
            {
                self.token(&at, text, scope);
            }
        }
        for (name, secret) in &profile.secrets {
            for source in &secret.from {
                self.token(&format!("secrets.{name}"), source, plain);
            }
        }
        for (position, path) in profile.secret_paths.iter().enumerate() {
            self.token(&format!("secret_paths.{position}"), path, plain);
        }
        for (position, action) in profile.install.iter().enumerate() {
            let at = format!("install.{position}");
            for text in action.make_directory.iter().flatten() {
                self.token(&at, text, plain);
            }
            if let Some(command) = &action.run_command {
                for text in command.args.iter().chain(&command.cwd) {
                    self.token(&at, text, plain);
                }
            }
            if let Some(file) = &action.write_file {
                self.token(&at, &file.path, plain);
            }
        }
    }

    fn drive_ref(&mut self, path: &str, drive: Option<&str>) {
        if let Some(drive) = drive
            && !self.profile.drives.contains_key(drive)
        {
            self.error(path, format!("drive `{drive}` is not declared in [drives]"));
        }
    }

    fn names_and_paths(&mut self) {
        let profile = self.profile;
        let mut seen = BTreeSet::new();
        for (position, variable) in profile.variable.iter().enumerate() {
            let at = format!("variable.{position}");
            if !seen.insert((variable.scope.as_str(), variable.name.as_str())) {
                self.error(
                    &at,
                    format!(
                        "variable {} is declared twice in scope {}",
                        variable.name, variable.scope
                    ),
                );
            }
            let scope_ok = variable.scope == "all"
                || ["kind:", "lane:", "timer:"].iter().any(|prefix| {
                    variable
                        .scope
                        .strip_prefix(prefix)
                        .is_some_and(|rest| !rest.is_empty())
                });
            if !scope_ok {
                self.error(
                    &at,
                    format!(
                        "scope `{}` is not all, kind:<kind>, lane:<lane> or timer:<name>",
                        variable.scope
                    ),
                );
            }
            if variable.value.is_some() && variable.secret.is_some() {
                self.error(
                    &at,
                    format!(
                        "variable {} holds both a literal and a secret; use one",
                        variable.name
                    ),
                );
            } else {
                let kinds = usize::from(variable.value.is_some())
                    + usize::from(variable.path_add.is_some())
                    + usize::from(variable.unset.is_some())
                    + usize::from(variable.secret.is_some());
                if kinds != 1 {
                    self.error(
                        &at,
                        format!(
                            "variable {} needs exactly one of value, path_add, unset, secret",
                            variable.name
                        ),
                    );
                }
            }
            if variable.path_add.is_some() && variable.name != "PATH" {
                self.error(
                    &at,
                    format!(
                        "path_add is for the variable PATH only, not {}",
                        variable.name
                    ),
                );
            }
            if let Some(secret) = &variable.secret
                && !profile.secrets.contains_key(secret)
            {
                self.error(
                    &at,
                    format!(
                        "variable {} names secret `{secret}`, which is not declared",
                        variable.name
                    ),
                );
            }
        }

        let mut script_paths: Vec<(String, &str)> = Vec::new();
        for (kind, scripts) in std::iter::once((None, &profile.hooks.all))
            .chain(profile.hooks.kinds.iter().map(|(k, s)| (Some(k), s)))
        {
            for (point, script) in scripts {
                let at = match kind {
                    Some(kind) => format!("hooks.kinds.{kind}.{point}"),
                    None => format!("hooks.{point}"),
                };
                script_paths.push((at, script));
            }
        }
        for (position, requirement) in profile.requirement.iter().enumerate() {
            script_paths.push((format!("requirement.{position}"), &requirement.probe));
        }
        for (position, action) in profile.install.iter().enumerate() {
            let at = format!("install.{position}");
            if let Some(command) = &action.run_command {
                let at = format!("{at}.run_command");
                script_paths.push((format!("{at}.script"), &command.script));
                if let Some(script) = &command.skip_if {
                    script_paths.push((format!("{at}.skip_if"), script));
                }
                if let Some(script) = &command.undo {
                    script_paths.push((format!("{at}.undo"), script));
                }
            }
            if let Some(file) = &action.write_file {
                script_paths.push((format!("{at}.write_file.template"), &file.template));
            }
        }
        for (at, path) in script_paths {
            if let Some(why) = path_leaves_folder(path) {
                self.error(&at, format!("`{path}` {why}"));
            }
        }
    }

    fn secrets(&mut self) {
        let profile = self.profile;
        let rules = self.rules;
        let compiled = match compile_secret_patterns(&rules.secret_patterns) {
            Ok(compiled) => compiled,
            Err(error) => {
                self.error("schema", error);
                Vec::new()
            }
        };
        let names = &rules.secret_name_patterns;
        let mut found: Vec<(String, String)> = Vec::new();

        for (position, variable) in profile.variable.iter().enumerate() {
            let at = format!("variable.{position}");
            if let Some(value) = &variable.value {
                if is_secret_name(&variable.name, names) {
                    found.push((
                        at.clone(),
                        literal_under_secret_name("variable", &variable.name),
                    ));
                } else if compiled.iter().any(|pattern| pattern.is_match(value)) {
                    found.push((at, secret_text("variable", &variable.name)));
                }
            }
        }
        for (kind, section) in &profile.lanes {
            for (position, binding) in section.lane.iter().enumerate() {
                for (name, value) in &binding.env {
                    let at = format!("lanes.{kind}.lane.{position}.env.{name}");
                    if is_secret_name(name, names) {
                        found.push((at, literal_under_secret_name("variable", name)));
                    } else if compiled.iter().any(|pattern| pattern.is_match(value)) {
                        found.push((at, secret_text("variable", name)));
                    }
                }
            }
        }
        for (name, value) in &profile.values {
            if let Some(text) = value.as_str()
                && compiled.iter().any(|pattern| pattern.is_match(text))
            {
                found.push((format!("values.{name}"), secret_text("value", name)));
            }
        }
        for (key, value) in &profile.settings {
            if let Some(text) = value.as_str()
                && compiled.iter().any(|pattern| pattern.is_match(text))
            {
                found.push((format!("settings.{key}"), secret_text("setting", key)));
            }
        }
        for (at, reason) in found {
            self.error(&at, reason);
        }
    }

    fn timers(&mut self) {
        let profile = self.profile;
        for (name, timer) in &profile.timers {
            let at = format!("timers.{name}");
            let mut table = toml::Table::new();
            if !timer.at.is_empty() {
                table.insert("at".to_string(), strings(&timer.at));
            }
            if !timer.days.is_empty() {
                table.insert("days".to_string(), strings(&timer.days));
            }
            if let Some(every) = &timer.every {
                table.insert("every".to_string(), toml::Value::String(every.clone()));
            }
            if let Err(reason) = bongos_pools_model::schedule::parse_timer(&table) {
                self.error(&at, format!("timer {name}: {reason}"));
            }
            if timer.logged_out == Some(true) && profile.expects.os.as_deref() == Some("macos") {
                let line = profile.lines.of(&format!("{at}.logged_out"));
                self.problems.push(ProfileProblem::warning(
                    self.file,
                    line,
                    format!("timer {name} runs logged out, which macOS does not support"),
                ));
            }
        }
    }

    fn settings(&mut self) {
        for key in self.profile.settings.keys() {
            if !self
                .rules
                .overridable_keys
                .iter()
                .any(|allowed| allowed == key)
            {
                self.error(
                    &format!("settings.{key}"),
                    format!("setting `{key}` may not be overridden by a profile"),
                );
            }
        }
    }

    fn install(&mut self) {
        let profile = self.profile;
        let mut ids: BTreeMap<&str, usize> = BTreeMap::new();
        for (position, action) in profile.install.iter().enumerate() {
            let at = format!("install.{position}");
            if !is_action_id(&action.id) {
                self.error(&at, format!("install id `{}` is not [a-z0-9-]+", action.id));
            }
            if ids.insert(action.id.as_str(), position).is_some() {
                self.error(&at, format!("install id `{}` is used twice", action.id));
            }
            match action.action_count() {
                1 => {}
                0 => self.error(&at, format!("install {} has no action", action.id)),
                _ => self.error(
                    &at,
                    format!("install {} has more than one action; use one", action.id),
                ),
            }
            if let Some(command) = &action.run_command
                && let Some(minutes) = command.timeout_minutes
                && !(1..=crate::format::MAX_INSTALL_STEP_TIMEOUT_MINUTES).contains(&minutes)
            {
                self.error(
                    &format!("{at}.run_command.timeout_minutes"),
                    format!(
                        "install {} timeout_minutes is {minutes}; it must be 1 to {}",
                        action.id,
                        crate::format::MAX_INSTALL_STEP_TIMEOUT_MINUTES
                    ),
                );
            }
            self.install_refs(&at, action);
        }
    }

    /// The `[warm] install` entries: each names one `[[install]]` step the warm run may do.
    fn warm_install(&mut self, warm: &crate::format::Warm) {
        let Some(entries) = &warm.install else {
            return;
        };
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        for (index, entry) in entries.iter().enumerate() {
            let at = format!("warm.install.{index}");
            let Some(step) = self.profile.install.iter().find(|step| step.id == *entry) else {
                self.error(
                    &at,
                    format!("warm install entry `{entry}` names no install step"),
                );
                continue;
            };
            if !seen.insert(entry.as_str()) {
                self.error(&at, format!("warm install entry `{entry}` is listed twice"));
            }
            let kind = if step.make_link.is_some() {
                "make_link"
            } else if step.set_variable.is_some() {
                "set_variable"
            } else if step.install_timer.is_some() {
                "install_timer"
            } else {
                continue;
            };
            self.error(
                &at,
                format!(
                    "warm install entry `{entry}` is a {kind} step, which a warm run cannot do"
                ),
            );
        }
    }

    fn install_refs(&mut self, at: &str, action: &Install) {
        let profile = self.profile;
        if let Some(link) = &action.make_link
            && !profile.links.contains_key(link)
        {
            self.error(
                at,
                format!("make_link names link `{link}`, which is not in [links]"),
            );
        }
        if let Some(timer) = &action.install_timer
            && !profile.timers.contains_key(timer)
        {
            self.error(
                at,
                format!("install_timer names timer `{timer}`, which is not in [timers]"),
            );
        }
        if let Some(scope) = &action.set_variable
            && scope != "all"
            && !["kind:", "lane:", "timer:"]
                .iter()
                .any(|prefix| scope.starts_with(prefix))
        {
            self.error(at, format!("set_variable scope `{scope}` is not a scope"));
        }
    }
}

fn literal_under_secret_name(what: &str, name: &str) -> String {
    format!(
        "{what} {name} holds a literal; declare a secret by name ([secrets.{name}]) and reference it"
    )
}

fn secret_text(what: &str, name: &str) -> String {
    format!(
        "{what} {name} holds text that looks like a secret; declare a secret by name ([secrets.{name}]) and reference it"
    )
}

fn strings(items: &[String]) -> toml::Value {
    toml::Value::Array(items.iter().cloned().map(toml::Value::String).collect())
}

fn value_text(value: &toml::Value) -> String {
    match value {
        toml::Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// Why a script or template path leaves the profile folder, if it does.
fn path_leaves_folder(path: &str) -> Option<&'static str> {
    let bytes = path.as_bytes();
    if path.is_empty() {
        Some("is empty")
    } else if path.starts_with('/') || path.starts_with('\\') || path.starts_with('~') {
        Some("is absolute; a path stays inside the profile folder")
    } else if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        Some("is absolute; a path stays inside the profile folder")
    } else if path.split(['/', '\\']).any(|part| part == "..") {
        Some("has `..`; a path stays inside the profile folder")
    } else {
        None
    }
}
