# Scenario for feature 96-fan-out-over-hosted-jobs: a spread fan-out. Sourced by script/bongos/smoke
# after the base flow (the app is quit, final.png exists), inside the bwrap sandbox, with set -euo
# pipefail, RUN, HOME, DISPLAY, the proxy and the helpers of lib.sh. Debug builds only. Modelled on
# scenario 65, whose project setup, hand over and run-time fake `gh` it reuses.
#
# Setup: a project, Spread Demo, with one hosted lane kind `build` (runner label bongos-smoke), its
# hosted settings with `caps.fan_out = 4` and a `[fan]` table, a runner profile, one declared code
# repository `demo` whose GitHub URL git maps to a local bare repository, and the workflow "spread
# job": a program node lists four pages, a per-item `fan_out` with `spread = true` runs the agent
# node `render` once per page (a fake `claude` commits one file per page), a program join collects
# them and the shipped merge brings the run into the task branch. A window adds the project from a
# bare repository and hands its authority over to GitHub by keys, as scenario 65 does. The user
# setting `github_lanes.fan_out` is named nowhere: it is on by its default.
#
# The stages run in this order and the run stops at the first that fails:
#   1. verify: `github verify-job` passes with the fan file served as generated; hosted/verify
#      hashes bongos-fan.yml too.
#   2. spread: the runner's `github job` takes the first task; its run places the fan (a request
#      record hosted/fan-<id> with four requested indexes and a head ref on the code repository).
#      The scenario, as the dispatcher, runs `github dispatch`: one run of bongos-fan.yml for round 1
#      with the indexes [0,1,2,3]. As the fan runner it runs `github branch` for indexes 0, 1 and 2
#      (each pushes its branch ref: three placed branches) and drops index 3's job; the fake gh then
#      says the round's run completed. The lane job's driver finds index 3 lost and marks it retry;
#      the next dispatch pass starts round 2 with [3], whose `github branch` pushes the fourth
#      placed branch. The join takes all four and the job exits 0 with the four pages on the task
#      branch.
#   3. nothing left: no hosted/fan-* record on the project remote and no refs/bongos/fan/ ref on the
#      code repository.
#   4. a cap of 2 holds the fan whole: with `caps.fan_out = 2` the spread limit is 2, so the second
#      task's four-page fan is placed not at all (no request, no fan dispatch) and runs whole inside
#      its run; its task branch's tree equals the first task's, the same definition run in the run.
# The scenario leaves the app quit and restores settings.json.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 96-fan-out-over-hosted-jobs skipped under BONGOS_STOCK=1: the stock run has no hosted lanes"
  return 0
fi

for tool in git python3 pgrep timeout; do
  command -v "$tool" >/dev/null || { echo "bongos: $tool is not installed; the scenario needs it" >&2; exit 1; }
done

fail() {
  echo "bongos: $*" >&2
  # The engine host logs of the runner homes, where a hosted job's engine says what it did.
  local log
  for log in $(find "$RUN"/home-96-* -name 'engine-host-*.log' 2>/dev/null); do
    echo "bongos: --- $log (tail)" >&2
    tail -n 40 "$log" >&2 || true
  done
  exit 1
}

HOME_ONE=$HOME
HOME_JOB="$RUN/home-96-job"
HOME_BRANCH="$RUN/home-96-branch"
mkdir -p "$HOME_JOB" "$HOME_BRANCH"

CONFIG_DIR="$HOME_ONE/$BONGOS_CONFIG_PATH"
SETTINGS_FILE="$CONFIG_DIR/settings.json"
LOGS_DIR="$HOME_ONE/${BONGOS_LOG_PATH%/*}"
DATA_DIR="${LOGS_DIR%/logs}"
SEED="$RUN/seed-96"
BARE="$RUN/remote-96/spread-demo.git"
CODE_BARE="$RUN/remote-96/demo.git"
CODE="$RUN/code-96/demo"
CODE_SLUG=bongos-smoke/demo
CODE_URL="https://github.com/$CODE_SLUG.git"
NOTE="$HOME_ONE/note-96.txt"
GIT_ID=(-c user.name=bongos -c user.email=bongos@example.invalid)
HEADLESS="$(dirname "$BONGOS_BIN")/bongos-headless"
ENGINE_ID=hosted-build-1
LABEL=bongos-smoke
SLUG=bongos/spread-demo
PAGES=(alpha bravo charlie delta)
DEMO_TOKEN_VALUE="demo-token-$(cat /proc/sys/kernel/random/uuid)"
PROJECT_TOKEN_VALUE="project-token-$(cat /proc/sys/kernel/random/uuid)"

# --- Input (as scenario 65) ------------------------------------------------------------------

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
task_owner() {
  local text
  text=$(git -C "$BARE" show "refs/bongos/state/v1/task/$1:record.toml" 2>/dev/null) || return 0
  python3 -I -c '
import sys, tomllib
body = tomllib.loads(sys.stdin.read()).get("body", "")
record = tomllib.loads(body) if isinstance(body, str) else body
print(record.get("engine", "") if record.get("lane") else "")
' <<<"$text"
}
# The fan request records on the project remote (hosted/fan-f<hex>), one id per line.
fan_requests() {
  git -C "$BARE" for-each-ref --format='%(refname)' refs/bongos/state/v1/hosted/ |
    sed -n 's|^refs/bongos/state/v1/hosted/fan-\(f[0-9a-f]*\)$|\1|p'
}
# Every fan record (requests and results) on the project remote.
fan_records() { git -C "$BARE" for-each-ref --format='%(refname)' 'refs/bongos/state/v1/hosted/fan-*'; }
# Every fan ref (heads and branches) on the code repository.
fan_refs() { git -C "$CODE_BARE" for-each-ref --format='%(refname)' refs/bongos/fan/; }
# The states of request <id>'s indexes, space-separated (requested, dispatched-<round>, retry, ...).
request_states() {
  local text
  text=$(git -C "$BARE" show "refs/bongos/state/v1/hosted/fan-$1:record.toml" 2>/dev/null) || return 0
  python3 -I -c '
import sys, tomllib
record = tomllib.loads(tomllib.loads(sys.stdin.read())["body"])
print(" ".join(record.get("indexes", [])))
' <<<"$text"
}
# The task branches of the code remote, one per line.
task_branches() { git -C "$CODE_BARE" for-each-ref --format='%(refname:short)' refs/heads/ | grep -vx main || true; }
# The task branch whose tree holds every page, empty when none does.
paged_branch() {
  local branch page
  for branch in $(task_branches); do
    for page in "${PAGES[@]}"; do
      git -C "$CODE_BARE" cat-file -e "$branch:pages/$page.txt" 2>/dev/null || continue 2
    done
    if [ -z "${1:-}" ] || [ "$branch" != "$1" ]; then
      echo "$branch"
      return 0
    fi
  done
}

# --- The project ---------------------------------------------------------------------------------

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

build_seed() {
  rm -rf "$SEED"
  mkdir -p "$SEED/definitions/lanes" "$SEED/definitions/github" "$SEED/definitions/profiles/runner" \
    "$SEED/definitions/workflows/spread-job"
  git init -q -b main "$SEED"
  printf '* text=auto\n' >"$SEED/.gitattributes"
  : >"$SEED/definitions/plan.md"
  PROJECT_ID=$(new_id)
  TASK_ID=$(new_id)
  cat >"$SEED/definitions/project.toml" <<TOML
schema = 1
id = "$PROJECT_ID"
title = "Spread Demo"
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
goal = "Spread Demo"
kind = "other"
created = $(iso_now)
TOML
  write_task "$SEED" render-pages "$TASK_ID" "Render the pages"
  cat >"$SEED/definitions/lanes/lanes.toml" <<TOML
schema = 1
owner = "top"

[[kind]]
name = "build"
runner = "$LABEL"
areas = false
rules = ["render"]
unattended = false

[rules.render]
work_kind = "docs"
state = ["ready", "in-progress"]
workflow = "spread job"
TOML
  cat >"$SEED/definitions/github/github.toml" <<'TOML'
schema = 1
trigger_kind = "build"

[switches]
dispatch = true

[caps]
fan_out = 4

[tokens]
project = "PROJECT_TOKEN"
actions = "job"

[timing]
idle_exit_seconds = 10

[fan]
retries = 1
poll_seconds = 1
TOML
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
routes = [{ to = "merge" }]

[nodes.merge]
kind = "program"
purpose = "Bring the run branch into the task branch"
use = "merge"
with = { style = "merge-commit" }
output = { result = { type = "choice", values = ["merged", "conflict"] } }
routes = [
  { when = { result = "merged" }, to = "done" },
  { when = { result = "conflict" }, to = "stuck" },
]

[ends.done]
kind = "success"

[ends.stuck]
kind = "failure"
reason = "merge conflict needs a hand"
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
  git -C "$SEED" add -A
  git -C "$SEED" "${GIT_ID[@]}" commit -qm "the spread demo project"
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
step "setup: a project with a spread fan-out, handed over to github by keys"
mkdir -p "$RUN/config-backup"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-96.json"
for home in "$HOME_ONE" "$HOME_JOB" "$HOME_BRANCH"; do
  printf '[user]\n\tname = bongos\n\temail = bongos@example.invalid\n' >"$home/.gitconfig"
done
for home in "$HOME_JOB" "$HOME_BRANCH"; do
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
mkdir -p "$RUN/no-bwrap-96"
printf '#!/bin/sh\necho "bwrap is not available in this scenario" >&2\nexit 1\n' >"$RUN/no-bwrap-96/bwrap"
chmod +x "$RUN/no-bwrap-96/bwrap"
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
cp "$RUN/config-backup/settings-96.json" "$SETTINGS_FILE"
say "smoke: the spread demo project is under github authority on $BARE"

# ---------------------------------------------------------------------------------------------
step "verify: github verify-job passes with the fan file"
FAKE_GH_DIR="$RUN/fake-gh-96"
FAKE_GH_LOG="$RUN/fake-gh-96.log"
FAKE_RUNNER_DIR="$RUN/fake-runner-96"
FAKE_NODE_DIR="$RUN/fake-node-96"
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
# The agent the render node runs: it writes and commits pages/<page>.txt for the page its prompt
# names and answers the node's typed output.
cat >"$FAKE_NODE_DIR/claude" <<'PY'
#!/usr/bin/env python3
import json, os, re, subprocess, sys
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
if "-p" not in args and "--print" not in args:
    sys.exit(1)
def value(name):
    return args[args.index(name) + 1] if name in args else None
session = value("--session-id") or value("--resume") or "00000000-0000-4000-8000-000960000001"
prompt = sys.stdin.read() if not sys.stdin.isatty() else ""
page = re.search(r"ITEM: (\S+)", prompt).group(1)
os.makedirs("pages", exist_ok=True)
with open(os.path.join("pages", page + ".txt"), "w") as out:
    out.write("rendered " + page + "\n")
for git in (["add", "pages"], ["-c", "user.name=bongos", "-c", "user.email=bongos@example.invalid",
                               "commit", "-qm", "render " + page]):
    subprocess.run(["git"] + git, capture_output=True)
def emit(event):
    print(json.dumps(event), flush=True)
emit({"type": "system", "subtype": "init", "cwd": os.getcwd(), "session_id": session,
      "tools": ["Write", "StructuredOutput"], "mcp_servers": [], "model": "claude-haiku-5-5",
      "permissionMode": "acceptEdits", "claude_code_version": "2.1.400"})
output = {"summary": "rendered " + page}
emit({"type": "result", "subtype": "success", "is_error": False, "num_turns": 1, "total_cost_usd": 0.0,
      "session_id": session, "permission_denials": [],
      "usage": {"input_tokens": 10, "output_tokens": 5, "cache_creation_input_tokens": 0,
                "cache_read_input_tokens": 0},
      "result": json.dumps(output), "structured_output": output})
PY
chmod +x "$FAKE_RUNNER_DIR/claude" "$FAKE_RUNNER_DIR/bwrap" "$FAKE_NODE_DIR/claude"
VERIFY_CHECKOUT="$RUN/checkout-96-verify"
git clone -q "$BARE" "$VERIFY_CHECKOUT"
VERIFY_OUT=$(env -u DISPLAY -u WAYLAND_DISPLAY -u XDG_RUNTIME_DIR HOME="$HOME_JOB" \
  PATH="$FAKE_RUNNER_DIR:$FAKE_GH_DIR:$PATH" BONGOS_ENGINE_ID=hosted-verify BONGOS_RUNNER_LABEL="$LABEL" \
  GITHUB_REPOSITORY="$SLUG" DEFAULT_BRANCH=main FAKE_GH_LOG="$FAKE_GH_LOG" \
  DEMO_TOKEN="$DEMO_TOKEN_VALUE" PROJECT_TOKEN="$PROJECT_TOKEN_VALUE" \
  timeout 300 "$HEADLESS" github verify-job --project "$VERIFY_CHECKOUT" --nonce "smoke-96-$(new_id)" </dev/null 2>&1) ||
  fail "github verify-job failed: $VERIFY_OUT (gh calls: $(cat "$FAKE_GH_LOG"))"
VERIFIED=$(git -C "$BARE" show refs/bongos/state/v1/hosted/verify:record.toml 2>/dev/null | python3 -I -c '
import sys, tomllib
record = tomllib.loads(tomllib.loads(sys.stdin.read())["body"])
print(record.get("passed", False), " ".join(sorted(record.get("hashes", {}))))
')
case "$VERIFIED" in
  True*bongos-fan.yml*) ;;
  *) fail "hosted/verify did not pass with the fan file: $VERIFIED ($VERIFY_OUT)" ;;
esac
say "smoke: github verify-job passed and hashed the fan file: $VERIFIED"

# ---------------------------------------------------------------------------------------------
step "spread: four placed branches, one lost and retried, joined"
# The processes of the runner and of the fan's branch jobs: the node's agent first on PATH, and no
# working bwrap, so the agent runs unconfined as in scenario 65's job.
runner_env() {
  env -u DISPLAY -u WAYLAND_DISPLAY -u XDG_RUNTIME_DIR HOME="$HOME_JOB" \
    PATH="$RUN/no-bwrap-96:$FAKE_NODE_DIR:$FAKE_GH_DIR:$PATH" FAKE_GH_LOG="$FAKE_GH_LOG" \
    GITHUB_REPOSITORY="$SLUG" DEFAULT_BRANCH=main BONGOS_RUNNER_LABEL="$LABEL" \
    DEMO_TOKEN="$DEMO_TOKEN_VALUE" PROJECT_TOKEN="$PROJECT_TOKEN_VALUE" "$@"
}
# The lane job's own run, live at the provider, so the dispatcher's cleanup leaves its fans alone.
lane_run_file() {
  printf '{"id": %s, "workflow": "bongos-lane-build.yml", "status": "%s", "conclusion": null, "url": "https://example.invalid/runs/%s", "created_at": "%s", "name": "bongos build-1"}\n' \
    "$1" "$2" "$1" "$(iso_now)" >"$FAKE_GH_LOG.runs/$1.json"
}
DISPATCHER_ENGINE_ID=$(sed -n 's/^ *BONGOS_ENGINE_ID: *//p' \
  "$BONGOS_ROOT/crates/bongos_hosted_model/src/golden/host_is_project/bongos-dispatch.yml")
[ -n "$DISPATCHER_ENGINE_ID" ] || fail "the golden dispatcher workflow sets no BONGOS_ENGINE_ID"
DISPATCH_N=0
dispatch_pass() {
  DISPATCH_N=$((DISPATCH_N + 1))
  local checkout="$RUN/checkout-96-dispatch-$DISPATCH_N"
  git clone -q "$BARE" "$checkout"
  runner_env HOME="$HOME_BRANCH" BONGOS_ENGINE_ID="$DISPATCHER_ENGINE_ID" \
    timeout 240 "$HEADLESS" github dispatch --project "$checkout" </dev/null
}
BRANCH_N=0
# Runs `github branch` for <request> <round> <index> as one matrix job of the fan workflow: a fresh
# clone of the project, the job's engine id, its role and its run.
branch_job() {
  BRANCH_N=$((BRANCH_N + 1))
  local checkout="$RUN/checkout-96-branch-$BRANCH_N" run_id
  run_id=$(fan_run_id "$1" "$2")
  git clone -q "$BARE" "$checkout"
  runner_env HOME="$HOME_BRANCH" BONGOS_ENGINE_ID="hosted-branch-$1-$3" BONGOS_HOSTED_ROLE=branch \
    BONGOS_HOSTED_RUN_ID="$run_id" BONGOS_HOSTED_RUN_ATTEMPT=1 BONGOS_HOSTED_RUN_URL="https://example.invalid/runs/$run_id" \
    timeout 300 "$HEADLESS" github branch --project "$checkout" --request "$1" --round "$2" --index "$3" </dev/null
}
# The id of the fake gh's run of round <round> of request <request>.
fan_run_id() {
  python3 -I - "$FAKE_GH_LOG.runs" "bongos fan $1 r$2" <<'PY'
import json, os, sys
for name in sorted(os.listdir(sys.argv[1])):
    run = json.load(open(os.path.join(sys.argv[1], name)))
    if run.get("name") == sys.argv[2]:
        print(run["id"])
PY
}
complete_run() {
  python3 -I - "$FAKE_GH_LOG.runs/$1.json" <<'PY'
import json, sys
run = json.load(open(sys.argv[1]))
run.update(status="completed", conclusion="success")
json.dump(run, open(sys.argv[1], "w"))
PY
}
# The fan dispatches the fake gh was asked for, as "<request> <round> <indexes>" lines.
fan_dispatches() {
  sed -n 's/^workflow run bongos-fan.yml .* -f request=\([^ ]*\) -f round=\([^ ]*\) -f indexes=\([^ ]*\) .*$/\1 \2 \3/p' "$FAKE_GH_LOG"
}

JOB_CHECKOUT="$RUN/checkout-96-job"
JOB_OUT="$RUN/job-96.out"
JOB_ERR="$RUN/job-96.err"
git clone -q "$BARE" "$JOB_CHECKOUT"
lane_run_file 6600 in_progress
runner_env BONGOS_ENGINE_ID="$ENGINE_ID" \
  BONGOS_HOSTED_RUN_ID=6600 BONGOS_HOSTED_RUN_ATTEMPT=1 BONGOS_HOSTED_RUN_URL=https://example.invalid/runs/6600 \
  timeout 540 "$HEADLESS" github job --project "$JOB_CHECKOUT" --kind build >"$JOB_OUT" 2>"$JOB_ERR" </dev/null &
JOB_PID=$!
job_running() { kill -0 "$JOB_PID" 2>/dev/null; }
placed() {
  [ -n "$(fan_requests)" ] && return 0
  job_running || fail "github job exited before its run placed the fan: $(cat "$JOB_OUT") $(cat "$JOB_ERR")"
  return 1
}
poll 240 "the job's run to place its fan (a hosted/fan request on the remote)" placed ||
  fail "no fan request reached the remote (task owner: $(task_owner "$TASK_ID")): $(cat "$JOB_OUT")"
REQUEST=$(fan_requests)
[ "$(wc -l <<<"$REQUEST")" = 1 ] || fail "more than one fan request: $REQUEST"
[ "$(request_states "$REQUEST")" = "requested requested requested requested" ] ||
  fail "the request does not hold four requested indexes: $(request_states "$REQUEST")"
git -C "$CODE_BARE" rev-parse -q --verify "refs/bongos/fan/$REQUEST/head" >/dev/null ||
  fail "the fan's head ref is not on the code repository: $(fan_refs)"
say "smoke: the run placed request $REQUEST with four indexes and its head ref"

PASS_OUT=$(dispatch_pass 2>&1) || fail "github dispatch failed: $PASS_OUT (gh calls: $(cat "$FAKE_GH_LOG"))"
[ "$(fan_dispatches)" = "$REQUEST 1 [0,1,2,3]" ] ||
  fail "the pass did not start round 1 with the four indexes: $(fan_dispatches) ($PASS_OUT)"
[ "$(request_states "$REQUEST")" = "dispatched-1 dispatched-1 dispatched-1 dispatched-1" ] ||
  fail "the request's indexes are not dispatched to round 1: $(request_states "$REQUEST")"
for index in 0 1 2; do
  BRANCH_OUT=$(branch_job "$REQUEST" 1 "$index" 2>&1) || fail "github branch $index failed: $BRANCH_OUT"
  git -C "$CODE_BARE" rev-parse -q --verify "refs/bongos/fan/$REQUEST/branch-$index-r1" >/dev/null ||
    fail "branch $index pushed no branch ref: $(fan_refs) ($BRANCH_OUT)"
done
say "smoke: branches 0, 1 and 2 ran and pushed their refs; the job of index 3 is dropped"
complete_run "$(fan_run_id "$REQUEST" 1)"
retried() {
  [ "$(request_states "$REQUEST")" = "dispatched-1 dispatched-1 dispatched-1 retry" ] && return 0
  job_running || fail "github job exited before index 3 was retried: $(cat "$JOB_OUT") $(cat "$JOB_ERR")"
  return 1
}
poll 120 "the driver to mark the lost index 3 retry" retried ||
  fail "index 3 was not marked retry: $(request_states "$REQUEST")"
AGAIN_OUT=$(dispatch_pass 2>&1) || fail "the second github dispatch failed: $AGAIN_OUT"
[ "$(fan_dispatches | tail -n 1)" = "$REQUEST 2 [3]" ] ||
  fail "the second pass did not start round 2 with index 3: $(fan_dispatches) ($AGAIN_OUT)"
BRANCH_OUT=$(branch_job "$REQUEST" 2 3 2>&1) || fail "github branch 3 of round 2 failed: $BRANCH_OUT"
git -C "$CODE_BARE" rev-parse -q --verify "refs/bongos/fan/$REQUEST/branch-3-r2" >/dev/null ||
  fail "the retried branch pushed no branch ref: $(fan_refs) ($BRANCH_OUT)"
complete_run "$(fan_run_id "$REQUEST" 2)"
say "smoke: index 3 was retried in round 2: four placed branches"
job_done() { ! job_running; }
poll 300 "github job to join the branches and exit" job_done || fail "github job did not exit: $(cat "$JOB_OUT")"
JOB_CODE=0
wait "$JOB_PID" || JOB_CODE=$?
[ "$JOB_CODE" = 0 ] || fail "github job exited $JOB_CODE: $(cat "$JOB_OUT") $(cat "$JOB_ERR")"
SPREAD_BRANCH=$(paged_branch)
[ -n "$SPREAD_BRANCH" ] || fail "no task branch holds the four pages (branches: $(task_branches | tr '\n' ' ')): $(cat "$JOB_OUT")"
SPREAD_TREE=$(git -C "$CODE_BARE" rev-parse "$SPREAD_BRANCH^{tree}")
for page in "${PAGES[@]}"; do
  [ "$(git -C "$CODE_BARE" show "$SPREAD_BRANCH:pages/$page.txt")" = "rendered $page" ] ||
    fail "the joined page $page is not the branch's: $(git -C "$CODE_BARE" show "$SPREAD_BRANCH:pages/$page.txt")"
done
say "smoke: the join took the four branches: $SPREAD_BRANCH at tree $SPREAD_TREE"

# ---------------------------------------------------------------------------------------------
step "nothing left: no fan request, result or ref after the run"
records_gone() { [ -z "$(fan_records)" ] && [ -z "$(fan_refs)" ]; }
poll 60 "the fan's records and refs to be deleted" records_gone ||
  fail "the fan left records or refs: $(fan_records) $(fan_refs)"
say "smoke: no hosted/fan record on the project remote and no refs/bongos/fan ref on the code repository"

# ---------------------------------------------------------------------------------------------
step "a cap of 2 holds the fan whole: the four pages run inside the run, as the same tree"
EDIT="$RUN/edit-96"
git clone -q "$BARE" "$EDIT"
SECOND_ID=$(new_id)
write_task "$EDIT" render-again "$SECOND_ID" "Render the pages again"
python3 -I - "$EDIT/definitions/github/github.toml" <<'PY'
import sys
path = sys.argv[1]
text = open(path).read().replace("[caps]\nfan_out = 4\n", "[caps]\nfan_out = 2\n", 1)
open(path, "w").write(text)
PY
grep -qx 'fan_out = 2' "$EDIT/definitions/github/github.toml" || fail "the cap edit did not apply"
git -C "$EDIT" add -A
git -C "$EDIT" "${GIT_ID[@]}" commit -qm "a second task and a fan-out cap of 2"
git -C "$EDIT" push -q origin HEAD:refs/heads/main
FAN_RUNS_BEFORE=$(fan_dispatches | wc -l)
INSIDE_CHECKOUT="$RUN/checkout-96-inside"
git clone -q "$BARE" "$INSIDE_CHECKOUT"
lane_run_file 6601 in_progress
INSIDE_OUT="$RUN/job-96-inside.out"
INSIDE_ERR="$RUN/job-96-inside.err"
runner_env BONGOS_ENGINE_ID="$ENGINE_ID" \
  BONGOS_HOSTED_RUN_ID=6601 BONGOS_HOSTED_RUN_ATTEMPT=1 BONGOS_HOSTED_RUN_URL=https://example.invalid/runs/6601 \
  timeout 400 "$HEADLESS" github job --project "$INSIDE_CHECKOUT" --kind build >"$INSIDE_OUT" 2>"$INSIDE_ERR" </dev/null &
INSIDE_PID=$!
inside_done() {
  [ -z "$(fan_requests)" ] || fail "the capped fan was placed: $(fan_requests)"
  ! kill -0 "$INSIDE_PID" 2>/dev/null
}
poll 360 "the capped job to run its fan inside and exit" inside_done || fail "the capped job did not exit: $(cat "$INSIDE_OUT")"
INSIDE_CODE=0
wait "$INSIDE_PID" || INSIDE_CODE=$?
[ "$INSIDE_CODE" = 0 ] || fail "the capped job exited $INSIDE_CODE: $(cat "$INSIDE_OUT") $(cat "$INSIDE_ERR")"
[ "$(fan_dispatches | wc -l)" = "$FAN_RUNS_BEFORE" ] || fail "a fan round was dispatched for the capped fan: $(fan_dispatches)"
[ -z "$(fan_records)" ] && [ -z "$(fan_refs)" ] || fail "the capped fan left records or refs: $(fan_records) $(fan_refs)"
INSIDE_BRANCH=$(paged_branch "$SPREAD_BRANCH")
[ -n "$INSIDE_BRANCH" ] || fail "the capped run's task branch does not hold the four pages (branches: $(task_branches | tr '\n' ' '))"
INSIDE_TREE=$(git -C "$CODE_BARE" rev-parse "$INSIDE_BRANCH^{tree}")
[ "$INSIDE_TREE" = "$SPREAD_TREE" ] ||
  fail "the spread join's tree $SPREAD_TREE differs from the in-run tree $INSIDE_TREE: $(git -C "$CODE_BARE" diff --stat "$SPREAD_BRANCH" "$INSIDE_BRANCH")"
say "smoke: with caps.fan_out = 2 nothing was placed; $INSIDE_BRANCH ran the four pages inside its run, at the spread join's tree $SPREAD_TREE"
