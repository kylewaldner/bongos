# Scenario for feature 69-step-pipelining. Sourced by script/bongos/smoke after the base flow (the
# app is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME,
# DISPLAY, the proxy and the helpers of lib.sh. Debug builds only. Modelled on scenarios 48 and 67
# (the project, the lanes, the host) and 53 (the fake headless Claude, the fake `gh`). The switch
# off is scenario 69-step-pipelining-off.
#
# Setup: `"base_keymap": "Emacs"`, one code repository $HOME/src/storefront, a fake headless Claude
# (`chats.agents.claude.command`: no model runs) and a fake `gh` first on PATH that logs each call.
# `lanes.pipelining` is named nowhere: it is on by default, and the project's lane table says
# `[pipeline] enabled = true`. The project "Relay" has two chains of pull-request tasks under the
# groups Stack and Fork, and two `build` lanes running the workflow "pipeline job" (one agent node,
# then the shipped `merge` node):
#   Stack:  Alpha -> Bravo -> Charlie  (`after` the one before, unblocked at merged)
#   Fork:   Delta -> Echo
# Alpha and Delta are in review (their implement todo is done and their pull request is open); each
# has a branch and a worktree from `task: start` and one commit. Bravo, Charlie and Echo wait on
# their parent. The fake Claude holds the goals named in $SCRATCH/hold, runs the work-ahead hook of
# its settings file (the program of the engine host, as the real CLI would) at its stop, and logs
# each call.
#   1. Works ahead: Bravo and Echo each start on a lane while Alpha and Delta are in review: a
#      work-ahead record names the parent, the task records `work_ahead_parent`, Bravo's branch
#      holds Alpha's commit. Charlie waits: the dry run refuses it with "the parent is not in
#      review". The Lanes view shows the markers (a screenshot).
#   2. A review fix: a commit on Alpha's branch while Bravo's agent runs is handed to the running
#      node (history line); the agent's stop hook merges it and tells the agent (the hook's answer
#      names the commit and its file); Bravo's branch ends up holding the fix.
#   3. Parent changed: `task: drop` on Delta; Echo's record becomes parent-changed, its history says
#      so, and the Lanes view shows the marker (a screenshot).
#   4. Landing: `task: complete` on Alpha. Bravo's `work_ahead_parent` clears, its history says it
#      is based on main, its record is gone, and the fake `gh` is asked to retarget its pull request
#      (12) to main. Charlie, refused until Bravo's own parent is done, is then worked ahead of Bravo.
# The scenario leaves the app and the host stopped and restores settings.json.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 69-step-pipelining skipped under BONGOS_STOCK=1: the stock run has no lanes"
  return 0
fi

for tool in git python3 find awk; do
  command -v "$tool" >/dev/null || { echo "bongos: $tool is not installed; the scenario needs it" >&2; exit 1; }
done

fail() {
  echo "bongos: $*" >&2
  exit 1
}

CONFIG_DIR="$HOME/$BONGOS_CONFIG_PATH"
SETTINGS_FILE="$CONFIG_DIR/settings.json"
LOGS_DIR="$HOME/${BONGOS_LOG_PATH%/*}"
DATA_DIR="${LOGS_DIR%/logs}"
PROJECTS="$DATA_DIR/projects"
PROJ="$PROJECTS/relay"
REPO="$PROJ/repository"
CODE="$HOME/src/storefront"
SEED="$RUN/seed-69"
BARE="$RUN/remote-69/relay.git"
SCRATCH="$RUN/lanes-69"
GH_LOG="$SCRATCH/gh-calls.log"
CALLS="$SCRATCH/claude-calls.jsonl"
GIT_ID=(-c user.name=bongos -c user.email=bongos@example.invalid)

# --- Input -----------------------------------------------------------------------------------

wkeys() { act keys ctrl+c w "$@"; }
lkeys() { act keys ctrl+c f shift+l "$@"; }

choose() {
  act type_text "$1"
  act keys Return
}

palette() {
  act keys ctrl+shift+p
  choose "$1"
}

# The click goes to the left editor pane: the base flow leaves a terminal in the right pane, which would take the keys.
focus_center() {
  local WINDOW X Y WIDTH HEIGHT SCREEN
  eval "$(xdo getwindowgeometry --shell "$WIN")"
  xdo mousemove --window "$WIN" $((WIDTH / 4)) $((HEIGHT / 3)) click 1
  wait_for_settled
}

launch_drawn() {
  launch "$@"
  wait_for_window
  poll 60 "a rendered frame" ui_rendered
  wait_for_settled
}

# --- The command line, with no display -------------------------------------------------------------

BONGOS_CLI=${BONGOS_CLI:-$(dirname "$BONGOS_BIN")/cli}
CLI_OUT="$RUN/cli-69.out"
CLI_ERR="$RUN/cli-69.err"
CLI_CODE=0

cli() {
  CLI_CODE=0
  env -u DISPLAY -u WAYLAND_DISPLAY "$BONGOS_CLI" "$@" >"$CLI_OUT" 2>"$CLI_ERR" || CLI_CODE=$?
}

cli_ok() {
  cli "$@"
  [ "$CLI_CODE" = 0 ] || fail "bongos $* exited $CLI_CODE: $(cat "$CLI_ERR") $(cat "$CLI_OUT")"
}

status_json() { cli lanes status --json; [ "$CLI_CODE" = 0 ]; }

# lane_field <lane id> <field>: the field of a lane in the last `status --json`, empty for null.
lane_field() {
  python3 -I - "$CLI_OUT" "$1" "$2" <<'PY'
import json, sys
doc = json.load(open(sys.argv[1]))
for lane in doc["lanes"]:
    if lane["id"] == sys.argv[2]:
        value = lane.get(sys.argv[3])
        print("" if value is None else value)
        break
PY
}

# lane_with_task <task id>: the lane whose live run, in the last `status --json`, works the task.
lane_with_task() {
  python3 -I - "$CLI_OUT" "$PROJ/files" "$1" <<'PY'
import json, pathlib, sys, tomllib
doc = json.load(open(sys.argv[1]))
for lane in doc["lanes"]:
    run = lane.get("run")
    if not run:
        continue
    for record in pathlib.Path(sys.argv[2]).glob("*/runs/" + run + "/run.toml"):
        if tomllib.loads(record.read_text()).get("task_id") == sys.argv[3]:
            print(lane["id"])
            sys.exit(0)
sys.exit(1)
PY
}
task_runs_on_a_lane() { status_json && lane_with_task "$1" >/dev/null; }

# runs_of <task id>: how many run records name the task.
runs_of() {
  python3 -I - "$PROJ/files" "$1" <<'PY'
import pathlib, sys, tomllib
count = 0
for record in pathlib.Path(sys.argv[1]).glob("*/runs/*/run.toml"):
    if tomllib.loads(record.read_text()).get("task_id") == sys.argv[2]:
        count += 1
print(count)
PY
}
has_run() { [ "$(runs_of "$1")" -gt 0 ]; }

HOST_FILE="$PROJ/state/host.json"
host_json() {
  python3 -I - "$HOST_FILE" "$1" <<'PY'
import json, sys
doc = json.load(open(sys.argv[1]))
print(doc.get(sys.argv[2], ""))
PY
}
host_mode_is() { [ -f "$HOST_FILE" ] && [ "$(host_json mode)" = "$1" ]; }
pid_is_gone() { ! kill -0 "$1" 2>/dev/null; }

lanes_started() { cli lanes start; [ "$CLI_CODE" = 0 ]; }

start_host() {
  poll 60 "lanes start to be taken" lanes_started || fail "lanes start: $(cat "$CLI_ERR") $(cat "$CLI_OUT")"
  host_mode_is host || fail "host.json does not say host: $(cat "$HOST_FILE")"
  HOST_PID=$(host_json pid)
}

stop_host() {
  cli_ok host stop --now
  poll 60 "the host to exit" pid_is_gone "$HOST_PID" || fail "the host $HOST_PID did not exit"
}

# --- The state store -------------------------------------------------------------------------------

STATE_DB="$PROJ/state/state.db"

# state_field <task id> <key>: a key of the task's row in the state store; empty when it has none.
state_field() {
  python3 -I - "$STATE_DB" "$1" "$2" <<'PY'
import sqlite3, sys, tomllib
db = sqlite3.connect("file:" + sys.argv[1] + "?mode=ro", uri=True)
row = db.execute("select state_toml from tasks where id = ?", (sys.argv[2],)).fetchone()
print(tomllib.loads(row[0]).get(sys.argv[3], "") if row else "")
PY
}

# history_has <task id> <text>
history_has() {
  python3 -I - "$STATE_DB" "$1" "$2" <<'PY'
import sqlite3, sys
db = sqlite3.connect("file:" + sys.argv[1] + "?mode=ro", uri=True)
for (entry,) in db.execute("select entry_toml from history where task_id = ?", (sys.argv[2],)):
    if sys.argv[3] in entry:
        sys.exit(0)
sys.exit(1)
PY
}

# todo_is_done <task id> <todo id>: the todo is done in the state store.
todo_is_done() {
  python3 -I - "$STATE_DB" "$1" "$2" <<'PY'
import sqlite3, sys
db = sqlite3.connect("file:" + sys.argv[1] + "?mode=ro", uri=True)
row = db.execute("select state from todos where task_id = ? and todo_id = ?", (sys.argv[2], sys.argv[3])).fetchone()
sys.exit(0 if row and row[0] == "done" else 1)
PY
}

# ahead_record <task id>: the work-ahead record of the task, as stored; fails when there is none.
ahead_record() {
  python3 -I - "$STATE_DB" "$1" <<'PY'
import sqlite3, sys
db = sqlite3.connect("file:" + sys.argv[1] + "?mode=ro", uri=True)
row = db.execute("select value_toml from kv where namespace = 'lanes' and key = ?", ("workahead/" + sys.argv[2],)).fetchone()
if row is None:
    sys.exit(1)
print(row[0])
PY
}
no_ahead_record() { ! ahead_record "$1" >/dev/null; }
any_ahead_record() {
  python3 -I - "$STATE_DB" <<'PY'
import sqlite3, sys
db = sqlite3.connect("file:" + sys.argv[1] + "?mode=ro", uri=True)
sys.exit(0 if db.execute("select 1 from kv where namespace = 'lanes' and key like 'workahead/%'").fetchone() else 1)
PY
}

# A project row of the Work view, to know the project is loaded in the window.
VIEW_FILE="$LOGS_DIR/work-view.txt"

dump_view() {
  rm -f "$VIEW_FILE"
  palette "work: dump view"
  assert_file "$VIEW_FILE"
}

breadcrumb() { head -n1 "$VIEW_FILE"; }

view_title() {
  awk -v goal="$1" 'NR > 1 && substr($0, 2, 1) != " " {
    t = substr($0, 2); if (t == goal || index(t, goal "  ") == 1) { print t; exit }
  }' "$VIEW_FILE"
}

go_top() {
  local i
  for i in 1 2 3 4 5; do
    dump_view
    [ "$(breadcrumb)" = Work ] && return 0
    palette "work: up"
  done
  fail "work: up did not reach the top level: $(breadcrumb)"
}

view_lists() { dump_view; [ -n "$(view_title "$1")" ]; }
wait_listed() {
  go_top
  poll 40 "$1 in the Work view" view_lists "$1" || fail "$1 is not in the Work view: $(cat "$VIEW_FILE")"
}

worktree_in_state() {
  local path
  path=$(state_field "$1" worktree)
  [ -n "$path" ] && echo "$path"
}

# start_task <path text in the picker> <task id>: `task: start`, then waits for the worktree.
start_task() {
  focus_center
  wkeys s
  choose "$1"
  poll 40 "the worktree of $1 in the state store" worktree_in_state "$2" ||
    fail "$1 was not started: no worktree in the state store"
  poll 20 "the worktree directory of $1" test -d "$(worktree_in_state "$2")"
}

# --- The project as files ------------------------------------------------------------------------

new_id() { cat /proc/sys/kernel/random/uuid; }
iso_now() { date -u +%Y-%m-%dT%H:%M:%SZ; }

# write_group <folder under definitions/tasks> <goal>
write_group() {
  mkdir -p "$SEED/definitions/tasks/$1"
  cat >"$SEED/definitions/tasks/$1/task.toml" <<TOML
schema = 1
id = "$(new_id)"
goal = "$2"
kind = "other"
created = $(iso_now)
TOML
}

# write_step <group folder> <folder> <goal> <after folder or "">; the id goes to $LAST_ID and the id of
# its implement todo to $LAST_IMPLEMENT. The todos have ids, so the state store's rows match them.
# The result and the state of the todos are state, not definition: seed_state writes them.
write_step() {
  local dir="$SEED/definitions/tasks/$1/tasks/$2" after=""
  LAST_ID=$(new_id)
  LAST_IMPLEMENT=$(new_id)
  mkdir -p "$dir"
  if [ -n "$4" ]; then after="after = [{ task = \"$4\", unblock = \"merged\" }]"; fi
  cat >"$dir/task.toml" <<TOML
schema = 1
id = "$LAST_ID"
goal = "$3"
kind = "pr-ship"
work_kind = "code"
$after
created = $(iso_now)

[[todos]]
id = "$LAST_IMPLEMENT"
name = "implement"
role = "produces-branch"

[[todos]]
id = "$(new_id)"
name = "review"

[[todos]]
id = "$(new_id)"
name = "ship"
role = "ships"
TOML
}

# seed_state <task id> <pull request number> <implement todo id> <done|open>: gives the task an open
# pull request as its result in the state store and, for done, its implement todo done: a task in
# review. The app is quit.
seed_state() {
  python3 -I - "$STATE_DB" "$@" <<'PY'
import sqlite3, sys
path, task, number, implement, state = sys.argv[1:6]
db = sqlite3.connect(path)
row = db.execute("select state_toml from tasks where id = ?", (task,)).fetchone()
text = row[0] if row else 'status = "open"\n'
assert "[result]" not in text, text
text = text.rstrip("\n") + '\n\n[result]\nkind = "pr"\nurl = "https://github.com/acme/storefront/pull/%s"\nstate = "open"\n' % number
db.execute("insert into tasks (id, state_toml) values (?, ?) on conflict (id) do update set state_toml = excluded.state_toml", (task, text))
if state == "done":
    found = db.execute("select position from todos where task_id = ? and todo_id = ?", (task, implement)).fetchone()
    if found:
        db.execute("update todos set state = 'done' where task_id = ? and todo_id = ?", (task, implement))
    else:
        db.execute("insert into todos (task_id, position, todo_id, state, started) values (?, 0, ?, 'done', null)", (task, implement))
db.commit()
PY
}

LANE_TABLE='schema = 1
owner = "top"

[pipeline]
enabled = true

[[kind]]
name = "build"
count = 2
areas = false
unattended = false
rules = ["build"]

[rules.build]
work_kind = "code"
state = ["ready", "in-progress"]
todo = "implement"
workflow = "pipeline job"
'

build_seed() {
  rm -rf "$SEED"
  mkdir -p "$SEED/definitions" "$SCRATCH"
  git init -q -b main "$SEED"
  printf '* text=auto\n' >"$SEED/.gitattributes"
  : >"$SEED/definitions/plan.md"
  PROJECT_ID=$(new_id)
  printf 'schema = 1\nid = "%s"\ntitle = "Relay"\nrepositories = ["storefront"]\n\n[rebalance]\non_landing = false\n' "$PROJECT_ID" >"$SEED/definitions/project.toml"
  cat >"$SEED/definitions/task.toml" <<TOML
schema = 1
id = "$PROJECT_ID"
goal = "Relay"
kind = "other"
created = $(iso_now)
TOML
  write_group stack "Stack"
  write_step stack alpha "Alpha" ""
  ALPHA_ID=$LAST_ID; ALPHA_IMPL=$LAST_IMPLEMENT
  write_step stack bravo "Bravo" alpha
  BRAVO_ID=$LAST_ID; BRAVO_IMPL=$LAST_IMPLEMENT
  write_step stack charlie "Charlie" bravo
  CHARLIE_ID=$LAST_ID; CHARLIE_IMPL=$LAST_IMPLEMENT
  write_group fork "Fork"
  write_step fork delta "Delta" ""
  DELTA_ID=$LAST_ID; DELTA_IMPL=$LAST_IMPLEMENT
  write_step fork echo "Echo" delta
  ECHO_ID=$LAST_ID; ECHO_IMPL=$LAST_IMPLEMENT
  mkdir -p "$SEED/definitions/lanes" "$SEED/definitions/workflows/pipeline-job"
  printf '%s' "$LANE_TABLE" >"$SEED/definitions/lanes/lanes.toml"
  cat >"$SEED/definitions/workflows/pipeline-job/workflow.toml" <<'TOML'
schema = 1
name = "pipeline job"
description = "One agent node on the fake runner, then the merge"
start = "work"

[inputs]
goal = { type = "text", from = "task.goal" }

[defaults]
agent = "claude"
model = "haiku"
permission_mode = "acceptEdits"
allowed_tools = ["Read", "Bash"]
max_turns = 3
max_cost_usd = 0.5
max_minutes = 5

[nodes.work]
kind = "agent"
purpose = "Do the work"
prompt = "work.md"
output = { done = { type = "text" } }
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
  printf '{{inputs.goal}}\n' >"$SEED/definitions/workflows/pipeline-job/work.md"
  git -C "$SEED" add -A
  git -C "$SEED" "${GIT_ID[@]}" commit -qm "the relay project"
  mkdir -p "$(dirname "$BARE")"
  git init -q --bare -b main "$BARE"
  git -C "$SEED" push -q "$BARE" main
}

# The fake headless Claude: `--version`, `--help` and `mcp list` as the engine asks, and for a
# `-p` call: hold while the goal (the last line of the prompt) is in $SCRATCH/hold, commit one
# file, run the Stop hook of the `--settings` file (the work-ahead hook of the engine host) and
# record what it answered. Every call is one JSON line in $CALLS.
write_fake_claude() {
  mkdir -p "$RUN/bin"
  cat >"$RUN/bin/claude-69.py" <<'PY'
import json
import os
import subprocess
import sys
import time

scratch = sys.argv[1]
args = sys.argv[2:]
if args[:1] == ["--version"]:
    print("2.1.331 (Claude Code)")
    sys.exit(0)
if args[:1] == ["--help"]:
    print("Usage: claude [options] [command] [prompt]\n\nOptions:\n"
          "  --allowedTools, --allowed-tools <tools...>\n  --append-system-prompt <prompt>\n"
          "  --disallowedTools, --disallowed-tools <tools...>\n  --effort <level>\n"
          "  --fork-session\n  --json-schema <schema>\n  --max-budget-usd <amount>\n"
          "  --model <model>\n  --output-format <format>\n  --permission-mode <mode>\n"
          "  -p, --print\n  -r, --resume [value]\n  --session-id <uuid>\n"
          "  --settings <file-or-json>\n  --verbose\n\nCommands:\n  mcp")
    sys.exit(0)
if args[:2] == ["mcp", "list"]:
    print("No MCP servers configured.")
    sys.exit(0)


def value(flag):
    return args[args.index(flag) + 1] if flag in args and args.index(flag) + 1 < len(args) else None


def listed(name):
    try:
        return open(os.path.join(scratch, name)).read().splitlines()
    except OSError:
        return []


def emit(event):
    print(json.dumps(event), flush=True)


prompt = sys.stdin.read() if not sys.stdin.isatty() else ""
lines = [line for line in prompt.splitlines() if line.strip()]
goal = lines[-1].strip() if lines else ""
session = value("--resume") or value("--session-id") or "00000000-0000-4000-8000-000690000099"
call = {"goal": goal, "session": session, "prompt": prompt}
emit({"type": "system", "subtype": "init", "cwd": os.getcwd(), "session_id": session,
      "tools": ["Read", "Bash", "StructuredOutput"], "mcp_servers": [],
      "model": "claude-haiku-5-5", "permissionMode": "acceptEdits", "claude_code_version": "2.1.331"})
# The scenario holds a goal until it lets it go.
while goal in listed("hold"):
    time.sleep(0.2)
# Some work in the run's tree, committed (the hook merges into a clean tree).
name = "work-%s.txt" % goal.lower()
with open(name, "w") as out:
    out.write("done\n")
for git in (["add", name], ["-c", "user.name=bongos", "-c", "user.email=bongos@example.invalid",
                            "commit", "-qm", "the work of " + goal]):
    subprocess.run(["git"] + git, capture_output=True)
# The stop of the agent: the CLI runs the Stop hook of its settings file.
settings = value("--settings") or ""
try:
    doc = json.load(open(settings)) if os.path.exists(settings) else json.loads(settings)
    command = doc["hooks"]["Stop"][0]["hooks"][0]["command"]
    payload = {"session_id": session, "hook_event_name": "Stop", "stop_hook_active": False, "cwd": os.getcwd()}
    done = subprocess.run(command, shell=True, input=json.dumps(payload), capture_output=True, text=True)
    call["stop"] = {"code": done.returncode, "stdout": done.stdout, "stderr": done.stderr.strip()}
except (OSError, ValueError, KeyError, IndexError, TypeError) as error:
    call["stop"] = {"error": str(error)}
output = {"done": "done"}
emit({"type": "result", "subtype": "success", "is_error": False, "num_turns": 1,
      "total_cost_usd": 0.0, "session_id": session, "permission_denials": [],
      "usage": {"input_tokens": 10, "output_tokens": 5, "cache_creation_input_tokens": 0,
                "cache_read_input_tokens": 0},
      "result": json.dumps(output), "structured_output": output})
with open(os.path.join(scratch, "claude-calls.jsonl"), "a") as log:
    log.write(json.dumps(call) + "\n")
PY
  cat >"$RUN/bin/claude" <<SH
#!/bin/sh
exec python3 -I '$RUN/bin/claude-69.py' '$SCRATCH' "\$@"
SH
  chmod +x "$RUN/bin/claude"
  # The fake gh: every call is logged; a pull request edit succeeds, a view says OPEN.
  mkdir -p "$RUN/gh-69"
  cat >"$RUN/gh-69/gh" <<SH
#!/bin/sh
echo "\$*" >>'$GH_LOG'
case "\$1 \$2" in
  "pr edit") exit 0 ;;
  "pr view") echo '{"state":"OPEN"}' ;;
  *) echo "gh (fake): \$*" >&2; exit 1 ;;
esac
SH
  chmod +x "$RUN/gh-69/gh"
}

# The calls of the fake Claude for a goal: the number of calls, and one field of the last one.
calls_of() {
  python3 -I - "$CALLS" "$1" <<'PY'
import json, os, sys
count = 0
if os.path.exists(sys.argv[1]):
    for line in open(sys.argv[1]):
        if json.loads(line)["goal"] == sys.argv[2]:
            count += 1
print(count)
PY
}
called() { [ "$(calls_of "$1")" -gt 0 ]; }
# call_stop_output <goal>: what the work-ahead hook answered at the stop of the goal's last call.
call_stop_output() {
  python3 -I - "$CALLS" "$1" <<'PY'
import json, sys
found = ""
for line in open(sys.argv[1]):
    call = json.loads(line)
    if call["goal"] == sys.argv[2]:
        found = call.get("stop", {}).get("stdout", "") or call.get("stop", {}).get("error", "")
print(found)
PY
}

# dry_run_json: `lanes dry-run --json` in $CLI_OUT; the command that checks it prints what failed.
dry_run_json() { cli lanes dry-run --json; [ "$CLI_CODE" = 0 ]; }
# dry_waits <task id>: the task is in the dry run's waiting list.
dry_waits() {
  python3 -I - "$CLI_OUT" "$1" <<'PY'
import json, sys
doc = json.load(open(sys.argv[1]))
sys.exit(0 if any(w.get("task") == sys.argv[2] for w in doc.get("waiting", [])) else 1)
PY
}
# dry_ahead_line <task id>: the work-ahead line of the task in the dry run, as flat lower-case text.
dry_ahead_line() {
  python3 -I - "$CLI_OUT" "$1" <<'PY'
import json, re, sys
doc = json.load(open(sys.argv[1]))
for line in doc.get("work_ahead", []):
    if line.get("leaf") == sys.argv[2]:
        print(re.sub(r"[^a-z]", "", json.dumps(line.get("verdict")).lower()))
        sys.exit(0)
sys.exit(1)
PY
}

# ---------------------------------------------------------------------------------------------
step "setup: the code repository, the project, the fake Claude and gh; the project added in a window; Alpha and Delta started"
mkdir -p "$RUN/config-backup" "$SCRATCH"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-69.json"
printf '[user]\n\tname = bongos\n\temail = bongos@example.invalid\n' >"$HOME/.gitconfig"
git init -q -b main "$CODE"
printf '# storefront\n' >"$CODE/README.md"
git -C "$CODE" add README.md
git -C "$CODE" "${GIT_ID[@]}" commit -qm "first commit"
build_seed
write_fake_claude
: >"$GH_LOG"
printf '%s\n' "Bravo" "Echo" >"$SCRATCH/hold"
# The smoke sandbox is itself a bubblewrap sandbox whose /tmp/h is a symlink, so a program node's own
# sandbox cannot see the run's files: a `bwrap` that always fails makes the engine run the node under
# the audit hook alone (see scenario 48).
mkdir -p "$RUN/no-bwrap"
printf '#!/bin/sh\necho "bwrap is not available in this scenario" >&2\nexit 1\n' >"$RUN/no-bwrap/bwrap"
chmod +x "$RUN/no-bwrap/bwrap"
export PATH="$RUN/gh-69:$RUN/no-bwrap:$PATH"
cat >"$SETTINGS_FILE" <<JSON
{
  "base_keymap": "Emacs",
  "task_builder": { "enabled": false },
  "project_repository": { "enabled": true },
  "workflows": { "programs": { "unsandboxed": "allow" } },
  "chats": { "enabled": true, "agents": { "claude": { "command": "$RUN/bin/claude" } } },
  "work": {
    "repositories": [
      { "name": "storefront", "path": "~/src/storefront", "deployments": true, "merge_is_ship": true, "branch_template": "{slug}" }
    ]
  },
  "lanes": { "reevaluate_interval": 2, "on_interruption": "ask" }
}
JSON
launch_drawn
focus_center
wkeys g a
choose "$BARE"
poll 90 "the clone in $PROJ" test -d "$PROJ/repository/.git"
poll 30 "the project list" test -s "$HOME/.local/state/bongos/project-repositories.toml"
wait_listed Relay
start_task "Stack / Alpha" "$ALPHA_ID"
start_task "Fork / Delta" "$DELTA_ID"
quit_app
ALPHA_TREE=$(worktree_in_state "$ALPHA_ID")
DELTA_TREE=$(worktree_in_state "$DELTA_ID")
ALPHA_BRANCH=$(state_field "$ALPHA_ID" branch)
[ -n "$ALPHA_BRANCH" ] || fail "Alpha records no branch after task: start"
# The pull requests and the review state of the five tasks, written to the state store with the app quit.
seed_state "$ALPHA_ID" 11 "$ALPHA_IMPL" done
seed_state "$BRAVO_ID" 12 "$BRAVO_IMPL" open
seed_state "$CHARLIE_ID" 13 "$CHARLIE_IMPL" open
seed_state "$DELTA_ID" 21 "$DELTA_IMPL" done
seed_state "$ECHO_ID" 22 "$ECHO_IMPL" open
# Each parent holds one commit of its own work.
for pair in "alpha:$ALPHA_TREE" "delta:$DELTA_TREE"; do
  printf 'work\n' >"${pair#*:}/${pair%%:*}-work.txt"
  git -C "${pair#*:}" add "${pair%%:*}-work.txt"
  git -C "${pair#*:}" "${GIT_ID[@]}" commit -qm "the work of ${pair%%:*}"
done
say "smoke: project Relay added from $BARE; Alpha ($ALPHA_BRANCH) and Delta started, one commit each"

# ---------------------------------------------------------------------------------------------
step "Works ahead: Bravo and Echo start while Alpha and Delta are in review; Charlie waits"
start_host
poll 90 "a lane to work Bravo ahead" task_runs_on_a_lane "$BRAVO_ID" || fail "no lane runs Bravo: $(cat "$CLI_OUT")"
poll 90 "a lane to work Echo ahead" task_runs_on_a_lane "$ECHO_ID" || fail "no lane runs Echo: $(cat "$CLI_OUT")"
status_json
BRAVO_LANE=$(lane_with_task "$BRAVO_ID")
ECHO_LANE=$(lane_with_task "$ECHO_ID")
[ "$BRAVO_LANE" != "$ECHO_LANE" ] || fail "Bravo and Echo run on one lane ($BRAVO_LANE)"
for pair in "$BRAVO_ID:$ALPHA_ID" "$ECHO_ID:$DELTA_ID"; do
  record=$(ahead_record "${pair%%:*}") || fail "no work-ahead record of ${pair%%:*}"
  grep -qF "${pair#*:}" <<<"$record" || fail "the record of ${pair%%:*} does not name its parent ${pair#*:}: $record"
  records_parent() { [ "$(state_field "${pair%%:*}" work_ahead_parent)" = "${pair#*:}" ]; }
  poll 60 "${pair%%:*} to record work_ahead_parent ${pair#*:}" records_parent || fail "${pair%%:*} does not record work_ahead_parent ${pair#*:}"
done
BRAVO_BRANCH=$(state_field "$BRAVO_ID" branch)
[ -n "$BRAVO_BRANCH" ] || fail "Bravo records no branch"
git -C "$CODE" show "$BRAVO_BRANCH:alpha-work.txt" >/dev/null || fail "Bravo's branch $BRAVO_BRANCH does not hold Alpha's commit"
dry_run_json || fail "dry-run: $(cat "$CLI_ERR")"
dry_waits "$CHARLIE_ID" || fail "Charlie is not waiting: $(cat "$CLI_OUT")"
LINE=$(dry_ahead_line "$CHARLIE_ID") || fail "the dry run has no work-ahead line for Charlie: $(cat "$CLI_OUT")"
case "$LINE" in
  *parentnotinreview*) ;;
  *) fail "Charlie is not refused for a parent that is not in review: $LINE" ;;
esac
[ "$(runs_of "$CHARLIE_ID")" = 0 ] || fail "Charlie ran before Alpha was done"
launch_drawn
focus_center
lkeys L
sleep 2
wait_for_settled
shot pipeline-working-ahead
frame_has_ui pipeline-working-ahead
say "smoke: Bravo works ahead of Alpha on $BRAVO_LANE and Echo of Delta on $ECHO_LANE (records, work_ahead_parent, Alpha's commit in Bravo's branch); Charlie waits: $LINE"

# ---------------------------------------------------------------------------------------------
step "A review fix on Alpha reaches Bravo and its agent"
printf 'fix\n' >"$ALPHA_TREE/fix.txt"
git -C "$ALPHA_TREE" add fix.txt
git -C "$ALPHA_TREE" "${GIT_ID[@]}" commit -qm "review fix: guard the empty case"
handed() { history_has "$BRAVO_ID" "handed to the running node"; }
poll 60 "the review fix to be handed to Bravo's running node" handed || fail "the review fix was not handed to Bravo's node"
# Bravo's agent is let go: its stop hook merges the fix and tells it.
printf '%s\n' "Echo" >"$SCRATCH/hold"
stop_answered() { [ -n "$(call_stop_output Bravo)" ]; }
poll 90 "Bravo's agent to stop" stop_answered || fail "Bravo's agent never stopped: $(cat "$CALLS")"
STOP=$(call_stop_output Bravo)
grep -qF "review fix: guard the empty case" <<<"$STOP" || fail "the stop hook did not tell the agent the commit: $STOP"
grep -qF "fix.txt" <<<"$STOP" || fail "the stop hook did not tell the agent the file: $STOP"
bravo_has_fix() { git -C "$CODE" show "$BRAVO_BRANCH:fix.txt" >/dev/null 2>&1; }
poll 90 "Bravo's branch to hold the review fix" bravo_has_fix || fail "Bravo's branch does not hold the review fix"
say "smoke: the review fix on Alpha was handed to Bravo's node, its stop hook told the agent ($(tr '\n' ' ' <<<"$STOP" | cut -c1-160)) and $BRAVO_BRANCH holds fix.txt"

# ---------------------------------------------------------------------------------------------
step "Parent changed: cancelling Delta marks Echo's record and says parent changed"
focus_center
palette "task: drop"
choose "Fork / Delta"
sleep 2
wait_for_settled
changed_record() { ahead_record "$ECHO_ID" | grep -q 'parent_changed'; }
poll 60 "Echo's record to say the parent changed" changed_record || fail "Echo's record is not parent-changed: $(ahead_record "$ECHO_ID")"
history_has "$ECHO_ID" "parent changed" || fail "Echo's history does not say parent changed"
sleep 1
wait_for_settled
shot pipeline-parent-changed
frame_has_ui pipeline-parent-changed
say "smoke: Delta cancelled; Echo's record is parent-changed and its history says so"

# ---------------------------------------------------------------------------------------------
step "Landing: Alpha is done; Bravo's pull request is retargeted to main and work_ahead_parent clears; Charlie goes"
[ "$(state_field "$BRAVO_ID" work_ahead_parent)" = "$ALPHA_ID" ] || fail "Bravo lost work_ahead_parent before Alpha was done"
# Bravo's own work is done, yet it is still worked ahead of Alpha and so not in review (it is blocked
# on Alpha): Charlie must keep waiting, refused by the work-ahead rules, not for want of a chance.
bravo_work_done() { todo_is_done "$BRAVO_ID" "$BRAVO_IMPL"; }
poll 90 "Bravo's work to be done" bravo_work_done || fail "Bravo's implement todo never finished"
sleep 3
dry_run_json || fail "dry-run: $(cat "$CLI_ERR")"
dry_waits "$CHARLIE_ID" || fail "Charlie is not waiting while Bravo's work is done: $(cat "$CLI_OUT")"
LINE=$(dry_ahead_line "$CHARLIE_ID") || fail "the dry run has no work-ahead line for Charlie while Bravo's work is done: $(cat "$CLI_OUT")"
case "$LINE" in
  *parentnotinreview*|*workaheadused*|*grandparentnotcomplete*) ;;
  *) fail "Charlie is not refused for a parent that works ahead of Alpha: $LINE" ;;
esac
[ "$(runs_of "$CHARLIE_ID")" = 0 ] || fail "Charlie ran while Alpha was not done"
focus_center
palette "task: complete"
choose "Stack / Alpha"
sleep 2
wait_for_settled
cleared() { [ -z "$(state_field "$BRAVO_ID" work_ahead_parent)" ]; }
poll 90 "Bravo's work_ahead_parent to clear" cleared || fail "Bravo still records work_ahead_parent after Alpha was done"
history_has "$BRAVO_ID" "now based on main" || fail "Bravo's history does not say it is now based on main"
poll 60 "Bravo's work-ahead record to go" no_ahead_record "$BRAVO_ID" || fail "Bravo's work-ahead record is still there after the landing"
retargeted() { grep -qxF "pr edit 12 --repo acme/storefront --base main" "$GH_LOG"; }
poll 60 "the fake gh to be asked to retarget pull request 12" retargeted || fail "no retarget of pull request 12 to main: $(cat "$GH_LOG")"
poll 90 "Charlie to start ahead of Bravo" has_run "$CHARLIE_ID" || fail "Charlie did not start once Alpha was done: $(cat "$CLI_OUT")"
ahead_record "$CHARLIE_ID" | grep -qF "$BRAVO_ID" || fail "Charlie's record does not name Bravo as its parent"
shot pipeline-landed
frame_has_ui pipeline-landed
say "smoke: Alpha done: Bravo's work_ahead_parent cleared, based on main, record gone, 'pr edit 12 --base main' sent; Charlie started ahead of Bravo"

# ---------------------------------------------------------------------------------------------
quit_app
stop_host
cp "$RUN/config-backup/settings-69.json" "$CONFIG_DIR/settings.json"
