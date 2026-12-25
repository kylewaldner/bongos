# Scenario for feature 105-hosted-job-budget: one number of hosted jobs, fair starts, partial fans,
# the fan wait policy, areas on fixes and dead holds. Sourced by script/bongos/smoke after the base
# flow (the app is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN,
# HOME, DISPLAY, the proxy and the helpers of lib.sh. Debug builds only. Modeled on scenario 96,
# whose project setup, hand over, verify and run-time fake `gh` it reuses; the scenario acts as the
# dispatcher (`github dispatch`), and the fake `gh` keeps a run for every workflow it is asked to
# start. The user setting `github_lanes.job_budget` is named nowhere: it is on by its default.
#
# Setup: a project, Budget Demo, with one hosted lane kind `build` (runner label bongos-smoke) that
# pulls the queue `fixes` and holds the pool `db` for each job, 24 ready tasks, its hosted settings
# with `caps.hosted_jobs = 20` and no other cap, `fan.wait_minutes = 1` and
# `timing.start_grace_minutes = 1`, one declared code repository `demo` mapped to a local bare
# repository, the workflow "spread job" (a spread fan of four pages, as scenario 96's) and the
# workflow "fix note" (a program that holds its job). A window adds it and hands its authority to
# GitHub by keys, and `github verify-job` passes.
#
# The stages run in this order and the run stops at the first that fails:
#   1. 20 then 40: with a fan request of 32 waiting indexes (written as a lane job's run writes it),
#      a pass at hosted_jobs = 20 starts lane jobs and fan branches; a pass at 40 doubles both
#      totals, and its second round of the fan starts while the first round's run is live.
#   2. 40 then 10 with 30 live: the pass at 10 starts and cancels nothing; once the runs complete
#      and the fan's run is gone, a pass starts lanes again.
#   3. a large fan first: with no lane work, an older fan of 12 and a later fan of 2 at 20: the
#      large one starts 8 (in part, the fan-out cap) and the small one waits; at 40 the large
#      one's round 2 starts while round 1 runs, ahead of the small one.
#   4. status: `github status` shows the budget, the share of `build`, the order, the wait policy
#      and the small fan's wait.
#   5. wait policy: a `github job` whose run spreads four pages, with no dispatcher, waits past
#      fan.wait_minutes under `wait`, says so, and no page runs on the job's own runner.
#   6. a fix wins its start: a fix pushed by `queue push fixes` in a checkout; the pass's start
#      carries it as its pick and the job started for that slot pulls that item, holding the
#      pool `db`.
#   7. dead hold: that job is killed; once its run is gone the pass releases its hold of `db` with
#      a record hosted/released-db-<engine>-...
#   8. areas: a fix pushed with `--areas billing` reaches the remote with its area, and waits for
#      the group Invoice export, whose leaf has the area and is worked by a live hosted job (its
#      claim active); once the leaf's claim is halted (the group parks), a pass starts the fix.
# The scenario leaves the app quit and restores settings.json.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 105-hosted-job-budget skipped under BONGOS_STOCK=1: the stock run has no hosted lanes"
  return 0
fi

for tool in git python3 pgrep timeout; do
  command -v "$tool" >/dev/null || { echo "bongos: $tool is not installed; the scenario needs it" >&2; exit 1; }
done

fail() {
  echo "bongos: $*" >&2
  local log
  for log in $(find "$RUN"/home-105-* -name 'engine-host-*.log' 2>/dev/null); do
    echo "bongos: --- $log (tail)" >&2
    tail -n 40 "$log" >&2 || true
  done
  exit 1
}

HOME_ONE=$HOME
HOME_JOB="$RUN/home-105-job"
HOME_PASS="$RUN/home-105-pass"
HOME_WAIT="$RUN/home-105-wait"
HOME_FIX="$RUN/home-105-fix"
mkdir -p "$HOME_JOB" "$HOME_PASS" "$HOME_WAIT" "$HOME_FIX"

CONFIG_DIR="$HOME_ONE/$BONGOS_CONFIG_PATH"
SETTINGS_FILE="$CONFIG_DIR/settings.json"
LOGS_DIR="$HOME_ONE/${BONGOS_LOG_PATH%/*}"
DATA_DIR="${LOGS_DIR%/logs}"
SEED="$RUN/seed-105"
BARE="$RUN/remote-105/budget-demo.git"
CODE_BARE="$RUN/remote-105/demo.git"
CODE="$RUN/code-105/demo"
CODE_SLUG=bongos-smoke/demo
CODE_URL="https://github.com/$CODE_SLUG.git"
NOTE="$HOME_ONE/note-105.txt"
EDIT="$RUN/edit-105"
GIT_ID=(-c user.name=bongos -c user.email=bongos@example.invalid)
HEADLESS="$(dirname "$BONGOS_BIN")/bongos-headless"
LABEL=bongos-smoke
SLUG=bongos/budget-demo
PAGES=(alpha bravo charlie delta)
TASKS=24
DEMO_TOKEN_VALUE="demo-token-$(cat /proc/sys/kernel/random/uuid)"
PROJECT_TOKEN_VALUE="project-token-$(cat /proc/sys/kernel/random/uuid)"
STATE=refs/bongos/state/v1

# --- Input (as scenario 96) -------------------------------------------------------------------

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

# --- The remote ---------------------------------------------------------------------------------

new_id() { cat /proc/sys/kernel/random/uuid; }
iso_now() { date -u +%Y-%m-%dT%H:%M:%SZ; }
main_names() { git -C "$BARE" show main:definitions/project.toml 2>/dev/null | grep -qE "$1"; }
has_state() { [ -n "$(git -C "$BARE" for-each-ref --format='%(refname)' "$STATE/" 2>/dev/null)" ]; }
# The body of the record <name> (a path under the state refs), empty when there is none.
record_body() {
  git -C "$BARE" show "$STATE/$1:record.toml" 2>/dev/null | python3 -I -c '
import sys, tomllib
text = sys.stdin.read()
if text.strip():
    body = tomllib.loads(text).get("body", "")
    print(body if isinstance(body, str) else "")
' || true
}
# Writes <body> as the record <name>, as a writer under the project's authority would.
write_record() {
  local handoff format blob tree commit text
  handoff=$(git -C "$BARE" show main:definitions/project.toml | sed -n 's/^handoff = \([0-9]*\)$/\1/p')
  [ -n "$handoff" ] || fail "no handoff number in the remote's project.toml"
  format=$(printf 'bongos-state 1\n' | git -C "$BARE" hash-object -w --stdin)
  text=$(python3 -I -c 'import json, sys; print("schema = 1\nhandoff = %s\nbody = %s" % (sys.argv[1], json.dumps(sys.argv[2])))' "$handoff" "$2")
  blob=$(printf '%s\n' "$text" | git -C "$BARE" hash-object -w --stdin)
  tree=$(printf '100644 blob %s\tFORMAT\n100644 blob %s\trecord.toml\n' "$format" "$blob" | git -C "$BARE" mktree)
  # A record written again follows its last version, as every writer's swap does.
  local parent=()
  if git -C "$BARE" rev-parse -q --verify "$STATE/$1" >/dev/null; then
    parent=(-p "$(git -C "$BARE" rev-parse "$STATE/$1")")
  fi
  commit=$(git -C "$BARE" "${GIT_ID[@]}" commit-tree "$tree" "${parent[@]}" -m "$1")
  git -C "$BARE" update-ref "$STATE/$1" "$commit"
}
fan_records() { git -C "$BARE" for-each-ref --format='%(refname)' "$STATE/hosted/fan-*"; }
# The states of request <id>'s indexes, space-separated.
request_states() {
  record_body "hosted/fan-$1" | python3 -I -c '
import sys, tomllib
text = sys.stdin.read()
print(" ".join(tomllib.loads(text).get("indexes", [])) if text.strip() else "")
'
}
# A field of the last pass record: live, fan_live, or the picks of its starts ("picks").
pass_field() {
  python3 -I - "$1" "$(record_body hosted/pass)" <<'PY'
import sys, tomllib
text = sys.argv[2]
record = tomllib.loads(text) if text.strip() else {}
if sys.argv[1] == "picks":
    for entry in record.get("started", []) + record.get("pending", []):
        if entry.get("pick"):
            print("%s %s %s" % (entry["kind"], entry["slot"], entry["pick"]))
else:
    print(record.get(sys.argv[1], ""))
PY
}

# --- The project ----------------------------------------------------------------------------------

write_task() {
  mkdir -p "$1/definitions/tasks/$2"
  cat >"$1/definitions/tasks/$2/task.toml" <<TOML
schema = 1
id = "$3"
goal = "$4"
kind = "pr-ship"
created = $(iso_now)
work_kind = "docs"

[[todos]]
id = "$(new_id)"
name = "implement"
TOML
}

# The github.toml with hosted_jobs <n> and health_actions <true|false>.
write_hosted() {
  cat >"$1/definitions/github/github.toml" <<TOML
schema = 1
trigger_kind = "build"

[switches]
dispatch = true
health_actions = $3

[caps]
hosted_jobs = $2

[tokens]
project = "PROJECT_TOKEN"
actions = "job"

[timing]
idle_exit_seconds = 10
start_grace_minutes = 1

[fan]
retries = 1
poll_seconds = 1
wait_minutes = 1
TOML
}

build_seed() {
  rm -rf "$SEED"
  mkdir -p "$SEED/definitions/lanes" "$SEED/definitions/github" "$SEED/definitions/profiles/runner" \
    "$SEED/definitions/workflows/spread-job" "$SEED/definitions/workflows/fix-note" \
    "$SEED/definitions/queues" "$SEED/definitions/pools"
  git init -q -b main "$SEED"
  printf '* text=auto\n' >"$SEED/.gitattributes"
  : >"$SEED/definitions/plan.md"
  PROJECT_ID=$(new_id)
  cat >"$SEED/definitions/project.toml" <<TOML
schema = 1
id = "$PROJECT_ID"
title = "Budget Demo"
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
goal = "Budget Demo"
kind = "other"
created = $(iso_now)
TOML
  local n
  for n in $(seq 1 "$TASKS"); do
    write_task "$SEED" "note-$n" "$(new_id)" "Write note $n"
  done
  cat >"$SEED/definitions/lanes/lanes.toml" <<TOML
schema = 1
owner = "top"

[[kind]]
name = "build"
runner = "$LABEL"
areas = false
rules = ["render"]
unattended = false
pulls = [{ queue = "fixes", workflow = "fix note", repo = "demo", base = "main" }]

[kind.binding]
pools = ["db"]

[rules.render]
work_kind = "docs"
state = ["ready", "in-progress"]
workflow = "spread job"
TOML
  cat >"$SEED/definitions/queues/queues.toml" <<'TOML'
schema = 1

[[queue]]
name = "fixes"
item = { reason = { type = "text" } }
TOML
  cat >"$SEED/definitions/pools/pools.toml" <<'TOML'
schema = 1

[[pool]]
name = "db"
kind = "slots"
size = 8
TOML
  write_hosted "$SEED" 20 false
  cat >"$SEED/definitions/profiles/runner/profile.toml" <<TOML
schema = 1
name = "runner"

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
TOML
  cat >"$SEED/definitions/workflows/spread-job/workflow.toml" <<'TOML'
schema = 1
name = "spread job"
description = "Render each page in a branch of its own"
start = "list"

[defaults]
agent = "claude"
model = "claude-haiku-5-5"
permission_mode = "acceptEdits"
allowed_tools = ["Write"]
max_turns = 5
max_minutes = 10
retries = 0

[nodes.list]
kind = "program"
purpose = "List the pages"
script = "list.py"
language = "python"
permissions = { commands = [], network = [], mcp = [] }
output = { pages = { type = "list", of = "text" } }
routes = [{ fan_out = { over = "pages", to = "render", spread = true } }]

[nodes.render]
kind = "agent"
purpose = "Render one page"
prompt = "render.md"
output = { summary = { type = "text" } }
routes = [{ to = "collect" }]

[nodes.collect]
kind = "program"
purpose = "Collect the pages"
join = { wait = "all" }
script = "collect.py"
language = "python"
permissions = { commands = [], network = [], mcp = [] }
output = { result = { type = "choice", values = ["ok"] } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
TOML
  printf 'Render the page.\n\nITEM: {{item}}\n' >"$SEED/definitions/workflows/spread-job/render.md"
  cat >"$SEED/definitions/workflows/spread-job/list.py" <<PY
import json
import os

with open(os.environ["BONGOS_RESULT"], "w") as out:
    json.dump({"pages": $(printf '"%s",' "${PAGES[@]}" | sed 's/^/[/; s/,$/]/')}, out)
PY
  cat >"$SEED/definitions/workflows/spread-job/collect.py" <<'PY'
import json
import os

with open(os.environ["BONGOS_RESULT"], "w") as out:
    json.dump({"result": "ok"}, out)
PY
  cat >"$SEED/definitions/workflows/fix-note/workflow.toml" <<'TOML'
schema = 1
name = "fix note"
description = "Hold the job while the fix is looked at"
start = "hold"

[nodes.hold]
kind = "program"
purpose = "Hold the job"
script = "hold.py"
language = "python"
permissions = { commands = [], network = [], mcp = [] }
output = { result = { type = "choice", values = ["ok"] } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
TOML
  cat >"$SEED/definitions/workflows/fix-note/hold.py" <<'PY'
import json
import os
import time

time.sleep(900)
with open(os.environ["BONGOS_RESULT"], "w") as out:
    json.dump({"result": "ok"}, out)
PY
  git -C "$SEED" add -A
  git -C "$SEED" "${GIT_ID[@]}" commit -qm "the budget demo project"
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

# Commits what <edit> does to a fresh checkout of the project's main and pushes it.
edit_project() {
  rm -rf "$EDIT"
  git clone -q "$BARE" "$EDIT"
  "$@"
  git -C "$EDIT" add -A
  git -C "$EDIT" "${GIT_ID[@]}" commit -qm "edit: $*"
  git -C "$EDIT" push -q origin HEAD:refs/heads/main
}
set_budget() { write_hosted "$EDIT" "$1" "$2"; }

# ---------------------------------------------------------------------------------------------
step "setup: a budget demo project handed over to github by keys, verified"
mkdir -p "$RUN/config-backup"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-105.json"
for home in "$HOME_ONE" "$HOME_JOB" "$HOME_PASS" "$HOME_WAIT" "$HOME_FIX"; do
  printf '[user]\n\tname = bongos\n\temail = bongos@example.invalid\n' >"$home/.gitconfig"
done
for home in "$HOME_JOB" "$HOME_PASS" "$HOME_WAIT" "$HOME_FIX"; do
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
mkdir -p "$RUN/no-bwrap-105"
printf '#!/bin/sh\necho "bwrap is not available in this scenario" >&2\nexit 1\n' >"$RUN/no-bwrap-105/bwrap"
chmod +x "$RUN/no-bwrap-105/bwrap"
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
cp "$RUN/config-backup/settings-105.json" "$SETTINGS_FILE"

FAKE_GH_DIR="$RUN/fake-gh-105"
FAKE_GH_LOG="$RUN/fake-gh-105.log"
FAKE_RUNNER_DIR="$RUN/fake-runner-105"
FAKE_NODE_DIR="$RUN/fake-node-105"
NODE_CALLS="$RUN/node-105.calls"
mkdir -p "$FAKE_GH_DIR" "$FAKE_RUNNER_DIR" "$FAKE_NODE_DIR" "$FAKE_GH_LOG.runs"
: >"$FAKE_GH_LOG"
: >"$FAKE_GH_LOG.dispatches"
: >"$NODE_CALLS"
# Scenario 96's fake gh, keeping a run for every workflow it starts: a lane run is named
# `bongos <kind>-<slot>` and a fan run `bongos fan <request> r<round>`, as the generated files name
# them; each start is also one JSON line in $FAKE_GH_LOG.dispatches. The scenario completes a run
# by rewriting its file.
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
    workflow = args[2]
    inputs = dict(value.split("=", 1) for flag_name, value in zip(args, args[1:]) if flag_name == "-f")
    counter = os.path.join(runs, "counter")
    number = int(open(counter).read()) + 1 if os.path.exists(counter) else 7000
    open(counter, "w").write(str(number))
    if workflow == "bongos-fan.yml":
        name = "bongos fan %s r%s" % (inputs.get("request"), inputs.get("round"))
    elif workflow.startswith("bongos-lane-"):
        name = "bongos %s-%s" % (workflow[len("bongos-lane-"):-len(".yml")], inputs.get("slot"))
    else:
        name = "bongos " + workflow
    run = {"id": number, "workflow": workflow, "status": "in_progress", "conclusion": None,
           "url": "https://example.invalid/runs/%d" % number,
           "created_at": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
           "name": name}
    json.dump(run, open(os.path.join(runs, "%d.json" % number), "w"))
    with open(LOG + ".dispatches", "a") as out:
        out.write(json.dumps({"workflow": workflow, "inputs": inputs, "run": number}) + "\n")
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
# The agent of the render node: every call that would render a page is logged, so a branch that
# ran on the lane job's own runner shows.
cat >"$FAKE_NODE_DIR/claude" <<'PY'
#!/usr/bin/env python3
import json, os, sys
args = sys.argv[1:]
if args[:1] == ["--version"]:
    print("2.1.400 (Claude Code)")
    sys.exit(0)
if args[:1] == ["--help"]:
    for flag in ["--print", "--output-format", "--verbose", "--model", "--permission-mode", "--allowedTools",
                 "--max-turns", "--json-schema", "--append-system-prompt-file", "--session-id",
                 "--resume", "--disallowedTools", "--max-budget-usd", "--settings", "--mcp-config"]:
        print("  %s <value>  a flag" % flag)
    sys.exit(0)
with open(os.environ["NODE_CALLS"], "a") as calls:
    calls.write(" ".join(args) + "\n")
sys.exit(1)
PY
chmod +x "$FAKE_GH_DIR/gh" "$FAKE_RUNNER_DIR/claude" "$FAKE_RUNNER_DIR/bwrap" "$FAKE_NODE_DIR/claude"

runner_env() {
  env -u DISPLAY -u WAYLAND_DISPLAY -u XDG_RUNTIME_DIR \
    PATH="$RUN/no-bwrap-105:$FAKE_NODE_DIR:$FAKE_GH_DIR:$PATH" FAKE_GH_LOG="$FAKE_GH_LOG" NODE_CALLS="$NODE_CALLS" \
    GITHUB_REPOSITORY="$SLUG" DEFAULT_BRANCH=main BONGOS_RUNNER_LABEL="$LABEL" \
    DEMO_TOKEN="$DEMO_TOKEN_VALUE" PROJECT_TOKEN="$PROJECT_TOKEN_VALUE" "$@"
}
VERIFY_CHECKOUT="$RUN/checkout-105-verify"
git clone -q "$BARE" "$VERIFY_CHECKOUT"
VERIFY_OUT=$(env -u DISPLAY -u WAYLAND_DISPLAY -u XDG_RUNTIME_DIR HOME="$HOME_JOB" \
  PATH="$FAKE_RUNNER_DIR:$FAKE_GH_DIR:$PATH" BONGOS_ENGINE_ID=hosted-verify BONGOS_RUNNER_LABEL="$LABEL" \
  GITHUB_REPOSITORY="$SLUG" DEFAULT_BRANCH=main FAKE_GH_LOG="$FAKE_GH_LOG" \
  DEMO_TOKEN="$DEMO_TOKEN_VALUE" PROJECT_TOKEN="$PROJECT_TOKEN_VALUE" \
  timeout 300 "$HEADLESS" github verify-job --project "$VERIFY_CHECKOUT" --nonce "smoke-105-$(new_id)" </dev/null 2>&1) ||
  fail "github verify-job failed: $VERIFY_OUT"
case "$(record_body hosted/verify)" in
  *"passed = true"*bongos-fan.yml*) ;;
  *) fail "hosted/verify did not pass with the fan file: $(record_body hosted/verify) ($VERIFY_OUT)" ;;
esac
say "smoke: the budget demo project is under github authority on $BARE and verified"

DISPATCHER_ENGINE_ID=$(sed -n 's/^ *BONGOS_ENGINE_ID: *//p' \
  "$BONGOS_ROOT/crates/bongos_hosted_model/src/golden/host_is_project/bongos-dispatch.yml")
[ -n "$DISPATCHER_ENGINE_ID" ] || fail "the golden dispatcher workflow sets no BONGOS_ENGINE_ID"
DISPATCH_N=0
PASS_OUT=""
# One dispatcher pass on a fresh clone; its text in $PASS_OUT.
dispatch_pass() {
  DISPATCH_N=$((DISPATCH_N + 1))
  local checkout="$RUN/checkout-105-dispatch-$DISPATCH_N"
  git clone -q "$BARE" "$checkout"
  PASS_OUT=$(runner_env HOME="$HOME_PASS" BONGOS_ENGINE_ID="$DISPATCHER_ENGINE_ID" \
    timeout 240 "$HEADLESS" github dispatch --project "$checkout" </dev/null 2>&1) ||
    fail "github dispatch failed: $PASS_OUT"
  rm -rf "$checkout"
}
# The dispatches since line <from> of the dispatch log: "lanes" (their count), "fan <request>"
# (the indexes started for it), or "order" (one workflow and request per line).
dispatched() {
  python3 -I - "$FAKE_GH_LOG.dispatches" "$@" <<'PY'
import json, sys
lines = [json.loads(line) for line in open(sys.argv[1]) if line.strip()][int(sys.argv[2]):]
what = sys.argv[3]
if what == "lanes":
    print(sum(1 for d in lines if d["workflow"].startswith("bongos-lane-")))
elif what == "fan":
    print(sum(len(json.loads(d["inputs"]["indexes"])) for d in lines
              if d["workflow"] == "bongos-fan.yml" and d["inputs"].get("request") == sys.argv[4]))
elif what == "rounds":
    print(" ".join(d["inputs"]["round"] for d in lines
                   if d["workflow"] == "bongos-fan.yml" and d["inputs"].get("request") == sys.argv[4]))
elif what == "order":
    for d in lines:
        if d["workflow"] == "bongos-fan.yml":
            print("%s r%s" % (d["inputs"]["request"], d["inputs"]["round"]))
PY
}
dispatch_mark() { wc -l <"$FAKE_GH_LOG.dispatches" | tr -d ' '; }
# Sets the run <id> (or every lane run with "lanes", every run with "all") to <status>.
set_runs() {
  python3 -I - "$FAKE_GH_LOG.runs" "$1" "$2" <<'PY'
import json, os, sys
directory, which, status = sys.argv[1:]
for name in os.listdir(directory):
    if not name.endswith(".json"):
        continue
    path = os.path.join(directory, name)
    run = json.load(open(path))
    if which == "all" or (which == "lanes" and run["workflow"].startswith("bongos-lane-")) or str(run["id"]) == which:
        run["status"] = status
        run["conclusion"] = "success" if status == "completed" else None
        json.dump(run, open(path, "w"))
PY
}
# A lane run the scenario makes as a lane job's own: <id> <slot> <status> [<workflow>]. The fan
# fixtures' drivers name another workflow, so no lane listing counts them as lane jobs.
lane_run_file() {
  printf '{"id": %s, "workflow": "%s", "status": "%s", "conclusion": null, "url": "https://example.invalid/runs/%s", "created_at": "%s", "name": "bongos build-%s"}\n' \
    "$1" "${4:-bongos-lane-build.yml}" "$3" "$1" "$(iso_now)" "$2" >"$FAKE_GH_LOG.runs/$1.json"
}
# Writes a fan request of <count> requested indexes, made <age> seconds ago by the lane run
# <driver>, as a lane job's run writes it; prints its id.
write_fan() {
  local id body
  read -r id body < <(python3 -I - "$1" "$2" "$3" "$LABEL" <<'PY'
import hashlib, json, struct, sys, time
count, age, driver, label = int(sys.argv[1]), int(sys.argv[2]), sys.argv[3], sys.argv[4]
head = hashlib.sha1(("head %d %d" % (count, age)).encode()).hexdigest()
fan = "render-%d" % count
parts = ["run-" + driver, "1", fan, "render", head]
encoded = b"".join(struct.pack(">Q", len(p.encode())) + p.encode() for p in parts)
request = "f" + hashlib.sha256(encoded).hexdigest()[:20]
items = json.dumps(["page %d" % i for i in range(count)])
def s(text):
    return json.dumps(text)
body = "\n".join([
    "run = %s" % s("run-" + driver), "attempt = 1", 'workflow = "spread job"', 'layer = "project"',
    "definition_commit = %s" % s("d" * 40), "fan = %s" % s(fan), 'node = "render"', "head = %s" % s(head),
    'repository = "demo"', "label = %s" % s(label), "created_at = %d" % (int(time.time()) - age),
    'class = "step"', 'branch_list = "pages"', "items = %s" % s(items), 'inputs = "{}"', 'upstream = "{}"',
    "indexes = [%s]" % ", ".join(['"requested"'] * count),
    "", "[driver]", "run_id = %s" % s(driver), "attempt = 1",
    "url = %s" % s("https://example.invalid/runs/" + driver), ""])
print(request, json.dumps(body))
PY
)
  # The id is the one the request's own fields give (run, attempt, fan, node, head), or the pass
  # skips it.
  write_record "hosted/fan-$id" "$(python3 -I -c 'import json, sys; print(json.loads(sys.argv[1]))' "$body")"
  echo "$id"
}

# ---------------------------------------------------------------------------------------------
step "20 then 40: lane starts and fan branches double, and the next round starts while one runs"
lane_run_file 6600 40 in_progress fan-driver-105.yml
WIDE=$(write_fan 32 300 6600)
[ "$(request_states "$WIDE" | wc -w)" = 32 ] || fail "the wide fan request did not read back: $(record_body "hosted/fan-$WIDE")"
MARK=$(dispatch_mark)
dispatch_pass
LANES_20=$(dispatched "$MARK" lanes)
FAN_20=$(dispatched "$MARK" fan "$WIDE")
[ "$LANES_20" -gt 0 ] || fail "the pass at 20 started no lane job: $PASS_OUT"
[ "$FAN_20" -gt 0 ] || fail "the pass at 20 started no branch of the wide fan: $PASS_OUT"
say "smoke: at hosted_jobs = 20 the pass started $LANES_20 lane jobs and $FAN_20 fan branches"
edit_project set_budget 40 false
dispatch_pass
LANES_40=$(dispatched "$MARK" lanes)
FAN_40=$(dispatched "$MARK" fan "$WIDE")
[ "$LANES_40" = $((LANES_20 * 2)) ] || fail "at 40 the lane jobs started are $LANES_40, not twice $LANES_20: $PASS_OUT"
[ "$FAN_40" = $((FAN_20 * 2)) ] || fail "at 40 the fan branches started are $FAN_40, not twice $FAN_20: $PASS_OUT"
[ "$(dispatched "$MARK" rounds "$WIDE")" = "1 2" ] ||
  fail "the wide fan's rounds are not 1 then 2: $(dispatched "$MARK" rounds "$WIDE") ($PASS_OUT)"
say "smoke: at hosted_jobs = 40 the totals doubled: $LANES_40 lane jobs, $FAN_40 fan branches; round 2 started while round 1 runs"

# ---------------------------------------------------------------------------------------------
step "40 then 10 with 30 live: nothing canceled, nothing new until fewer run"
LIVE=$(pass_field live)
[ -n "$LIVE" ] && [ "$LIVE" -ge 30 ] || fail "the pass record counts $LIVE live jobs, not 30 or more: $(record_body hosted/pass)"
edit_project set_budget 10 false
CANCELS=$(grep -c '^run cancel' "$FAKE_GH_LOG" || true)
MARK=$(dispatch_mark)
dispatch_pass
[ "$(dispatch_mark)" = "$MARK" ] || fail "the pass at 10 with $LIVE live started jobs: $PASS_OUT"
[ "$(grep -c '^run cancel' "$FAKE_GH_LOG" || true)" = "$CANCELS" ] || fail "the pass at 10 canceled a run: $(grep '^run cancel' "$FAKE_GH_LOG")"
say "smoke: at hosted_jobs = 10 with $LIVE live the pass started and canceled nothing"
# The jobs end: every lane run completes and the wide fan's run is gone; its request is cleaned up.
edit_project set_budget 10 true
set_runs all completed
MARK=$(dispatch_mark)
dispatch_pass
fan_gone() { [ -z "$(fan_records)" ]; }
fan_gone || fail "the wide fan's request was not cleaned up after its run ended: $(fan_records) ($PASS_OUT)"
AGAIN=$(dispatched "$MARK" lanes)
[ "$AGAIN" -gt 0 ] && [ "$AGAIN" -le 8 ] || fail "with every job ended the pass at 10 started $AGAIN lane jobs, not 1 to 8: $PASS_OUT"
say "smoke: once fewer ran, the pass at 10 started $AGAIN lane jobs again"

# ---------------------------------------------------------------------------------------------
step "a large fan first: it starts in part before a later small one, and its round 2 while round 1 runs"
drop_tasks() { git -C "$EDIT" rm -rq definitions/tasks; set_budget 20 true; }
edit_project drop_tasks
set_runs all completed
lane_run_file 6601 41 in_progress fan-driver-105.yml
LARGE=$(write_fan 12 240 6601)
SMALL=$(write_fan 2 120 6601)
MARK=$(dispatch_mark)
dispatch_pass
LARGE_1=$(dispatched "$MARK" fan "$LARGE")
[ "$LARGE_1" -gt 0 ] && [ "$LARGE_1" -lt 12 ] || fail "the large fan started $LARGE_1 of 12, not part of it: $PASS_OUT"
[ "$(dispatched "$MARK" fan "$SMALL")" = 0 ] || fail "the small fan started ahead of the large one: $PASS_OUT"
grep -q "fan request $SMALL waits" <<<"$PASS_OUT" || fail "the pass does not say the small fan waits: $PASS_OUT"
say "smoke: the large fan started $LARGE_1 of 12 and the small one waits"
STATUS_CHECKOUT="$RUN/checkout-105-status"
git clone -q "$BARE" "$STATUS_CHECKOUT"
# A read word of a checkout reads its running engine: one is started for it, as on a runner.
# It is not a runner's lane engine, so it carries no runner label.
status_env() { runner_env HOME="$HOME_PASS" BONGOS_ENGINE_ID="$DISPATCHER_ENGINE_ID" env -u BONGOS_RUNNER_LABEL "$@"; }
# Its lanes need not start (a fresh clone restores first): the host it starts is what is read.
STARTED_OUT=$(status_env timeout 120 "$HEADLESS" lanes start --project "$STATUS_CHECKOUT" </dev/null 2>&1) || true
STATUS_OUT=""
status_read() {
  STATUS_OUT=$(status_env timeout 120 "$HEADLESS" github status --project "$STATUS_CHECKOUT" </dev/null 2>&1)
}
poll 90 "github status to answer from the checkout's engine" status_read ||
  fail "github status failed: $STATUS_OUT (lanes start: $STARTED_OUT)"
status_env timeout 120 "$HEADLESS" host stop --now --project "$STATUS_CHECKOUT" </dev/null >/dev/null 2>&1 ||
  fail "the status engine did not stop"
edit_project set_budget 40 true
MARK=$(dispatch_mark)
dispatch_pass
[ "$(dispatched "$MARK" order)" = "$LARGE r2
$SMALL r1" ] || fail "at 40 the large fan's round 2 did not start ahead of the small fan's round 1: $(dispatched "$MARK" order) ($PASS_OUT)"
[ "$(dispatched "$MARK" fan "$LARGE")" = $((12 - LARGE_1)) ] || fail "the large fan's round 2 is not its rest: $PASS_OUT"
say "smoke: at 40 the large fan's round 2 started while round 1 runs, then the small fan"
set_runs all completed
dispatch_pass
fan_gone || fail "the fans were not cleaned up after their run ended: $(fan_records) ($PASS_OUT)"

# ---------------------------------------------------------------------------------------------
step "status: the budget, the shares, the order, the wait policy and the waits"
for line in "budget: 20 hosted jobs (caps.hosted_jobs)" "share build: rest" \
  "order: fixes, then finishes and release checks, then steps; oldest first" \
  "fan wait: keep waiting after 1 minutes (fan.wait_policy)" "waits: fan $SMALL (step"; do
  grep -qF -- "$line" <<<"$STATUS_OUT" || fail "github status does not show \"$line\": $STATUS_OUT"
done
say "smoke: github status shows the budget, the share of build, the order, the wait policy and the small fan's wait"

# ---------------------------------------------------------------------------------------------
step "wait policy: a fan past its wait under wait never runs on the job's runner"
add_render() { write_task "$EDIT" render-pages "$(new_id)" "Render the pages"; }
edit_project add_render
WAIT_CHECKOUT="$RUN/checkout-105-wait"
WAIT_OUT="$RUN/job-105-wait.out"
git clone -q "$BARE" "$WAIT_CHECKOUT"
WAIT_REAL=$(cd "$WAIT_CHECKOUT" && pwd -P)
lane_run_file 6700 42 in_progress
runner_env HOME="$HOME_WAIT" BONGOS_ENGINE_ID=hosted-build-42 \
  BONGOS_HOSTED_RUN_ID=6700 BONGOS_HOSTED_RUN_ATTEMPT=1 BONGOS_HOSTED_RUN_URL=https://example.invalid/runs/6700 \
  timeout 600 "$HEADLESS" github job --project "$WAIT_CHECKOUT" --kind build >"$WAIT_OUT" 2>&1 </dev/null &
WAIT_PID=$!
wait_running() { kill -0 "$WAIT_PID" 2>/dev/null; }
wait_placed() {
  [ -n "$(fan_records)" ] && return 0
  wait_running || fail "the job exited before its run placed the fan: $(cat "$WAIT_OUT")"
  return 1
}
poll 240 "the job's run to place its fan" wait_placed || fail "no fan request reached the remote: $(cat "$WAIT_OUT")"
waited_long() {
  grep -rqsE 'waited [0-9]+ minutes for a hosted job \(wait\)|still waits \(wait policy wait\)' "$HOME_WAIT" && return 0
  wait_running || fail "the job exited while its fan waited: $(cat "$WAIT_OUT")"
  return 1
}
poll 300 "the run to say its fan waited past fan.wait_minutes under wait" waited_long ||
  fail "the job never said its fan waited past its wait: $(cat "$WAIT_OUT")"
WAITING=$(fan_records | sed -n "s|^$STATE/hosted/fan-\(f[0-9a-f]*\)$|\1|p" | head -n1)
[ "$(request_states "$WAITING")" = "requested requested requested requested" ] ||
  fail "the waiting fan's indexes are not all requested: $(request_states "$WAITING")"
[ ! -s "$NODE_CALLS" ] || fail "a branch ran on the job's own runner: $(cat "$NODE_CALLS")"
job_tree() {
  local real=$1 root=$2 pid queue child
  queue="$root"
  for pid in $(pgrep -f -- '--engine-host' || true); do
    tr '\0' '\n' <"/proc/$pid/cmdline" 2>/dev/null | grep -qxF -- "$real" && queue="$queue $pid"
  done
  while [ -n "$queue" ]; do
    set -- $queue
    pid=$1
    shift
    queue="$*"
    echo "$pid"
    for child in $(pgrep -P "$pid" || true); do queue="$queue $child"; done
  done
}
hosts_of_gone() {
  local pid
  for pid in $(pgrep -f -- '--engine-host' || true); do
    if tr '\0' '\n' <"/proc/$pid/cmdline" 2>/dev/null | grep -qxF -- "$1"; then
      return 1
    fi
  done
  return 0
}
kill_job() {
  local pids
  pids=$(job_tree "$1" "$2" | sort -u | tr '\n' ' ')
  kill -KILL $pids 2>/dev/null || true
  wait "$2" 2>/dev/null || true
  poll 60 "every process of the job to be gone" hosts_of_gone "$1" || fail "the job's engine host survived the kill"
}
kill_job "$WAIT_REAL" "$WAIT_PID"
set_runs 6700 completed
say "smoke: request $WAITING waited past its wait under wait; no page ran on the job's runner"

# ---------------------------------------------------------------------------------------------
step "a fix wins its start, and the job of that start pulls it"
# A fix is pushed as a person pushes one, by `queue push` in a checkout: the command starts the
# checkout's engine (as `github status` did above), which writes the shared queue/fixes record.
PUSH_OUT=""
# The id of the pushed fix whose reason is $1, and its areas, from the remote record.
pushed_item() {
  python3 -I - "$1" "$(record_body queue/fixes)" <<'PY'
import sys, tomllib
text = sys.argv[2]
for entry in (tomllib.loads(text).get("items", []) if text.strip() else []):
    item = entry["item"]
    if item.get("fields", {}).get("reason") == sys.argv[1]:
        print(item["id"], ",".join(item.get("areas", [])))
PY
}
push_fix() {
  local reason=$1
  shift
  PUSH_OUT=$(status_env timeout 120 "$HEADLESS" queue push fixes --field "reason=$reason" "$@" \
    --project "$STATUS_CHECKOUT" </dev/null 2>&1) || fail "queue push of \"$reason\" failed: $PUSH_OUT"
  grep -q '^pushed item fixes#' <<<"$PUSH_OUT" || fail "queue push does not say it pushed: $PUSH_OUT"
  status_env timeout 120 "$HEADLESS" host stop --now --project "$STATUS_CHECKOUT" </dev/null >/dev/null 2>&1 ||
    fail "the engine of the push did not stop"
  [ -n "$(pushed_item "$reason")" ] || fail "the pushed fix \"$reason\" is not on the remote: $(record_body queue/fixes)"
}
push_fix "the note is wrong"
read -r FIX_ID FIX_AREAS <<<"$(pushed_item "the note is wrong")"
[ -z "$FIX_AREAS" ] || fail "the fix pushed with no areas carries $FIX_AREAS"
dispatch_pass
FIX_START=$(pass_field picks | awk -v id="$FIX_ID" '$3 == id { print $2; exit }')
[ -n "$FIX_START" ] || fail "no start of the pass carries the fix $FIX_ID as its pick: $(pass_field picks) ($PASS_OUT)"
FIX_RUN=$(python3 -I - "$FAKE_GH_LOG.dispatches" "$FIX_START" <<'PY'
import json, sys
runs = [json.loads(l)["run"] for l in open(sys.argv[1]) if l.strip()
        and json.loads(l)["workflow"] == "bongos-lane-build.yml" and json.loads(l)["inputs"].get("slot") == sys.argv[2]]
print(runs[-1] if runs else "")
PY
)
[ -n "$FIX_RUN" ] || fail "the pass dispatched no run for slot $FIX_START"
FIX_ENGINE="hosted-build-$FIX_START"
FIX_CHECKOUT="$RUN/checkout-105-fix"
FIX_OUT="$RUN/job-105-fix.out"
git clone -q "$BARE" "$FIX_CHECKOUT"
FIX_REAL=$(cd "$FIX_CHECKOUT" && pwd -P)
runner_env HOME="$HOME_FIX" BONGOS_ENGINE_ID="$FIX_ENGINE" \
  BONGOS_HOSTED_RUN_ID="$FIX_RUN" BONGOS_HOSTED_RUN_ATTEMPT=1 BONGOS_HOSTED_RUN_URL="https://example.invalid/runs/$FIX_RUN" \
  timeout 600 "$HEADLESS" github job --project "$FIX_CHECKOUT" --kind build >"$FIX_OUT" 2>&1 </dev/null &
FIX_PID=$!
item_holder() {
  python3 -I - "$1" "$(record_body queue/fixes)" <<'PY'
import sys, tomllib
text = sys.argv[2]
for entry in (tomllib.loads(text).get("items", []) if text.strip() else []):
    if entry["item"]["id"] == sys.argv[1]:
        print(entry.get("holder", ""))
PY
}
pool_engines() {
  record_body pool/db | python3 -I -c '
import sys, tomllib
text = sys.stdin.read()
print(" ".join(h["engine"] for h in (tomllib.loads(text).get("holds", []) if text.strip() else [])))
'
}
fix_pulled() {
  [ "$(item_holder "$FIX_ID")" = "$FIX_ENGINE" ] && return 0
  kill -0 "$FIX_PID" 2>/dev/null || fail "the fix job exited before it pulled the fix: $(cat "$FIX_OUT")"
  return 1
}
poll 240 "the job of slot $FIX_START to pull the fix it was started for" fix_pulled ||
  fail "the fix $FIX_ID is held by '$(item_holder "$FIX_ID")', not $FIX_ENGINE: $(cat "$FIX_OUT")"
say "smoke: the start of slot $FIX_START carried the fix as its pick and its job pulled that fix"

# ---------------------------------------------------------------------------------------------
step "dead hold: the killed job's hold of db is released with a record"
holds_db() {
  grep -qw -- "$FIX_ENGINE" <<<"$(pool_engines)" && return 0
  kill -0 "$FIX_PID" 2>/dev/null || fail "the fix job exited before it held db: $(cat "$FIX_OUT")"
  return 1
}
poll 120 "the fix job to hold the pool db" holds_db || fail "the fix job holds no db: $(pool_engines)"
kill_job "$FIX_REAL" "$FIX_PID"
set_runs "$FIX_RUN" completed
released_record() { git -C "$BARE" for-each-ref --format='%(refname)' "$STATE/hosted/released-db-$FIX_ENGINE-*" | head -n1; }
released() {
  dispatch_pass
  [ -n "$(released_record)" ]
}
poll 240 "a pass to release the dead job's hold of db" released ||
  fail "no pass released $FIX_ENGINE's hold of db: $(pool_engines) ($PASS_OUT)"
RELEASED=$(released_record)
RELEASED_BODY=$(record_body "${RELEASED#"$STATE/"}")
grep -q '^reason = ' <<<"$RELEASED_BODY" && grep -q '^run = ' <<<"$RELEASED_BODY" ||
  fail "the release record names no reason or run: $RELEASED_BODY"
! grep -qw -- "$FIX_ENGINE" <<<"$(pool_engines)" || fail "the pool db still holds $FIX_ENGINE: $(pool_engines)"
say "smoke: the dead job's hold was released with ${RELEASED#"$STATE/"}"

# ---------------------------------------------------------------------------------------------
step "areas: a fix waits for the started group that shares its area, then starts when it parks"
LEAF_ID=$(new_id)
add_group() {
  local dir="$EDIT/definitions/tasks/invoice-export"
  mkdir -p "$dir/tasks/export-step"
  cat >"$dir/task.toml" <<TOML
schema = 1
id = "$(new_id)"
goal = "Invoice export"
kind = "other"
work_kind = "docs"
created = $(iso_now)
TOML
  cat >"$dir/tasks/export-step/task.toml" <<TOML
schema = 1
id = "$LEAF_ID"
goal = "Export step"
kind = "pr-ship"
work_kind = "docs"
areas = ["billing"]
created = $(iso_now)

[[todos]]
id = "$(new_id)"
name = "implement"
TOML
}
edit_project add_group
# A hosted job of slot 9 works the leaf: its run is live and its claim on the remote is active.
lane_run_file 6800 9 in_progress
write_record "task/$LEAF_ID" 'engine = "hosted-build-9"
lane = "build-1"
runs_on = "bongos-smoke"
state = "active"

[run]
run_id = "6800"
attempt = 1
url = "https://example.invalid/runs/6800"'
push_fix "the totals are off" --areas billing
read -r AREA_FIX AREA_TAGS <<<"$(pushed_item "the totals are off")"
[ "$AREA_TAGS" = billing ] || fail "the fix pushed with --areas billing carries '$AREA_TAGS' on the remote"
say "smoke: queue push wrote the fix $AREA_FIX with its area billing to the remote"
dispatch_pass
grep -q "waits for task group Invoice export (area billing)" <<<"$PASS_OUT" ||
  fail "the pass does not say the fix waits for Invoice export: $PASS_OUT"
! pass_field picks | grep -qw -- "$AREA_FIX" || fail "the fix started while the group runs: $(pass_field picks)"
# The leaf's job halts and releases its claim, keeping the task halted: the group can no longer
# move.
write_record "task/$LEAF_ID" 'state = "halted"'
# The jobs the last pass started end without a task, so no live job is left idle to take the fix
# itself: the start that takes it is this pass's.
set_runs all completed
dispatch_pass
pass_field picks | grep -qw -- "$AREA_FIX" || fail "the fix $AREA_FIX did not start once the group parked: $(pass_field picks) ($PASS_OUT)"
say "smoke: the fix waited for Invoice export (area billing) and started once its leaf was halted"

set_runs all completed
cp "$RUN/config-backup/settings-105.json" "$SETTINGS_FILE"
