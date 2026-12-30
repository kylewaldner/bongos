# Scenario for feature 97-workflow-scoped-tokens: named repository tokens held by workflow version.
# Sourced by script/bongos/smoke after the base flow (the app is quit, final.png exists), inside the
# bwrap sandbox, with set -euo pipefail, RUN, HOME, DISPLAY, the proxy and the helpers of lib.sh.
# Debug builds only. Modeled on scenario 96, whose hand over, fake `gh` and hosted job it reuses.
#
# Setup: a project, Scoped Demo, with one hosted lane kind `build`, one code repository `demo` that
# declares two tokens in a `tokens` table (`work`, the default, and `ship`, which merges), a runner
# profile that binds both secrets for every kind (`work` as GH_TOKEN, `ship` as SHIP_TOKEN), and
# `[[token_grants]]` of `ship` to the shipped "ship PR", "babysit PR" and "ship group" at their
# current definition hashes. `workflows.scoped_tokens` is at its default (on). The runner's profile is
# the active one on the runner's machine (its pointer is written by hand, as installing it does). A window adds the
# project and hands its authority over to GitHub by keys; each stage then pushes one task to the
# project remote and runs `github job --kind build` for it, as a runner would.
#
# The stages run in this order and the run stops at the first that fails:
#   1. requirements: with a grant at a wrong hash `github requirements` says "stale, current hash
#      <hash>" for each shipped workflow; the grants are rewritten at those hashes and the list then
#      shows both tokens with their scope and holders (`work`: every workflow; `ship`: the three
#      shipped workflows, current) and the lane kinds that bind them.
#   2. work only: a node of the test workflow "probe flow" records which variables hold a token; it
#      holds the `work` value in GH_TOKEN and no variable holds the `ship` value.
#   3. refused: the node of "ask ship", whose `token = "ship"` the project did not grant it, does not
#      start; the run fails naming the token and the workflow.
#   4. an edited copy: a project-layer workflow named "ship PR" asks for `ship`; the grant is for
#      the shipped one, so it is refused too, naming the project layer.
#   5. one token as before: with the repository declaring only `token = "WORK_TOKEN"` and no grants
#      the probe node holds the `work` value as it always did.
# The scenario leaves the app quit and restores settings.json.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 97-workflow-scoped-tokens skipped under BONGOS_STOCK=1: the stock run has no hosted lanes"
  return 0
fi

for tool in git python3 pgrep timeout; do
  command -v "$tool" >/dev/null || { echo "bongos: $tool is not installed; the scenario needs it" >&2; exit 1; }
done

fail() {
  echo "bongos: $*" >&2
  local log
  for log in $(find "$RUN"/home-97-* -name 'engine-host-*.log' 2>/dev/null); do
    echo "bongos: --- $log (tail)" >&2
    tail -n 40 "$log" >&2 || true
  done
  exit 1
}

HOME_ONE=$HOME
HOME_JOB="$RUN/home-97-job"
mkdir -p "$HOME_JOB"

CONFIG_DIR="$HOME_ONE/$BONGOS_CONFIG_PATH"
SETTINGS_FILE="$CONFIG_DIR/settings.json"
LOGS_DIR="$HOME_ONE/${BONGOS_LOG_PATH%/*}"
DATA_DIR="${LOGS_DIR%/logs}"
SEED="$RUN/seed-97"
BARE="$RUN/remote-97/scoped-demo.git"
CODE_BARE="$RUN/remote-97/demo.git"
CODE="$RUN/code-97/demo"
CODE_SLUG=bongos-smoke/demo
CODE_URL="https://github.com/$CODE_SLUG.git"
NOTE="$HOME_ONE/note-97.txt"
GIT_ID=(-c user.name=bongos -c user.email=bongos@example.invalid)
HEADLESS="$(dirname "$BONGOS_BIN")/bongos-headless"
ENGINE_ID=hosted-build-1
LABEL=bongos-smoke
SLUG=bongos/scoped-demo
WORK_VALUE="work-token-$(cat /proc/sys/kernel/random/uuid)"
SHIP_VALUE="ship-token-$(cat /proc/sys/kernel/random/uuid)"
PROJECT_TOKEN_VALUE="project-token-$(cat /proc/sys/kernel/random/uuid)"

# --- Input (as scenario 96) ------------------------------------------------------------------

choose() {
  act type_text "$1"
  act keys Return
}

focus_center() {
  local WINDOW X Y WIDTH HEIGHT SCREEN
  eval "$(xdo getwindowgeometry --shell "$WIN")"
  xdo mousemove --window "$WIN" $((WIDTH / 6)) $((HEIGHT / 3)) click 1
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
# --- The remote ------------------------------------------------------------------------------

new_id() { cat /proc/sys/kernel/random/uuid; }
iso_now() { date -u +%Y-%m-%dT%H:%M:%SZ; }
main_names() { git -C "$BARE" show main:definitions/project.toml 2>/dev/null | grep -qE "$1"; }
has_state() { [ -n "$(git -C "$BARE" for-each-ref --format='%(refname)' 'refs/bongos/state/' 2>/dev/null)" ]; }

# --- The project ---------------------------------------------------------------------------------

# write_task <dir> <slug> <id> <goal> <work kind>
write_task() {
  mkdir -p "$1/definitions/tasks/$2"
  cat >"$1/definitions/tasks/$2/task.toml" <<TOML
schema = 1
id = "$3"
goal = "$4"
kind = "pr-ship"
created = $(iso_now)
work_kind = "$5"

[[todos]]
id = "$(new_id)"
name = "implement"
TOML
}

# The repository table of project.toml: two named tokens, or (single) the one `token` it always had.
repository_table() {
  if [ "$1" = single ]; then
    printf '[code_repository.demo]\nurl = "%s"\ntoken = "WORK_TOKEN"\n' "$CODE_URL"
  else
    printf '[code_repository.demo]\nurl = "%s"\n\n' "$CODE_URL"
    printf '[code_repository.demo.tokens.work]\nsecret = "WORK_TOKEN"\npurpose = "push work branches and open pull requests"\ndefault = true\n\n'
    printf '[code_repository.demo.tokens.ship]\nsecret = "SHIP_TOKEN"\npurpose = "merge pull requests to the default branch"\nmerges = true\n'
  fi
}

# grants <hash>: the [[token_grants]] of `ship` to the three shipped workflows, at one hash.
grants() {
  local name
  for name in "ship PR" "babysit PR" "ship group"; do
    printf '\n[[token_grants]]\nrepository = "demo"\ntoken = "ship"\nworkflow = "%s"\nlayer = "shipped"\nhash = "%s"\n' "$name" "$1"
  done
}

# write_project_file <dir> <named|single> <grants hash or none>
write_project_file() {
  {
    printf 'schema = 1\nid = "%s"\ntitle = "Scoped Demo"\nrepositories = ["demo"]\n\n[rebalance]\non_landing = false\n\n' "$PROJECT_ID"
    repository_table "$2"
    if [ "$3" != none ]; then grants "$3"; fi
  } >"$1/definitions/project.toml"
}

# A one-node workflow whose program reports, as outputs, which variables hold a token (never the values). <token> is the node's `token` statement or empty.
write_probe_workflow() {
  local folder=$1 name=$2 token=$3 dir="$SEED/definitions/workflows/$1"
  mkdir -p "$dir"
  {
    printf 'schema = 1\nname = "%s"\ndescription = "Records which variables hold a token"\nstart = "probe"\n\n' "$name"
    printf '[nodes.probe]\nkind = "program"\npurpose = "Record the tokens in the environment"\nscript = "probe.py"\nlanguage = "python"\n'
    if [ -n "$token" ]; then printf 'token = "%s"\n' "$token"; fi
    printf 'permissions = { commands = [], network = [], mcp = [] }\noutput = { result = { type = "choice", values = ["ok"] }, flow = { type = "text" }, work = { type = "text" }, ship = { type = "text" } }\nroutes = [{ to = "done" }]\n\n[ends.done]\nkind = "success"\n'
  } >"$dir/workflow.toml"
  cat >"$dir/probe.py" <<PY
import json
import os

holding = {"work": [], "ship": []}
for name, value in os.environ.items():
    for kind in holding:
        if value.startswith(kind + "-token-"):
            holding[kind].append(name)
with open(os.environ["BONGOS_RESULT"], "w") as out:
    json.dump({"result": "ok", "flow": "$folder", "work": " ".join(sorted(holding["work"])) or "none",
               "ship": " ".join(sorted(holding["ship"])) or "none"}, out)
PY
}

build_seed() {
  rm -rf "$SEED"
  mkdir -p "$SEED/definitions/lanes" "$SEED/definitions/github" "$SEED/definitions/profiles/runner"
  git init -q -b main "$SEED"
  printf '* text=auto\n' >"$SEED/.gitattributes"
  : >"$SEED/definitions/plan.md"
  PROJECT_ID=$(new_id)
  write_project_file "$SEED" named stale0
  cat >"$SEED/definitions/task.toml" <<TOML
schema = 1
id = "$PROJECT_ID"
goal = "Scoped Demo"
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
rules = ["probe", "ask-ship", "edited", "single"]
unattended = false

[rules.probe]
work_kind = "probe"
state = ["ready", "in-progress"]
workflow = "probe flow"

[rules.ask-ship]
work_kind = "ask-ship"
state = ["ready", "in-progress"]
workflow = "ask ship"

[rules.edited]
work_kind = "edited"
state = ["ready", "in-progress"]
workflow = "ship PR"

[rules.single]
work_kind = "single"
state = ["ready", "in-progress"]
workflow = "probe single"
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
TOML
  cat >"$SEED/definitions/profiles/runner/profile.toml" <<TOML
schema = 1
name = "runner"

[runner]
labels = ["$LABEL"]

[[variable]]
scope = "all"
name = "GH_TOKEN"
secret = "WORK_TOKEN"

[[variable]]
scope = "all"
name = "SHIP_TOKEN"
secret = "SHIP_TOKEN"

[secrets.WORK_TOKEN]
from = ["env"]

[secrets.SHIP_TOKEN]
from = ["env"]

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
TOML
  write_probe_workflow probe-flow "probe flow" ""
  write_probe_workflow probe-single "probe single" ""
  write_probe_workflow ask-ship "ask ship" ship
  write_probe_workflow ship-pr-edited "ship PR" ship
  git -C "$SEED" add -A
  git -C "$SEED" "${GIT_ID[@]}" commit -qm "the scoped demo project"
  mkdir -p "$(dirname "$BARE")"
  git init -q --bare -b main "$BARE"
  git -C "$SEED" push -q "$BARE" main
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
step "setup: a project with two named tokens, handed over to github by keys"
mkdir -p "$RUN/config-backup"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-97.json"
for home in "$HOME_ONE" "$HOME_JOB"; do
  printf '[user]\n\tname = bongos\n\temail = bongos@example.invalid\n' >"$home/.gitconfig"
done
for home in "$HOME_JOB"; do
  printf '[url "%s"]\n\tinsteadOf = %s\n' "$CODE_BARE" "$CODE_URL" >>"$home/.gitconfig"
done
mkdir -p "$(dirname "$CODE_BARE")"
git init -q --bare -b main "$CODE_BARE"
git init -q -b main "$CODE"
printf '# demo\n' >"$CODE/README.md"
git -C "$CODE" add README.md
git -C "$CODE" "${GIT_ID[@]}" commit -qm "first commit"
git -C "$CODE" push -q "$CODE_BARE" main
build_seed
mkdir -p "$RUN/no-bwrap-97"
printf '#!/bin/sh\necho "bwrap is not available in this scenario" >&2\nexit 1\n' >"$RUN/no-bwrap-97/bwrap"
chmod +x "$RUN/no-bwrap-97/bwrap"
printf 'a note the editor holds focus in\n' >"$NOTE"
write_settings "$SETTINGS_FILE"
launch_drawn
focus_center
act keys ctrl+c w g a
choose "$BARE"
project_cloned() { compgen -G "$DATA_DIR/projects/*/repository/.git" >/dev/null; }
poll 90 "the project's clone under $DATA_DIR/projects" project_cloned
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
cp "$RUN/config-backup/settings-97.json" "$SETTINGS_FILE"
say "smoke: the scoped demo project is under github authority on $BARE"

FAKE_GH_DIR="$RUN/fake-gh-97"
FAKE_GH_LOG="$RUN/fake-gh-97.log"
FAKE_RUNNER_DIR="$RUN/fake-runner-97"
FAKE_NODE_DIR="$RUN/fake-node-97"
mkdir -p "$FAKE_GH_DIR" "$FAKE_RUNNER_DIR" "$FAKE_NODE_DIR" "$FAKE_GH_LOG.runs"
: >"$FAKE_GH_LOG"
# Scenario 65's fake gh, with the runs of the fan workflow kept: a `workflow run bongos-fan.yml`
# records a live run named as the fan workflow names it, `run list` lists them and the API serves
# each; the scenario completes a run by rewriting its file. The fan file is served with its
# branch job's bongos-branch step.
cat >"$FAKE_GH_DIR/gh" <<'PY'
#!/usr/bin/env python3
import base64, datetime, hashlib, json, os, sys, urllib.parse
args = sys.argv[1:]
LOG = os.environ.get("FAKE_GH_LOG") or "@FAKE_GH_LOG@"
with open(LOG, "a") as log:
    log.write(" ".join(args) + "\n")
runs = LOG + ".runs"
def flag(name):
    return args[args.index(name) + 1] if name in args else ""
def stored_runs():
    return [json.load(open(os.path.join(runs, name))) for name in sorted(os.listdir(runs)) if name.endswith(".json")]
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
elif args[:1] == ["api"] and len(args) > 1 and "/actions/runs/" in args[1]:
    run_file = os.path.join(runs, args[1].rsplit("/", 1)[-1] + ".json")
    if not os.path.exists(run_file):
        sys.stderr.write("gh: Not Found (HTTP 404)\n")
        sys.exit(1)
    run = json.load(open(run_file))
    print(json.dumps({"id": run["id"], "status": run["status"], "conclusion": run.get("conclusion"),
                      "run_attempt": 1, "path": ".github/workflows/" + run.get("workflow", ""),
                      "html_url": run["url"], "created_at": run["created_at"], "display_title": run["name"]}))
elif args[:2] == ["workflow", "run"]:
    if args[2] == "bongos-fan.yml":
        inputs = dict(value.split("=", 1) for flag_name, value in zip(args, args[1:]) if flag_name == "-f")
        number = 7000 + len([name for name in os.listdir(runs) if name.startswith("7")])
        run = {"id": number, "workflow": "bongos-fan.yml", "status": "in_progress", "conclusion": None,
               "url": "https://example.invalid/runs/%d" % number,
               "created_at": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
               "name": "bongos fan %s r%s" % (inputs["request"], inputs["round"])}
        json.dump(run, open(os.path.join(runs, "%d.json" % number), "w"))
elif args[:1] == ["api"] and len(args) > 1 and "/contents/" in args[1]:
    path = urllib.parse.unquote(args[1].split("/contents/", 1)[1].split("?", 1)[0])
    name = path.rsplit("/", 1)[-1]
    body = "name: 'fake " + name + "'\non:\n  workflow_dispatch:\njobs:\n"
    if name == "bongos-fan.yml":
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
sed -i "s|@FAKE_GH_LOG@|$FAKE_GH_LOG|" "$FAKE_GH_DIR/gh"
chmod +x "$FAKE_GH_DIR/gh"
# The verify job's agent CLI and sandbox, as scenario 65 has them.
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
VERIFY_CHECKOUT="$RUN/checkout-97-verify"
git clone -q "$BARE" "$VERIFY_CHECKOUT"
VERIFY_OUT=$(env -u DISPLAY -u WAYLAND_DISPLAY -u XDG_RUNTIME_DIR HOME="$HOME_JOB" \
  PATH="$FAKE_RUNNER_DIR:$FAKE_GH_DIR:$PATH" BONGOS_ENGINE_ID=hosted-verify BONGOS_RUNNER_LABEL="$LABEL" \
  GITHUB_REPOSITORY="$SLUG" DEFAULT_BRANCH=main FAKE_GH_LOG="$FAKE_GH_LOG" \
  WORK_TOKEN="$WORK_VALUE" SHIP_TOKEN="$SHIP_VALUE" PROJECT_TOKEN="$PROJECT_TOKEN_VALUE" \
  timeout 300 "$HEADLESS" github verify-job --project "$VERIFY_CHECKOUT" --nonce "smoke-97-$(new_id)" </dev/null 2>&1) ||
  fail "github verify-job failed: $VERIFY_OUT (gh calls: $(cat "$FAKE_GH_LOG"))"


VERIFIED=$(git -C "$BARE" show refs/bongos/state/v1/hosted/verify:record.toml 2>/dev/null | python3 -I -c '
import sys, tomllib
record = tomllib.loads(tomllib.loads(sys.stdin.read())["body"])
print(record.get("passed", False))
')
[ "$VERIFIED" = True ] || fail "hosted/verify did not pass: $VERIFIED"
say "smoke: github verify-job passed"

# --- Jobs ------------------------------------------------------------------------------------------

runner_env() {
  env -u DISPLAY -u WAYLAND_DISPLAY -u XDG_RUNTIME_DIR HOME="$HOME_JOB" \
    PATH="$RUN/no-bwrap-97:$FAKE_RUNNER_DIR:$FAKE_GH_DIR:$PATH" FAKE_GH_LOG="$FAKE_GH_LOG" \
    GITHUB_REPOSITORY="$SLUG" DEFAULT_BRANCH=main BONGOS_RUNNER_LABEL="$LABEL" \
    WORK_TOKEN="$WORK_VALUE" SHIP_TOKEN="$SHIP_VALUE" PROJECT_TOKEN="$PROJECT_TOKEN_VALUE" "$@"
}
lane_run_file() {
  printf '{"id": %s, "workflow": "bongos-lane-build.yml", "status": "%s", "conclusion": null, "url": "https://example.invalid/runs/%s", "created_at": "%s", "name": "bongos build-1"}\n' \
    "$1" "$2" "$1" "$(iso_now)" >"$FAKE_GH_LOG.runs/$1.json"
}

# The runner's profile is the active one on the runner's machine (what installing it writes), so the
# variables it declares reach the nodes of the jobs.
POINTER_DIR="$HOME_JOB/.local/state/bongos/project-profiles/$PROJECT_ID"
mkdir -p "$POINTER_DIR"
printf 'schema = 1\nactive = "runner"\nset_at = "%s"\n' "$(iso_now)" >"$POINTER_DIR/pointer.toml"

# push_edit <message>: commits the working changes of $EDIT_DIR and updates the remote's main.
push_edit() {
  git -C "$EDIT_DIR" add -A
  git -C "$EDIT_DIR" "${GIT_ID[@]}" commit -qm "$1"
  git -C "$EDIT_DIR" push -q origin HEAD:refs/heads/main
}

# fresh_edit: a fresh clone of the remote in $EDIT_DIR.
EDIT_N=0
fresh_edit() {
  EDIT_N=$((EDIT_N + 1))
  EDIT_DIR="$RUN/edit-97-$EDIT_N"
  git clone -q "$BARE" "$EDIT_DIR"
}

# push_task <slug> <work kind>: a new task on the project remote.
push_task() {
  fresh_edit
  write_task "$EDIT_DIR" "$1" "$(new_id)" "Task $1" "$2"
  push_edit "task $1"
}

# run_job <name>: a lane job of kind build; it exits when no task is left. Its output goes to
# $RUN/job-97-<name>.out and .err, its exit code to $JOB_CODE.
JOB_N=0
run_job() {
  JOB_N=$((JOB_N + 1))
  local checkout="$RUN/checkout-97-job-$JOB_N" id=$((6600 + JOB_N))
  JOB_OUT="$RUN/job-97-$1.out"
  JOB_ERR="$RUN/job-97-$1.err"
  git clone -q "$BARE" "$checkout"
  lane_run_file "$id" in_progress
  JOB_CODE=0
  runner_env BONGOS_ENGINE_ID="$ENGINE_ID" \
    BONGOS_HOSTED_RUN_ID="$id" BONGOS_HOSTED_RUN_ATTEMPT=1 BONGOS_HOSTED_RUN_URL="https://example.invalid/runs/$id" \
    timeout 400 "$HEADLESS" github job --project "$checkout" --kind build >"$JOB_OUT" 2>"$JOB_ERR" </dev/null || JOB_CODE=$?
  JOB_CHECKOUT=$checkout
}

# Everything a job wrote that could say why a run ended: its output and the run records under its
# home and checkout.
job_words() {
  cat "$JOB_OUT" "$JOB_ERR"
  local file
  for file in $(find "$HOME_JOB" "$JOB_CHECKOUT" -name 'events.jsonl' 2>/dev/null | sort); do
    cat "$file"
  done
}
job_said() {
  local words
  words=$(job_words)
  case "$words" in *"$1"*) return 0 ;; *) return 1 ;; esac
}
# probe_field <flow> <work|ship|ran>: the outputs of the finished probe node of workflow folder <flow>,
# from the run records the job left. `work` and `ship` print the variables holding that token (or none);
# `ran` prints yes or nothing. The last such node counts.
probe_field() {
  python3 -I - "$1" "$2" "$HOME_JOB" "$JOB_CHECKOUT" <<'PY'
import json, os, sys
flow, field, roots = sys.argv[1], sys.argv[2], sys.argv[3:]
def find(value, key):
    if isinstance(value, dict):
        if key in value and isinstance(value[key], str):
            return value[key]
        for inner in value.values():
            found = find(inner, key)
            if found is not None:
                return found
    elif isinstance(value, list):
        for inner in value:
            found = find(inner, key)
            if found is not None:
                return found
    return None
answer = None
for root in roots:
    for here, _, names in os.walk(root):
        if "events.jsonl" not in names:
            continue
        for line in open(os.path.join(here, "events.jsonl")):
            try:
                event = json.loads(line)
            except ValueError:
                continue
            if event.get("event") != "NodeFinished" or event.get("failure"):
                continue
            if find(event, "flow") == flow:
                answer = event
if answer is None:
    sys.exit(0)
print("yes" if field == "ran" else find(answer, field))
PY
}

# requirements: `github requirements` on a fresh clone, as a person's machine would run it (no runner
# label, so its engine host takes no task); the host is started for the read and stopped again.
# hosts_gone <checkout>: no engine host runs for that checkout.
hosts_gone() {
  local real pid
  real=$(cd "$1" && pwd -P)
  for pid in $(pgrep -f -- '--engine-host' || true); do
    if tr '\0' '\n' <"/proc/$pid/cmdline" 2>/dev/null | grep -qxF -- "$real"; then
      return 1
    fi
  done
  return 0
}
requirements() {
  # Runs in a subshell, so a counter would not count: each call names its clone and home by a new id.
  local REQ_N
  REQ_N=$(new_id)
  local checkout="$RUN/checkout-97-requirements-$REQ_N" HOME_REQ="$RUN/home-97-requirements-$REQ_N"
  mkdir -p "$HOME_REQ"
  printf '[user]\n\tname = bongos\n\temail = bongos@example.invalid\n' >"$HOME_REQ/.gitconfig"
  git clone -q "$BARE" "$checkout"
  local run=(env -u DISPLAY -u WAYLAND_DISPLAY -u XDG_RUNTIME_DIR -u BONGOS_RUNNER_LABEL HOME="$HOME_REQ"
    PATH="$FAKE_GH_DIR:$PATH" FAKE_GH_LOG="$FAKE_GH_LOG" GITHUB_REPOSITORY="$SLUG" DEFAULT_BRANCH=main)
  "${run[@]}" timeout 120 "$HEADLESS" lanes start --project "$checkout" >"$RUN/requirements-97.start" 2>&1 </dev/null || true
  "${run[@]}" timeout 120 "$HEADLESS" github requirements --project "$checkout" 2>&1 </dev/null || true
  "${run[@]}" timeout 120 "$HEADLESS" host stop --now --project "$checkout" >>"$RUN/requirements-97.start" 2>&1 </dev/null || true
  poll 120 "the requirements engine host to exit" hosts_gone "$checkout" >&2 || fail "the engine host of $checkout still runs"
  # The fake gh answers the forge checks with a refusal, so the exit code is 1: the token section is
  # drawn from the declarations alone and prints either way.
  return 0
}

write_grants_at_current_hashes() {
  python3 -I - "$EDIT_DIR/definitions/project.toml" "$HASH_SHIP_PR" "$HASH_BABYSIT" "$HASH_GROUP" <<'PY'
import sys
path, ship_pr, babysit, group = sys.argv[1:]
text = open(path).read()
head = text.split("\n[[token_grants]]", 1)[0]
grants = ""
for name, value in (("ship PR", ship_pr), ("babysit PR", babysit), ("ship group", group)):
    grants += '\n[[token_grants]]\nrepository = "demo"\ntoken = "ship"\nworkflow = "%s"\nlayer = "shipped"\nhash = "%s"\n' % (name, value)
open(path, "w").write(head.rstrip("\n") + "\n" + grants)
PY
}

# one_token_project_file: $EDIT_DIR's project.toml with the repository declaring only `token` and no grants
# (the rest of the file, the authority a hand over wrote, stays).
one_token_project_file() {
  python3 -I - "$EDIT_DIR/definitions/project.toml" <<'PY'
import sys
path = sys.argv[1]
blocks = open(path).read().split("\n\n")
kept = []
for block in blocks:
    first = block.lstrip("\n").split("\n", 1)[0]
    if first.startswith("[code_repository.demo.tokens.") or first == "[[token_grants]]":
        continue
    if first == "[code_repository.demo]":
        block = block.rstrip("\n") + '\ntoken = "WORK_TOKEN"'
    kept.append(block)
open(path, "w").write("\n\n".join(kept).rstrip("\n") + "\n")
PY
}

# --- Stages ----------------------------------------------------------------------------------------

# ---------------------------------------------------------------------------------------------
step "requirements: both tokens with their scopes and holders; the grants are at the current hashes"
STALE=$(requirements)
printf '%s\n' "$STALE" >"$RUN/requirements-97.stale"
for name in "ship PR" "babysit PR" "ship group"; do
  printf '%s\n' "$STALE" | grep -qF "$name (shipped): stale, current hash " ||
    fail "requirements does not call the grant of $name stale: $STALE"
done
HASH_SHIP_PR=$(printf '%s\n' "$STALE" | sed -n 's/.*[^a-z]ship PR (shipped): stale, current hash \([0-9a-z:]*\).*/\1/p' | head -n1)
HASH_BABYSIT=$(printf '%s\n' "$STALE" | sed -n 's/.*babysit PR (shipped): stale, current hash \([0-9a-z:]*\).*/\1/p' | head -n1)
HASH_GROUP=$(printf '%s\n' "$STALE" | sed -n 's/.*ship group (shipped): stale, current hash \([0-9a-z:]*\).*/\1/p' | head -n1)
[ -n "$HASH_SHIP_PR" ] && [ -n "$HASH_BABYSIT" ] && [ -n "$HASH_GROUP" ] || fail "no current hashes in: $STALE"
fresh_edit
write_grants_at_current_hashes
push_edit "grant ship to the shipped ship workflows"
LISTED=$(requirements)
printf '%s\n' "$LISTED" >"$RUN/requirements-97.listed"
for want in "[token] <repository 1> work (WORK_TOKEN)" "[token] <repository 1> ship (SHIP_TOKEN)" "    holders: every workflow" \
  "ship PR (shipped): current" "babysit PR (shipped): current" "ship group (shipped): current" \
  "    scope: " "    where: lane kinds build"; do
  printf '%s\n' "$LISTED" | grep -qF -- "$want" || fail "requirements lacks '$want': $LISTED"
done
! printf '%s\n' "$LISTED" | grep -qF "stale" || fail "requirements still lists a stale grant: $LISTED"
say "smoke: github requirements lists work and ship with scopes and holders; ship is granted to the shipped ship PR ($HASH_SHIP_PR), babysit PR ($HASH_BABYSIT) and ship group ($HASH_GROUP)"

# ---------------------------------------------------------------------------------------------
step "work only: a node of the test workflow holds the work token and not the ship token"
push_task probe-one probe
run_job probe
[ "$(probe_field probe-flow ran)" = yes ] || fail "the probe node did not finish (exit $JOB_CODE): $(job_words | tail -n 20)"
[ "$(probe_field probe-flow work)" = "GH_TOKEN" ] || fail "the probe holds work in: '$(probe_field probe-flow work)' (want GH_TOKEN)"
[ "$(probe_field probe-flow ship)" = none ] || fail "the probe holds ship in: $(probe_field probe-flow ship)"
say "smoke: the probe node held the work token in GH_TOKEN and no variable held the ship token"

# ---------------------------------------------------------------------------------------------
step "refused: a node asking for ship in a workflow that was not granted it does not start"
push_task ask-one ask-ship
run_job ask
[ -z "$(probe_field ask-ship ran)" ] || fail "the node of ask ship ran with a token it was not granted: $(probe_field ask-ship ship)"
job_said "token ship of demo is not held by workflow ask ship" ||
  fail "no run says the token is not held by ask ship (exit $JOB_CODE): $(job_words | tail -n 20)"
say "smoke: the node of ask ship was refused: token ship of demo is not held by workflow ask ship"

# ---------------------------------------------------------------------------------------------
step "an edited copy: a project-layer ship PR does not get the ship token"
push_task edited-one edited
run_job edited
[ -z "$(probe_field ship-pr-edited ran)" ] || fail "the edited ship PR ran with the ship token: $(probe_field ship-pr-edited ship)"
job_said "token ship of demo is not held by workflow ship PR (project layer)" ||
  fail "no run says the token is not held by the project layer ship PR (exit $JOB_CODE): $(job_words | tail -n 20)"
say "smoke: the project-layer copy of ship PR was refused: token ship of demo is not held by workflow ship PR (project layer)"

# ---------------------------------------------------------------------------------------------
step "one token as before: a repository with only token set gives its node that token"
fresh_edit
one_token_project_file
push_edit "one token again"
push_task single-one single
run_job single
[ "$(probe_field probe-single ran)" = yes ] || fail "the probe node did not finish under the single token (exit $JOB_CODE): $(job_words | tail -n 20)"
case " $(probe_field probe-single work) " in
  *" GH_TOKEN "*) ;;
  *) fail "the single token is not in GH_TOKEN: '$(probe_field probe-single work)'" ;;
esac
say "smoke: with one token the probe node held it in $(probe_field probe-single work), as before"

