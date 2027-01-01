//! The second layer of profile validation, across folders, and the landing check that runs it.
//!
//! A profile names things its project declares elsewhere: lane kinds in `lanes/lanes.toml`,
//! pools in `pools/pools.toml`, timers in `triggers/triggers.toml`, hook points and locations in
//! a lane kind's binding. [`profile_problems`] reports every problem of every profile, with file
//! and line; [`refusals`] is what a landing refuses: the errors a change adds to the profiles it
//! touches. An error that predates the change, or that a change to `lanes/`, `pools/` or
//! `triggers/` leaves behind in a profile it does not touch (a pool removed while a profile
//! still sizes it), does not stop the landing: validation reports it and the stale entry is
//! ignored at run time.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, RwLock};

use bongos_confine::protected::{ProtectedLocation, ProtectedLocations};
use bongos_lanes_model::LaneTable;
use bongos_pools_model::{On, PoolKind};
use bongos_project_profile_model::format::{LaneBinding, Profile, ProfileProblem};
use bongos_project_profile_model::parse_profile;
use bongos_project_profile_model::validate::{Rules, validate};
use bongos_project_repo::{CheckInput, LandingCheck, TreeFiles};
use bongos_project_repo_model::FileChange;
use bongos_project_repo_model::checks::{CheckOutcome, CheckPhase};
use bongos_project_repo_model::layout::DEFINITIONS_DIR;
use bongos_project_repo_model::{ChangeSummary, Diagnostic};
use futures::FutureExt as _;
use futures::future::BoxFuture;

use crate::definition_files::{
    DefinitionFiles, LANE_TABLE, LANES_FOLDER, POOLS_FILE, POOLS_FOLDER, PROFILES_FOLDER,
    TRIGGERS_FILE, TRIGGERS_FOLDER,
};

/// The name of the landing check, as results and trailers show it.
pub const CHECK_NAME: &str = "project-profile";

/// The rules the check applies, kept current by the settings.
pub type SharedRules = Arc<RwLock<Rules>>;

/// What a lane kind declares, as far as a profile may name it.
#[derive(Default)]
struct KindFacts {
    dirs: BTreeSet<String>,
    trees: BTreeSet<String>,
    /// The hook points of its binding; `None` when they could not be read.
    hooks: Option<BTreeSet<String>>,
}

/// What the project declares. A part that does not parse is `None`: the rules that need it are
/// skipped (its own validation reports the parse error).
struct Declared {
    kinds: Option<BTreeMap<String, KindFacts>>,
    pools: Option<BTreeMap<String, PoolKind>>,
    /// Trigger name to whether it is a timer.
    triggers: Option<BTreeMap<String, bool>>,
}

impl Declared {
    fn read(files: &DefinitionFiles) -> Self {
        Self {
            kinds: read_kinds(files.text(LANE_TABLE).unwrap_or_default()),
            pools: bongos_pools_model::parse_pools(files.text(POOLS_FILE).unwrap_or_default())
                .ok()
                .map(|parsed| {
                    parsed
                        .decls
                        .into_iter()
                        .map(|pool| (pool.name, pool.kind))
                        .collect()
                }),
            triggers: bongos_pools_model::parse_triggers(
                files.text(TRIGGERS_FILE).unwrap_or_default(),
            )
            .ok()
            .map(|parsed| {
                parsed
                    .decls
                    .into_iter()
                    .map(|trigger| {
                        let timer = matches!(trigger.on, On::Timer(_));
                        (trigger.name, timer)
                    })
                    .collect()
            }),
        }
    }
}

fn read_kinds(lanes_toml: &str) -> Option<BTreeMap<String, KindFacts>> {
    let table: LaneTable = bongos_lanes_model::parse(lanes_toml).ok()?;
    let hooks = bongos_pools_model::lane_fields(lanes_toml).ok();
    Some(
        table
            .kinds
            .into_iter()
            .map(|kind| {
                let mut facts = KindFacts::default();
                if let Some(binding) = &kind.binding {
                    facts
                        .dirs
                        .extend(binding.dirs.iter().map(|dir| dir.value.clone()));
                    for tree in &binding.trees {
                        facts.trees.insert(tree.repo.clone());
                        if let Some(base) = &tree.base_tree {
                            facts
                                .dirs
                                .extend(base.dirs.iter().map(|dir| dir.value.clone()));
                        }
                    }
                }
                facts.hooks = hooks.as_ref().map(|fields| {
                    fields
                        .get(&kind.name)
                        .map(|fields| {
                            fields
                                .hooks
                                .iter()
                                .map(|(point, _)| point.clone())
                                .collect()
                        })
                        .unwrap_or_default()
                });
                (kind.name, facts)
            })
            .collect(),
    )
}

/// Every problem of every profile of `files`: its own validation with `rules`, then the rules
/// across folders, then links that leave the project. Errors and warnings, ordered by file and
/// line.
pub fn profile_problems(files: &DefinitionFiles, rules: &Rules) -> Vec<ProfileProblem> {
    let declared = Declared::read(files);
    let mut problems = Vec::new();
    for (_, path, text) in files.profiles() {
        match parse_profile(&path, &text) {
            Err(problem) => problems.push(problem),
            Ok(profile) => {
                problems.extend(validate(&path, &profile, rules));
                problems.extend(cross_problems(&path, &profile, &declared));
            }
        }
    }
    for path in files.escaping() {
        problems.push(ProfileProblem::error(
            path,
            1,
            "is a symbolic link that leaves the project; links in a profile must stay inside it",
        ));
    }
    problems.sort_by(|a, b| {
        a.file
            .cmp(&b.file)
            .then(a.line.cmp(&b.line))
            .then_with(|| a.reason.cmp(&b.reason))
    });
    problems.dedup();
    problems
}

fn cross_problems(file: &str, profile: &Profile, declared: &Declared) -> Vec<ProfileProblem> {
    let mut out = Vec::new();
    let mut error = |path: &str, reason: String| {
        out.push(ProfileProblem::error(file, profile.lines.of(path), reason));
    };

    if let Some(kinds) = &declared.kinds {
        for (kind, section) in &profile.lanes {
            let Some(facts) = kinds.get(kind) else {
                error(&format!("lanes.{kind}"), unknown_kind(kind));
                continue;
            };
            for (index, binding) in section.lane.iter().enumerate() {
                let base = format!("lanes.{kind}.lane.{index}");
                location_problems(&base, kind, binding, facts, &mut error);
            }
        }
        for (kind, points) in &profile.hooks.kinds {
            let Some(facts) = kinds.get(kind) else {
                error(&format!("hooks.kinds.{kind}"), unknown_kind(kind));
                continue;
            };
            let Some(declared_points) = &facts.hooks else {
                continue;
            };
            for point in points.keys() {
                if !declared_points.contains(point) {
                    error(
                        &format!("hooks.kinds.{kind}.{point}"),
                        format!("lane kind `{kind}` does not declare hook point `{point}`"),
                    );
                }
            }
        }
        // The all-kinds form applies to the kinds that declare the point; it is an error only
        // when none does.
        let readable = kinds.values().all(|facts| facts.hooks.is_some());
        if readable {
            for point in profile.hooks.all.keys() {
                let declared_anywhere = kinds.values().any(|facts| {
                    facts
                        .hooks
                        .as_ref()
                        .is_some_and(|points| points.contains(point))
                });
                if !declared_anywhere {
                    error(
                        &format!("hooks.{point}"),
                        format!("no lane kind in {LANE_TABLE} declares hook point `{point}`"),
                    );
                }
            }
        }
    }

    if let Some(pools) = &declared.pools {
        for (name, pool) in &profile.pools {
            match pools.get(name) {
                None => error(
                    &format!("pools.{name}"),
                    format!("pool `{name}` is not declared in {POOLS_FILE}"),
                ),
                Some(kind @ (PoolKind::Rw | PoolKind::Guard)) if pool.size.is_some() => error(
                    &format!("pools.{name}.size"),
                    format!("pool `{name}` is a {} pool and has no size", kind.word()),
                ),
                Some(_) => {}
            }
        }
    }

    if let Some(triggers) = &declared.triggers {
        for name in profile.timers.keys() {
            match triggers.get(name) {
                None => error(
                    &format!("timers.{name}"),
                    format!("timer `{name}` is not declared in {TRIGGERS_FILE}"),
                ),
                Some(false) => error(
                    &format!("timers.{name}"),
                    format!("trigger `{name}` in {TRIGGERS_FILE} is not a timer"),
                ),
                Some(true) => {}
            }
        }
    }
    out
}

fn unknown_kind(kind: &str) -> String {
    format!("lane kind `{kind}` is not in {LANE_TABLE}")
}

fn location_problems(
    base: &str,
    kind: &str,
    binding: &LaneBinding,
    facts: &KindFacts,
    error: &mut impl FnMut(&str, String),
) {
    for name in binding.dirs.keys() {
        let declared = facts.dirs.contains(name)
            || name
                .strip_suffix("-base")
                .is_some_and(|name| facts.dirs.contains(name));
        if !declared {
            error(
                &format!("{base}.dirs.{name}"),
                format!("lane kind `{kind}` has no directory `{name}` in its binding"),
            );
        }
    }
    for repo in binding.trees.keys() {
        let declared = facts.trees.contains(repo)
            || repo
                .strip_suffix(":base")
                .is_some_and(|repo| facts.trees.contains(repo));
        if !declared {
            error(
                &format!("{base}.trees.{repo}"),
                format!("lane kind `{kind}` has no tree `{repo}` in its binding"),
            );
        }
    }
}

/// The paths of `summary` that are present after the change.
pub fn changed_paths(summary: &ChangeSummary) -> Vec<String> {
    summary
        .files
        .iter()
        .filter(|(_, change)| *change != FileChange::Removed)
        .map(|(path, _)| path.clone())
        .collect()
}

/// The errors of every profile of `files` (no warnings), ordered by file and line: what a tree
/// check reports for a tree on its own, with no master to compare with.
pub fn error_problems(files: &DefinitionFiles, rules: &Rules) -> Vec<ProfileProblem> {
    profile_problems(files, rules)
        .into_iter()
        .filter(|problem| !problem.warning)
        .collect()
}

/// The files of a tree the profile checks read, as text: every file of `files` under the
/// folders the checks read (a file that is not UTF-8 is left out).
pub fn definition_files_of(files: &TreeFiles) -> DefinitionFiles {
    DefinitionFiles::new(files.all_relative().filter_map(|(path, bytes)| {
        let folder = path.split_once('/')?.0;
        [PROFILES_FOLDER, LANES_FOLDER, POOLS_FOLDER, TRIGGERS_FOLDER]
            .contains(&folder)
            .then_some(())?;
        Some((path.to_string(), String::from_utf8(bytes.to_vec()).ok()?))
    }))
}

/// The findings of `project-profile` over the files of a tree alone: the errors of
/// [`error_problems`], each a finding of the file it names with its line as the span.
pub fn tree_diagnostics(files: &TreeFiles, rules: &Rules) -> Vec<Diagnostic> {
    error_problems(&definition_files_of(files), rules)
        .iter()
        .map(ProfileProblem::to_diagnostic)
        .collect()
}

/// What a landing refuses: the errors `after` has in profiles the change touched (a changed
/// file under `profiles/<slug>/`) that `before` did not have. Warnings never refuse.
pub fn refusals(
    before: &DefinitionFiles,
    after: &DefinitionFiles,
    changed: &[String],
    rules: &Rules,
) -> Vec<ProfileProblem> {
    let touched = touched_slugs(changed);
    let old: BTreeSet<(String, String)> = error_problems(before, rules)
        .into_iter()
        .map(|problem| (problem.file, problem.reason))
        .collect();
    error_problems(after, rules)
        .into_iter()
        .filter(|problem| {
            problem
                .file
                .strip_prefix("profiles/")
                .and_then(|rest| rest.split_once('/'))
                .is_some_and(|(slug, _)| touched.contains(slug))
        })
        .filter(|problem| !old.contains(&(problem.file.clone(), problem.reason.clone())))
        .collect()
}

/// Whether a change touches a folder the check reads.
pub fn touches_profile_folders(summary: &ChangeSummary) -> bool {
    summary.files.iter().any(|(path, _)| {
        [PROFILES_FOLDER, LANES_FOLDER, POOLS_FOLDER, TRIGGERS_FOLDER]
            .iter()
            .any(|folder| {
                path.strip_prefix(folder)
                    .is_some_and(|rest| rest.starts_with('/'))
            })
    })
}

/// The slugs of the profiles `changed` touches (a changed file under `profiles/<slug>/`).
fn touched_slugs(changed: &[String]) -> BTreeSet<&str> {
    changed
        .iter()
        .filter_map(|path| path.strip_prefix("profiles/")?.split_once('/'))
        .map(|(slug, _)| slug)
        .collect()
}

/// The refusals for a directory that a profile the change touches declares inside, around or
/// at a protected location. Unlike [`refusals`], one that predates the change refuses too: no
/// job could ever write there.
pub fn protected_refusals(
    after: &DefinitionFiles,
    changed: &[String],
    locations: &[ProtectedLocation],
) -> Vec<Diagnostic> {
    if locations.is_empty() {
        return Vec::new();
    }
    let touched = touched_slugs(changed);
    after
        .profiles()
        .into_iter()
        .filter(|(slug, _, _)| touched.contains(slug.as_str()))
        .filter_map(|(slug, path, text)| {
            let profile = parse_profile(&path, &text).ok()?;
            Some(crate::protected_dirs::profile_refusals(
                &path, &slug, &profile, locations,
            ))
        })
        .flatten()
        .collect()
}

/// The outcome for a change: pass, or fail with one refusal per line.
pub fn outcome(
    before: &DefinitionFiles,
    after: &DefinitionFiles,
    changed: &[String],
    rules: &Rules,
    locations: &[ProtectedLocation],
) -> CheckOutcome {
    let mut refused: Vec<String> = refusals(before, after, changed, rules)
        .iter()
        .map(ToString::to_string)
        .collect();
    refused.extend(
        protected_refusals(after, changed, locations)
            .iter()
            .map(refusal_text),
    );
    CheckOutcome::from_refusals(refused)
}

/// What a landing prints for a finding of a profile: `file line N: message`.
pub fn refusal_text(diagnostic: &Diagnostic) -> String {
    match diagnostic.span {
        Some(span) => format!(
            "{} line {}: {}",
            diagnostic.file, span.line, diagnostic.message
        ),
        None => format!("{}: {}", diagnostic.file, diagnostic.message),
    }
}

/// The `project-profile` landing check, run in the queue on the change's tree.
pub struct ProfileLandingCheck {
    rules: SharedRules,
    /// The locations no job may write, which no declared directory may overlap.
    protected: ProtectedLocations,
}

impl ProfileLandingCheck {
    pub fn new(rules: SharedRules) -> Self {
        Self {
            rules,
            protected: ProtectedLocations::default(),
        }
    }

    /// The check reading the protected locations from `protected`.
    pub fn with_protected(mut self, protected: ProtectedLocations) -> Self {
        self.protected = protected;
        self
    }
}

impl LandingCheck for ProfileLandingCheck {
    fn name(&self) -> &str {
        CHECK_NAME
    }

    fn phase(&self) -> CheckPhase {
        CheckPhase::InQueue
    }

    fn applies(&self, summary: &ChangeSummary) -> bool {
        touches_profile_folders(summary)
    }

    fn run(&self, input: CheckInput) -> BoxFuture<'static, CheckOutcome> {
        let rules = self
            .rules
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        let after = DefinitionFiles::load(&input.root.join(DEFINITIONS_DIR));
        let before = DefinitionFiles::load(&input.master_root.join(DEFINITIONS_DIR));
        let changed = changed_paths(input.summary);
        let locations = self.protected.current();
        futures::future::ready(outcome(&before, &after, &changed, &rules, &locations)).boxed()
    }
}
