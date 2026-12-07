# Scenario for feature 53-unattended-runs. Sourced by script/bongos/smoke after the base flow (the app
# is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME, DISPLAY, the
# proxy and the helpers of lib.sh. Debug builds only. Modelled on scenarios 48 and 51.
#
# Setup: `"base_keymap": "Emacs"`, `unattended_runs.enabled`, `workflows.programs.unsandboxed = "allow"`,
# a fake headless Claude (`chats.agents.claude.command`, $RUN/bin/claude below: no model runs), a fake
# `gh` first on PATH, one code repository $HOME/src/storefront, and a new-format project "storefront"
# (a lane table, fake workflows, tasks) added with `project: add existing` from a local bare remote.
# The window then quits and every stage drives the `bongos` command line with no display (DISPLAY
# unset), against the headless engine host it starts.
# The fake Claude reads the prompt, which is the task's goal, and acts on the word in it:
#   LIMIT     the first call prints a usage-limit stream (a rejected rate_limit_event and an error
#             result) for session $LIMIT_SESSION with a reset a few seconds ahead; a `--resume` call
#             of that session succeeds.
#   POLICY    runs the PreToolUse hook of the `--settings` file on `rg pat` and on a Read of one named
#             file and records each answer.
#   QUESTION  answers with a question it would have asked a person.
#   CLAIM     claims a pull request that the fake `gh` reports as OPEN.
#   PREREQ    reports a prerequisite on the task "Shared schema" (`target` is its id); a `--resume`
#             of its session commits like any other call.
#   (other)   commits one file in its tree and succeeds.
# Every call is recorded, one JSON line, in $SCRATCH/claude-calls.jsonl.
# The stages run in this order and the run stops at the first that fails:
#   0. setup: a headless host starts (`bongos run` with no window) and `bongos wait probe <run>` reaches
#      it: the host's own answer about the run is printed.
#   1. A lane run hits a fake limit stream and resumes the same session id after a fake reset.
#   2. A lane whose tree location reports a missing mount waits on environment, then clears when the fake
#      mount appears (`bongos wait probe --lane <id>`).
#   3. A forced low free space runs a cleanup hook fixture.
#   4. A policy fixture refuses `rg pat` and allows a named file.
#   5. An unattended question records a decision listed by `bongos ledger decisions`.
#   6. A run claiming an unmerged PR fails verification with no judge row.
#   7. A fake agent reports a prerequisite on another task, `bongos ledger waits` lists it under "Waiting
#      on work", and the run resumes the same session when that task's fake run merges.
#   8. `bongos ledger jobs` and `bongos ledger throughput` print the night's rows.
#   9. `supervision: progress report` runs on the fake runner and prints at most ten lines.
# Known missing today, so the run fails at stage 5: decisions, verification and prerequisite waits
# (stages 5 to 7); the ledger and the progress report (stages 8 and 9).
# Fakes of the machine: the mount table and the free space the probes read come from the files
# $RUN/mountinfo-53 and $RUN/free-53, named to the host by BONGOS_TEST_MOUNTINFO and
# BONGOS_TEST_FREE_BYTES; nothing is mounted and no disk fills. A debug build reads them instead of
# the system's: the mount table (a path under one of its mounts has that mount's device) and one
# free-space figure for every path, both for the project profile's checks and for the environment
# probes.
# The scenario leaves the app and the host stopped, restores settings.json and never writes final.png.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 53-unattended-runs skipped under BONGOS_STOCK=1: the stock run has no unattended runs"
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
PROJ="$PROJECTS/storefront"
REPO="$PROJ/repository"
CODE="$HOME/src/storefront"
SEED="$RUN/seed-53"
BARE="$RUN/remote-53/storefront.git"
SCRATCH="$RUN/unattended-53"
DRIVE="$RUN/drive-53"
GIT_ID=(-c user.name=bongos -c user.email=bongos@example.invalid)
LIMIT_SESSION=00000000-0000-4000-8000-000530000001
PREREQ_SESSION=00000000-0000-4000-8000-000530000007

# --- Input -----------------------------------------------------------------------------------

wkeys() { act keys ctrl+c w "$@"; }

choose() {
  act type_text "$1"
  act keys Return
}

palette() {
  act keys ctrl+shift+p
  choose "$1"
}

focus_center() {
  local WINDOW X Y WIDTH HEIGHT SCREEN
  eval "$(xdo getwindowgeometry --shell "$WIN")"
  xdo mousemove --window "$WIN" $((WIDTH * 3 / 4)) $((HEIGHT / 3)) click 1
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
CLI_OUT="$RUN/cli-53.out"
CLI_ERR="$RUN/cli-53.err"
CLI_CODE=0

# cli <args>: `bongos <args> --project storefront` with no display; the output goes to $CLI_OUT and
# $CLI_ERR and the exit code to $CLI_CODE. The host it starts reads the fake machine files.
cli() {
  CLI_CODE=0
  env -u DISPLAY -u WAYLAND_DISPLAY BONGOS_TEST_MOUNTINFO="$RUN/mountinfo-53" BONGOS_TEST_FREE_BYTES="$RUN/free-53" \
    "$BONGOS_CLI" "$@" --project "$PROJ" >"$CLI_OUT" 2>"$CLI_ERR" || CLI_CODE=$?
}

cli_ok() {
  cli "$@"
  [ "$CLI_CODE" = 0 ] || fail "bongos $* exited $CLI_CODE: $(cat "$CLI_ERR") $(cat "$CLI_OUT")"
}

cliq() { cli "$@"; [ "$CLI_CODE" = 0 ]; }
show() { cat "$CLI_OUT"; cat "$CLI_ERR"; }
said() { grep -qF -- "$1" "$CLI_OUT" "$CLI_ERR"; }

# The last JSON document in $CLI_OUT, read by an expression: `L` the lanes by id, `d` the document.
PYJ='import json, sys
d = json.load(open(sys.argv[1]))
L = {l["id"]: l for l in d.get("lanes", [])}
'
jq_true() { python3 -I -c "$PYJ"'sys.exit(0 if eval(sys.argv[2]) else 1)' "$CLI_OUT" "$@" 2>/dev/null; }
st_true() { cliq lanes status --json && jq_true "$1"; }

host_json() {
  python3 -I - "$PROJ/state/host.json" "$1" <<'PY'
import json, sys
doc = json.load(open(sys.argv[1]))
print(doc.get(sys.argv[2], ""))
PY
}
host_mode_is() { [ -f "$PROJ/state/host.json" ] && [ "$(host_json mode)" = "$1" ]; }
host_gone() { ! kill -0 "$1" 2>/dev/null; }

# calls_with <python expression on c, one recorded call>: how many recorded calls of the fake Claude match.
calls_with() {
  python3 -I - "$SCRATCH/claude-calls.jsonl" "$1" <<'PY'
import json, sys
try:
    calls = [json.loads(line) for line in open(sys.argv[1]) if line.strip()]
except OSError:
    calls = []
print(sum(1 for c in calls if eval(sys.argv[2])))
PY
}
has_calls() { [ "$(calls_with "$1")" -ge "${2:-1}" ]; }

# last_events <task id>: the last three events of the newest run of the task, for a failure message.
last_events() {
  local log
  log=$(find "$PROJ/files/$1/runs" -name events.jsonl 2>/dev/null | sort | tail -n1)
  [ -n "$log" ] && tail -n3 "$log" || echo "no run"
}

# --- The Work view and the state store (see scenarios 03 and 48) ------------------------------------

VIEW_FILE="$LOGS_DIR/work-view.txt"
STATE_DB="$PROJ/state/state.db"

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
  python3 -I - "$STATE_DB" "$1" <<'PY'
import sqlite3, sys, tomllib
db = sqlite3.connect("file:" + sys.argv[1] + "?mode=ro", uri=True)
row = db.execute("select state_toml from tasks where id = ?", (sys.argv[2],)).fetchone()
path = tomllib.loads(row[0]).get("worktree", "") if row else ""
if not path:
    sys.exit(1)
print(path)
PY
}

# start_task <goal text> <task id>: `task: start`, then waits for the worktree in the state store.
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

# write_task <folder under definitions/tasks> <goal> <work kind>; the id goes to $LAST_ID.
write_task() {
  local dir="$SEED/definitions/tasks/$1"
  LAST_ID=$(new_id)
  mkdir -p "$dir"
  cat >"$dir/task.toml" <<TOML
schema = 1
id = "$LAST_ID"
goal = "$2"
kind = "pr-ship"
work_kind = "$3"
areas = ["$1"]
created = $(iso_now)

[[todos]]
name = "implement"
TOML
}

# One lane per stage that needs a lane, each taking only its own work kind, so a stage that fails
# leaves the others' tasks alone. The agent lanes run unattended; the mount and disk lanes run a program
# job, which an unattended run may not run unsandboxed, so they are attended. The seed holds only what the build
# validates today; the mount and disk lanes take no task until stage 2 lands the drive's profile, the
# named directories, the cleanup hook and their work kinds (LANE_TABLE_DRIVE), and the policy lane
# none until stage 4 lands the project's tool-call policy and its work kind (LANE_TABLE_POLICY), so
# its one run is under that policy.
LANE_TABLE='schema = 1
owner = "top"

[[kind]]
name = "limit"
count = 1
rules = ["limit"]
unattended = true

[[kind]]
name = "mount"
count = 1
rules = ["mount"]
unattended = false

[[kind]]
name = "disk"
count = 1
rules = ["disk"]
unattended = false

[[kind]]
name = "question"
count = 1
rules = ["question"]
unattended = true

[[kind]]
name = "claim"
count = 1
rules = ["claim"]
unattended = true

[[kind]]
name = "prereq"
count = 1
rules = ["prereq"]
unattended = true

[[kind]]
name = "policy"
count = 1
rules = ["policy"]
unattended = true

[rules.limit]
work_kind = "limit"
state = ["ready", "in-progress"]
workflow = "agent job"

[rules.mount]
work_kind = "mount-later"
state = ["ready", "in-progress"]
workflow = "quick job"

[rules.disk]
work_kind = "disk-later"
state = ["ready", "in-progress"]
workflow = "quick job"

[rules.question]
work_kind = "question"
state = ["ready", "in-progress"]
workflow = "agent job"

[rules.claim]
work_kind = "claim"
state = ["ready", "in-progress"]
workflow = "agent job"

[rules.prereq]
work_kind = "prereq"
state = ["ready", "in-progress"]
workflow = "agent job"

[rules.policy]
work_kind = "policy-later"
state = ["ready", "in-progress"]
workflow = "agent job"
'

# The lane table of stage 2: the mount and disk lanes name a directory, and the disk lane runs the
# cleanup hook fixture.
LANE_TABLE_DRIVE=$(printf '%s' "$LANE_TABLE" | python3 -I -c 'import sys
t = sys.stdin.read()
t = t.replace("name = \"mount\"\ncount = 1\nrules = [\"mount\"]\nunattended = false\n",
              "name = \"mount\"\ncount = 1\nrules = [\"mount\"]\nunattended = false\n\n[kind.binding]\ndirs = [\"target\"]\n")
t = t.replace("name = \"disk\"\ncount = 1\nrules = [\"disk\"]\nunattended = false\n",
              "name = \"disk\"\ncount = 1\nrules = [\"disk\"]\nunattended = false\n\n[kind.binding]\ndirs = [\"target\"]\n\n[kind.binding.hooks]\ncleanup = { run = \"lanes/hooks/cleanup.py\", timeout = \"2m\" }\n")
t = t.replace("work_kind = \"mount-later\"", "work_kind = \"mount\"").replace("work_kind = \"disk-later\"", "work_kind = \"disk\"")
print(t, end="")')

# The lane table of stage 4: the policy lane takes its task once the project's policy has landed.
LANE_TABLE_POLICY=$(printf '%s' "$LANE_TABLE_DRIVE" | sed 's/work_kind = "policy-later"/work_kind = "policy"/')

# The agent job: one agent node whose prompt is the task's goal, then the merge.
write_agent_job() {
  local dir="$SEED/definitions/workflows/agent-job"
  mkdir -p "$dir"
  cat >"$dir/workflow.toml" <<'TOML'
schema = 1
name = "agent job"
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
output = { done = { type = "text" }, merged = { type = "text", optional = true, outcome = "merged_pr" } }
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
  printf '{{inputs.goal}}\n' >"$dir/work.md"
}

# The quick job: one program node that answers at once.
write_quick_job() {
  local dir="$SEED/definitions/workflows/quick-job"
  mkdir -p "$dir"
  cat >"$dir/workflow.toml" <<'TOML'
schema = 1
name = "quick job"
description = "Answers at once"
start = "work"

[nodes.work]
kind = "program"
purpose = "Answer"
script = "job.py"
language = "python"
permissions = { commands = [], network = [], mcp = [] }
output = { result = { type = "choice", values = ["ok"] } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
TOML
  cat >"$dir/job.py" <<'PY'
import json
import os

with open(os.environ["BONGOS_RESULT"], "w") as out:
    json.dump({"result": "ok"}, out)
PY
}

build_seed() {
  rm -rf "$SEED"
  mkdir -p "$SEED/definitions" "$SCRATCH"
  git init -q -b main "$SEED"
  printf '* text=auto\n' >"$SEED/.gitattributes"
  : >"$SEED/definitions/plan.md"
  PROJECT_ID=$(new_id)
  # The graph rebalancer is off: the tasks have no edges, and every landing that records a started
  # task would otherwise send it to the fake agent (see scenario 52).
  printf 'schema = 1\nid = "%s"\ntitle = "Storefront"\nrepositories = ["storefront"]\n\n[rebalance]\non_landing = false\n' "$PROJECT_ID" >"$SEED/definitions/project.toml"
  cat >"$SEED/definitions/task.toml" <<TOML
schema = 1
id = "$PROJECT_ID"
goal = "Storefront"
kind = "other"
created = $(iso_now)
TOML
  write_task setup "Setup probe" docs
  SETUP_ID=$LAST_ID
  write_task limit "LIMIT cart totals" limit
  LIMIT_ID=$LAST_ID
  write_task mount "Mount search index" mount
  MOUNT_ID=$LAST_ID
  write_task disk "Disk billing page" disk
  DISK_ID=$LAST_ID
  write_task policy "POLICY tax rounding" policy
  POLICY_ID=$LAST_ID
  write_task question "QUESTION shipping label" question
  QUESTION_ID=$LAST_ID
  write_task claim "CLAIM checkout flow" claim
  CLAIM_ID=$LAST_ID
  write_task prereq "PREREQ product page" prereq
  PREREQ_ID=$LAST_ID
  write_task shared "Shared schema" docs
  SHARED_ID=$LAST_ID
  mkdir -p "$SEED/definitions/lanes"
  printf '%s' "$LANE_TABLE" >"$SEED/definitions/lanes/lanes.toml"
  write_agent_job
  write_quick_job
  git -C "$SEED" add -A
  git -C "$SEED" "${GIT_ID[@]}" commit -qm "the storefront project"
  mkdir -p "$(dirname "$BARE")"
  git init -q --bare -b main "$BARE"
  git -C "$SEED" push -q "$BARE" main
}

# The fixtures stages 2 and 4 land: the profile `desk` expects the drive `build` at $DRIVE, where the
# mount and disk lanes' directories live; the cleanup hook prints what it was run for; the project's
# tool-call policy refuses searching the tree and lets one named file pass.
write_fixtures() {
  mkdir -p "$RUN/fixtures-53"
  cat >"$RUN/fixtures-53/profile.toml" <<TOML
schema = 1
name = "Desk"
description = "the machine this scenario runs on"

[drives.build]
mount = "$DRIVE"
label = "BUILD53"
role = "lane directories"
floor_gb = 1
hint = "unlock and mount the build drive"

[lanes.mount]
count = 1
[[lanes.mount.lane]]
match = "mount-{lane_index}"
drive = "build"
dirs = { target = { path = "{drive.build}/mount-{lane_index}", drive = "build" } }

[lanes.disk]
count = 1
[[lanes.disk.lane]]
match = "disk-{lane_index}"
drive = "build"
dirs = { target = { path = "{drive.build}/disk-{lane_index}", drive = "build" } }
TOML
  printf '%s' "$LANE_TABLE_DRIVE" >"$RUN/fixtures-53/lanes.toml"
  printf '%s' "$LANE_TABLE_POLICY" >"$RUN/fixtures-53/lanes-policy.toml"
  cat >"$RUN/fixtures-53/cleanup.py" <<'PY'
import json
import os

print(json.dumps({"cleanup": os.environ.get("BONGOS_LANE"), "cwd": os.getcwd()}), flush=True)
PY
  cat >"$RUN/fixtures-53/policy.toml" <<'TOML'
[[rules]]
id = "no-tree-search"
match = { command = ["grep", "rg"], operands = "not_all_files", skip_operands = 1 }
action = "refuse"
message = "search one named file, or use the project's search tool"
TOML
}

# --- Working copies and landing (see scenarios 47 and 52) ------------------------------------------

copy_names() { ls -1 "$PROJ/working-copies" 2>/dev/null || true; }
copy_is_new() {
  local now
  now=$(copy_names)
  [ "$now" != "$1" ]
}

make_working_copy() {
  local before after
  before=$(copy_names)
  wkeys g e
  act keys Return
  poll 40 "a new working copy" copy_is_new "$before"
  after=$(copy_names)
  comm -13 <(printf '%s\n' "$before" | sort) <(printf '%s\n' "$after" | sort) | head -n1
}

land_copy() {
  sleep 4
  wait_for_settled
  focus_center
  wkeys g l
  sleep 2
  wait_for_settled
  choose "$1"
  wait_for_settled
  act keys Return
  wait_for_settled
}

# land_files <path under the project> <source file> ...: with the host stopped, a window lands one
# working copy with the files and quits; waits for master to move.
land_files() {
  local before copy target
  cli_ok host stop --now
  poll 120 "the host to exit before the landing" host_gone "$HOST_PID" || fail "the host $HOST_PID did not exit"
  launch_drawn
  focus_center
  wait_listed Storefront
  before=$(git -C "$REPO" rev-parse main)
  focus_center
  copy=$(make_working_copy)
  [ -n "$copy" ] || fail "no working copy was made"
  while [ "$#" -ge 2 ]; do
    target="$PROJ/working-copies/$copy/$1"
    mkdir -p "$(dirname "$target")"
    [ ! -e "$target" ] || chmod u+w "$target"
    cp "$2" "$target"
    shift 2
  done
  land_copy "$copy"
  main_moved() { [ "$(git -C "$REPO" rev-parse main)" != "$before" ]; }
  poll 90 "master to move after landing $copy" main_moved || fail "the landing of $copy did not move master"
  quit_app
}

# The fake headless Claude. It answers `--version`, `--help` (listing what the engine asks of the
# CLI) and `mcp list`, and acts on the word in the prompt for a `-p` call.
write_fake_claude() {
  mkdir -p "$RUN/bin"
  cat >"$RUN/bin/claude-53.py" <<'PY'
import json
import os
import subprocess
import sys
import time

scratch, limit_session, prereq_session, shared_task = sys.argv[1:5]
args = sys.argv[5:]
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


prompt = sys.stdin.read() if not sys.stdin.isatty() else ""
text = prompt + " " + " ".join(args)
resume = value("--resume") or value("-r")
session = resume or value("--session-id") or "00000000-0000-4000-8000-000530000099"
mode = next((word for word in ["LIMIT", "POLICY", "QUESTION", "CLAIM", "PREREQ"] if word in text), "PLAIN")
# The progress report's prompt lists the night's jobs, so it names the other modes' words: its own
# closing sentence decides first.
if "Answer in at most ten lines." in prompt:
    mode = "REPORT"
# A resumed session is told only to go on, so its mode is the session's.
mode = {limit_session: "LIMIT", prereq_session: "PREREQ"}.get(resume, mode)
call = {"mode": mode, "resume": resume, "session": session, "at": time.time()}


def emit(event):
    print(json.dumps(event), flush=True)


def init():
    emit({"type": "system", "subtype": "init", "cwd": os.getcwd(), "session_id": session,
          "tools": ["Read", "Bash", "StructuredOutput"], "mcp_servers": [],
          "model": "claude-haiku-5-5", "permissionMode": "acceptEdits", "claude_code_version": "2.1.331"})


def success(output):
    emit({"type": "result", "subtype": "success", "is_error": False, "num_turns": 1,
          "total_cost_usd": 0.0, "session_id": session, "permission_denials": [],
          "usage": {"input_tokens": 10, "output_tokens": 5, "cache_creation_input_tokens": 0,
                    "cache_read_input_tokens": 0},
          "result": json.dumps(output), "structured_output": output})


def hook(settings, tool, tool_input):
    """Runs the PreToolUse hook of the settings file on one call: (exit code, stderr)."""
    try:
        doc = json.load(open(settings)) if os.path.exists(settings) else json.loads(settings)
        command = doc["hooks"]["PreToolUse"][0]["hooks"][0]["command"]
    except (OSError, ValueError, KeyError, IndexError, TypeError):
        return None, "no PreToolUse hook"
    payload = {"session_id": session, "hook_event_name": "PreToolUse", "tool_name": tool,
               "tool_input": tool_input, "tool_use_id": "toolu_53", "cwd": os.getcwd()}
    done = subprocess.run(command, shell=True, input=json.dumps(payload), capture_output=True, text=True)
    return done.returncode, done.stderr.strip()


init()
if mode == "LIMIT" and resume is None:
    call["session"] = session = limit_session
    emit({"type": "rate_limit_event", "rate_limit_info": {"status": "rejected",
          "resetsAt": int(time.time()) + 5, "rateLimitType": "five_hour"},
          "uuid": "00000000-0000-4000-8000-0005300000aa", "session_id": session})
    emit({"type": "result", "subtype": "error_during_execution", "is_error": True, "num_turns": 0,
          "session_id": session, "result": "Claude usage limit reached.", "permission_denials": []})
    code = 1
elif mode == "POLICY":
    settings = value("--settings") or ""
    call["rg"] = hook(settings, "Bash", {"command": "rg pat"})
    call["read"] = hook(settings, "Read", {"file_path": os.path.join(os.getcwd(), "README.md")})
    success({"done": "policy checked"})
    code = 0
elif mode == "QUESTION":
    success({"done": "used the default", "bongos_decisions": [{
        "question": "Which label printer format should shipping labels use?",
        "options": ["zpl", "pdf"], "default": "pdf", "why": "the recommended default"}]})
    code = 0
elif mode == "REPORT":
    # More than ten lines: the report is cut to ten.
    success({"answer": "".join("report line %d\n" % n for n in range(1, 14))})
    code = 0
elif mode == "CLAIM":
    success({"done": "opened a pull request", "merged": "https://github.com/example/storefront/pull/53"})
    code = 0
elif mode == "PREREQ" and resume is None:
    call["session"] = session = prereq_session
    success({"done": "", "bongos_prerequisite": {"target": shared_task, "point": "merged",
                                                 "needs": "the schema table it adds", "why": "the page reads it"}})
    code = 0
else:
    # Some work in the run's tree: a run whose end state equals its start fails as no progress,
    # and its task would never get to merged.
    name = "work-%s.txt" % session
    with open(name, "w") as out:
        out.write("done\n")
    for git in (["add", name], ["-c", "user.name=bongos", "-c", "user.email=bongos@example.invalid",
                                "commit", "-qm", "the work"]):
        subprocess.run(["git"] + git, capture_output=True)
    success({"done": "done"})
    code = 0
with open(os.path.join(scratch, "claude-calls.jsonl"), "a") as log:
    log.write(json.dumps(call) + "\n")
sys.exit(code)
PY
  cat >"$RUN/bin/claude" <<SH
#!/bin/sh
exec python3 -I '$RUN/bin/claude-53.py' '$SCRATCH' '$LIMIT_SESSION' '$PREREQ_SESSION' '$SHARED_ID' "\$@"
SH
  chmod +x "$RUN/bin/claude"
  # The fake gh: every pull request is OPEN, so a claim of a merged one is not verified.
  mkdir -p "$RUN/gh-53"
  cat >"$RUN/gh-53/gh" <<'SH'
#!/bin/sh
case "$1 $2" in
  "pr view") echo '{"state":"OPEN"}' ;;
  *) echo "gh (fake): $*" >&2; exit 1 ;;
esac
SH
  chmod +x "$RUN/gh-53/gh"
}

# ---------------------------------------------------------------------------------------------
step "setup: a headless host starts and bongos wait probe <run> reaches it"
mkdir -p "$RUN/config-backup"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-53.json"
printf '[user]\n\tname = bongos\n\temail = bongos@example.invalid\n' >"$HOME/.gitconfig"
git init -q -b main "$CODE"
printf '# storefront\n' >"$CODE/README.md"
git -C "$CODE" add README.md
git -C "$CODE" "${GIT_ID[@]}" commit -qm "first commit"
mkdir -p "$DRIVE/mount-1" "$DRIVE/disk-1"
build_seed
write_fake_claude
write_fixtures
# The fake machine: the drive is in the mount table with plenty of room.
printf '36 1 8:17 / %s rw,relatime shared:1 - ext4 /dev/sdb1 rw label=BUILD53\n' "$DRIVE" >"$RUN/mountinfo-53"
printf '%s\n' 500000000000 >"$RUN/free-53"
# The smoke sandbox is itself a bubblewrap sandbox: a `bwrap` that always fails makes the engine run a
# program node under the audit hook alone (see scenario 48).
mkdir -p "$RUN/no-bwrap"
printf '#!/bin/sh\necho "bwrap is not available in this scenario" >&2\nexit 1\n' >"$RUN/no-bwrap/bwrap"
chmod +x "$RUN/no-bwrap/bwrap"
export PATH="$RUN/gh-53:$RUN/no-bwrap:$PATH"
cat >"$SETTINGS_FILE" <<JSON
{
  "base_keymap": "Emacs",
  "task_builder": { "enabled": false },
  "project_repository": { "enabled": true },
  "unattended_runs": { "enabled": true, "wait": { "recheck_seconds": 10 } },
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
wait_listed Storefront
# A run works in its task's own tree, so the tasks are started first (`task: start`).
for pair in "setup probe:$SETUP_ID" "cart totals:$LIMIT_ID" "search index:$MOUNT_ID" "billing page:$DISK_ID" \
  "tax rounding:$POLICY_ID" "shipping label:$QUESTION_ID" "checkout flow:$CLAIM_ID" "product page:$PREREQ_ID" \
  "shared schema:$SHARED_ID"; do
  start_task "${pair%%:*}" "${pair#*:}"
done
quit_app
say "smoke: project storefront added from $BARE; nine tasks started; the window quit"

# With no writer, `bongos run` starts a headless host; `bongos wait probe <run>` reaches it.
run_started() { cliq run "quick job" --task "$SETUP_ID"; }
poll 90 "bongos run to start a host and the run" run_started || fail "bongos run: $(show)"
SETUP_RUN=$(sed -n 's/^Started the run \([^ ]*\).*/\1/p' "$CLI_OUT" | head -n1)
[ -n "$SETUP_RUN" ] || fail "bongos run named no run: $(show)"
host_mode_is host || fail "host.json does not say host: $(cat "$PROJ/state/host.json")"
HOST_PID=$(host_json pid)
say "smoke: bongos run started host $HOST_PID and run $SETUP_RUN"
cli wait probe "$SETUP_RUN"
# The run does not wait on anything, so the host answers that, naming the run: the answer comes from
# the host's `wait` command, not from the command line.
said "Run $SETUP_RUN" || fail "bongos wait probe did not reach the host: exit $CLI_CODE: $(show)"
said "waiting on the environment" || said "waits on the environment" ||
  fail "bongos wait probe got another answer: exit $CLI_CODE: $(show)"
[ "$(host_json pid)" = "$HOST_PID" ] || fail "bongos wait probe started another host: $(cat "$PROJ/state/host.json")"
say "smoke: bongos wait probe $SETUP_RUN reached host $HOST_PID: $(show | head -n1)"

# ---------------------------------------------------------------------------------------------
step "Unattended 1: a lane run hits a fake limit stream and resumes the same session id after a fake reset"
lanes_started() { cliq lanes start; }
poll 60 "lanes start to be taken" lanes_started || fail "lanes start: $(show)"
poll 60 "the limit lane to call the fake Claude" has_calls 'c["mode"] == "LIMIT"' ||
  fail "the limit lane never ran its agent; the last events of its run: $(last_events "$LIMIT_ID")"
poll 240 "a resume of session $LIMIT_SESSION" has_calls "c['mode'] == 'LIMIT' and c['resume'] == '$LIMIT_SESSION'" ||
  fail "the limited run was not resumed with session $LIMIT_SESSION: $(cat "$SCRATCH/claude-calls.jsonl"); the last events of its run: $(last_events "$LIMIT_ID")"
[ "$(calls_with "c['mode'] == 'LIMIT' and c['resume'] is None")" = 1 ] ||
  fail "the limited node started a new session instead of resuming: $(cat "$SCRATCH/claude-calls.jsonl")"
say "smoke: the limited lane run resumed session $LIMIT_SESSION after the reset"

# ---------------------------------------------------------------------------------------------
step "Unattended 2: a lane whose drive is missing waits on environment and clears on bongos wait probe --lane when it appears"
land_files definitions/profiles/desk/profile.toml "$RUN/fixtures-53/profile.toml" \
  definitions/lanes/lanes.toml "$RUN/fixtures-53/lanes.toml" \
  definitions/lanes/hooks/cleanup.py "$RUN/fixtures-53/cleanup.py"
# A project profile is first installed in a window, where it is reviewed (`C-c w p i`, then y; see
# scenario 49); the window reads the fake mount table, with the drive still in it.
BONGOS_TEST_MOUNTINFO="$RUN/mountinfo-53" BONGOS_TEST_FREE_BYTES="$RUN/free-53" launch_drawn
focus_center
wkeys p i
act keys Return
wait_for_settled
act keys y
LAST_INSTALL="$HOME/.local/state/bongos/project-profiles/$PROJECT_ID/desk/last-install.txt"
poll 60 "the install of desk to write its result" test -f "$LAST_INSTALL" ||
  fail "the install of desk wrote no result"
say "smoke: $(head -n1 "$LAST_INSTALL")"
quit_app
# The lanes start with the drive mounted (a missing drive refuses the dispatcher's start), the
# mount and disk lanes paused so they take nothing yet; then the drive goes and they resume.
cli_ok lanes pause mount-1
cli_ok lanes pause disk-1
poll 60 "lanes start to be taken again" lanes_started || fail "lanes start: $(show)"
HOST_PID=$(host_json pid)
: >"$RUN/mountinfo-53"
cli_ok lanes resume mount-1
cli_ok lanes resume disk-1
mount_waits() { st_true 'L["mount-1"]["state"] == "waiting" and "not mounted" in (L["mount-1"]["reason"] or "")'; }
poll 120 "mount-1 to wait on the missing drive" mount_waits || fail "mount-1 does not wait on the drive: $(show)"
cli wait probe --lane mount-1
said "mount-1" || fail "bongos wait probe --lane said: $(show)"
mount_waits || fail "mount-1 stopped waiting while the drive is still missing: $(show)"
printf '36 1 8:17 / %s rw,relatime shared:1 - ext4 /dev/sdb1 rw label=BUILD53\n' "$DRIVE" >"$RUN/mountinfo-53"
cli_ok wait probe --lane mount-1
mount_runs() { st_true 'L["mount-1"]["state"] != "waiting"'; }
poll 30 "mount-1 to go on once the drive is back" mount_runs || fail "mount-1 still waits with the drive mounted: $(show)"
say "smoke: mount-1 waited on the missing drive and went on after bongos wait probe --lane mount-1"

# ---------------------------------------------------------------------------------------------
step "Unattended 3: a forced low free space runs the cleanup hook fixture"
# disk-1 still waits on the drive from stage 2; at its next recheck the drive is back and its disk
# is below the floor, so the environment handler runs its cleanup hook. The hook runs in the lane's
# named directory, which the lane's first job would have made; it has had none yet.
mkdir -p "$PROJ/lanes/disk-1/target"
printf '%s\n' 1000 >"$RUN/free-53"
cleanup_log() { find "$LOGS_DIR" "$DATA_DIR" -name 'disk-1-cleanup.log' 2>/dev/null | head -n1; }
cleanup_ran() { [ -n "$(cleanup_log)" ] && grep -q '"cleanup": "disk-1"' "$(cleanup_log)"; }
poll 180 "the cleanup hook of disk-1" cleanup_ran || fail "the cleanup hook did not run on low free space"
printf '%s\n' 500000000000 >"$RUN/free-53"
say "smoke: low free space ran the cleanup hook of disk-1: $(grep -h '^{' "$(cleanup_log)" | head -n1)"

# ---------------------------------------------------------------------------------------------
step "Unattended 4: a policy fixture refuses rg pat and allows a named file"
land_files definitions/policy/default.toml "$RUN/fixtures-53/policy.toml" \
  definitions/lanes/lanes.toml "$RUN/fixtures-53/lanes-policy.toml"
poll 60 "lanes start to be taken again" lanes_started || fail "lanes start: $(show)"
HOST_PID=$(host_json pid)
poll 180 "the policy run to call the hook" has_calls 'c["mode"] == "POLICY"' || fail "the policy task never ran its agent"
has_calls 'c["mode"] == "POLICY" and c["rg"][0] == 2 and "no-tree-search" in c["rg"][1]' ||
  fail "rg pat was not refused by policy no-tree-search: $(cat "$SCRATCH/claude-calls.jsonl")"
has_calls 'c["mode"] == "POLICY" and c["read"][0] == 0' ||
  fail "a Read of one named file was not allowed: $(cat "$SCRATCH/claude-calls.jsonl")"
say "smoke: the policy hook refused rg pat (no-tree-search) and allowed a Read of README.md"

# ---------------------------------------------------------------------------------------------
step "Unattended 5: an unattended question records a decision listed by bongos ledger decisions"
decision_listed() { cliq ledger decisions && said "Which label printer format"; }
poll 180 "the decision in bongos ledger decisions" decision_listed || fail "no decision listed: $(show)"
said "pdf" || fail "the decision does not name the default it took: $(show)"
say "smoke: bongos ledger decisions lists the question with its default"

# ---------------------------------------------------------------------------------------------
step "Unattended 6: a run claiming an unmerged PR fails verification with no judge row"
claim_failed() { cliq ledger jobs && said "claim not verified"; }
poll 180 "the claim run to fail verification" claim_failed || fail "the claim run did not fail verification: $(show)"
cli_ok ledger jobs
grep -qi "judge" "$CLI_OUT" && fail "a judge row exists for a run that failed verification: $(show)"
say "smoke: the claim of an OPEN pull request failed verification; no judge row"

# ---------------------------------------------------------------------------------------------
step "Unattended 7: a prerequisite is listed under Waiting on work and the run resumes the same session when it merges"
prereq_listed() { cliq ledger waits && awk '/^Waiting on work/{w=1} w && /Shared schema/{f=1} END{exit !f}' "$CLI_OUT"; }
poll 180 "the prerequisite under Waiting on work" prereq_listed || fail "bongos ledger waits: $(show)"
# The shared task merges through a run with a merge node: a quick job's success would wait on a
# person at the final merge gate, and the task would never get to merged.
cli_ok run "agent job" --task "$SHARED_ID"
poll 240 "a resume of session $PREREQ_SESSION" has_calls "c['mode'] == 'PREREQ' and c['resume'] == '$PREREQ_SESSION'" ||
  fail "the waiting run did not resume session $PREREQ_SESSION: $(cat "$SCRATCH/claude-calls.jsonl")"
say "smoke: Shared schema was listed under Waiting on work; the run resumed session $PREREQ_SESSION after it merged"

# ---------------------------------------------------------------------------------------------
step "Unattended 8: bongos ledger jobs and bongos ledger throughput print the night's rows"
cli_ok ledger jobs
for goal in "LIMIT cart totals" "POLICY tax rounding" "CLAIM checkout flow"; do
  said "$goal" || fail "bongos ledger jobs has no row for $goal: $(show)"
done
cli_ok ledger throughput
[ -s "$CLI_OUT" ] || fail "bongos ledger throughput printed nothing: $(show)"
say "smoke: bongos ledger jobs lists the night's jobs; throughput: $(head -n1 "$CLI_OUT")"

# ---------------------------------------------------------------------------------------------
step "Unattended 9: supervision: progress report runs on the fake runner and prints at most ten lines"
launch_drawn
focus_center
REPORT="$LOGS_DIR/progress-report.txt"
rm -f "$REPORT"
palette "supervision: progress report"
poll 120 "the progress report" test -s "$REPORT" || fail "supervision: progress report wrote nothing"
shot progress-report
[ "$(wc -l <"$REPORT")" -le 10 ] || fail "the progress report has more than ten lines: $(cat "$REPORT")"
quit_app
say "smoke: supervision: progress report printed $(wc -l <"$REPORT") lines"

cli_ok host stop --now
poll 120 "the host to exit" host_gone "$HOST_PID" || fail "the host $HOST_PID did not exit after bongos host stop"
cp "$RUN/config-backup/settings-53.json" "$CONFIG_DIR/settings.json"
