use super::*;

pub(super) fn cache_prefix(cache: &PlanCache) -> String {
    format!(
        "bongos-{}-{}-${{{{ runner.os }}}}-",
        cache.profile, cache.name
    )
}

pub(super) fn cache_paths(paths: &[String]) -> String {
    let mut out = String::new();
    for path in paths {
        let _ = writeln!(out, "{}", path.replace("{home}", "~"));
    }
    out
}

/// The folder of the runner's home that holds the clones of the code repositories: `github warm`
/// clones the warm repository there (its state directory's `repositories`, the default state
/// directory of a runner with no `XDG_STATE_HOME`), and the warm build runs in that clone.
pub const CLONES_DIR: &str = "{home}/.local/state/bongos/repositories";

/// The paths of a keyed cache as its restore and save steps give them: a relative path is under
/// the warm repository's clone ([`CLONES_DIR`]), where the warm build that writes it runs, not
/// under the job's workspace. The warm, lane and fan files give the same paths, so an entry the
/// warm job saves is one a lane restores; a lane restores only a cache whose paths are all
/// outside the clone ([`lane_restores`]). With no warm repository the paths are as written.
pub fn keyed_paths(plan: &HostedPlan, cache: &PlanCache) -> Vec<String> {
    let Some(repository) = warm_repository(plan, &cache.profile) else {
        return cache.paths.clone();
    };
    let root = format!("{CLONES_DIR}/{}", repository.name);
    cache
        .paths
        .iter()
        .map(|path| in_clone(&root, path))
        .collect()
}

/// Whether a lane or fan file restores keyed `cache`. With the warm setup kept (`warm_setup`) it
/// always does: a `github cache-place` step comes first and makes the folders of a clone-relative
/// path, and `github job` and `github branch` keep those paths when they prepare the clone
/// (`clone_keep`). Without it, only when none of its paths is under the warm repository's clone:
/// preparing removes a folder that is not a git clone, so a relative path restored there would be
/// downloaded and thrown away. Such a cache is then restored and saved by the warm job only, and
/// is left out of the lane and fan files whole: an entry's version is all its paths.
pub(super) fn lane_restores(plan: &HostedPlan, cache: &PlanCache) -> bool {
    plan.warm_setup || !clone_relative(plan, cache)
}

/// Whether some path of keyed `cache` is under the warm repository's clone. With the warm setup
/// kept, a lane or fan file restores such a cache too, after a `github cache-place` step makes its
/// folders (the clone may be missing, and the restore then needs them to exist).
pub(super) fn clone_relative(plan: &HostedPlan, cache: &PlanCache) -> bool {
    keyed_paths(plan, cache) != cache.paths
}

/// `path` under `root` when it is relative (an exclusion `!path` too); an absolute path, or one
/// under the home (`~`, `{home}`), as written.
pub(super) fn in_clone(root: &str, path: &str) -> String {
    let trimmed = path.trim();
    let (exclude, rest) = match trimmed.strip_prefix('!') {
        Some(rest) => ("!", rest),
        None => ("", trimmed),
    };
    if rest.is_empty() || rest.starts_with(['/', '~']) || rest.starts_with("{home}") {
        return path.to_string();
    }
    let rest = rest.strip_prefix("./").unwrap_or(rest);
    format!("{exclude}{root}/{rest}")
}

// ---- keyed caches ----
//
// A keyed cache (`PlanCache::keyed`) is restored under the key `github cache-key --profile <p>`
// computes from the warm repository's tree, so its steps run after the install and clone steps.
// The design, kept as simple as the outputs allow:
//
// - One "Cache keys" step per profile with a keyed cache in the file, in the order the profiles'
//   first keyed caches appear: the first is `bongos-cache-keys`, later ones `bongos-cache-keys-2`,
//   `-3` and so on. The word writes `key-<n>` and `restore-<n>` for every keyed cache of the
//   profile, `n` its index among the profile's keyed caches in plan order (not among the file's),
//   so each restore reads `n` from the whole plan and the outputs line up whichever of them the
//   file restores. The step's `env` holds the warm repository's token and nothing else.
// - Each keyed cache then gets its restore, clean and log steps ([`keyed_restore_steps`]); the
//   restore ids are `bongos-cache-restore-<k>`, `k` counting the file's keyed caches from 1.
// - Every step may fail without failing the job: a missing key or a failed restore builds cold.
//   A keyed cache is never saved from a lane or fan file, and one with a path under the warm
//   repository's clone is not restored there either ([`lane_restores`]).

/// The id of the cache-key step of the `group`-th profile (from 0) of a file.
pub(super) fn cache_keys_id(group: usize) -> String {
    if group == 0 {
        "bongos-cache-keys".into()
    } else {
        format!("bongos-cache-keys-{}", group + 1)
    }
}

/// The `n` of the `key-<n>`/`restore-<n>` outputs of a keyed cache: its index among its
/// profile's keyed caches, in plan order.
pub(super) fn keyed_index(plan: &HostedPlan, cache: &PlanCache) -> usize {
    plan.caches
        .iter()
        .filter(|other| other.profile == cache.profile && other.keyed.is_some())
        .position(|other| other.name == cache.name)
        .unwrap_or_default()
}

/// The token name of the repository whose tree keys `profile`'s caches: its warm run's
/// repository, else the only declared repository. `None` when there is none, and the word then
/// writes empty keys.
pub(super) fn warm_token<'a>(plan: &'a HostedPlan, profile: &str) -> Option<&'a str> {
    warm_repository(plan, profile).map(|repository| repository.token.as_str())
}

/// The repository whose tree keys `profile`'s caches: its warm run's repository, else the only
/// declared repository.
pub(crate) fn warm_repository<'a>(
    plan: &'a HostedPlan,
    profile: &str,
) -> Option<&'a PlanRepository> {
    match plan.warm.iter().find(|warm| warm.profile == profile) {
        Some(warm) => plan
            .repositories
            .iter()
            .find(|repository| repository.name == warm.repository),
        None => match plan.repositories.as_slice() {
            [only] => Some(only),
            _ => None,
        },
    }
}

/// An `if:` value: plain when it is safe, else single-quoted.
pub(super) fn condition_scalar(expression: &str) -> String {
    let plain = expression
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b" ._-'=|/()!&".contains(&b));
    if plain {
        expression.to_string()
    } else {
        quoted(expression)
    }
}

/// `condition`, and `extra` too when given.
pub(super) fn and_condition(extra: Option<&str>, condition: &str) -> String {
    match extra {
        Some(extra) => condition_scalar(&format!("({extra}) && ({condition})")),
        None => condition_scalar(condition),
    }
}

/// A cache path as a shell word: `{home}` (or a leading `~`) is `"$HOME"`, the rest single-quoted.
/// `None` for a path that is empty or would remove the home directory or the root.
pub(super) fn shell_path(path: &str) -> Option<String> {
    let path = path.trim();
    let path = match path.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => format!("{{home}}{rest}"),
        _ => path.to_string(),
    };
    let bare = path.replace("{home}", "");
    if bare.trim_matches('/').is_empty() {
        return None;
    }
    // A glob, an exclusion or a parent folder is never removed.
    if bare.contains(['*', '?', '[', ']', '{', '}', '!'])
        || bare.split('/').any(|part| part == "..")
    {
        return None;
    }
    let word: String = path
        .split("{home}")
        .map(|part| {
            if part.is_empty() {
                String::new()
            } else {
                shell(part)
            }
        })
        .collect::<Vec<_>>()
        .join("\"$HOME\"");
    Some(word)
}

/// Whether cache `path` is written as an absolute path (not `{home}`, `~`, relative or an
/// exclusion): one that may lie under `RUNNER_TEMP` or a write root, which `cache-place` claims.
pub(super) fn is_outside_home(path: &str) -> bool {
    path.trim().starts_with('/')
}

/// The shell function a clean step with the cache limits on defines: `bongos_under_home <path>`
/// holds when `<path>` is under `HOME` or `RUNNER_WORKSPACE` and not under `RUNNER_TEMP`, the
/// roots `cache-place` never marks, so such a path is removed as before, without the marker. A
/// variable that is empty, `/` or not absolute matches nothing (it is never the pattern `/*`),
/// and only a path strictly below a root matches (not the root itself, nor `root/`).
pub(super) const UNDER_HOME_FUNCTION: &str = r#"bongos_under_home() {
  case "${RUNNER_TEMP:-}" in /?*) case "$1" in "$RUNNER_TEMP"/*) return 1;; esac;; esac
  for bongos_root in "${HOME:-}" "${RUNNER_WORKSPACE:-}"; do
    bongos_root="${bongos_root%/}"
    case "$bongos_root" in /?*) case "$1" in "$bongos_root"/?*) return 0;; esac;; esac
  done
  return 1
}
"#;

/// An absolute cache path without repeated `/`, `.` components or a trailing `/`, so a path such
/// as `/home/runner/.` is the folder `/home/runner` in the clean step.
pub(super) fn normalize_absolute(path: &str) -> String {
    let parts: Vec<&str> = path
        .trim()
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect();
    format!("/{}", parts.join("/"))
}

/// Whether `cache` needs a `github cache-place` step before its restore to claim its paths: the
/// cache limits are on and it has an absolute path.
pub(super) fn claims_paths(plan: &HostedPlan, cache: &PlanCache) -> bool {
    plan.cache_limits && cache.paths.iter().any(|path| is_outside_home(path))
}

/// The step that computes the keys of `profile`'s keyed caches.
pub(super) fn cache_keys_step(
    plan: &HostedPlan,
    profile: &str,
    id: &str,
    condition: Option<&str>,
) -> Step {
    let mut step = Step::run(
        &format!("Cache keys {profile}"),
        format!(
            "{} github cache-key --project {} --profile {}\n",
            shell(HEADLESS),
            shell(PROJECT_DIR),
            shell(profile)
        ),
    )
    .id(id);
    step.condition = condition.map(condition_scalar);
    step.continue_on_error = true;
    if let Some(token) = warm_token(plan, profile) {
        step = step.env(token, secret(token));
    }
    step
}

/// The step that makes the folders of keyed cache number `n` of its profile before its restore;
/// it writes output `placed=true` only when every path was placed. It may fail without failing
/// the job.
pub(super) fn cache_place_step(
    cache: &PlanCache,
    n: usize,
    id: &str,
    condition: Option<&str>,
) -> Step {
    let mut step = Step::run(
        &format!("Place cache {}/{}", cache.profile, cache.name),
        format!(
            "{} github cache-place --project {} --profile {} --index {n}\n",
            shell(HEADLESS),
            shell(PROJECT_DIR),
            shell(&cache.profile)
        ),
    )
    .id(id);
    step.condition = condition.map(condition_scalar);
    step.continue_on_error = true;
    step
}

/// The restore, clean and log steps of a keyed cache whose key is output `key-<n>` of step
/// `key_step_id`: the restore (id `restore_id`) runs only with a key and may fail or time out
/// after `restore_minutes`; a failed restore removes what it left; a run with no key or no match
/// says it builds cold. `extra_condition`, an expression, holds for every step when given.
/// `paths` are the cache's paths as [`keyed_paths`] gives them. With `place_id`, the id of a
/// `github cache-place` step that runs before, the restore runs only when it wrote `placed=true`.
/// With `marked_only` (the cache limits on), the clean step removes an absolute path (one that
/// may lie under `RUNNER_TEMP` or a write root) only when, at run time, it is under the home or
/// the workspace and not the temporary folder ([`UNDER_HOME_FUNCTION`]), or it holds the marker
/// `cache-place` claims it with ([`CACHE_MARKER`](crate::cache_paths::CACHE_MARKER)).
#[allow(clippy::too_many_arguments)]
pub(super) fn keyed_restore_steps(
    cache: &PlanCache,
    paths: &[String],
    n: usize,
    restore_minutes: u32,
    key_step_id: &str,
    restore_id: &str,
    extra_condition: Option<&str>,
    place_id: Option<&str>,
    marked_only: bool,
) -> Vec<Step> {
    let key = format!("steps.{key_step_id}.outputs.key-{n}");
    let placed = place_id.map(|id| format!("steps.{id}.outputs.placed == 'true'"));
    let label = format!("{}/{}", cache.profile, cache.name);
    let restore = Step {
        name: format!("Restore cache {label}"),
        id: Some(restore_id.into()),
        condition: Some(and_condition(
            extra_condition,
            &match &placed {
                Some(placed) => format!("{key} != '' && {placed}"),
                None => format!("{key} != ''"),
            },
        )),
        continue_on_error: true,
        timeout_minutes: Some(restore_minutes),
        uses: Some(CACHE_RESTORE.uses()),
        env: vec![(
            "SEGMENT_DOWNLOAD_TIMEOUT_MINS".into(),
            restore_minutes.to_string(),
        )],
        with: vec![
            ("path".into(), cache_paths(paths)),
            ("key".into(), format!("${{{{ {key} }}}}")),
            (
                "restore-keys".into(),
                format!("${{{{ steps.{key_step_id}.outputs.restore-{n} }}}}"),
            ),
        ],
        ..Step::default()
    };

    let mut script = String::new();
    let words: Vec<Option<String>> = paths
        .iter()
        .map(|path| {
            if marked_only && is_outside_home(path) {
                let normal = normalize_absolute(path);
                if normal == "/" {
                    return None;
                }
                shell_path(&normal)
            } else {
                shell_path(path)
            }
        })
        .collect();
    if words.iter().flatten().any(|word| word.contains("$HOME")) {
        script.push_str(
            "if [ -z \"${HOME:-}\" ]; then\n  echo \"::warning::HOME is not set; the cache is not cleaned\"\n  exit 0\nfi\n",
        );
    }
    let marked = |(path, word): (&String, &Option<String>)| {
        marked_only && word.is_some() && is_outside_home(path)
    };
    if paths.iter().zip(&words).any(marked) {
        script.push_str(UNDER_HOME_FUNCTION);
    }
    for (path, word) in paths.iter().zip(&words) {
        match word {
            Some(word) if marked_only && is_outside_home(path) => {
                let _ = writeln!(
                    script,
                    "if bongos_under_home {word} || [ -e {word}/{marker} ]; then rm -rf -- {word}; fi",
                    marker = crate::cache_paths::CACHE_MARKER
                );
            }
            Some(word) => {
                let _ = writeln!(script, "rm -rf -- {word}");
            }
            None => {
                let _ = writeln!(
                    script,
                    "echo {}",
                    shell(&format!("::warning::not removing cache path {path:?}"))
                );
            }
        }
    }
    if script.is_empty() {
        script.push_str("true\n");
    }
    let clean = Step::run(&format!("Clean cache {label}"), script).condition(&and_condition(
        extra_condition,
        &format!("steps.{restore_id}.outcome == 'failure'"),
    ));

    let restored = format!("steps.{restore_id}");
    let mut cold = format!(
        "{key} == '' || {restored}.outcome == 'failure' || ({restored}.outcome == 'success' && {restored}.outputs.cache-hit != 'true' && {restored}.outputs.cache-matched-key == '')"
    );
    if let Some(id) = place_id {
        let _ = write!(cold, " || steps.{id}.outputs.placed != 'true'");
    }
    let log = Step::run(
        &format!("Cache {label} miss"),
        format!(
            "echo {}\n",
            shell(&format!(
                "cache `{}`: cache miss, building cold",
                cache.name
            ))
        ),
    )
    .condition(&and_condition(extra_condition, &cold));
    vec![restore, clean, log]
}

/// The steps of a file's keyed caches, each with the labels it restores on (empty: always): one
/// cache-key step per profile, then each of its caches' [`keyed_restore_steps`].
pub(super) fn keyed_cache_steps(
    plan: &HostedPlan,
    caches: &[(&PlanCache, Vec<&str>)],
) -> Vec<Step> {
    let mut profiles: Vec<&str> = Vec::new();
    for (cache, _) in caches {
        if !profiles.contains(&cache.profile.as_str()) {
            profiles.push(&cache.profile);
        }
    }
    let mut steps = Vec::new();
    let mut restored = 0;
    for (group, profile) in profiles.into_iter().enumerate() {
        let id = cache_keys_id(group);
        let members: Vec<&(&PlanCache, Vec<&str>)> = caches
            .iter()
            .filter(|(cache, _)| cache.profile == profile)
            .collect();
        let mut labels: Vec<&str> = Vec::new();
        for (_, cache_labels) in &members {
            for label in cache_labels {
                if !labels.contains(label) {
                    labels.push(label);
                }
            }
        }
        let group_condition = (!labels.is_empty()).then(|| label_expression(&labels));
        steps.push(cache_keys_step(
            plan,
            profile,
            &id,
            group_condition.as_deref(),
        ));
        for (cache, cache_labels) in members {
            restored += 1;
            let extra = (!cache_labels.is_empty()).then(|| label_expression(cache_labels));
            let place_id = format!("bongos-cache-place-{restored}");
            let places =
                (plan.warm_setup && clone_relative(plan, cache)) || claims_paths(plan, cache);
            if places {
                steps.push(cache_place_step(
                    cache,
                    keyed_index(plan, cache),
                    &place_id,
                    extra.as_deref(),
                ));
            }
            steps.extend(keyed_restore_steps(
                cache,
                &keyed_paths(plan, cache),
                keyed_index(plan, cache),
                plan.cache.restore_minutes,
                &id,
                &format!("bongos-cache-restore-{restored}"),
                extra.as_deref(),
                places.then_some(place_id.as_str()),
                plan.cache_limits,
            ));
        }
    }
    steps
}
