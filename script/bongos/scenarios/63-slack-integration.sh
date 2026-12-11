# Scenario for feature 63-slack-integration. Sourced by script/bongos/smoke after the base flow (the
# app is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME,
# DISPLAY, the proxy and the helpers of lib.sh. Dev builds only: what the status item and the read
# buffers show is read through `slack: dump state` (<logs>/slack-state.txt), a command that exists
# in dev builds (debug assertions) alone and deletes its file on a disconnect.
#
# script/bongos/fixtures/fake_slack.py is the Slack Web API on 127.0.0.1 (workspace Fake Team, user
# kyle; #general with 60 messages and a thread, #team, #release). It accepts one token, given to it
# alone through its environment, and logs `<method> <details> auth=<present|absent>` per request to
# $RUN/fake-slack.log, never a header value. The app is started with BONGOS_SLACK_API_URL at it,
# NO_PROXY=127.0.0.1 and ZED_RELEASE_CHANNEL=dev (the debug build's stable channel stores secrets in
# the system keychain, which the sandbox lacks; dev stores them in development_credentials).
#   1. Slack is on by default: before a connect the dump shows no status item and the fake has no
#      request.
#   2. A token Slack refuses: one auth.test, refused; nothing is stored.
#   3. The good token: one auth.test; the status item reads `Slack: Fake Team`; the token is in no
#      file under the run directory (config, data, logs), the credential store file aside, nor in
#      the app's arguments or environment.
#   4. slack: read channel #general: the newest 50 messages; slack: load older messages: the 10
#      before them, and nothing older.
#   5. slack: post of the selected region of a file to #team, confirmed with y: one
#      chat.postMessage with the region's text.
#   6. slack: reply on the thread's parent in the read buffer, confirmed: one chat.postMessage in
#      that thread.
#   7. A 429 burst: a post waits (the status item reads `Slack: waiting`), then goes out once.
#   8. A chat agent (the fake Claude behind a wrapper) on the task Ask the team of an old-format
#      project runs `bongos --slack post team ...` with its chat's environment: the post waits, the
#      dump lists it with `slack: post to #team waits for you` on that task and the Work view shows
#      the same needs-you reason; `slack: review pending posts` (picker, preview buffer, y) sends it
#      once.
#   9. A project repository Comms (added from a local bare remote) with the workflow `slack note`
#      (one slack-post of "<goal> is out" to #release) and a lane that runs it on code tasks.
#      `bongos run` (attended, in the window that holds the writer) posts at once with no gate.
#  10. `bongos lanes start` starts an engine host (inheriting the dev channel and the fake's url):
#      the lane's unattended run opens its start gate (needs you: gate: Post to #release ...) and
#      posts nothing; in a window attached as a client, `slack: allow channel` #release; the host
#      then posts once (through the dev credential file).
#  11. Slack revokes the token: the next read fails and the status item reads `Slack: reconnect`;
#      Slack accepts the token again and `slack: connect` with it reads `Slack: Fake Team` again.
#  12. slack: disconnect: connection.toml is gone and the item shows nothing.
# Deviations, each forced by the app or the harness:
# - The status item and toasts cannot be read from a script: `slack: dump state` (dev builds only)
#   writes what the item, the pending posts and the read buffers show.
# - The chat agent's task is in the old-format project Chatroom: a chat on a task of a project
#   repository fails to start ("Could not read what the task shares with chats:
#   <files>/<id>/task.toml"). The project has no allowed channels, so the agent's post always asks,
#   which is what step 8 checks.
# - The attended run then waits at the merge gate of its run branch; the check is the post node's
#   result in the run record, not the run's end.
# The scenario leaves the app quit, restores settings.json and never writes final.png.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 63-slack-integration skipped under BONGOS_STOCK=1: the stock run has no Slack"
  return 0
fi

CONFIG_DIR="$HOME/$BONGOS_CONFIG_PATH"
SETTINGS_FILE="$CONFIG_DIR/settings.json"
LOGS_DIR="$HOME/${BONGOS_LOG_PATH%/*}"
DATA_DIR="${LOGS_DIR%/logs}"
SLACK_DIR="$DATA_DIR/slack"
STATE_FILE="$LOGS_DIR/slack-state.txt"
FAKE_LOG="$RUN/fake-slack.log"
FAKE_PORT_FILE="$RUN/fake-slack.port"
FAKE_PID=""
TOKEN="xoxp-1111-2222-SmokeToken0123456789abcdef"
BAD_TOKEN="xoxp-1111-2222-RefusedToken0123456789abc"
VIEW_FILE="$LOGS_DIR/work-view.txt"
WORK_ROOT="$HOME/.bongos"
CHAT_PROJECT="$WORK_ROOT/projects/chatroom"
PROJ="$DATA_DIR/projects/comms"
STATE_DB="$PROJ/state/state.db"
HOST_FILE="$PROJ/state/host.json"
HOST_PID=""
CODE="$HOME/src/comms"
SEED="$RUN/seed-63"
BARE="$RUN/remote-63/comms.git"
SCRATCH="$RUN/slack-63"
GIT_ID=(-c user.name=bongos -c user.email=bongos@example.invalid)
CHAT_FIXTURES="$BONGOS_ROOT/crates/bongos_chat/test-fixtures"
CHAT_BIN="$RUN/slack-chat-bin"
export FAKE_CLI_LOG="$RUN/fake-cli-63.log"
AGENT_MARK="$SCRATCH/agent-posted"
AGENT_OUT="$SCRATCH/agent-slack.out"
AGENT_GO="$SCRATCH/agent-go"
AGENT_TEXT="standup notes from the agent"
BONGOS_CLI=${BONGOS_CLI:-$(dirname "$BONGOS_BIN")/cli}
CLI_OUT="$RUN/cli-63.out"
CLI_ERR="$RUN/cli-63.err"
CLI_CODE=0

for tool in git python3 curl find; do
  command -v "$tool" >/dev/null || { echo "bongos: $tool is not installed; the scenario needs it" >&2; exit 1; }
done

fail() {
  echo "bongos: $*" >&2
  exit 1
}

# The smoke trap waits for every child, so the fake must go first, with the exit status kept.
scenario_exit() {
  local rc=$?
  set +e
  [ -z "${FAKE_PID:-}" ] || kill "$FAKE_PID" 2>/dev/null
  [ -z "${HOST_PID:-}" ] || kill "$HOST_PID" 2>/dev/null
  [ ! -f "$RUN/config-backup/settings-63.json" ] || cp "$RUN/config-backup/settings-63.json" "$SETTINGS_FILE"
  (exit "$rc")
  cleanup
}
trap scenario_exit EXIT

# --- Input -----------------------------------------------------------------------------------

choose() {
  act type_text "$1"
  act keys Return
}

palette() {
  act keys ctrl+shift+p
  choose "$1"
}

focus_editor() {
  local WINDOW X Y WIDTH HEIGHT SCREEN
  eval "$(xdo getwindowgeometry --shell "$WIN")"
  xdo mousemove --window "$WIN" $((WIDTH * 3 / 5)) $((HEIGHT / 3)) click 1
  wait_for_settled
}

launch_drawn() {
  launch "$RUN/project"
  wait_for_window
  poll 60 "a rendered frame" ui_rendered
  wait_for_settled
}

quit_any() {
  local pid=$APP_PID
  focus_editor
  keys ctrl+q
  APP_PID=
  if ! poll 4 "the app to quit" pid_gone "$pid"; then
    keys d
    if ! poll 5 "the app to quit after the quit question" pid_gone "$pid"; then
      keys Return
    fi
  fi
  if ! poll 30 "the app to quit after the prompt" pid_gone "$pid"; then
    kill -TERM "$pid"
    return 1
  fi
  wait "$pid" || true
}

# --- The fake Slack ------------------------------------------------------------------------------

start_fake() {
  rm -f "$FAKE_PORT_FILE"
  env FAKE_SLACK_TOKEN="$TOKEN" python3 -I -u "$BONGOS_ROOT/script/bongos/fixtures/fake_slack.py" \
    "$FAKE_PORT_FILE" "$FAKE_LOG" >>"$RUN/fake-slack.out" 2>&1 &
  FAKE_PID=$!
  poll 15 "the fake Slack" test -s "$FAKE_PORT_FILE"
  FAKE_PORT=$(cat "$FAKE_PORT_FILE")
}

fake_control() {
  curl -s -f --noproxy '*' -X POST --data "$1" "http://127.0.0.1:$FAKE_PORT/control" >/dev/null ||
    fail "the fake Slack refused $1"
}

fake_count() { grep -c -E -- "$1" "$FAKE_LOG" || true; }
fake_has_count() { [ "$(fake_count "$1")" = "$2" ]; }
fake_at_least() { [ "$(fake_count "$1")" -ge "$2" ]; }
wait_fake() { poll "${3:-30}" "the fake to log $1 ($2 times)" fake_at_least "$1" "$2" || fail "the fake did not log $1: $(cat "$FAKE_LOG")"; }

# --- The dump ----------------------------------------------------------------------------------

dump_state() {
  local i
  for i in 1 2 3 4 5; do
    rm -f "$STATE_FILE"
    palette "slack: dump state"
    if poll 3 "the Slack state dump" test -f "$STATE_FILE" 2>/dev/null; then
      cp "$STATE_FILE" "$RUN/slack-state-$1.txt"
      return 0
    fi
  done
  fail "slack: dump state wrote nothing"
}

state_has() { grep -qxF -- "$1" "$STATE_FILE"; }
need_state() { state_has "$1" || fail "the Slack state lacks '$1': $(cat "$STATE_FILE")"; }

# wait_state <line> <name>: dumps again until the dump has the line.
dumped_has() { dump_state "$2" && state_has "$1"; }
wait_state() { poll "${3:-30}" "the Slack state to read '$1'" dumped_has "$1" "$2" || fail "the Slack state never read '$1': $(cat "$STATE_FILE")"; }

# The 0-based row of the first transcript line of the read buffers that ends with <$1>, as the
# buffer numbers its lines from 1.
buffer_line_of() {
  awk -v want="$1" '/^  \| / { n++; t = substr($0, 5); if (t ~ (want "$")) { print n; exit } }' "$STATE_FILE"
}

# Puts the cursor on line <$1> of the active editor with `emacs: goto line` from the palette (C-g is
# keyboard-quit in the Emacs keymap, and the palette names the one command, unlike a key chord).
go_to_line() {
  palette "emacs: goto line"
  act type_text "$1"
  act keys Return
}

# --- The project, its tasks, the Work view and the command line (see scenarios 46 and 48) ----------

wkeys() { act keys ctrl+c w "$@"; }

# Clicks the editor area between the docks (the Work panel is on the left, the chats on the right),
# so the workspace has the keyboard focus (a chat terminal sends C-c keys to the agent).
focus_center() { focus_editor; }

dump_view() {
  rm -f "$VIEW_FILE"
  palette "work: dump view"
  assert_file "$VIEW_FILE"
  cp "$VIEW_FILE" "$RUN/work-view-$1.txt"
}

breadcrumb() { head -n1 "$VIEW_FILE"; }

view_title() {
  awk -v goal="$1" 'NR > 1 && substr($0, 2, 1) != " " {
    t = substr($0, 2); if (t == goal || index(t, goal "  ") == 1) { print t; exit }
  }' "$VIEW_FILE"
}

# The detail line of the row of <goal> in the last dump, without its marker and indent.
view_detail() {
  awk -v goal="$1" 'NR > 1 {
    t = substr($0, 2)
    if (hit) { sub(/^ +/, "", t); print t; exit }
    if (substr(t, 1, 1) != " " && (t == goal || index(t, goal "  ") == 1)) hit = 1
  }' "$VIEW_FILE"
}

focus_panel() {
  focus_center
  keys ctrl+c w w
  wait_for_settled
}

select_row() {
  local pos sel tgt
  dump_view select
  pos=$(awk -v goal="$1" 'NR > 1 && substr($0, 2, 1) != " " {
    n++; t = substr($0, 2)
    if (substr($0, 1, 1) == ">") sel = n
    if (t == goal || index(t, goal "  ") == 1) tgt = n
  } END { print sel + 0, tgt + 0 }' "$VIEW_FILE")
  sel=${pos% *}
  tgt=${pos#* }
  [ "$tgt" -gt 0 ] || fail "no row '$1' in the Work view: $(cat "$VIEW_FILE")"
  focus_panel
  if [ "$sel" = 0 ]; then
    keys Down
    sel=1
  fi
  while [ "$sel" -lt "$tgt" ]; do keys Down; sel=$((sel + 1)); done
  while [ "$sel" -gt "$tgt" ]; do keys Up; sel=$((sel - 1)); done
  wait_for_settled
}

go_top() {
  local i
  for i in 1 2 3 4 5; do
    dump_view top
    [ "$(breadcrumb)" = Work ] && return 0
    palette "work: up"
  done
  fail "work: up did not reach the top level: $(breadcrumb)"
}

# project_level <project> <name>: dumps the level that lists the tasks of <project>, as <name>.
project_level() {
  go_top
  select_row "$1"
  act keys Return
  dump_view "$2"
  [ "$(breadcrumb)" = "Work > $1" ] || fail "drilling into $1 shows '$(breadcrumb)'"
}

view_lists() { dump_view listed; [ -n "$(view_title "$1")" ]; }
wait_listed() {
  go_top
  poll 40 "$1 in the Work view" view_lists "$1" || fail "$1 is not in the Work view: $(cat "$VIEW_FILE")"
}

# Focuses the task whose picker row has the words <$1> (C-c w f), then the editor area.
focus_task() {
  focus_center
  wkeys f
  act type_text zzz
  act keys BackSpace BackSpace BackSpace
  choose "$1"
  focus_center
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
  poll 40 "the worktree of $1 in the state store" worktree_in_state "$2" >/dev/null ||
    fail "$1 was not started: no worktree in the state store"
}

cli() {
  CLI_CODE=0
  env -u DISPLAY -u WAYLAND_DISPLAY "$BONGOS_CLI" "$@" >"$CLI_OUT" 2>"$CLI_ERR" || CLI_CODE=$?
}

cli_ok() {
  cli "$@"
  [ "$CLI_CODE" = 0 ] || fail "bongos $* exited $CLI_CODE: $(cat "$CLI_ERR") $(cat "$CLI_OUT")"
}

host_json() {
  python3 -I - "$HOST_FILE" "$1" <<'PY'
import json, sys
doc = json.load(open(sys.argv[1]))
print(doc.get(sys.argv[2], ""))
PY
}
host_mode_is() { [ -f "$HOST_FILE" ] && [ "$(host_json mode)" = "$1" ]; }

# The events.jsonl of every run of the project's tasks.
events_files() { find "$PROJ/files" -path '*/runs/*/attempts/*/events.jsonl' 2>/dev/null | sort; }

events_has() {
  local file
  while IFS= read -r file; do
    grep -qE -- "$1" "$file" && return 0
  done < <(events_files)
  return 1
}

agent_answered() { grep -q '^exit=' "$AGENT_OUT" 2>/dev/null; }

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
areas = []
created = $(iso_now)

[[todos]]
name = "implement"
TOML
}

# The project Comms as a git repository pushed to a local bare remote: three tasks, the workflow
# `slack note` (one slack-post to #release) and a lane table whose one lane runs it on code tasks.
build_seed() {
  rm -rf "$SEED"
  mkdir -p "$SEED/definitions"
  git init -q -b main "$SEED"
  printf '* text=auto\n' >"$SEED/.gitattributes"
  : >"$SEED/definitions/plan.md"
  PROJECT_ID=$(new_id)
  # The graph rebalancer is off: the tasks have no edges, and every landing that records a started
  # task would otherwise send it to the fake agent (see scenario 52).
  printf 'schema = 1\nid = "%s"\ntitle = "Comms"\nrepositories = ["comms"]\n\n[rebalance]\non_landing = false\n' "$PROJECT_ID" >"$SEED/definitions/project.toml"
  cat >"$SEED/definitions/task.toml" <<TOML
schema = 1
id = "$PROJECT_ID"
goal = "Comms"
kind = "other"
created = $(iso_now)
TOML
  write_task announce-release "Announce release" docs
  ANNOUNCE_ID=$LAST_ID
  write_task nightly-digest "Nightly digest" code
  NIGHTLY_ID=$LAST_ID
  mkdir -p "$SEED/definitions/lanes" "$SEED/definitions/workflows/slack-note"
  cat >"$SEED/definitions/lanes/lanes.toml" <<'TOML'
schema = 1
owner = "top"

[[kind]]
name = "ops"
count = 1
rules = ["ops"]

[rules.ops]
work_kind = "code"
state = ["ready", "in-progress"]
workflow = "slack note"
TOML
  cat >"$SEED/definitions/workflows/slack-note/workflow.toml" <<'TOML'
schema = 1
name = "slack note"
description = "Tells #release that the task's goal is done"
start = "post"

[inputs]
goal = { type = "text", from = "task.goal" }

[nodes.post]
kind = "program"
purpose = "Tell the team"
use = "slack-post"
with = { channel = "#release", text = "{{inputs.goal}} is out" }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
TOML
  git -C "$SEED" add -A
  git -C "$SEED" "${GIT_ID[@]}" commit -qm "the comms project"
  mkdir -p "$(dirname "$BARE")"
  git init -q --bare -b main "$BARE"
  git -C "$SEED" push -q "$BARE" main
}

toml() {
  python3 -I -c 'import sys, tomllib; d = tomllib.load(open(sys.argv[1], "rb")); print(eval(sys.argv[2]))' "$1" "$2"
}

toml_is() { [ -f "$1" ] && [ "$(toml "$1" "$2" 2>/dev/null)" = "$3" ]; }

wait_toml() { poll 20 "$1: $2 == $3" toml_is "$1" "$2" "$3"; }

# The directory of the task whose goal is <$1> under the old-format Work root.
task_dir_of() {
  python3 -I -c 'import os, sys, tomllib
for base, dirs, files in os.walk(sys.argv[1]):
    dirs[:] = [d for d in dirs if d not in (".git", "chats", "runs", "proposals")]
    if "task.toml" not in files:
        continue
    try:
        with open(os.path.join(base, "task.toml"), "rb") as f:
            d = tomllib.load(f)
    except Exception:
        continue
    if d.get("goal") == sys.argv[2]:
        print(base)
        break' "$WORK_ROOT" "$1"
}

have_task() { [ -n "$(task_dir_of "$1")" ]; }

have_chat_record() { ls "$1"/chats/*.toml >/dev/null 2>&1; }

# write_settings <project repositories on>: the Emacs keymap, the chat agent wrapper, the code
# repository and the lanes.
write_settings() {
  cat >"$SETTINGS_FILE" <<JSON
{
  "session": { "trust_all_worktrees": true },
  "base_keymap": "Emacs",
  "task_builder": { "enabled": false },
  "project_repository": { "enabled": $1 },
  "chats": {
    "enabled": true,
    "agents": {
      "claude": { "command": "$CHAT_BIN/claude" }
    }
  },
  "work": {
    "repositories": [
      { "name": "comms", "path": "$CODE", "deployments": true, "merge_is_ship": true, "branch_template": "{slug}" }
    ]
  },
  "lanes": { "reevaluate_interval": 2, "on_interruption": "ask" }
}
JSON
}

connect_with() {
  palette "slack: connect"
  act keys p
  act type_text "$1"
  shot "slack-token-modal-$2"
  frame_has_ui "slack-token-modal-$2"
  act keys Return
}

# ---------------------------------------------------------------------------------------------
step "Slack 1: on by default, nothing shown and nothing asked before a connect"
mkdir -p "$RUN/config-backup"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-63.json"
printf '{\n  "session": { "trust_all_worktrees": true }\n}\n' >"$SETTINGS_FILE"
printf 'release notes line one\nrelease notes line two\n' >"$RUN/project/notes.txt"
start_fake
export BONGOS_SLACK_API_URL="http://127.0.0.1:$FAKE_PORT/api/"
export NO_PROXY=127.0.0.1
export ZED_RELEASE_CHANNEL=dev
launch_drawn
focus_editor
dump_state before
need_state "enabled: true"
need_state "state: not connected"
need_state "status item: none"
[ ! -s "$FAKE_LOG" ] || fail "the fake has a request before a connect: $(cat "$FAKE_LOG")"
say "smoke: Slack is on by default; no status item and no request before a connect"

# ---------------------------------------------------------------------------------------------
step "Slack 2: a token Slack refuses is not stored"
connect_with "$BAD_TOKEN" bad
wait_fake '^auth\.test refused auth=present$' 1
wait_for_settled
[ "$(fake_count .)" = 1 ] || fail "the refused token made other requests: $(cat "$FAKE_LOG")"
[ ! -e "$SLACK_DIR/connection.toml" ] || fail "a refused token wrote connection.toml"
if [ -f "$CONFIG_DIR/development_credentials" ] && grep -qF -- "$BAD_TOKEN" "$CONFIG_DIR/development_credentials"; then
  fail "the refused token was stored"
fi
dump_state bad
need_state "state: not connected"
need_state "status item: none"
say "smoke: the refused token made one auth.test and stored nothing"

# ---------------------------------------------------------------------------------------------
step "Slack 3: the good token connects; the token is in no file"
connect_with "$TOKEN" good
wait_fake '^auth\.test auth=present$' 1
assert_file "$SLACK_DIR/connection.toml" 'Fake Team'
assert_file "$CONFIG_DIR/development_credentials"
wait_state "status item: Slack: Fake Team" connected
need_state "state: connected to Fake Team"
leaks=$(grep -rIlF -- "$TOKEN" "$RUN" --exclude=development_credentials 2>/dev/null || true)
[ -z "$leaks" ] || fail "the token is in: $leaks"
for proc_file in cmdline environ; do
  if tr '\0' '\n' <"/proc/$APP_PID/$proc_file" | grep -qF -- "$TOKEN"; then
    fail "the token is in the app's $proc_file"
  fi
done
say "smoke: connected; the status item reads Slack: Fake Team; the token is only in the credential store"

# ---------------------------------------------------------------------------------------------
step "Slack 4: read #general, then load older messages"
palette "slack: read channel"
wait_fake '^conversations\.list ' 1
choose "#general"
wait_fake '^conversations\.history C0GENERAL latest=none count=50 auth=present$' 1
dumped_read() { dump_state read && grep -qE '^  \| .*general message 60$' "$STATE_FILE"; }
poll 30 "the read buffer to show the newest message" dumped_read || fail "the read buffer lacks the newest message: $(cat "$STATE_FILE")"
grep -qE '^  Slack: #general older=yes ' "$STATE_FILE" || fail "the read buffer says nothing is older: $(cat "$STATE_FILE")"
if grep -qE '^  \| .*general message 10$' "$STATE_FILE"; then fail "the first page holds an old message: $(cat "$STATE_FILE")"; fi
shot slack-read-channel
frame_has_ui slack-read-channel
palette "slack: load older messages"
wait_fake '^conversations\.history C0GENERAL latest=1730000011\.000100 count=10 auth=present$' 1
dumped_older() { dump_state older && grep -qE '^  \| .*general message 1$' "$STATE_FILE"; }
poll 30 "the read buffer to show the oldest message" dumped_older || fail "load older did not add the oldest message: $(cat "$STATE_FILE")"
grep -qE '^  Slack: #general older=no ' "$STATE_FILE" || fail "the read buffer still says older messages exist: $(cat "$STATE_FILE")"
say "smoke: #general read 50 messages, then 10 older ones and the start of the conversation"

# ---------------------------------------------------------------------------------------------
step "Slack 5: post the selected region of a file to #team"
act keys ctrl+p
choose "notes.txt"
act keys ctrl+a
palette "slack: post"
choose "#team"
shot slack-post-confirm
frame_has_ui slack-post-confirm
[ "$(fake_count '^chat\.postMessage')" = 0 ] || fail "a post went out before the answer: $(cat "$FAKE_LOG")"
act keys y
wait_fake '^chat\.postMessage C0TEAM thread=none text=release notes line one\\nrelease notes line two(\\n)? auth=present$' 1
say "smoke: the region went to #team once, after y"

# ---------------------------------------------------------------------------------------------
step "Slack 6: reply in the thread at point"
act keys ctrl+w
dump_state thread
row=$(buffer_line_of 'general message 55')
[ -n "$row" ] || fail "no row of the thread's parent: $(cat "$STATE_FILE")"
go_to_line "$row"
palette "slack: reply"
choose "a reply from the smoke"
act keys y
wait_fake '^chat\.postMessage C0GENERAL thread=1730000055\.000100 text=a reply from the smoke auth=present$' 1
say "smoke: the reply went to the thread of general message 55"

# ---------------------------------------------------------------------------------------------
step "Slack 7: a 429 burst: the post waits, the item reads Slack: waiting, then it goes out once"
fake_control '{"op": "ratelimit", "retry_after": 40}'
palette "slack: post"
choose "after the wait"
choose "#team"
act keys y
wait_fake '^chat\.postMessage ratelimited auth=present$' 1
wait_state "status item: Slack: waiting" waiting 30
shot slack-waiting
frame_has_ui slack-waiting
wait_fake '^chat\.postMessage C0TEAM thread=none text=after the wait auth=present$' 1 80
[ "$(fake_count '^chat\.postMessage C0TEAM thread=none text=after the wait ')" = 1 ] || fail "the limited post went out more than once: $(cat "$FAKE_LOG")"
wait_state "status item: Slack: Fake Team" after-wait
say "smoke: the limited post waited behind Slack: waiting and went out once"
quit_any

# ---------------------------------------------------------------------------------------------
step "Slack 8 setup: a code repository, a chat agent behind a wrapper, a task of the project Chatroom"
mkdir -p "$CHAT_BIN" "$SCRATCH"
printf '[user]\n\tname = bongos\n\temail = bongos@example.invalid\n' >"$HOME/.gitconfig"
git init -q -b main "$CODE"
printf '# comms\n' >"$CODE/README.md"
git -C "$CODE" add README.md
git -C "$CODE" "${GIT_ID[@]}" commit -qm "first commit"
: >"$FAKE_CLI_LOG"
cat >"$CHAT_BIN/claude" <<SH
#!/bin/sh
# A chat launch (it has the chat channel) asks the bridge for one post, as an agent would, once the
# scenario says so (the go file), with the chat's own environment.
if [ -n "\${BONGOS_CHAT_ID:-}" ] && [ ! -e '$AGENT_MARK' ]; then
  : >'$AGENT_MARK'
  (
    tries=0
    until [ -e '$AGENT_GO' ] || [ \$tries -ge 600 ]; do sleep 0.2; tries=\$((tries + 1)); done
    '$BONGOS_BIN' --slack post team --text '$AGENT_TEXT' >'$AGENT_OUT.tmp' 2>&1
    echo "exit=\$?" >>'$AGENT_OUT.tmp'
    mv '$AGENT_OUT.tmp' '$AGENT_OUT'
  ) </dev/null >/dev/null 2>&1 &
fi
FAKE_CLI_LOG='$FAKE_CLI_LOG'
export FAKE_CLI_LOG
exec '$CHAT_FIXTURES/fake-claude' "\$@"
SH
chmod +x "$CHAT_BIN/claude"
write_settings false
launch_drawn
focus_center
wkeys p n
choose Chatroom
poll 15 "$CHAT_PROJECT/project.toml" test -f "$CHAT_PROJECT/project.toml"
python3 -I -c 'import re, sys
p = sys.argv[1]
t = open(p).read()
line = "repositories = [\"comms\"]"
if re.search(r"^repositories = .*$", t, re.M):
    t = re.sub(r"^repositories = .*$", line, t, count=1, flags=re.M)
else:
    t = re.sub(r"^(title = .*)$", lambda m: m.group(1) + "\n" + line, t, count=1, flags=re.M)
open(p, "w").write(t)' "$CHAT_PROJECT/project.toml"
wait_toml "$CHAT_PROJECT/project.toml" 'd["repositories"]' "['comms']"
focus_center
wkeys shift+n
choose chatroom
choose "Ask the team"
poll 15 "the task Ask the team" have_task "Ask the team"
ASK_DIR=$(task_dir_of "Ask the team")
ASK_ID=$(toml "$ASK_DIR/task.toml" 'd["id"]')
focus_center
wkeys s
choose "Ask the team"
wait_worktree_line "$ASK_DIR" || fail "Ask the team has no worktree line: $(cat "$ASK_DIR/task.toml")"
say "smoke: the task Ask the team of Chatroom is started"

# ---------------------------------------------------------------------------------------------
step "Slack 8: an agent's bongos --slack post to #team waits for you; slack: review pending posts sends it"
POSTS_BEFORE=$(fake_count '^chat\.postMessage C0TEAM ')
focus_task "Ask the team"
act keys ctrl+c c n
choose claude
choose "implement:"
poll 30 "a chat record of Ask the team" have_chat_record "$ASK_DIR" || fail "no chat record in $ASK_DIR/chats"
: >"$AGENT_GO"
poll 60 "the agent's bridge call" agent_answered || fail "the agent's bongos --slack call did not answer: $(cat "$AGENT_OUT" 2>/dev/null)"
grep -qE "^Waiting for your approval \(pending [0-9a-f]+-1\): post to #team$" "$AGENT_OUT" ||
  fail "the agent's post did not wait: $(cat "$AGENT_OUT")"
[ "$(fake_count '^chat\.postMessage C0TEAM ')" = "$POSTS_BEFORE" ] || fail "the agent's post went out unasked: $(cat "$FAKE_LOG")"
focus_center
wait_state "pending posts: 1" pending
grep -qE "^  [0-9a-f]+-1 task=$ASK_ID reason=slack: post to #team waits for you$" "$STATE_FILE" ||
  fail "the pending post is not the agent's, on its task: $(cat "$STATE_FILE")"
project_level Chatroom needs-you
[ "$(view_detail "Ask the team" | grep -o 'needs you: slack: post to #team waits for you' || true)" != "" ] ||
  fail "the Work view does not show the needs-you reason of Ask the team: $(cat "$VIEW_FILE")"
focus_center
palette "slack: review pending posts"
shot slack-review-picker
frame_has_ui slack-review-picker
choose "#team"
shot slack-review-preview
frame_has_ui slack-review-preview
[ "$(fake_count '^chat\.postMessage C0TEAM ')" = "$POSTS_BEFORE" ] || fail "the agent's post went out before the answer: $(cat "$FAKE_LOG")"
act keys y
wait_fake "^chat\\.postMessage C0TEAM thread=none text=$AGENT_TEXT auth=present\$" 1
wait_state "pending posts: 0" approved
say "smoke: the agent's post waited (needs you: slack: post to #team waits for you), was previewed and went out once after y ($RUN/slack-review-preview.png)"

quit_any

# ---------------------------------------------------------------------------------------------
step "Slack 9 setup: a project repository Comms with two tasks, the workflow slack note and a lane"
build_seed
write_settings true
launch_drawn
focus_center
wkeys g a
choose "$BARE"
poll 90 "the clone in $PROJ" test -d "$PROJ/repository/.git"
wait_listed Comms
for pair in "Announce release:$ANNOUNCE_ID" "Nightly digest:$NIGHTLY_ID"; do
  start_task "${pair%%:*}" "${pair#*:}"
done
host_mode_is window || fail "the window is not the writer: $(cat "$HOST_FILE" 2>/dev/null)"
say "smoke: Comms added from $BARE; two tasks started; the window is the writer"

# ---------------------------------------------------------------------------------------------
step "Slack 9: attended: bongos run slack note posts to #release at once"
# Runs are unattended by default (`unattended_runs.runs_unattended`), so this start says attended.
cli_ok run "slack note" --task "$ANNOUNCE_ID" --unattended off
grep -q '^Started the run ' "$CLI_OUT" || fail "bongos run said: $(cat "$CLI_OUT")"
wait_fake '^chat\.postMessage C0RELEASE thread=none text=Announce release is out auth=present$' 1 60
poll 60 "the attended run's post node to finish" events_has '"event":"NodeFinished","key":\{"node":"post".*"channel":"C0RELEASE"' ||
  fail "the attended run's post did not finish: $(cat $(events_files))"
if events_has '"event":"GateOpened","key":\{"node":"post"'; then fail "the attended run asked before posting: $(cat $(events_files))"; fi
[ "$(fake_count '^chat\.postMessage C0RELEASE thread=none text=Announce release is out ')" = 1 ] || fail "the attended run posted more than once: $(cat "$FAKE_LOG")"
say "smoke: the attended run posted 'Announce release is out' to #release with no gate"

# ---------------------------------------------------------------------------------------------
step "Slack 10: unattended: a lane's run waits at its gate on an engine host, then posts after slack: allow channel"
quit_any
lanes_started() { cli lanes start; [ "$CLI_CODE" = 0 ]; }
poll 60 "lanes start to be taken" lanes_started || fail "lanes start: $(cat "$CLI_ERR") $(cat "$CLI_OUT")"
host_mode_is host || fail "host.json does not say host: $(cat "$HOST_FILE")"
HOST_PID=$(host_json pid)
poll 90 "the lane's run to open its gate" events_has '"event":"GateOpened","key":\{"node":"post".*Nightly digest is out' ||
  fail "the lane's run did not ask: $(cat $(events_files) 2>/dev/null)"
if fake_at_least '^chat\.postMessage C0RELEASE thread=none text=Nightly digest is out ' 1; then
  fail "the unattended post went out before it was allowed: $(cat "$FAKE_LOG")"
fi
launch_drawn
focus_center
host_mode_is host || fail "the window took the writer from the host: $(cat "$HOST_FILE")"
project_level Comms gate
[ "$(view_detail "Nightly digest" | grep -o 'needs you: gate: Post to #release' || true)" != "" ] ||
  fail "the Work view does not show the gate of Nightly digest: $(cat "$VIEW_FILE")"
focus_task "Nightly digest"
palette "slack: allow channel"
choose "#release"
poll 20 "allowed.toml" test -f "$SLACK_DIR/allowed.toml" || fail "slack: allow channel wrote nothing"
grep -qF 'C0RELEASE' "$SLACK_DIR/allowed.toml" || fail "allowed.toml lacks #release: $(cat "$SLACK_DIR/allowed.toml")"
wait_fake '^chat\.postMessage C0RELEASE thread=none text=Nightly digest is out auth=present$' 1 90
say "smoke: the lane's run on host $HOST_PID asked (needs you: gate: Post to #release ...), then posted once #release was allowed"
quit_any
cli lanes stop
kill "$HOST_PID" 2>/dev/null || true
poll 60 "the engine host to exit" pid_gone "$HOST_PID" || fail "the engine host $HOST_PID did not exit"
HOST_PID=""
launch_drawn
focus_center

# ---------------------------------------------------------------------------------------------
step "Slack 11: a revoked token shows reconnect"
palette "slack: read channel"
choose "#release"
wait_fake '^conversations\.history C0RELEASE latest=none ' 1
fake_control '{"op": "revoke"}'
palette "slack: read channel"
choose "#team"
wait_fake '^conversations\.history revoked auth=present$' 1
wait_state "status item: Slack: reconnect" reconnect
need_state "state: reconnect Fake Team"
shot slack-reconnect
frame_has_ui slack-reconnect
say "smoke: the revoked token moved the status item to Slack: reconnect"
fake_control '{"op": "restore"}'
palette "slack: connect"
act keys y
act keys p
act type_text "$TOKEN"
shot slack-token-modal-again
frame_has_ui slack-token-modal-again
act keys Return
wait_fake '^auth\.test auth=present$' 2
wait_state "status item: Slack: Fake Team" reconnected
need_state "state: connected to Fake Team"
say "smoke: connecting again after the revoke read Slack: Fake Team"

# ---------------------------------------------------------------------------------------------
step "Slack 12: disconnect"
palette "slack: disconnect"
poll 20 "connection.toml to go" test ! -e "$SLACK_DIR/connection.toml" || fail "connection.toml is still there"
wait_state "status item: none" disconnected
need_state "state: not connected"
if grep -qF -- "$TOKEN" "$CONFIG_DIR/development_credentials" 2>/dev/null; then fail "the token is still in the credential store"; fi
if grep -q 'auth=absent' "$FAKE_LOG"; then fail "a request had no Authorization header: $(cat "$FAKE_LOG")"; fi
if grep -qF -- "$TOKEN" "$FAKE_LOG"; then fail "the fake's log has the token"; fi
cp "$FAKE_LOG" "$RUN/fake-slack-final.log"
say "smoke: disconnected; the fake logged $(grep -c . "$FAKE_LOG") requests, none without the header and none with its value"
quit_any

cp "$RUN/config-backup/settings-63.json" "$SETTINGS_FILE"
unset BONGOS_SLACK_API_URL NO_PROXY ZED_RELEASE_CHANNEL
kill "$FAKE_PID" 2>/dev/null || true
wait "$FAKE_PID" 2>/dev/null || true
FAKE_PID=""
trap cleanup EXIT
