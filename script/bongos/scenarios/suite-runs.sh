# Scenario suite-runs: a suite run in slices, its flakes, and the caches of a warm run. Sourced by
# script/bongos/smoke after the base flow (the app is quit, final.png exists), inside the bwrap
# sandbox, with set -euo pipefail, RUN, HOME, DISPLAY, the proxy and the helpers of lib.sh. Debug
# builds only. Modelled on scenarios 101 and 108 (the local project runs a queue pull starts) and on
# scenario 106 (the fake `gh` with the Actions cache API, the cache action stand-in and the warm
# and lane jobs it plays). The four settings it exercises, `workflows.fan_beside`,
# `task_checks.flaky_slices`, `task_checks.flaky_project_close` and `github_lanes.cache_limits`, are
# named nowhere: they are on by default. Every forge is a fake: the scenario controls what its check
# runners fail and when, and plays the Actions cache itself. No clock is faked: only the `created`
# fields of the task and project files it writes (`iso_now`, the real `date`) and the run times
# the fake `gh` stamps use the real time; nothing asserts on a date.
#
# Part one, hosted: a project, Suite Cache, whose warm run saves caches under a write root (see
# the section's own header). It runs first; its project leaves the window before part two.
# Part two, local: a project, Seedbed, with one code repository, no task, a flaky registry that
# names the fix queue `fixes`, the check sets `slices` (one check `suite`, a fake test runner whose
# items are test keys, with `close_repeats = 2`) and `side` (one check `lint`), a trigger `sweeps`
# that starts the workflow "slice sweep" for each item and a trigger `fix-flaky` that consumes each
# `fixes` item with a fake workflow that holds while a hold file exists. "slice sweep" lists three
# test keys; a spread `fan_out` with `beside = ["side"]` runs the checks node `slice` once per key
# and the checks node `side` once beside them, and a join reads all four verdicts. The test
# `beta::two` fails the first time it ever runs and passes after.
#   4. beside: the three slices and the side node run together; the join's verdicts name the
#      three slices and the side node.
#   5. slice flake: the slice of `beta::two` fails once, its reruns pass, and the slice is green
#      with one flaky entry on master and one item in `fixes`; the other slices ran once.
#   6. project close: the fix runs, the item is done, and after project runs that pass `beta::two`
#      in its slice the item closes and the entry leaves master. `close_repeats = 2` needs two
#      counting runs after the item's watch began; the scenario runs three sweeps (2 to 4), so that
#      one that began before the watch, and does not count, cannot leave it short.
# The scenario leaves the app quit and restores settings.json.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario suite-runs skipped under BONGOS_STOCK=1: the stock run has no checks"
  return 0
fi

for tool in git python3 timeout find; do
  command -v "$tool" >/dev/null || { echo "bongos: $tool is not installed; the scenario needs it" >&2; exit 1; }
done

fail() {
  echo "bongos: $*" >&2
  local log
  for log in $(find "$RUN"/s-suite-runs -name 'engine-host-*.log' 2>/dev/null | tail -n 4); do
    echo "bongos: --- $log (tail)" >&2
    tail -n 30 "$log" >&2 || true
  done
  [ -f "${FAKE_GH_LOG:-}" ] && { echo "bongos: --- gh calls (tail)" >&2; tail -n 30 "$FAKE_GH_LOG" >&2; }
  exit 1
}

W="$RUN/s-suite-runs"
mkdir -p "$W"
HOME_ONE=$HOME
CONFIG_DIR="$HOME_ONE/$BONGOS_CONFIG_PATH"
SETTINGS_FILE="$CONFIG_DIR/settings.json"
LOGS_DIR="$HOME_ONE/${BONGOS_LOG_PATH%/*}"
DATA_DIR="${LOGS_DIR%/logs}"
PROJECTS="$DATA_DIR/projects"
GIT_ID=(-c user.name=bongos -c user.email=bongos@example.invalid)
HEADLESS="$(dirname "$BONGOS_BIN")/bongos-headless"
BONGOS_CLI=${BONGOS_CLI:-$(dirname "$BONGOS_BIN")/cli}
NOTE="$HOME_ONE/note-suite-runs.txt"

# --- Input -------------------------------------------------------------------------------------

choose() {
  act type_text "$1"
  act keys Return
}

focus_center() {
  local WINDOW X Y WIDTH HEIGHT SCREEN
  eval "$(xdo getwindowgeometry --shell "$WIN")"
  xdo mousemove --window "$WIN" $((WIDTH / 4)) $((HEIGHT / 3)) click 1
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

# --- Shared helpers ------------------------------------------------------------------------------

new_id() { cat /proc/sys/kernel/random/uuid; }
iso_now() { date -u +%Y-%m-%dT%H:%M:%SZ; }
pyrepr() { python3 -I -c 'import sys; print(repr(sys.argv[1]))' "$1"; }

# The signature of test <key> of check <check>, as the registry and the fix queue name it.
signature() {
  python3 -I -c 'import hashlib, sys; print("flaky-" + hashlib.sha256(sys.argv[1].encode() + b"\0" + sys.argv[2].encode()).hexdigest()[:16])' "$1" "$2"
}

# set_list <dir> <name> [line...]: writes the control file <dir>/<name> (aside, then renamed).
set_list() {
  local dir=$1 name=$2
  shift 2
  printf '%s\n' "$@" >"$dir/.$name"
  mv -f "$dir/.$name" "$dir/$name"
}

project_dirs() { { find "$PROJECTS" -mindepth 1 -maxdepth 1 -type d 2>/dev/null || true; } | sort; }

mkdir -p "$RUN/config-backup"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-suite-runs.json"
printf '[user]\n\tname = bongos\n\temail = bongos@example.invalid\n' >"$HOME_ONE/.gitconfig"
mkdir -p "$W/no-bwrap"
printf '#!/bin/sh\necho "bwrap is not available in this scenario" >&2\nexit 1\n' >"$W/no-bwrap/bwrap"
chmod +x "$W/no-bwrap/bwrap"
printf 'a note the editor holds focus in\n' >"$NOTE"

# =================================================================================================
# Part one: the caches of a warm run, with fake forge and cache action (modelled on scenario 106)
#
# A project, Suite Cache, with one hosted lane kind `build` (runner label bongos-smoke), hosted
# settings with `[cache] keyed = true`, `quota_gb = 1` and `write_roots = [<a temporary folder>]`,
# one declared code repository `demo` whose GitHub URL git maps to a local bare repository, and the
# runner profile `runner` with two keyed caches over the key folder `locks`, both under the write
# root and both written by the warm job: `deps` (`key_toolchain = ["cat toolchain.txt"]`) and `big`
# (`max_bytes = 100`, and its warm build writes 400 bytes). The fake `gh` is scenario 106's, with
# the Actions cache API kept in a JSON store; a shell stand-in plays `actions/cache/restore` and
# `actions/cache/save`; the warm and lane jobs run their steps in the order of the generated files
# with the cache limits on (cache-place before each restore, cache-fit before the budget).
#   1. warm: the first warm run saves `deps` (its folder holds the warm build's output and the
#      cache marker) under the write root and skips `big` with the message `over max_bytes`.
#   2. restore: a lane job that finds the write root empty restores `deps` by the saved key.
#   3. toolchain: after the toolchain file changes, a lane's key differs and its restore misses.
# =================================================================================================

WB="$W/cache"
mkdir -p "$WB"
SEED="$WB/seed"
BARE="$WB/remote/suite-cache.git"
CODE_BARE="$WB/remote/demo.git"
CODE="$WB/code/demo"
CODE_SLUG=bongos-smoke/demo
CODE_URL="https://github.com/$CODE_SLUG.git"
WROOT="$WB/write-root"
LABEL=bongos-smoke
SLUG=bongos/suite-cache
PROFILE=runner
CACHES=(deps big)
declare -A CACHE_PATHS=([deps]="$WROOT/deps" [big]="$WROOT/big")
DEMO_TOKEN_VALUE="demo-token-$(new_id)"
PROJECT_TOKEN_VALUE="project-token-$(new_id)"
JOB_TOKEN_VALUE="job-token-$(new_id)"
HOME_JOB="$WB/home-job"
HOME_PASS="$WB/home-pass"
mkdir -p "$HOME_JOB" "$HOME_PASS" "$WROOT"

main_names() { git -C "$BARE" show main:definitions/project.toml 2>/dev/null | grep -qE "$1"; }
has_state() { [ -n "$(git -C "$BARE" for-each-ref --format='%(refname)' 'refs/bongos/state/' 2>/dev/null)" ]; }

# The profile text: two keyed caches under the write root.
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

[[cache]]
name = "deps"
paths = ["${CACHE_PATHS[deps]}"]
key_files_in = ["locks"]
writer = "warm"
key_toolchain = ["cat toolchain.txt"]

[[cache]]
name = "big"
paths = ["${CACHE_PATHS[big]}"]
key_files_in = ["locks"]
writer = "warm"
max_bytes = 100

[warm]
run = "sh build.sh"
repository = "demo"
every_hours = 24
minutes = 20
TOML
}

build_seed_b() {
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
title = "Suite Cache"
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
goal = "Suite Cache"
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
  cat >"$SEED/definitions/github/github.toml" <<TOML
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
write_roots = ["$WROOT"]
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
  git -C "$SEED" "${GIT_ID[@]}" commit -qm "the suite cache project"
  mkdir -p "$(dirname "$BARE")"
  git init -q --bare -b main "$BARE"
  git -C "$SEED" push -q "$BARE" main
}

write_settings_b() {
  cat >"$SETTINGS_FILE" <<JSON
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

# Commits <file> with <content> to the code repository and pushes it.
code_commit() {
  mkdir -p "$(dirname "$CODE/$1")"
  printf '%s\n' "$2" >"$CODE/$1"
  git -C "$CODE" add "$1"
  git -C "$CODE" "${GIT_ID[@]}" commit -qm "$3"
  git -C "$CODE" push -q "$CODE_BARE" main
}

# ---------------------------------------------------------------------------------------------
step "caches setup: a project with keyed caches under a write root, handed over to github by keys"
GITCONFIG_JOB="$WB/gitconfig-job"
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
printf 'tool v1\n' >"$CODE/toolchain.txt"
# The warm build: what `deps` keeps, from the key file, and a blob four times the cap of `big`.
cat >"$CODE/build.sh" <<SH
set -e
mkdir -p "$WROOT/deps" "$WROOT/big"
cp locks/deps.lock "$WROOT/deps/deps.txt"
head -c 400 /dev/zero >"$WROOT/big/blob.bin"
echo "warm build: \$(cat locks/deps.lock)"
SH
git -C "$CODE" add README.md locks/deps.lock toolchain.txt build.sh
git -C "$CODE" "${GIT_ID[@]}" commit -qm "first commit"
git -C "$CODE" push -q "$CODE_BARE" main
build_seed_b
NO_BWRAP="$W/no-bwrap"
write_settings_b
PROJECTS_BEFORE=$(project_dirs)
launch_drawn
focus_center
act keys ctrl+c w g a
choose "$BARE"
project_b_added() { [ -n "$(comm -13 <(printf '%s\n' "$PROJECTS_BEFORE") <(project_dirs))" ]; }
poll 90 "the project's folder under $PROJECTS" project_b_added
PROJ_B=$(comm -13 <(printf '%s\n' "$PROJECTS_BEFORE") <(project_dirs) | head -n1)
poll 90 "the clone in $PROJ_B" test -d "$PROJ_B/repository/.git"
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
cp "$RUN/config-backup/settings-suite-runs.json" "$SETTINGS_FILE"
say "smoke: the suite cache project ($PROJ_B) is under github authority on $BARE"

# ---------------------------------------------------------------------------------------------
step "the fake gh with the actions cache, the cache action stand-in, and the verify job"
FAKE_GH_DIR="$WB/fake-gh"
FAKE_GH_LOG="$WB/fake-gh.log"
FAKE_RUNNER_DIR="$WB/fake-runner"
STORE="$WB/cache-store"
BIN="$WB/bin"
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
VERIFY_CHECKOUT="$WB/checkout-verify"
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
PASS_OUT="$WB/pass.out"
# One dispatcher pass, as the dispatcher workflow runs it; its output is in $PASS_OUT.
dispatch_pass_raw() {
  DISPATCH_N=$((DISPATCH_N + 1))
  local checkout="$WB/checkout-dispatch-$DISPATCH_N"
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
  JOB_DIR="$WB/job-$JOB_N"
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

# The cache steps of a job, as the generated files run them with the cache limits on. place_cache
# <role> <engine> <run> <n>: `github cache-place` of cache <n>, which writes `placed=true` only when
# the folders were placed. restore_cache <n> <name> <keys file> <caller>: the restore step runs on a
# key and a placed folder; a miss, an empty key or an unplaced folder logs the cold build line.
place_cache() {
  local role=$1 engine=$2 run=$3 n=$4 ids=()
  : >"$JOB_DIR/outputs/place-$n"
  job_step "$role" "$engine" "$run" GITHUB_OUTPUT="$JOB_DIR/outputs/place-$n" \
    timeout 300 "$HEADLESS" github cache-place --project "$JOB_DIR/project" --profile "$PROFILE" --index "$n" \
    >>"$JOB_DIR/log" 2>&1 || true
}
restore_cache() {
  local n=$1 name=$2 keys=$3 caller=$4 key placed out="$JOB_DIR/outputs/restore-$1"
  key=$(output_of "$keys" "key-$n")
  placed=$(output_of "$JOB_DIR/outputs/place-$n" placed)
  if [ -n "$key" ] && [ "$placed" = true ]; then
    python3 -I "$BIN/cache-action" restore --key "$key" --restore-keys "$(output_of "$keys" "restore-$n")" \
      --paths "${CACHE_PATHS[$name]}" --home "$JOB_DIR/home" --workspace "$JOB_DIR/workspace" \
      --output "$out" --caller "$caller" >>"$JOB_DIR/log"
  fi
  if [ -z "$key" ] || [ "$placed" != true ] ||
    { [ "$(output_of "$out" cache-hit)" != true ] && [ -z "$(output_of "$out" cache-matched-key)" ]; }; then
    echo "cache \`$name\`: cache miss, building cold" >>"$JOB_DIR/log"
  fi
}

# The entries of cache <name> whose key is a bongos key of the profile: the key folders' hash, after
# the toolchain tag of a cache with `key_toolchain`.
keyed_entries() { entries_of "bongos.$PROFILE.$1." | grep -E " bongos\.$PROFILE\.$1\.(t[0-9a-f]+\.)?[0-9a-f]{32}\$" || true; }

WARM_ENGINE="hosted-warm-$PROFILE"
# Runs warm run <id> as the warm file's job does: the checkout word writes the keys, each cache is
# placed and restored, the build word runs when one missed its exact key, each missed cache is
# measured by the fit word, the budget word says which caches save, those that fit save, and the
# prune word deletes the old entries. Leaves the job in JOB_DIR.
warm_run() {
  local id=$1 name n built=false keys
  new_job
  keys="$JOB_DIR/outputs/keys"
  job_step warm "$WARM_ENGINE" "$id" DEMO_TOKEN="$DEMO_TOKEN_VALUE" GITHUB_OUTPUT="$keys" \
    timeout 300 "$HEADLESS" github warm --project "$JOB_DIR/project" --profile "$PROFILE" --phase checkout \
    >>"$JOB_DIR/log" 2>&1 || fail "warm run $id: the checkout phase failed: $(tail -n 20 "$JOB_DIR/log")"
  n=0
  for name in "${CACHES[@]}"; do
    place_cache warm "$WARM_ENGINE" "$id" "$n"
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
    n=0
    for name in "${CACHES[@]}"; do
      if [ "$(output_of "$JOB_DIR/outputs/restore-$n" cache-hit)" != true ]; then
        job_step warm "$WARM_ENGINE" "$id" DEMO_TOKEN="$DEMO_TOKEN_VALUE" GITHUB_TOKEN="$JOB_TOKEN_VALUE" \
          GITHUB_OUTPUT="$JOB_DIR/outputs/fit-$n" timeout 300 "$HEADLESS" github cache-fit \
          --project "$JOB_DIR/project" --profile "$PROFILE" --index "$n" >>"$JOB_DIR/log" 2>&1 ||
          echo "the cache-fit step failed (continue-on-error)" >>"$JOB_DIR/log"
      fi
      n=$((n + 1))
    done
    job_step warm "$WARM_ENGINE" "$id" GITHUB_TOKEN="$JOB_TOKEN_VALUE" GITHUB_OUTPUT="$JOB_DIR/outputs/budget" \
      timeout 300 "$HEADLESS" github cache-budget --project "$JOB_DIR/project" --profile "$PROFILE" \
      >>"$JOB_DIR/log" 2>&1 || echo "the cache-budget step failed (continue-on-error)" >>"$JOB_DIR/log"
    n=0
    for name in "${CACHES[@]}"; do
      # An unset fit output, from a fit step that errored, counts as fit.
      if [ "$(output_of "$JOB_DIR/outputs/budget" "save-$n")" = true ] &&
        [ "$(output_of "$JOB_DIR/outputs/fit-$n" "fit-$n")" != false ] &&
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

# The cache steps of a lane job: the cache-key word (allowed to fail), then each cache placed and
# restored. A lane saves no keyed cache.
lane_restore() {
  new_job
  job_step lane hosted-build-1 "" BONGOS_RUNNER_LABEL="$LABEL" DEMO_TOKEN="$DEMO_TOKEN_VALUE" \
    PROJECT_TOKEN="$PROJECT_TOKEN_VALUE" GITHUB_OUTPUT="$JOB_DIR/outputs/keys" \
    timeout 300 "$HEADLESS" github cache-key --project "$JOB_DIR/project" --profile "$PROFILE" \
    >>"$JOB_DIR/log" 2>&1 || true
  local n=0 name
  for name in "${CACHES[@]}"; do
    place_cache lane hosted-build-1 "" "$n"
    restore_cache "$n" "$name" "$JOB_DIR/outputs/keys" lane
    n=$((n + 1))
  done
  LANE_KEYS="$JOB_DIR/outputs/keys"
}

# ---------------------------------------------------------------------------------------------
step "1 warm: the first warm run saves a cache under the write root and skips the one over its cap"
pass_starts 1 "the first pass"
grep -q "warm \`$PROFILE\`: started (first warm)" "$PASS_OUT" ||
  fail "the first pass did not say it started the warm run for the first warm: $(grep -i warm "$PASS_OUT" | tail -n 3)"
STARTED_RUN=$STARTED
warm_run "$STARTED_RUN"
complete_run "$STARTED_RUN" success
[ "$(keyed_entries deps | wc -l)" = 1 ] ||
  fail "the first warm run did not save deps: $(entries_of '') ($(tail -n 30 "$JOB_DIR/log"))"
DEPS_KEY=$(output_of "$WARM_KEYS" key-0)
[ -n "$DEPS_KEY" ] || fail "the warm run computed no key for deps: $(tail -n 20 "$JOB_DIR/log")"
[ "$(entry_file "$DEPS_KEY" p0/deps.txt)" = "lock v1" ] ||
  fail "the saved deps entry does not hold the build output under the write root: $(entry_file "$DEPS_KEY" p0/deps.txt || echo none)"
[ -e "$WROOT/deps/.bongos-cache" ] || fail "the cache folder under the write root has no marker: $(ls -a "$WROOT/deps")"
[ -z "$(keyed_entries big)" ] || fail "the over-cap cache was saved: $(entries_of '')"
grep -qF 'cache `big`: over max_bytes (100 bytes); not saved' "$JOB_DIR/log" ||
  fail "the fit word did not say big is over its cap: $(grep -i 'big\|fit' "$JOB_DIR/log" | tail -n 8)"
grep -qE "warm save .*bongos\.$PROFILE\.big" "$STORE/actions.log" && fail "a save of big was attempted: $(cat "$STORE/actions.log")"
say "smoke: the warm run saved $DEPS_KEY (holding the build output under $WROOT) and did not save big: over max_bytes (100 bytes)"

# ---------------------------------------------------------------------------------------------
step "2 restore: a lane job on an empty write root restores the saved cache"
rm -rf "$WROOT/deps" "$WROOT/big"
lane_restore
[ "$(output_of "$LANE_KEYS" key-0)" = "$DEPS_KEY" ] ||
  fail "the lane's key for deps is $(output_of "$LANE_KEYS" key-0), not the warm run's $DEPS_KEY: $(tail -n 10 "$JOB_DIR/log")"
grep -q "lane restore $DEPS_KEY matched $DEPS_KEY" "$STORE/actions.log" ||
  fail "the lane did not restore $DEPS_KEY: $(tail -n 4 "$STORE/actions.log")"
[ "$(cat "$WROOT/deps/deps.txt" 2>/dev/null)" = "lock v1" ] || fail "the restored folder lacks the saved file: $(ls -a "$WROOT/deps")"
! grep -qF 'cache `deps`: cache miss' "$JOB_DIR/log" || fail "the lane logged a miss for deps: $(tail -n 10 "$JOB_DIR/log")"
say "smoke: the lane restored $DEPS_KEY under $WROOT"

# ---------------------------------------------------------------------------------------------
step "3 toolchain: a change of the toolchain command's output gives another key and a miss"
code_commit toolchain.txt "tool v2" "a toolchain commit"
rm -rf "$WROOT/deps" "$WROOT/big"
lane_restore
NEW_KEY=$(output_of "$LANE_KEYS" key-0)
[ -n "$NEW_KEY" ] || fail "the lane computed no key after the toolchain change: $(tail -n 10 "$JOB_DIR/log")"
[ "$NEW_KEY" != "$DEPS_KEY" ] || fail "the toolchain change left the key $DEPS_KEY"
grep -q "lane restore $NEW_KEY matched nothing" "$STORE/actions.log" ||
  fail "the lane matched an entry under the other toolchain: $(tail -n 4 "$STORE/actions.log")"
grep -qF 'cache `deps`: cache miss, building cold' "$JOB_DIR/log" || fail "the lane did not log the cold build of deps: $(tail -n 10 "$JOB_DIR/log")"
[ ! -e "$WROOT/deps/deps.txt" ] || fail "the miss restored a file: $(ls -a "$WROOT/deps")"
say "smoke: after the toolchain change the key is $NEW_KEY, not $DEPS_KEY, and the restore missed"

# The cache project leaves this machine's window: part two works on a local project alone.
chmod -R u+w "$PROJ_B" 2>/dev/null || true
rm -rf "$PROJ_B"

# =================================================================================================
# Part two: slices, a side node, a slice's flake and its close, in local project runs
# =================================================================================================

SEED_A="$W/seed-seedbed"
BARE_A="$W/remote/seedbed.git"
CODE_A="$HOME_ONE/src/seedbed"
CONTROL_A="$W/control-seedbed"
HOLD="$CONTROL_A/hold-fix"
SLICES=(alpha::one beta::two gamma::three)
FLAKY_KEY=beta::two

# The JSON documents the command line writes, read by an expression: `I` the queue items, `Q` the
# items by ref, `d` the document, `A` the extra arguments.
PYJ='import json, sys
d = json.load(open(sys.argv[1]))
I = d.get("items", [])
Q = {i["ref"]: i for i in I}
A = sys.argv[3:]
'
CLI_OUT="$W/cli.out"
CLI_ERR="$W/cli.err"
CLI_CODE=0
# cli <project dir> <args>: `bongos <args> --project <dir>` with no display.
cli() {
  local project=$1
  shift
  CLI_CODE=0
  env -u DISPLAY -u WAYLAND_DISPLAY "$BONGOS_CLI" "$@" --project "$project" >"$CLI_OUT" 2>"$CLI_ERR" || CLI_CODE=$?
}
cli_ok() {
  cli "$@"
  [ "$CLI_CODE" = 0 ] || fail "bongos ${*:2} exited $CLI_CODE: $(cat "$CLI_ERR") $(cat "$CLI_OUT")"
}
jq_get() { python3 -I -c "$PYJ"'print(eval(sys.argv[2]))' "$CLI_OUT" "$@"; }
jq_true() { python3 -I -c "$PYJ"'sys.exit(0 if eval(sys.argv[2]) else 1)' "$CLI_OUT" "$@" 2>/dev/null; }

# report <events.jsonl>: the run as JSON: its end, each node's last result or failure by name
# (`nodes`), the last result of each branch of node `slice` by its test key (`slices`), and the
# result of the node `side` (`side`).
report() {
  python3 -I - "$1" <<'PY'
import json, sys
events = [json.loads(line) for line in open(sys.argv[1]) if line.strip()]
items, slices, side, nodes, ended = [], {}, None, {}, None
for event in events:
    if event["event"] == "NodeFinished":
        key = event["key"]
        outcome = event.get("result") or {"failure": event.get("failure")}
        node = key["node"]
        if node == "list" and event.get("result"):
            items = event["result"].get("slices", [])
        if node == "slice":
            index = key.get("branch", [["list", -1]])[0][1]
            slices[items[index] if 0 <= index < len(items) else str(index)] = outcome
        elif node == "side":
            side = outcome
        else:
            nodes[node] = outcome
    if event["event"] == "Ended":
        ended = event
print(json.dumps({"ended": ended, "nodes": nodes, "slices": slices, "side": side}))
PY
}
# rq <report file> <expression> [args...]: evaluates an expression on the report `r` (`A` the args).
rq() { python3 -I -c 'import json, sys; r = json.load(open(sys.argv[1])); A = sys.argv[3:]; print(eval(sys.argv[2]))' "$@"; }
rq_true() { [ "$(rq "$@")" = True ]; }
ended_as() { rq "$1" 'str((r["ended"] or {}).get("state", "")).lower()'; }

# write_runner <file> <body>: the fake check runners, one line a run in <control>/runs.log.
write_runner() {
  {
    printf '#!/usr/bin/env python3\nCONTROL = %s\n' "$(pyrepr "$CONTROL_A")"
    cat
  } >"$1"
  chmod +x "$1"
}

build_seed_a() {
  rm -rf "$SEED_A"
  mkdir -p "$SEED_A/definitions/checks/sets" "$SEED_A/definitions/queues" "$SEED_A/definitions/triggers" \
    "$SEED_A/definitions/workflows/slice-sweep" "$SEED_A/definitions/workflows/fix-flaky"
  git init -q -b main "$SEED_A"
  printf '* text=auto\n' >"$SEED_A/.gitattributes"
  : >"$SEED_A/definitions/plan.md"
  local project_id
  project_id=$(new_id)
  printf 'schema = 1\nid = "%s"\ntitle = "Seedbed"\nrepositories = ["seedbed"]\n\n[rebalance]\non_landing = false\n' "$project_id" >"$SEED_A/definitions/project.toml"
  printf 'schema = 1\nid = "%s"\ngoal = "Seedbed"\nkind = "other"\ncreated = %s\n' "$(new_id)" "$(iso_now)" >"$SEED_A/definitions/task.toml"
  # The registry: one entry of a test that never runs, so the file is valid and the queue is named.
  cat >"$SEED_A/definitions/checks/flaky.toml" <<'TOML'
version = 1

[registry]
queue = "fixes"

[[test]]
check = "suite"
key = "legacy::noop"
group = "legacy"
first_seen = "seeded"
TOML
  cat >"$SEED_A/definitions/checks/sets/slices.toml" <<'TOML'
[[check]]
name = "suite"
run = "checks/run-slices"
result_file = true
flaky = { close_repeats = 2 }
TOML
  cat >"$SEED_A/definitions/checks/sets/side.toml" <<'TOML'
[[check]]
name = "lint"
run = "checks/run-side"
TOML
  # A fake test runner whose items are test keys. A key listed in <control>/flaky-once fails the
  # first time it runs anywhere (a marker file says it did) and passes after, so a rerun alone, at
  # the tip or at the base, passes. One line a run in runs.log: `slice <keys>`.
  write_runner "$SEED_A/definitions/checks/run-slices" <<'PY'
import json
import os
import sys


def listed(name):
    try:
        return [line.strip() for line in open(os.path.join(CONTROL, name)) if line.strip()]
    except OSError:
        return []


if os.environ.get("BONGOS_CHECK_SCOPE") == "items":
    keys = [line.strip() for line in open(os.environ["BONGOS_CHECK_ITEMS"]) if line.strip()]
else:
    keys = ["*"]
failing = []
for key in keys:
    marker = os.path.join(CONTROL, ".flaked-" + key.replace(":", "_"))
    if key in listed("flaky-once") and not os.path.exists(marker):
        open(marker, "w").close()
        failing.append(key)
with open(os.path.join(CONTROL, "runs.log"), "a") as log:
    log.write("slice %s\n" % " ".join(keys))
for key in failing:
    print("FAIL " + key)
summary = "%d failing" % len(failing) if failing else "all passed"
with open(os.environ["BONGOS_CHECK_RESULT"], "w") as out:
    json.dump({"summary": summary, "failing": failing}, out)
sys.exit(1 if failing else 0)
PY
  write_runner "$SEED_A/definitions/checks/run-side" <<'PY'
import os

with open(os.path.join(CONTROL, "runs.log"), "a") as log:
    log.write("side\n")
print("lint passed")
PY
  cat >"$SEED_A/definitions/queues/queues.toml" <<'TOML'
schema = 1

[[queue]]
name = "fixes"
dedupe = "signature"
max_attempts = 3
unattended = false
item = { signature = { type = "text" }, kind = { type = "text", optional = true }, check = { type = "text", optional = true }, test = { type = "text", optional = true }, group = { type = "text", optional = true }, task = { type = "text", optional = true }, run = { type = "text", optional = true }, evidence = { type = "text", optional = true }, title = { type = "text", optional = true } }

[[queue]]
name = "sweeps"
max_attempts = 1
unattended = false
item = { note = { type = "text", optional = true } }
TOML
  cat >"$SEED_A/definitions/triggers/triggers.toml" <<'TOML'
schema = 1

[[trigger]]
name = "sweep-on-push"
on = { queue = "sweeps", consume = true }
action = { workflow = "slice sweep", repo = "seedbed" }
unattended = false

[[trigger]]
name = "fix-flaky"
on = { queue = "fixes", consume = true }
action = { workflow = "fix flaky", repo = "seedbed" }
unattended = false
TOML
  cat >"$SEED_A/definitions/workflows/slice-sweep/workflow.toml" <<'TOML'
schema = 1
name = "slice sweep"
description = "Check each slice of the suite, and a side node beside them"
start = "list"

[nodes.list]
kind = "program"
purpose = "List the slices"
script = "list.py"
language = "python"
permissions = { commands = [], network = [], mcp = [] }
output = { slices = { type = "list", of = "text" } }
routes = [{ fan_out = { over = "slices", to = "slice", spread = true, beside = ["side"] } }]

[nodes.slice]
kind = "program"
purpose = "Check one slice"
use = "checks"
with = { set = "slices", item = "{{item}}" }
max_minutes = 30
routes = [{ to = "gather" }]

[nodes.side]
kind = "program"
purpose = "Check the side"
use = "checks"
with = { set = "side" }
max_minutes = 30
routes = [{ to = "gather" }]

[nodes.gather]
kind = "program"
purpose = "Read the verdicts of the slices and the side"
join = { wait = "all" }
script = "gather.py"
language = "python"
permissions = { commands = [], network = [], mcp = [] }
output = { result = { type = "choice", values = ["pass", "fail"] }, verdicts = { type = "text" } }
routes = [
  { when = { result = "pass" }, to = "done" },
  { when = { result = "fail" }, to = "failed" },
]

[ends.done]
kind = "success"

[ends.failed]
kind = "failure"
reason = "a slice or the side did not pass"
TOML
  cat >"$SEED_A/definitions/workflows/slice-sweep/list.py" <<PY
import json
import os

with open(os.environ["BONGOS_RESULT"], "w") as out:
    json.dump({"slices": $(printf '"%s",' "${SLICES[@]}" | sed 's/^/[/; s/,$/]/')}, out)
PY
  cat >"$SEED_A/definitions/workflows/slice-sweep/gather.py" <<'PY'
import json
import os

state = json.load(open(os.environ["BONGOS_STATE"]))


def verdicts(name):
    got = state["results"].get(name, [])
    if isinstance(got, dict):
        got = [{"branch": "root", "result": got}]
    return sorted(str(entry["result"].get("verdict", "")) for entry in got)


sliced, sided = verdicts("slice"), verdicts("side")
passed = len(sliced) == 3 and len(sided) == 1 and set(sliced + sided) == {"pass"}
with open(os.environ["BONGOS_RESULT"], "w") as out:
    json.dump({"result": "pass" if passed else "fail",
               "verdicts": "slices: %s; side: %s" % (" ".join(sliced), " ".join(sided))}, out)
PY
  cat >"$SEED_A/definitions/workflows/fix-flaky/workflow.toml" <<'TOML'
schema = 1
name = "fix flaky"
description = "A fake fix that holds while its hold file exists, then succeeds"
start = "work"

[inputs]

[nodes.work]
kind = "program"
purpose = "Hold, then succeed"
script = "job.py"
language = "python"
permissions = { commands = [], network = [], mcp = [] }
output = { result = { type = "choice", values = ["ok"] } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
TOML
  {
    printf 'HOLD = %s\n' "$(pyrepr "$HOLD")"
    cat <<'PY'
import json
import os
import time

while os.path.exists(HOLD):
    time.sleep(0.2)
with open(os.environ["BONGOS_RESULT"], "w") as out:
    json.dump({"result": "ok"}, out)
PY
  } >"$SEED_A/definitions/workflows/fix-flaky/job.py"
  git -C "$SEED_A" add -A
  git -C "$SEED_A" "${GIT_ID[@]}" commit -qm "the seedbed project"
  mkdir -p "$(dirname "$BARE_A")"
  git init -q --bare -b main "$BARE_A"
  git -C "$SEED_A" push -q "$BARE_A" main
}

write_settings_a() {
  cat >"$SETTINGS_FILE" <<JSON
{
  "base_keymap": "Emacs",
  "task_builder": { "enabled": false },
  "project_repository": { "enabled": true },
  "work": {
    "repositories": [
      { "name": "seedbed", "path": "$CODE_A", "deployments": true, "branch_template": "{slug}" }
    ]
  },
  "workflows": { "programs": { "unsandboxed": "allow" } },
  "confinement": { "task_checks": false },
  "task_checks": { "tree_key_debounce_ms": 200, "kill_grace_seconds": 1, "live_write_ms": 100 }
}
JSON
}

cliq_list() { cli "$PROJ_A" queue list --json; [ "$CLI_CODE" = 0 ]; }
item_is() { cliq_list && jq_true 'A[0] in Q and Q[A[0]]["state"] == A[1]' "$1" "$2"; }

# no_filing_pending: the project state holds no pending flaky filing (see scenario 101).
no_filing_pending() {
  python3 -I - "$STATE_DB" <<'PY'
import sqlite3, sys
db = sqlite3.connect("file:" + sys.argv[1] + "?mode=ro", uri=True)
count = db.execute("select count(*) from kv where namespace = 'checks.flaky.pending'").fetchone()[0]
sys.exit(1 if count else 0)
PY
}

master_keys() {
  git -C "$REPO_A" show "main:definitions/checks/flaky.toml" 2>/dev/null | python3 -I -c '
import sys, tomllib
for test in tomllib.loads(sys.stdin.read()).get("test", []):
    print(test["check"] + ": " + test["key"])'
}
master_has() { master_keys | grep -qxF -- "$1"; }

# run_events <run id>: the event log of local run <run id>.
run_events() { compgen -G "$PROJ_A/files/*/runs/$1/attempts/*/events.jsonl" | tail -n1 || true; }
run_ended() { local log; log=$(run_events "$1"); [ -n "$log" ] && grep -q '"event":"Ended"' "$log"; }

# sweep <n>: pushes the n-th item of `sweeps`, waits for its run to end and reports it to
# $W/report-sweep-<n>.json; SWEEP_RUN is the run's id.
sweep() {
  local ref="sweeps#$1"
  cli_ok "$PROJ_A" queue push sweeps --field "note=sweep $1"
  grep -q "$ref" "$CLI_OUT" || fail "the push is not $ref: $(cat "$CLI_OUT")"
  poll 90 "the sweep trigger to take $ref" item_is "$ref" claimed || fail "no trigger took $ref: $(cat "$CLI_OUT")"
  SWEEP_RUN=$(jq_get "Q['$ref']['claim']['run']")
  [ -n "$SWEEP_RUN" ] || fail "$ref names no run: $(cat "$CLI_OUT")"
  poll 600 "run $SWEEP_RUN to end" run_ended "$SWEEP_RUN" ||
    fail "run $SWEEP_RUN did not end: $(tail -n 20 "$(run_events "$SWEEP_RUN")")"
  report "$(run_events "$SWEEP_RUN")" >"$W/report-sweep-$1.json"
  [ "$(ended_as "$W/report-sweep-$1.json")" = succeeded ] ||
    fail "sweep $1 did not succeed: $(cat "$W/report-sweep-$1.json")"
}

runs_of() { grep -c -- "$1" "$CONTROL_A/runs.log" || true; }

# ---------------------------------------------------------------------------------------------
step "setup: a project with check sets, a registry, a fix queue and a sweep trigger"
mkdir -p "$CONTROL_A"
: >"$CONTROL_A/runs.log"
: >"$HOLD"
git init -q -b main "$CODE_A"
printf '# seedbed\n' >"$CODE_A/README.md"
git -C "$CODE_A" add README.md
git -C "$CODE_A" "${GIT_ID[@]}" commit -qm "first commit"
build_seed_a
export PATH="$W/no-bwrap:$PATH"
write_settings_a
PROJECTS_BEFORE=$(project_dirs)
launch_drawn
focus_center
act keys ctrl+c w g a
choose "$BARE_A"
project_a_added() { [ -n "$(comm -13 <(printf '%s\n' "$PROJECTS_BEFORE") <(project_dirs))" ]; }
poll 90 "the project's folder under $PROJECTS" project_a_added
PROJ_A=$(comm -13 <(printf '%s\n' "$PROJECTS_BEFORE") <(project_dirs) | head -n1)
REPO_A="$PROJ_A/repository"
STATE_DB="$PROJ_A/state/state.db"
poll 90 "the clone in $PROJ_A" test -d "$REPO_A/.git"
poll 60 "the state store of $PROJ_A" test -f "$STATE_DB"
cli_ok "$PROJ_A" queue list --json
jq_true 'd["schema"] == "queue-items 1" and I == []' || fail "the queues are not empty at the start: $(cat "$CLI_OUT")"
say "smoke: Seedbed added in $PROJ_A"

# ---------------------------------------------------------------------------------------------
step "4 beside: three slices and a side node run together, and the join shows both"
set_list "$CONTROL_A" flaky-once "$FLAKY_KEY"
sweep 1
for key in "${SLICES[@]}"; do
  [ "$(runs_of "^slice $key\$")" -ge 1 ] || fail "the slice $key never ran: $(cat "$CONTROL_A/runs.log")"
done
[ "$(runs_of '^side$')" = 1 ] || fail "the side node did not run exactly once: $(cat "$CONTROL_A/runs.log")"
rq_true "$W/report-sweep-1.json" 'sorted(r["slices"]) == sorted(A) and r["side"] and r["side"].get("verdict") == "pass"' "${SLICES[@]}" ||
  fail "the branches are not the three slices and the side: $(cat "$W/report-sweep-1.json")"
JOINED=$(rq "$W/report-sweep-1.json" 'r["nodes"]["gather"].get("verdicts")')
[ "$JOINED" = "slices: pass pass pass; side: pass" ] || fail "the join read '$JOINED'"
say "smoke: 4 beside: the join read '$JOINED'"

# ---------------------------------------------------------------------------------------------
step "5 slice flake: the first-time flake of a slice passes its rerun; one entry, one item"
rq_true "$W/report-sweep-1.json" 'r["slices"][A[0]].get("verdict") == "pass" and "flaky" in r["slices"][A[0]].get("summary", "")' "$FLAKY_KEY" ||
  fail "the slice of $FLAKY_KEY is not green with a flake note: $(rq "$W/report-sweep-1.json" 'r["slices"]')"
[ "$(runs_of "^slice $FLAKY_KEY\$")" -ge 3 ] ||
  fail "$FLAKY_KEY was not rerun alone at the tip and at the base: $(cat "$CONTROL_A/runs.log")"
[ "$(runs_of '^slice alpha::one$')" = 1 ] && [ "$(runs_of '^slice gamma::three$')" = 1 ] ||
  fail "a slice that passed was rerun: $(cat "$CONTROL_A/runs.log")"
poll 60 "the filing of the sweep run to end" no_filing_pending || fail "a flaky filing is still pending"
FLAKY_SIG=$(signature suite "$FLAKY_KEY")
one_item() {
  cliq_list && jq_true 'len([i for i in I if i["queue"] == "fixes" and i["fields"].get("signature") == A[0]]) == 1' "$FLAKY_SIG"
}
poll 60 "one fixes item for $FLAKY_KEY" one_item || fail "$FLAKY_KEY did not file exactly one item: $(cat "$CLI_OUT")"
FIX_REF=$(jq_get '[i["ref"] for i in I if i["fields"].get("signature") == A[0]][0]' "$FLAKY_SIG")
poll 120 "the entry of $FLAKY_KEY on master" master_has "suite: $FLAKY_KEY" ||
  fail "no registry entry for $FLAKY_KEY landed on master: $(master_keys)"
[ "$(master_keys | grep -c "$FLAKY_KEY")" = 1 ] || fail "master lists $FLAKY_KEY more than once: $(master_keys)"
say "smoke: 5 slice flake: $FLAKY_KEY passed in its slice ($(rq "$W/report-sweep-1.json" 'r["slices"][A[0]].get("summary")' "$FLAKY_KEY")); item $FIX_REF and one entry on master"

# ---------------------------------------------------------------------------------------------
step "6 project close: after its passes in project runs the entry closes"
poll 90 "the fix trigger to take $FIX_REF" item_is "$FIX_REF" claimed || fail "no trigger took $FIX_REF: $(cat "$CLI_OUT")"
rm -f "$HOLD"
poll 120 "$FIX_REF to be done" item_is "$FIX_REF" done || fail "$FIX_REF did not become done: $(cat "$CLI_OUT")"
master_has "suite: $FLAKY_KEY" || fail "the entry left master before its passes: $(master_keys)"
for n in 2 3 4; do
  sweep "$n"
  rq_true "$W/report-sweep-$n.json" 'r["slices"][A[0]].get("verdict") == "pass"' "$FLAKY_KEY" ||
    fail "the slice of $FLAKY_KEY did not pass in sweep $n: $(rq "$W/report-sweep-$n.json" 'r["slices"]')"
done
closed() { cliq_list && jq_true 'Q[A[0]]["state"] == "closed"' "$FIX_REF"; }
poll 300 "$FIX_REF to close" closed || fail "$FIX_REF did not close: $(cat "$CLI_OUT")"
WHY=$(jq_get '(Q[A[0]].get("ended") or {}).get("why")' "$FIX_REF")
case "$WHY" in
  *"in project runs"*) ;;
  *) fail "$FIX_REF closed for '$WHY', not after passing project runs" ;;
esac
entry_gone() { ! master_has "suite: $FLAKY_KEY"; }
poll 120 "the entry of $FLAKY_KEY to leave master" entry_gone || fail "master still lists: $(master_keys)"
master_has "suite: legacy::noop" || fail "the unrelated entry left master: $(master_keys)"
say "smoke: 6 project close: $FIX_REF closed ('$WHY') and the entry left master"

quit_app
cp "$RUN/config-backup/settings-suite-runs.json" "$SETTINGS_FILE"
say "smoke: scenario suite-runs passed"
