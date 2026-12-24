# Scenario for feature 106-profile-cache-keys: profile cache keys and a warm writer. Sourced by
# script/bongos/smoke after the base flow (the app is quit, final.png exists), inside the bwrap
# sandbox, with set -euo pipefail, RUN, HOME, DISPLAY, the proxy and the helpers of lib.sh. Debug
# builds only. Modelled on scenario 96, whose project setup, hand over, verify job, dispatcher pass
# and run-time fake `gh` it reuses.
#
# Setup: a project, Cache Demo, with one hosted lane kind `build` (runner label bongos-smoke), its
# hosted settings with keyed caches on (`[cache] keyed = true`, `quota_gb = 1`), one declared code
# repository `demo` whose GitHub URL git maps to a local bare repository, and the runner profile
# `runner` with two keyed caches over the key folder `locks` (`deps`, budget first, keep 3, and
# `extras`, budget last), written by the warm job (`[warm] run = "sh build.sh"`). A window adds the
# project from a bare repository, installs the profile and hands the project over to GitHub.
#
# The fake `gh` is scenario 96's, with the Actions cache API kept in a JSON store (`actions/caches`
# by key prefix with pages, DELETE by id and 404 when gone, `actions/cache/usage` from the store
# and an extra-bytes file), entry times from a counter, the code repository's tree and contents read
# from its bare repository, and the warm workflow's runs. A scenario cannot run actions, so a shell
# stand-in plays `actions/cache/restore` (the exact key, else the newest entry of each restore
# prefix, of the same paths) and `actions/cache/save` (a tar of the paths, one new entry). The warm
# and lane jobs run their cache steps in the order of the generated files (the golden warm and lane
# files of crates/bongos_hosted_model), with the keys and restore lists the real words write.
#
# The stages run in this order:
#   1. a key-file commit starts one warm run, which saves; a README commit starts none. The first
#      pass starts the first warm, whose run builds and saves both caches; the saved `{home}` paths
#      hold the build output.
#   2. three more key-file commits each start one warm run: three entries of each cache are left
#      (keep 3), and the foreign entries are untouched.
#   3. a lane restores the newest entry for a key with no entry of its own and saves nothing; with
#      the entries gone, the lane logs a cold build and passes.
#   4. refusals: a misspelled key folder gives an empty key and starts no warm run; a keyed cache
#      with no writer, a `{home}/.ssh` cache and a cache on the profile env files directory are
#      refused by the lane's runner engine, and the dispatcher starts no warm run for them.
#   5. at a short quota (the usage near `quota_gb`), the `budget = "last"` cache is not saved while
#      the first cache is.
#   6. `bongos profile verify` prints the key of both caches.
#   7. a cache of a relative path (`target`) saves what the warm build wrote there; a lane, whose
#      checkout prepares the clone itself, restores only the caches outside the clone.
# A check that finds the product wrong is kept and reported at the end, so every stage runs. The
# scenario leaves the app quit and restores settings.json.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 106-profile-cache-keys skipped under BONGOS_STOCK=1: the stock run has no hosted lanes"
  return 0
fi

for tool in git python3 timeout mktemp; do
  command -v "$tool" >/dev/null || { echo "bongos: $tool is not installed; the scenario needs it" >&2; exit 1; }
done

W=$(mktemp -d "$RUN/s106.XXXXXX")

fail() {
  echo "bongos: $*" >&2
  local log
  for log in $(find "$W" -name 'engine-host-*.log' 2>/dev/null | tail -n 4); do
    echo "bongos: --- $log (tail)" >&2
    tail -n 30 "$log" >&2 || true
  done
  [ -f "${FAKE_GH_LOG:-}" ] && { echo "bongos: --- gh calls (tail)" >&2; tail -n 30 "$FAKE_GH_LOG" >&2; }
  exit 1
}

# Checks that found the product wrong, reported together at the end.
FINDINGS=()
finding() {
  echo "bongos: FINDING: $*" >&2
  FINDINGS+=("$*")
}

HOME_ONE=$HOME
HOME_JOB="$W/home-job"
HOME_PASS="$W/home-pass"
mkdir -p "$HOME_JOB" "$HOME_PASS"

CONFIG_DIR="$HOME_ONE/$BONGOS_CONFIG_PATH"
SETTINGS_FILE="$CONFIG_DIR/settings.json"
LOGS_DIR="$HOME_ONE/${BONGOS_LOG_PATH%/*}"
DATA_DIR="${LOGS_DIR%/logs}"
STATE_DIR="$HOME_ONE/.local/state/bongos"
SEED="$W/seed"
BARE="$W/remote/cache-demo.git"
CODE_BARE="$W/remote/demo.git"
CODE="$W/code/demo"
CODE_SLUG=bongos-smoke/demo
CODE_URL="https://github.com/$CODE_SLUG.git"
NOTE="$HOME_ONE/note-106.txt"
GIT_ID=(-c user.name=bongos -c user.email=bongos@example.invalid)
HEADLESS="$(dirname "$BONGOS_BIN")/bongos-headless"
REAL_CLI=${BONGOS_CLI:-$(dirname "$BONGOS_BIN")/cli}
LABEL=bongos-smoke
SLUG=bongos/cache-demo
PROFILE=runner
DEMO_TOKEN_VALUE="demo-token-$(cat /proc/sys/kernel/random/uuid)"
PROJECT_TOKEN_VALUE="project-token-$(cat /proc/sys/kernel/random/uuid)"
JOB_TOKEN_VALUE="job-token-$(cat /proc/sys/kernel/random/uuid)"
# The keyed caches of the profile in plan order (the index n of `key-<n>`), and the paths the
# generated files give each (`{home}` written `~`; a relative path is under the warm repository's
# clone, where the warm build runs).
CACHES=(deps extras)
# shellcheck disable=SC2088 # `~` is the action's own spelling of the home, never expanded here
declare -A CACHE_PATHS=([deps]='~/.demo-deps' [extras]='~/.demo-extras'
  [out]='~/.local/state/bongos/repositories/demo/target')

# --- Input (as scenario 96) ------------------------------------------------------------------

choose() {
  act type_text "$1"
  act keys Return
}

focus_center() {
  local WINDOW X Y WIDTH HEIGHT SCREEN
  eval "$(xdo getwindowgeometry --shell "$WIN")"
  xdo mousemove --window "$WIN" $((WIDTH * 3 / 4)) $((HEIGHT / 3)) click 1
  wait_for_settled
}

click_confirm() {
  local WINDOW X Y WIDTH HEIGHT SCREEN
  eval "$(xdo getwindowgeometry --shell "$WIN")"
  xdo mousemove --window "$WIN" $((WIDTH / 2)) 106 click 1
  wait_for_settled
}

launch_drawn() {
  launch "$@"
  wait_for_window
  poll 60 "a rendered frame" ui_rendered
  wait_for_settled
}

# --- The remote ------------------------------------------------------------------------------

new_id() { cat /proc/sys/kernel/random/uuid; }
iso_now() { date -u +%Y-%m-%dT%H:%M:%SZ; }
main_names() { git -C "$BARE" show main:definitions/project.toml 2>/dev/null | grep -qE "$1"; }
has_state() { [ -n "$(git -C "$BARE" for-each-ref --format='%(refname)' 'refs/bongos/state/' 2>/dev/null)" ]; }

# --- The project ---------------------------------------------------------------------------------

# The profile text; $1 is the `[[cache]]` tables (the valid ones when empty).
profile_text() {
  cat <<TOML
schema = 1
name = "$PROFILE"

[runner]
labels = ["$LABEL"]

[runner.settings.lanes]
reevaluate_interval = 2
on_interruption = "ask"

[runner.settings.lanes.host]
idle_exit_seconds = 600

[runner.settings.workflows.programs]
unsandboxed = "allow"

[runner.settings.project_authority]
enabled = true
fresh_seconds = 5
refresh_interval_seconds = 5
max_writes_per_minute = 600

${1:-$(cache_tables)}

[warm]
run = "sh build.sh"
repository = "demo"
every_hours = 24
minutes = 20
TOML
}

# The `[[cache]]` tables: deps and extras as valid; `$1` replaces the body of deps.
cache_tables() {
  local deps=${1:-'paths = ["{home}/.demo-deps"]
key_files_in = ["locks"]
writer = "warm"
keep = 3'}
  cat <<TOML
[[cache]]
name = "deps"
$deps

[[cache]]
name = "extras"
paths = ["{home}/.demo-extras"]
key_files_in = ["locks"]
writer = "warm"
budget = "last"
TOML
}

build_seed() {
  rm -rf "$SEED"
  mkdir -p "$SEED/definitions/lanes" "$SEED/definitions/github" "$SEED/definitions/profiles/$PROFILE" \
    "$SEED/definitions/workflows/demo-job"
  git init -q -b main "$SEED"
  printf '* text=auto\n' >"$SEED/.gitattributes"
  : >"$SEED/definitions/plan.md"
  PROJECT_ID=$(new_id)
  cat >"$SEED/definitions/project.toml" <<TOML
schema = 1
id = "$PROJECT_ID"
title = "Cache Demo"
repositories = ["demo"]

[rebalance]
on_landing = false

[code_repository.demo]
url = "$CODE_URL"
token = "DEMO_TOKEN"
TOML
  cat >"$SEED/definitions/task.toml" <<TOML
schema = 1
id = "$PROJECT_ID"
goal = "Cache Demo"
kind = "other"
created = $(iso_now)
TOML
  cat >"$SEED/definitions/lanes/lanes.toml" <<TOML
schema = 1
owner = "top"

[[kind]]
name = "build"
runner = "$LABEL"
areas = false
rules = ["work"]
unattended = false

[rules.work]
work_kind = "docs"
state = ["ready", "in-progress"]
workflow = "demo job"
TOML
  cat >"$SEED/definitions/github/github.toml" <<'TOML'
schema = 1
trigger_kind = "build"

[switches]
dispatch = true

[tokens]
project = "PROJECT_TOKEN"
actions = "job"

[timing]
idle_exit_seconds = 10

[cache]
keyed = true
quota_gb = 1
TOML
  profile_text >"$SEED/definitions/profiles/$PROFILE/profile.toml"
  cat >"$SEED/definitions/workflows/demo-job/workflow.toml" <<'TOML'
schema = 1
name = "demo job"
description = "A job no task of this project starts"
start = "work"

[nodes.work]
kind = "program"
purpose = "Pass"
script = "work.py"
language = "python"
permissions = { commands = [], network = [], mcp = [] }
output = { result = { type = "choice", values = ["ok"] } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
TOML
  cat >"$SEED/definitions/workflows/demo-job/work.py" <<'PY'
import json
import os

with open(os.environ["BONGOS_RESULT"], "w") as out:
    json.dump({"result": "ok"}, out)
PY
  git -C "$SEED" add -A
  git -C "$SEED" "${GIT_ID[@]}" commit -qm "the cache demo project"
  mkdir -p "$(dirname "$BARE")"
  git init -q --bare -b main "$BARE"
  git -C "$SEED" push -q "$BARE" main
}

# Replaces the profile on the project remote's main with `profile_text "$1"`.
EDIT_N=0
push_profile() {
  EDIT_N=$((EDIT_N + 1))
  local edit="$W/edit-$EDIT_N"
  git clone -q "$BARE" "$edit"
  profile_text "$1" >"$edit/definitions/profiles/$PROFILE/profile.toml"
  git -C "$edit" add -A
  git -C "$edit" "${GIT_ID[@]}" commit -qm "$2"
  git -C "$edit" push -q origin HEAD:refs/heads/main
}

# Commits <file> with <content> to the code repository and pushes it.
code_commit() {
  mkdir -p "$(dirname "$CODE/$1")"
  printf '%s\n' "$2" >"$CODE/$1"
  git -C "$CODE" add "$1"
  git -C "$CODE" "${GIT_ID[@]}" commit -qm "$3"
  git -C "$CODE" push -q "$CODE_BARE" main
}

write_settings() {
  mkdir -p "$(dirname "$1")"
  cat >"$1" <<JSON
{
  "base_keymap": "Emacs",
  "task_builder": { "enabled": false },
  "project_repository": { "enabled": true },
  "workflows": { "programs": { "unsandboxed": "allow" } },
  "work": {
    "repositories": [
      { "name": "demo", "path": "$CODE", "deployments": true, "branch_template": "{slug}" }
    ]
  },
  "project_authority": { "enabled": true, "fresh_seconds": 5, "refresh_interval_seconds": 5 },
  "lanes": { "reevaluate_interval": 2, "on_interruption": "ask", "host": { "idle_exit_seconds": 600 } }
}
JSON
}

# ---------------------------------------------------------------------------------------------
step "setup: a project with keyed caches, its profile installed, handed over to github by keys"
mkdir -p "$RUN/config-backup"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-106.json"
GITCONFIG_JOB="$W/gitconfig-job"
printf '[user]\n\tname = bongos\n\temail = bongos@example.invalid\n' >"$HOME_ONE/.gitconfig"
printf '[user]\n\tname = bongos\n\temail = bongos@example.invalid\n[url "%s"]\n\tinsteadOf = %s\n' \
  "$CODE_BARE" "$CODE_URL" >"$GITCONFIG_JOB"
cp "$GITCONFIG_JOB" "$HOME_JOB/.gitconfig"
cp "$GITCONFIG_JOB" "$HOME_PASS/.gitconfig"
mkdir -p "$(dirname "$CODE_BARE")"
git init -q --bare -b main "$CODE_BARE"
git init -q -b main "$CODE"
printf '# demo\n' >"$CODE/README.md"
mkdir -p "$CODE/locks"
printf 'lock v1\n' >"$CODE/locks/deps.lock"
# The warm build: what each cache keeps, from the key file, and an output in the working directory.
cat >"$CODE/build.sh" <<'SH'
set -e
mkdir -p "$HOME/.demo-deps" "$HOME/.demo-extras" target
cp locks/deps.lock "$HOME/.demo-deps/deps.txt"
cp locks/deps.lock "$HOME/.demo-extras/extras.txt"
cp locks/deps.lock target/build.txt
echo "warm build: $(cat locks/deps.lock)"
SH
git -C "$CODE" add README.md locks/deps.lock build.sh
git -C "$CODE" "${GIT_ID[@]}" commit -qm "first commit"
git -C "$CODE" push -q "$CODE_BARE" main
build_seed
NO_BWRAP="$W/no-bwrap"
mkdir -p "$NO_BWRAP"
printf '#!/bin/sh\necho "bwrap is not available in this scenario" >&2\nexit 1\n' >"$NO_BWRAP/bwrap"
chmod +x "$NO_BWRAP/bwrap"
printf 'a note the editor holds focus in\n' >"$NOTE"
write_settings "$SETTINGS_FILE"
launch_drawn
focus_center
act keys ctrl+c w g a
choose "$BARE"
project_cloned() { compgen -G "$DATA_DIR/projects/*/repository/.git" >/dev/null; }
poll 90 "the project's clone under $DATA_DIR/projects" project_cloned
PROJ=$(dirname "$(dirname "$(compgen -G "$DATA_DIR/projects/*/repository/.git" | head -n 1)")")
# The runner profile, installed on this machine from the window, so `profile verify` has it active.
POINTER="$STATE_DIR/project-profiles/$PROJECT_ID/pointer.toml"
focus_center
act keys ctrl+c w p i
shot s106-profile-install-picker
act keys Return
wait_for_settled
shot s106-profile-install-view
act keys y
poll 60 "the profile pointer at $POINTER" test -f "$POINTER" ||
  fail "installing the runner profile wrote no pointer: $(ls -R "$STATE_DIR/project-profiles" 2>/dev/null | head -20)"
shot s106-profile-installed
quit_app
launch_drawn "$NOTE"
focus_center
keys ctrl+c w g shift+h
wait_for_settled
act keys Return
wait_for_settled
click_confirm
act type_text Confirm
keys Return
poll 120 "the remote's main to name the github authority" main_names '^system = "github"$' || fail "the hand over did not reach the remote: $(git -C "$BARE" show main:definitions/project.toml)"
poll 60 "shared state on the remote" has_state || fail "no refs/bongos/state on the remote after the hand over"
quit_app
cp "$RUN/config-backup/settings-106.json" "$SETTINGS_FILE"
say "smoke: the cache demo project ($PROJ) has the runner profile installed and is under github authority on $BARE"

# ---------------------------------------------------------------------------------------------
step "the fake gh with the actions cache, the cache action stand-in, and the verify job"
FAKE_GH_DIR="$W/fake-gh"
FAKE_GH_LOG="$W/fake-gh.log"
FAKE_RUNNER_DIR="$W/fake-runner"
STORE="$W/cache-store"
BIN="$W/bin"
mkdir -p "$FAKE_GH_DIR" "$FAKE_RUNNER_DIR" "$FAKE_GH_LOG.runs" "$STORE/archives" "$BIN"
: >"$FAKE_GH_LOG"
# The foreign entries: another tool's cache, an older dash-joined bongos key, and a key under the
# deps namespace that is not a bongos key. None of them is ever deleted or restored.
cat >"$STORE/caches.json" <<'JSON'
{"clock": 3, "entries": [
  {"id": 1, "key": "npm-Linux-foreign", "ref": "refs/heads/main", "version": "foreign", "size_in_bytes": 1000, "created_at": "t0000000001", "last_accessed_at": "t0000000001"},
  {"id": 2, "key": "bongos-runner-deps-Linux-0123", "ref": "refs/heads/main", "version": "foreign", "size_in_bytes": 1000, "created_at": "t0000000002", "last_accessed_at": "t0000000002"},
  {"id": 3, "key": "bongos.runner.deps.legacy", "ref": "refs/heads/main", "version": "foreign", "size_in_bytes": 1000, "created_at": "t0000000003", "last_accessed_at": "t0000000003"}
]}
JSON
printf '{"extra_bytes": 0}\n' >"$STORE/usage.json"
# Scenario 96's fake gh with the warm workflow's runs, the Actions cache API over the store, and
# the code repository's metadata, tree and contents from its bare repository. `gh` gets a fresh
# environment from bongos, so every path is written into the script.
cat >"$FAKE_GH_DIR/gh" <<'PY'
#!/usr/bin/env python3
import base64, datetime, hashlib, json, os, subprocess, sys, urllib.parse
args = sys.argv[1:]
LOG = "@FAKE_GH_LOG@"
STORE = "@STORE@"
CODE_BARE = "@CODE_BARE@"
CODE_SLUG = "@CODE_SLUG@"
with open(LOG, "a") as log:
    log.write(" ".join(args) + "\n")
runs = LOG + ".runs"
def flag(name):
    return args[args.index(name) + 1] if name in args else ""
def not_found():
    sys.stderr.write("gh: Not Found (HTTP 404)\n")
    sys.exit(1)
def stored_runs():
    return [json.load(open(os.path.join(runs, name))) for name in sorted(os.listdir(runs)) if name.endswith(".json")]
def caches():
    return json.load(open(os.path.join(STORE, "caches.json")))
def save_caches(data):
    tmp = os.path.join(STORE, "caches.json.tmp")
    json.dump(data, open(tmp, "w"))
    os.replace(tmp, os.path.join(STORE, "caches.json"))
def git(*argv):
    return subprocess.run(["git", "-C", CODE_BARE] + list(argv), capture_output=True, text=True)
def now():
    return datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
api = args[1] if args[:1] == ["api"] and len(args) > 1 else ""
if args[:2] == ["run", "list"]:
    workflow = flag("--workflow")
    listed = [run for run in stored_runs() if run.get("workflow") == workflow]
    print(json.dumps([{"databaseId": run["id"], "status": run["status"], "conclusion": run.get("conclusion"),
                       "attempt": 1, "url": run["url"], "createdAt": run["created_at"],
                       "displayTitle": run["name"]} for run in listed]))
elif args[:2] == ["run", "view"]:
    print(json.dumps({"jobs": []}))
elif args[:2] == ["run", "cancel"]:
    run_file = os.path.join(runs, args[2] + ".json")
    if os.path.exists(run_file):
        run = json.load(open(run_file))
        run.update(status="completed", conclusion="cancelled")
        json.dump(run, open(run_file, "w"))
elif args[:3] == ["api", "-X", "DELETE"] and "/actions/caches/" in args[3]:
    number = int(args[3].rsplit("/", 1)[-1])
    data = caches()
    kept = [entry for entry in data["entries"] if entry["id"] != number]
    if len(kept) == len(data["entries"]):
        not_found()
    data["entries"] = kept
    save_caches(data)
    archive = os.path.join(STORE, "archives", "%d.tar" % number)
    if os.path.exists(archive):
        os.remove(archive)
elif api and "/actions/caches?" in api:
    query = urllib.parse.parse_qs(api.split("?", 1)[1])
    prefix = query.get("key", [""])[0]
    per_page = int(query.get("per_page", ["30"])[0])
    page = int(query.get("page", ["1"])[0])
    listed = [entry for entry in caches()["entries"] if entry["key"].startswith(prefix)]
    listed.sort(key=lambda entry: (entry["last_accessed_at"], entry["id"]), reverse=True)
    chunk = listed[(page - 1) * per_page:page * per_page]
    print(json.dumps({"total_count": len(listed), "actions_caches": [
        {key: entry[key] for key in ("id", "ref", "key", "version", "last_accessed_at", "created_at", "size_in_bytes")}
        for entry in chunk]}))
elif api.endswith("/actions/cache/usage"):
    entries = caches()["entries"]
    extra = json.load(open(os.path.join(STORE, "usage.json"))).get("extra_bytes", 0)
    print(json.dumps({"full_name": api.split("/")[1] + "/" + api.split("/")[2],
                      "active_caches_size_in_bytes": sum(entry["size_in_bytes"] for entry in entries) + extra,
                      "active_caches_count": len(entries)}))
elif api == "repos/" + CODE_SLUG:
    print(json.dumps({"default_branch": "main", "private": True, "visibility": "private"}))
elif api.startswith("repos/" + CODE_SLUG + "/git/trees/"):
    ref = urllib.parse.unquote(api.split("/git/trees/", 1)[1].split("?", 1)[0])
    listed = git("ls-tree", "-r", "-t", ref)
    if listed.returncode != 0:
        not_found()
    tree = []
    for line in listed.stdout.splitlines():
        meta, path = line.split("\t", 1)
        _mode, kind, sha = meta.split(" ")
        tree.append({"path": path, "type": kind, "sha": sha})
    print(json.dumps({"sha": ref, "tree": tree, "truncated": False}))
elif api.startswith("repos/" + CODE_SLUG + "/contents/"):
    rest = api.split("/contents/", 1)[1]
    path = urllib.parse.unquote(rest.split("?", 1)[0])
    ref = urllib.parse.unquote(rest.split("ref=", 1)[1]) if "ref=" in rest else "main"
    sha = git("rev-parse", "--verify", "--quiet", ref + ":" + path)
    kind = git("cat-file", "-t", ref + ":" + path)
    if sha.returncode != 0 or kind.stdout.strip() != "blob":
        not_found()
    body = subprocess.run(["git", "-C", CODE_BARE, "cat-file", "blob", sha.stdout.strip()], capture_output=True).stdout
    print(json.dumps({"content": base64.b64encode(body).decode(), "sha": sha.stdout.strip()}))
elif api and "/actions/runs/" in api:
    run_file = os.path.join(runs, api.rsplit("/", 1)[-1] + ".json")
    if not os.path.exists(run_file):
        not_found()
    run = json.load(open(run_file))
    print(json.dumps({"id": run["id"], "status": run["status"], "conclusion": run.get("conclusion"),
                      "run_attempt": 1, "path": ".github/workflows/" + run.get("workflow", ""),
                      "html_url": run["url"], "created_at": run["created_at"], "display_title": run["name"]}))
elif args[:2] == ["workflow", "run"]:
    inputs = dict(value.split("=", 1) for flag_name, value in zip(args, args[1:]) if flag_name == "-f")
    if args[2] == "bongos-warm.yml":
        number = 8000 + len([name for name in os.listdir(runs) if name.startswith("8")])
        run = {"id": number, "workflow": "bongos-warm.yml", "status": "in_progress", "conclusion": None,
               "url": "https://example.invalid/runs/%d" % number, "created_at": now(),
               "name": "bongos warm %s %s" % (inputs["profile"], inputs.get("key", ""))}
        json.dump(run, open(os.path.join(runs, "%d.json" % number), "w"))
    else:
        sys.stderr.write("fake gh: no dispatch of " + args[2] + " is expected\n")
        sys.exit(1)
elif api and "/contents/" in api:
    path = urllib.parse.unquote(api.split("/contents/", 1)[1].split("?", 1)[0])
    name = path.rsplit("/", 1)[-1]
    body = "name: 'fake " + name + "'\non:\n  workflow_dispatch:\njobs:\n"
    if name == "bongos-warm.yml":
        body += "  warm-runner:\n    runs-on: x\n    steps:\n      - name: Build\n        id: bongos-warm-build\n        run: 'true'\n"
        body += "      - name: Prune\n        id: bongos-cache-prune\n        if: always()\n        run: 'true'\n"
    elif name == "bongos-fan.yml":
        body += "  branch:\n    runs-on: x\n    steps:\n      - name: Branch\n        id: bongos-branch\n        run: 'true'\n"
    else:
        body += "  lane:\n    runs-on: x\n    steps:\n      - name: Job\n        id: bongos-job\n        run: 'true'\n"
        body += "      - name: Finish\n        id: bongos-finish\n        if: always()\n        run: 'true'\n"
    text = "# Generated by bongos.\n# bongos-generated: sha256=" + hashlib.sha256(body.encode()).hexdigest() + "\n" + body
    print(json.dumps({"content": base64.b64encode(text.encode()).decode(), "sha": "0"}))
elif args[:2] == ["repo", "view"]:
    print(json.dumps({"defaultBranchRef": {"name": "main"}}))
else:
    sys.stderr.write("fake gh: not scripted: " + " ".join(args) + "\n")
    sys.exit(1)
PY
sed -i -e "s|@FAKE_GH_LOG@|$FAKE_GH_LOG|" -e "s|@STORE@|$STORE|" -e "s|@CODE_BARE@|$CODE_BARE|" \
  -e "s|@CODE_SLUG@|$CODE_SLUG|" "$FAKE_GH_DIR/gh"
chmod +x "$FAKE_GH_DIR/gh"
# The stand-in of actions/cache/restore and actions/cache/save over the same store:
#   cache-action restore|save --key K [--restore-keys LINES] --paths LINES --home H --workspace D
#     --output FILE --caller NAME
# A path is resolved as the action resolves it: `~` is the home, a relative path is under the
# workspace (the job's working directory). An entry is of one set of paths (its version); a restore
# takes the exact key, else the newest entry (later created_at, then larger id) of the first
# restore prefix that has one. A save of a key that exists, or of paths that do not exist, saves
# nothing. Entry times come from the store's counter.
cat >"$BIN/cache-action" <<'PY'
#!/usr/bin/env python3
import hashlib, json, os, shutil, sys, tarfile, tempfile
STORE = "@STORE@"
mode = sys.argv[1]
opts = dict(zip(sys.argv[2::2], sys.argv[3::2]))
home, workspace = opts["--home"], opts["--workspace"]
paths = [line for line in opts["--paths"].split("\n") if line.strip()]
key = opts["--key"]
version = hashlib.sha256("\n".join(paths).encode()).hexdigest()
def resolve(path):
    if path == "~" or path.startswith("~/"):
        return os.path.join(home, path[2:])
    return path if os.path.isabs(path) else os.path.join(workspace, path)
def load():
    return json.load(open(os.path.join(STORE, "caches.json")))
def dump(data):
    tmp = os.path.join(STORE, "caches.json.tmp")
    json.dump(data, open(tmp, "w"))
    os.replace(tmp, os.path.join(STORE, "caches.json"))
def tick(data):
    data["clock"] += 1
    return data["clock"], "t%010d" % data["clock"]
def record(line):
    with open(os.path.join(STORE, "actions.log"), "a") as log:
        log.write("%s %s %s\n" % (opts["--caller"], mode, line))
    print("cache %s: %s" % (mode, line))
data = load()
if mode == "restore":
    prefixes = [line for line in opts.get("--restore-keys", "").split("\n") if line.strip()]
    own = [entry for entry in data["entries"] if entry.get("version") == version]
    hit = next((entry for entry in own if entry["key"] == key), None)
    matched = hit
    if matched is None:
        for prefix in prefixes:
            found = [entry for entry in own if entry["key"].startswith(prefix)]
            if found:
                matched = max(found, key=lambda entry: (entry["created_at"], entry["id"]))
                break
    if matched is not None:
        unpack = tempfile.mkdtemp(dir=STORE)
        with tarfile.open(os.path.join(STORE, "archives", "%d.tar" % matched["id"])) as archive:
            archive.extractall(unpack)
        for index, path in enumerate(paths):
            source, target = os.path.join(unpack, "p%d" % index), resolve(path)
            if os.path.exists(source):
                shutil.rmtree(target, ignore_errors=True)
                os.makedirs(os.path.dirname(target), exist_ok=True)
                shutil.move(source, target)
        shutil.rmtree(unpack)
        _, matched["last_accessed_at"] = tick(data)
        dump(data)
    with open(opts["--output"], "a") as out:
        out.write("cache-hit=%s\n" % ("true" if hit is not None else "false"))
        out.write("cache-primary-key=%s\n" % key)
        out.write("cache-matched-key=%s\n" % (matched["key"] if matched is not None else ""))
    record("%s matched %s" % (key, matched["key"] if matched is not None else "nothing"))
elif mode == "save":
    if any(entry["key"] == key for entry in data["entries"]):
        record("%s exists; nothing saved" % key)
        sys.exit(0)
    present = [(index, resolve(path)) for index, path in enumerate(paths) if os.path.exists(resolve(path))]
    if not present:
        record("%s: no path exists (%s); nothing saved" % (key, ", ".join(resolve(path) for path in paths)))
        sys.exit(0)
    number, stamp = tick(data)
    archive_path = os.path.join(STORE, "archives", "%d.tar" % number)
    with tarfile.open(archive_path, "w") as archive:
        for index, path in present:
            archive.add(path, arcname="p%d" % index)
    data["entries"].append({"id": number, "key": key, "ref": "refs/heads/main", "version": version,
                            "size_in_bytes": os.path.getsize(archive_path), "created_at": stamp,
                            "last_accessed_at": stamp})
    dump(data)
    record("%s saved as entry %d" % (key, number))
PY
sed -i "s|@STORE@|$STORE|" "$BIN/cache-action"
# The value of output <name> in a step's output file (the `name=value` and `name<<delim` forms).
cat >"$BIN/output-of" <<'PY'
#!/usr/bin/env python3
import os, sys
path, name = sys.argv[1], sys.argv[2]
lines = open(path).read().split("\n") if os.path.exists(path) else []
values, index = {}, 0
while index < len(lines):
    line = lines[index]
    head, _, rest = line.partition("=")
    if "<<" in line and ("=" not in line or line.index("<<") < line.index("=")):
        field, delimiter = line.split("<<", 1)
        index += 1
        body = []
        while index < len(lines) and lines[index] != delimiter:
            body.append(lines[index])
            index += 1
        values[field] = "\n".join(body)
    elif "=" in line:
        values[head] = rest
    index += 1
print(values.get(name, ""))
PY
# The entries of the store: `entries <prefix>` lists "<id> <key>" lines of the keys under prefix.
cat >"$BIN/entries" <<'PY'
#!/usr/bin/env python3
import json, sys
data = json.load(open(sys.argv[1]))
for entry in sorted(data["entries"], key=lambda entry: entry["id"]):
    if entry["key"].startswith(sys.argv[2]):
        print(entry["id"], entry["key"])
PY
chmod +x "$BIN/cache-action" "$BIN/output-of" "$BIN/entries"
output_of() { python3 -I "$BIN/output-of" "$1" "$2"; }
entries_of() { python3 -I "$BIN/entries" "$STORE/caches.json" "$1"; }
# The entries of cache <name> whose key is a bongos key of the profile.
keyed_entries() { entries_of "bongos.$PROFILE.$1." | grep -E " bongos\.$PROFILE\.$1\.[0-9a-f]{32}$" || true; }
# The file <member> of entry <key>'s archive, path index <n>.
entry_file() {
  python3 -I - "$STORE" "$1" "$2" <<'PY'
import json, os, sys, tarfile
store, key, member = sys.argv[1:]
entry = next((entry for entry in json.load(open(os.path.join(store, "caches.json")))["entries"] if entry["key"] == key), None)
if entry is None:
    sys.exit(1)
with tarfile.open(os.path.join(store, "archives", "%d.tar" % entry["id"])) as archive:
    try:
        sys.stdout.write(archive.extractfile(member).read().decode())
    except KeyError:
        sys.exit(1)
PY
}
# The verify job's agent CLI and sandbox, as scenario 96 has them.
cat >"$FAKE_RUNNER_DIR/claude" <<'SH'
#!/bin/sh
case "$1" in
  --version) echo "2.1.400 (Claude Code)" ;;
  --help)
    for flag in --print --output-format --verbose --model --permission-mode --allowedTools \
      --max-turns --json-schema --append-system-prompt-file --session-id; do
      echo "  $flag <value>  a flag"
    done ;;
  *) exit 1 ;;
esac
SH
printf '#!/bin/sh\nexit 0\n' >"$FAKE_RUNNER_DIR/bwrap"
chmod +x "$FAKE_RUNNER_DIR/claude" "$FAKE_RUNNER_DIR/bwrap"
VERIFY_CHECKOUT="$W/checkout-verify"
git clone -q "$BARE" "$VERIFY_CHECKOUT"
VERIFY_OUT=$(env -u DISPLAY -u WAYLAND_DISPLAY -u XDG_RUNTIME_DIR HOME="$HOME_JOB" \
  PATH="$FAKE_RUNNER_DIR:$FAKE_GH_DIR:$PATH" BONGOS_ENGINE_ID=hosted-verify BONGOS_RUNNER_LABEL="$LABEL" \
  GITHUB_REPOSITORY="$SLUG" DEFAULT_BRANCH=main \
  DEMO_TOKEN="$DEMO_TOKEN_VALUE" PROJECT_TOKEN="$PROJECT_TOKEN_VALUE" \
  timeout 300 "$HEADLESS" github verify-job --project "$VERIFY_CHECKOUT" --nonce "smoke-106-$(new_id)" </dev/null 2>&1) ||
  fail "github verify-job failed: $VERIFY_OUT"
VERIFIED=$(git -C "$BARE" show refs/bongos/state/v1/hosted/verify:record.toml 2>/dev/null | python3 -I -c '
import sys, tomllib
record = tomllib.loads(tomllib.loads(sys.stdin.read())["body"])
print(record.get("passed", False), " ".join(sorted(record.get("hashes", {}))))
')
case "$VERIFIED" in
  True*bongos-warm.yml*) ;;
  *) fail "hosted/verify did not pass with the warm file: $VERIFIED ($VERIFY_OUT)" ;;
esac
say "smoke: github verify-job passed and hashed the warm file: $VERIFIED"

# --- The jobs ------------------------------------------------------------------------------------

DISPATCHER_ENGINE_ID=$(sed -n 's/^ *BONGOS_ENGINE_ID: *//p' \
  "$BONGOS_ROOT/crates/bongos_hosted_model/src/golden/host_is_project/bongos-dispatch.yml")
[ -n "$DISPATCHER_ENGINE_ID" ] || fail "the golden dispatcher workflow sets no BONGOS_ENGINE_ID"
# A process of a hosted job: no display, the fake gh first on PATH, no working bwrap, and only the
# variables given after the home.
hosted_env() {
  local home=$1
  shift
  env -u DISPLAY -u WAYLAND_DISPLAY -u XDG_RUNTIME_DIR -u GITHUB_OUTPUT -u GITHUB_TOKEN -u DEMO_TOKEN \
    -u PROJECT_TOKEN -u BONGOS_RUNNER_LABEL HOME="$home" PATH="$NO_BWRAP:$FAKE_GH_DIR:$PATH" \
    GITHUB_REPOSITORY="$SLUG" DEFAULT_BRANCH=main "$@"
}
DISPATCH_N=0
PASS_OUT="$W/pass.out"
# One dispatcher pass, as the dispatcher workflow runs it; its output is in $PASS_OUT.
dispatch_pass_raw() {
  DISPATCH_N=$((DISPATCH_N + 1))
  local checkout="$W/checkout-dispatch-$DISPATCH_N"
  git clone -q "$BARE" "$checkout"
  hosted_env "$HOME_PASS" BONGOS_ENGINE_ID="$DISPATCHER_ENGINE_ID" GITHUB_TOKEN="$JOB_TOKEN_VALUE" \
    DEMO_TOKEN="$DEMO_TOKEN_VALUE" PROJECT_TOKEN="$PROJECT_TOKEN_VALUE" \
    timeout 240 "$HEADLESS" github dispatch --project "$checkout" </dev/null >"$PASS_OUT" 2>&1
}
dispatch_pass() { dispatch_pass_raw || fail "github dispatch failed: $(tail -n 20 "$PASS_OUT")"; }
warm_dispatches() { grep -c '^workflow run bongos-warm.yml ' "$FAKE_GH_LOG" || true; }
# The newest run of the warm workflow: "<id> <name>".
newest_warm_run() {
  python3 -I - "$FAKE_GH_LOG.runs" <<'PY'
import json, os, sys
listed = [json.load(open(os.path.join(sys.argv[1], name))) for name in os.listdir(sys.argv[1])]
listed = [run for run in listed if run.get("workflow") == "bongos-warm.yml"]
if listed:
    run = max(listed, key=lambda run: run["id"])
    print(run["id"], run["name"])
PY
}
complete_run() {
  python3 -I - "$FAKE_GH_LOG.runs/$1.json" "$2" <<'PY'
import json, sys
run = json.load(open(sys.argv[1]))
run.update(status="completed", conclusion=sys.argv[2])
json.dump(run, open(sys.argv[1], "w"))
PY
}
# Runs one pass and expects <n> new warm runs; prints nothing, sets STARTED to the new run's id.
pass_starts() {
  local before after
  before=$(warm_dispatches)
  dispatch_pass
  after=$(warm_dispatches)
  [ "$((after - before))" = "$1" ] ||
    fail "$2: the pass started $((after - before)) warm runs, not $1: $(grep -i warm "$PASS_OUT" | tail -n 8)"
  STARTED=""
  if [ "$1" != 0 ]; then
    STARTED=$(newest_warm_run | cut -d' ' -f1)
  fi
}

# One job directory: a fresh home with git's URL mapping, a workspace, and the project's clone.
JOB_N=0
new_job() {
  JOB_N=$((JOB_N + 1))
  JOB_DIR="$W/job-$JOB_N"
  mkdir -p "$JOB_DIR/home" "$JOB_DIR/workspace" "$JOB_DIR/outputs"
  cp "$GITCONFIG_JOB" "$JOB_DIR/home/.gitconfig"
  git clone -q "$BARE" "$JOB_DIR/project"
}
# Runs a step of the current job in its workspace with the job's own variables, then those given.
job_step() {
  local role=$1 engine=$2 run=$3
  shift 3
  local ids=()
  if [ -n "$run" ]; then
    ids=(BONGOS_HOSTED_RUN_ID="$run" BONGOS_HOSTED_RUN_ATTEMPT=1 BONGOS_HOSTED_RUN_URL="https://example.invalid/runs/$run")
  fi
  (cd "$JOB_DIR/workspace" && hosted_env "$JOB_DIR/home" BONGOS_ENGINE_ID="$engine" \
    BONGOS_DATA_DIR="$JOB_DIR/home/data" BONGOS_HOSTED_ROLE="$role" "${ids[@]}" \
    GITHUB_WORKSPACE="$JOB_DIR/workspace" "$@" </dev/null)
}
# The restore step of keyed cache <n> (<name>) with the keys in output file <keys>: skipped on an
# empty key; then the miss line when the key is empty or nothing matched. Sets HIT_<n>.
restore_cache() {
  local n=$1 name=$2 keys=$3 caller=$4 key out="$JOB_DIR/outputs/restore-$1"
  key=$(output_of "$keys" "key-$n")
  if [ -n "$key" ]; then
    python3 -I "$BIN/cache-action" restore --key "$key" --restore-keys "$(output_of "$keys" "restore-$n")" \
      --paths "${CACHE_PATHS[$name]}" --home "$JOB_DIR/home" --workspace "$JOB_DIR/workspace" \
      --output "$out" --caller "$caller" >>"$JOB_DIR/log"
  fi
  if [ -z "$key" ] || { [ "$(output_of "$out" cache-hit)" != true ] && [ -z "$(output_of "$out" cache-matched-key)" ]; }; then
    echo "cache \`$name\`: cache miss, building cold" >>"$JOB_DIR/log"
  fi
}

WARM_ENGINE="hosted-warm-$PROFILE"
# Runs warm run <id> as the warm file's job does: the checkout word writes the keys, each keyed
# cache is restored, the build word runs when one missed its exact key, the budget word says which
# caches save, those save, and the prune word deletes the old entries. Fails on a step the warm
# file does not let fail. Leaves the job in JOB_DIR.
warm_run() {
  local id=$1 name n built=false keys
  new_job
  keys="$JOB_DIR/outputs/keys"
  job_step warm "$WARM_ENGINE" "$id" DEMO_TOKEN="$DEMO_TOKEN_VALUE" GITHUB_OUTPUT="$keys" \
    timeout 300 "$HEADLESS" github warm --project "$JOB_DIR/project" --profile "$PROFILE" --phase checkout \
    >>"$JOB_DIR/log" 2>&1 || fail "warm run $id: the checkout phase failed: $(tail -n 20 "$JOB_DIR/log")"
  n=0
  for name in "${CACHES[@]}"; do
    restore_cache "$n" "$name" "$keys" warm
    n=$((n + 1))
  done
  local missed=false
  for n in "${!CACHES[@]}"; do
    [ "$(output_of "$JOB_DIR/outputs/restore-$n" cache-hit)" = true ] || missed=true
  done
  if [ "$missed" = true ]; then
    job_step warm "$WARM_ENGINE" "$id" timeout 300 "$HEADLESS" github warm --project "$JOB_DIR/project" \
      --profile "$PROFILE" --phase build >>"$JOB_DIR/log" 2>&1 ||
      fail "warm run $id: the build phase failed: $(tail -n 20 "$JOB_DIR/log")"
    built=true
  fi
  if [ "$built" = true ]; then
    job_step warm "$WARM_ENGINE" "$id" GITHUB_TOKEN="$JOB_TOKEN_VALUE" GITHUB_OUTPUT="$JOB_DIR/outputs/budget" \
      timeout 300 "$HEADLESS" github cache-budget --project "$JOB_DIR/project" --profile "$PROFILE" \
      >>"$JOB_DIR/log" 2>&1 || echo "the cache-budget step failed (continue-on-error)" >>"$JOB_DIR/log"
    n=0
    for name in "${CACHES[@]}"; do
      if [ "$(output_of "$JOB_DIR/outputs/budget" "save-$n")" = true ] &&
        [ "$(output_of "$JOB_DIR/outputs/restore-$n" cache-hit)" != true ]; then
        python3 -I "$BIN/cache-action" save --key "$(output_of "$keys" "key-$n")" --paths "${CACHE_PATHS[$name]}" \
          --home "$JOB_DIR/home" --workspace "$JOB_DIR/workspace" --output /dev/null --caller warm >>"$JOB_DIR/log"
      fi
      n=$((n + 1))
    done
  fi
  job_step warm "$WARM_ENGINE" "$id" DEMO_TOKEN="$DEMO_TOKEN_VALUE" GITHUB_TOKEN="$JOB_TOKEN_VALUE" \
    timeout 300 "$HEADLESS" github cache-prune --project "$JOB_DIR/project" --profile "$PROFILE" \
    >>"$JOB_DIR/log" 2>&1 || fail "warm run $id: the prune step failed: $(tail -n 20 "$JOB_DIR/log")"
  WARM_KEYS=$keys
}
# Starts and runs the warm run the last pass dispatched, checks its key set is the one the pass
# named, and completes it.
run_started() {
  local name
  name=$(newest_warm_run | cut -d' ' -f2-)
  warm_run "$STARTED"
  [ "$name" = "bongos warm $PROFILE $(output_of "$WARM_KEYS" key-set)" ] ||
    fail "warm run $STARTED is named '$name' but its checkout computed the key set $(output_of "$WARM_KEYS" key-set)"
  complete_run "$STARTED" success
}

LANE_N=0
# The keyed cache steps of the lane file, run as a lane job: the cache-key word (allowed to fail),
# each keyed cache's restore and miss line. CACHE_KEY_CODE is the word's exit code. The lane file
# restores no cache under the warm repository's clone (the lane's own checkout would remove it), so
# such a cache keeps its index n but gets no step here.
lane_restore() {
  LANE_N=$((LANE_N + 1))
  new_job
  CACHE_KEY_CODE=0
  job_step lane hosted-build-1 "" BONGOS_RUNNER_LABEL="$LABEL" DEMO_TOKEN="$DEMO_TOKEN_VALUE" \
    PROJECT_TOKEN="$PROJECT_TOKEN_VALUE" GITHUB_OUTPUT="$JOB_DIR/outputs/keys" \
    timeout 300 "$HEADLESS" github cache-key --project "$JOB_DIR/project" --profile "$PROFILE" \
    >>"$JOB_DIR/log" 2>&1 || CACHE_KEY_CODE=$?
  local n=0 name
  for name in "${CACHES[@]}"; do
    case "${CACHE_PATHS[$name]}" in
      *'/.local/state/bongos/repositories/'*) ;;
      *) restore_cache "$n" "$name" "$JOB_DIR/outputs/keys" lane ;;
    esac
    n=$((n + 1))
  done
}

# ---------------------------------------------------------------------------------------------
step "1: the first warm saves; a README commit starts no warm run; a key-file commit starts one, which saves"
pass_starts 1 "the first pass"
grep -q "warm \`$PROFILE\`: started (first warm)" "$PASS_OUT" ||
  fail "the first pass did not say it started the warm run for the first warm: $(grep -i warm "$PASS_OUT" | tail -n 3)"
run_started
for name in "${CACHES[@]}"; do
  [ "$(keyed_entries "$name" | wc -l)" = 1 ] ||
    fail "the first warm run did not save $name: $(entries_of '') ($(tail -n 20 "$JOB_DIR/log"))"
done
FIRST_KEY=$(output_of "$WARM_KEYS" key-0)
[ "$(entry_file "$FIRST_KEY" p0/deps.txt)" = "lock v1" ] ||
  fail "the saved deps entry does not hold the build output of the {home} path: $(entry_file "$FIRST_KEY" p0/deps.txt || echo none)"
say "smoke: the first warm run saved $FIRST_KEY, holding the warm build's \$HOME/.demo-deps"
code_commit README.md "# demo, read me again" "a readme commit"
pass_starts 0 "a README commit"
say "smoke: the README commit started no warm run"
code_commit locks/deps.lock "lock v2" "a key-file commit"
pass_starts 1 "a key-file commit"
grep -q "warm \`$PROFILE\`: started (key changed)" "$PASS_OUT" ||
  fail "the key-file pass did not say it started the warm run because the key changed: $(grep -i warm "$PASS_OUT" | tail -n 3)"
run_started
[ "$(keyed_entries deps | wc -l)" = 2 ] || fail "the key-file warm run did not save deps: $(entries_of '')"
[ "$(output_of "$WARM_KEYS" key-0)" != "$FIRST_KEY" ] || fail "the key-file commit did not change the deps key"
grep -q "warm restore .* matched $FIRST_KEY" "$STORE/actions.log" ||
  fail "the second warm run did not restore the first entry by its prefix: $(tail -n 4 "$STORE/actions.log")"
say "smoke: the key-file commit started one warm run; it restored $FIRST_KEY by prefix and saved $(output_of "$WARM_KEYS" key-0)"

# ---------------------------------------------------------------------------------------------
step "2: three more key-file commits leave three entries of each cache; the foreign entries stay"
FOREIGN_BEFORE=$(entries_of '' | grep -vE " bongos\.$PROFILE\.[a-z]+\.[0-9a-f]{32}$")
for version in 3 4 5; do
  code_commit locks/deps.lock "lock v$version" "key files v$version"
  pass_starts 1 "key files v$version"
  run_started
done
LAST_KEY=$(output_of "$WARM_KEYS" key-0)
for name in "${CACHES[@]}"; do
  [ "$(keyed_entries "$name" | wc -l)" = 3 ] ||
    fail "after five warm runs $name holds $(keyed_entries "$name" | wc -l) entries, not 3: $(keyed_entries "$name") ($(grep prune "$JOB_DIR/log"))"
done
keyed_entries deps | grep -q " $LAST_KEY$" || fail "the newest deps key $LAST_KEY is not kept: $(keyed_entries deps)"
keyed_entries deps | grep -q " $FIRST_KEY$" && fail "the oldest deps key $FIRST_KEY was not pruned: $(keyed_entries deps)"
FOREIGN_AFTER=$(entries_of '' | grep -vE " bongos\.$PROFILE\.[a-z]+\.[0-9a-f]{32}$")
[ "$FOREIGN_AFTER" = "$FOREIGN_BEFORE" ] || fail "the foreign entries changed: before $FOREIGN_BEFORE, after $FOREIGN_AFTER"
say "smoke: five warm runs keep three entries of each cache ($(keyed_entries deps | cut -d' ' -f1 | tr '\n' ' ')); the foreign entries are untouched"

# ---------------------------------------------------------------------------------------------
step "3: a lane restores the newest entry and never saves; with no entry it builds cold and passes"
code_commit locks/deps.lock "lock v6" "key files v6, not warmed"
ENTRIES_BEFORE=$(entries_of '')
lane_restore
[ "$CACHE_KEY_CODE" = 0 ] || fail "the lane's github cache-key exited $CACHE_KEY_CODE: $(tail -n 20 "$JOB_DIR/log")"
LANE_KEY=$(output_of "$JOB_DIR/outputs/keys" key-0)
[ -n "$LANE_KEY" ] && [ "$LANE_KEY" != "$LAST_KEY" ] || fail "the lane's deps key is '$LANE_KEY' (newest saved $LAST_KEY)"
[ "$(output_of "$JOB_DIR/outputs/restore-0" cache-hit)" = false ] &&
  [ "$(output_of "$JOB_DIR/outputs/restore-0" cache-matched-key)" = "$LAST_KEY" ] ||
  fail "the lane did not restore the newest deps entry $LAST_KEY: $(cat "$JOB_DIR/outputs/restore-0")"
[ "$(cat "$JOB_DIR/home/.demo-deps/deps.txt")" = "lock v5" ] || fail "the lane's restored deps hold $(cat "$JOB_DIR/home/.demo-deps/deps.txt")"
[ "$(entries_of '')" = "$ENTRIES_BEFORE" ] || fail "the lane changed the entries"
grep -q '^lane save' "$STORE/actions.log" && fail "a lane saved a cache: $(grep '^lane save' "$STORE/actions.log")"
say "smoke: the lane's key $LANE_KEY missed; it restored the newest entry $LAST_KEY and saved nothing"
python3 -I - "$STORE/caches.json" "bongos.$PROFILE." <<'PY'
import json, sys
data = json.load(open(sys.argv[1]))
data["entries"] = [entry for entry in data["entries"] if not entry["key"].startswith(sys.argv[2])]
json.dump(data, open(sys.argv[1], "w"))
PY
lane_restore
[ "$CACHE_KEY_CODE" = 0 ] || fail "the lane's github cache-key exited $CACHE_KEY_CODE with no entry: $(tail -n 20 "$JOB_DIR/log")"
for name in "${CACHES[@]}"; do
  grep -qF "cache \`$name\`: cache miss, building cold" "$JOB_DIR/log" ||
    fail "the lane with no entry did not log a cold build of $name: $(tail -n 10 "$JOB_DIR/log")"
done
say "smoke: with the entries gone the lane logged a cold build of both caches and passed"

# ---------------------------------------------------------------------------------------------
step "4: refused: a misspelled key folder, a cache without writer, a {home}/.ssh cache, a cache on the env files"
deps_body() {
  printf 'paths = ["%s"]\nkey_files_in = ["%s"]\n' "$1" "$2"
  [ "$3" = writer ] && printf 'writer = "warm"\n'
  printf 'keep = 3\n'
}
push_profile "$(cache_tables "$(deps_body '{home}/.demo-deps' lokcs writer)")" "a misspelled key folder"
lane_restore
[ "$CACHE_KEY_CODE" = 0 ] || fail "github cache-key exited $CACHE_KEY_CODE for a misspelled key folder: $(tail -n 20 "$JOB_DIR/log")"
[ -z "$(output_of "$JOB_DIR/outputs/keys" key-0)" ] || fail "a misspelled key folder gave the key $(output_of "$JOB_DIR/outputs/keys" key-0)"
grep -qF 'key file `lokcs` is missing from the warm repository' "$JOB_DIR/log" ||
  fail "cache-key did not name the misspelled key folder: $(tail -n 10 "$JOB_DIR/log")"
grep -qF 'cache `deps`: cache miss, building cold' "$JOB_DIR/log" || fail "the lane did not build cold with no deps key"
pass_starts 0 "a misspelled key folder"
say "smoke: a misspelled key folder: an empty key ($(grep -F lokcs "$JOB_DIR/log" | head -n 1)), a cold build and no warm run"
refused_case() {
  local what=$1 body=$2 expect=$3 before after
  push_profile "$(cache_tables "$body")" "$what"
  lane_restore
  # The word names the engine host's log, where the runner engine says why it would not start.
  local host_log
  host_log=$(find "$JOB_DIR/home" -name 'engine-host-*.log' | head -n 1)
  if [ "$CACHE_KEY_CODE" = 0 ] || [ -z "$host_log" ] || ! grep -qF -- "$expect" "$host_log"; then
    fail "the lane's runner engine did not refuse $what (exit $CACHE_KEY_CODE): $(tail -n 10 "$JOB_DIR/log") $(tail -n 5 "$host_log" 2>/dev/null)"
  fi
  grep -qF 'cache `deps`: cache miss, building cold' "$JOB_DIR/log" || fail "the refused lane did not build cold"
  # The dispatcher's pass: it must not start a warm run for the refused profile. A failing pass is
  # the product's behavior here: with the refused profile on main the pass exits 1 (it says
  # "hosted lanes need GitHub authority") and starts nothing; only the no-start is checked.
  before=$(warm_dispatches)
  PASS_CODE=0
  dispatch_pass_raw || PASS_CODE=$?
  after=$(warm_dispatches)
  if [ "$after" != "$before" ]; then
    finding "the dispatcher started a warm run for a profile the lane refuses ($what): $(grep -i warm "$PASS_OUT" | tail -n 2)"
    complete_run "$(newest_warm_run | cut -d' ' -f1)" cancelled
  fi
  say "smoke: $what: the lane's runner engine refused it ($(grep -F -- "$expect" "$host_log" | head -n 1)); the dispatcher started no warm run (exit $PASS_CODE: $(tail -n 1 "$PASS_OUT"))"
}
refused_case "a keyed cache with no writer" "$(deps_body '{home}/.demo-deps' locks none)" \
  'has key_files_in but no writer'
refused_case "a {home}/.ssh cache" "$(deps_body '{home}/.ssh' locks writer)" 'reaches the secrets path'
refused_case "a cache on the profile env files directory" "$(deps_body '{home}/.config/bongos/env' locks writer)" \
  'reaches the secrets path'
push_profile "" "the valid profile again"

# ---------------------------------------------------------------------------------------------
step "5: at a short quota the last cache is skipped while the first cache saves"
printf '{"extra_bytes": %d}\n' $((1000 * 1024 * 1024)) >"$STORE/usage.json"
# A new key set, so no warm run of stage 4 holds this one back.
code_commit locks/deps.lock "lock v7" "key files v7"
pass_starts 1 "key files v7 at a short quota"
run_started
QUOTA_KEYS=$WARM_KEYS
[ "$(output_of "$JOB_DIR/outputs/budget" save-0)" = true ] && [ "$(output_of "$JOB_DIR/outputs/budget" save-1)" = false ] ||
  fail "the budget at a short quota is not save-0 true, save-1 false: $(cat "$JOB_DIR/outputs/budget" 2>/dev/null) ($(grep budget "$JOB_DIR/log"))"
keyed_entries deps | grep -q " $(output_of "$QUOTA_KEYS" key-0)$" || fail "the first cache did not save at a short quota: $(entries_of '')"
[ -z "$(keyed_entries extras)" ] || fail "the last cache saved at a short quota: $(keyed_entries extras)"
printf '{"extra_bytes": 0}\n' >"$STORE/usage.json"
say "smoke: at a short quota deps saved $(output_of "$QUOTA_KEYS" key-0) and extras (budget last) saved nothing"

# ---------------------------------------------------------------------------------------------
step "6: bongos profile verify prints the key of both caches"
VERIFY_OUT_FILE="$W/profile-verify.out"
VERIFY_ERR_FILE="$W/profile-verify.err"
SAVED_PATH=$PATH
export PATH="$NO_BWRAP:$FAKE_GH_DIR:$PATH" GITHUB_REPOSITORY="$SLUG" DEMO_TOKEN="$DEMO_TOKEN_VALUE" \
  GITHUB_TOKEN="$JOB_TOKEN_VALUE"
VERIFY_CODE=0
env -u DISPLAY -u WAYLAND_DISPLAY "$REAL_CLI" profile verify --project "$PROJ" >"$VERIFY_OUT_FILE" 2>"$VERIFY_ERR_FILE" ||
  VERIFY_CODE=$?
export PATH=$SAVED_PATH
unset GITHUB_REPOSITORY DEMO_TOKEN GITHUB_TOKEN
for n in 0 1; do
  key=$(output_of "$QUOTA_KEYS" "key-$n")
  grep -qF "$key" "$VERIFY_OUT_FILE" ||
    finding "bongos profile verify (exit $VERIFY_CODE) does not print the key $key of ${CACHES[$n]}: $(grep -i cache "$VERIFY_OUT_FILE" | head -n 4) $(head -c 400 "$VERIFY_ERR_FILE")"
done
say "smoke: profile verify: $(grep -E 'cache' "$VERIFY_OUT_FILE" | head -n 2 | tr '\n' ' ')"

# ---------------------------------------------------------------------------------------------
step "7: a cache of a relative path saves what the warm build wrote there"
push_profile "$(cache_tables)
[[cache]]
name = \"out\"
paths = [\"target\"]
key_files_in = [\"locks\"]
writer = \"warm\"" "a cache of the relative path target"
CACHES=(deps extras out)
# The pass reads the keys again only when the warm repository's tip moved or the timer is due.
code_commit locks/deps.lock "lock v8" "key files v8"
pass_starts 1 "a new cache of a relative path"
run_started
OUT_KEY=$(output_of "$WARM_KEYS" key-2)
[ -n "$OUT_KEY" ] || fail "the warm checkout wrote no key for the cache out: $(tail -n 10 "$JOB_DIR/log")"
if [ "$(entry_file "$OUT_KEY" p0/build.txt 2>/dev/null)" != "lock v8" ]; then
  finding "the cache out (path target) did not save the warm build's output: the build runs in the warm clone ($(find "$JOB_DIR/home" -path '*/repositories/demo/target' | head -n 1)) while the save step resolves target in the workspace: $(grep -F "$OUT_KEY" "$STORE/actions.log" | tail -n 1)"
else
  say "smoke: the cache out saved target/build.txt of the warm build"
fi
# A lane restores the caches outside the clone and nothing into the clone, which its own checkout
# prepares; the cache out is warmed by the warm job only.
lane_restore
[ "$CACHE_KEY_CODE" = 0 ] || fail "the lane's github cache-key exited $CACHE_KEY_CODE with the cache out: $(tail -n 20 "$JOB_DIR/log")"
[ "$(output_of "$JOB_DIR/outputs/keys" key-2)" = "$OUT_KEY" ] ||
  fail "the lane's key of the cache out is not the warm job's $OUT_KEY: $(cat "$JOB_DIR/outputs/keys")"
[ "$(cat "$JOB_DIR/home/.demo-deps/deps.txt" 2>/dev/null)" = "lock v8" ] ||
  fail "the lane with the cache out did not restore deps: $(cat "$JOB_DIR/outputs/restore-0" 2>/dev/null)"
[ ! -e "$JOB_DIR/outputs/restore-2" ] && [ ! -e "$JOB_DIR/home/.local/state/bongos/repositories/demo/target" ] ||
  fail "the lane restored the cache out into the clone"
say "smoke: a lane restored deps and left the cache out (in the warm clone) to the warm job"

if [ "${#FINDINGS[@]}" != 0 ]; then
  fail "$(printf '%s\n' "${#FINDINGS[@]} check(s) found the product wrong:" "${FINDINGS[@]}")"
fi
say "smoke: profile cache keys and the warm writer passed every stage"
