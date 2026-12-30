use super::*;

/// The runner of the dispatcher, timer and verify jobs: the trigger kind's label, else the first
/// hosted kind's, else [`CONTROL_LABEL`].
pub(super) fn control_label(plan: &HostedPlan) -> String {
    plan.trigger_kind
        .as_deref()
        .and_then(|name| plan.kinds.iter().find(|kind| kind.name == name))
        .or_else(|| plan.kinds.first())
        .map_or_else(|| CONTROL_LABEL.to_string(), |kind| kind.label.clone())
}

/// The platform of the runner of [`control_label`]: that of the kind it picks, else the default.
pub(super) fn control_platform(plan: &HostedPlan) -> Platform {
    plan.trigger_kind
        .as_deref()
        .and_then(|name| plan.kinds.iter().find(|kind| kind.name == name))
        .or_else(|| plan.kinds.first())
        .map_or_else(Platform::default, |kind| kind.platform)
}

/// The credential of the Actions API: the job's own token or the declared secret.
pub(super) fn actions_credential(plan: &HostedPlan) -> Option<String> {
    if plan.tokens.actions_uses_job_token() {
        Some("${{ github.token }}".into())
    } else {
        plan.tokens.actions.as_deref().map(secret)
    }
}

pub(super) fn run_env() -> Vec<(String, String)> {
    vec![
        (RUN_ID_ENV.into(), "${{ github.run_id }}".into()),
        (RUN_ATTEMPT_ENV.into(), "${{ github.run_attempt }}".into()),
        (
            RUN_URL_ENV.into(),
            "${{ github.server_url }}/${{ github.repository }}/actions/runs/${{ github.run_id }}/attempts/${{ github.run_attempt }}".into(),
        ),
    ]
}

pub(super) fn secret_env<'a>(names: impl IntoIterator<Item = &'a str>) -> Vec<(String, String)> {
    names
        .into_iter()
        .map(|name| (name.to_string(), secret(name)))
        .collect()
}

/// Masks the project repository's URL, owner and name, read from the declared secret, so no log
/// line shows them. Nothing when the plan declares no such secret.
pub(super) fn mask_step(plan: &HostedPlan) -> Option<Step> {
    let name = plan.tokens.project_repository.as_deref()?;
    let script = format!(
        r#"url="${{{name}:?the secret {name} is empty}}"
path="${{url%/}}"
path="${{path%.git}}"
name="${{path##*/}}"
rest="${{path%/*}}"
owner="${{rest##*/}}"
owner="${{owner##*:}}"
echo "::add-mask::$url"
echo "::add-mask::$owner"
echo "::add-mask::$name"
"#
    );
    Some(Step::run("Mask the project repository", script))
}

/// Installs the headless binary under [`APP_DIR`]: the contract of `install-headless`, inlined.
/// It fetches `SHA256SUMS` and `bongos-headless-<version>-linux-x86_64.tar.gz` from the release
/// source (the release pin, else the newest version `SHA256SUMS` lists), checks the archive
/// against its one line there and only then unpacks it.
pub(super) fn install_step(plan: &HostedPlan, shell_of: RunnerShell) -> Step {
    let Some(source) = plan.release_source.as_deref() else {
        return Step::run(
            "Install bongos-headless",
            "echo \"::error::release_source is not set in github.toml\"\nexit 1\n".into(),
        );
    };
    let source = source.trim_end_matches('/');
    let version = plan.release_pin.as_deref().unwrap_or("");
    let platform = shell_of.platform().archive_suffix();
    let mktemp = shell_of.mktemp_dir();
    let check = shell_of.sha256_check("expected");
    let script = format!(
        r#"source={source}
version={version}
dest={dest}
download="$({mktemp})"
fetch() {{
  curl --fail --silent --show-error --location --proto '=https' --proto-redir '=https' \
    --retry 3 --retry-delay 5 \
    --output "$download/$1" "$source/$1"
}}
fetch SHA256SUMS
if [ -z "$version" ]; then
  version="$(awk '{{ name = $2; sub(/^\*/, "", name) }} name ~ /^bongos-headless-[0-9]+\.[0-9]+\.[0-9]+-{platform}\.tar\.gz$/ {{ sub(/^bongos-headless-/, "", name); sub(/-{platform}\.tar\.gz$/, "", name); print name }}' "$download/SHA256SUMS" | sort -V | tail -n 1)"
fi
if [ -z "$version" ]; then
  echo "::error::SHA256SUMS lists no bongos-headless release"
  exit 1
fi
archive="bongos-headless-$version-{platform}.tar.gz"
awk -v archive="$archive" 'length($1) == 64 && ($2 == archive || $2 == "*" archive)' \
  "$download/SHA256SUMS" > "$download/expected"
if [ "$(wc -l < "$download/expected")" -ne 1 ]; then
  echo "::error::SHA256SUMS needs exactly one line for $archive"
  exit 1
fi
fetch "$archive"
(cd "$download" && {check})
rm -rf "$dest"
mkdir -p "$dest"
tar -xzf "$download/$archive" -C "$dest" --strip-components=1
"$dest/bin/bongos-headless" --version
rm -rf "$download"
"#,
        source = shell(source),
        version = shell(version),
        dest = shell(shell_of.app_dir()),
    );
    Step::run("Install bongos-headless", script)
}

/// Clones the project repository to [`PROJECT_DIR`], with the headless binary as git's credential
/// helper for the project token, so no token is ever part of a URL.
pub(super) fn clone_step(plan: &HostedPlan) -> Step {
    let source = match (&plan.tokens.project_repository, &plan.host) {
        (Some(name), _) => format!("\"${name}\""),
        (None, WorkflowHost::ProjectRepository) => {
            "\"$GITHUB_SERVER_URL/$GITHUB_REPOSITORY.git\"".into()
        }
        (None, WorkflowHost::Repository(_)) => {
            return Step::run(
                "Clone the project repository",
                "echo \"::error::tokens.project_repository is not set in github.toml\"\nexit 1\n"
                    .into(),
            );
        }
    };
    let helper = match &plan.tokens.project {
        Some(token) => format!(
            " -c credential.helper= -c \"credential.helper=!{} --git-credential {token}\"",
            shell(HEADLESS)
        ),
        None => String::new(),
    };
    let script = format!(
        "rm -rf {dir}\ngit clone{helper} --quiet -- {source} {dir}\n",
        dir = shell(PROJECT_DIR)
    );
    Step::run("Clone the project repository", script)
}
