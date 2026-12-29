# Scenario for feature 121-retire-codex-runtime. Sourced by script/bongos/smoke after the base flow
# (the app is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME,
# DISPLAY, the proxy and the helpers of lib.sh. Debug builds only: it reads the Chats panel through
# `chat: dump view` (<logs>/chat-view.txt).
#
# Claude is the one agent runtime. What is left of Codex on a person's disk keeps working as far as
# reading goes, and is refused where it would run.
# Setup, all as files before the launch: a project `Legacy` with a leaf task `Legacy notes` in
# ~/.bongos/projects (the local layout, `project_repository` off), a chat record on the project with
# `agent = "codex"` (the shape the retired chat type wrote), the Codex CLI's own transcript of its
# session under ~/.codex, a profile workflow `retired-codex` whose one agent node names `codex`, and a
# user settings file with the stray `chats.agents.codex` and `confinement.agent_state_paths.codex`
# keys next to the Claude ones (`chats.agents.claude.command` names the fake Claude of
# crates/bongos_chat/test-fixtures, which logs every call).
# Toasts and the diagnostics buffer have no dump: the chat commands log each toast at debug, and
# `workflow: validate` logs its report at debug, so both are read from the log (RUST_LOG below).
#   1. Settings: the app starts with no settings error in the log; the Chats header reads
#      `claude: ready (...)` (the Claude command was kept and probed) and has no codex line.
#   2. List: the codex chat is listed under Open with `agent: codex` and the label
#      `retired agent: codex`; its record and the Codex transcript are byte-for-byte as written.
#   3. Open: `chat: open any` on it says the retirement message; the fake Claude is never launched.
#   4. Fork: `f` on its row in the list, into `Legacy notes`, says the same message; no record is
#      added under the project or the task, nothing is launched.
#   5. Workflow: `workflow: validate` reports exactly one problem for the codex node, on its line:
#      `the codex agent kind was retired; use claude`.
#   6. Nothing deleted: the record, the transcript and ~/.codex are still there, unchanged.
# The scenario leaves the app quit, restores settings.json and never writes final.png.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 121-retire-codex-runtime skipped under BONGOS_STOCK=1: the stock run has no Chats view"
  return 0
fi

for tool in python3 cmp; do
  command -v "$tool" >/dev/null || { echo "bongos: $tool is not installed; the scenario needs it" >&2; exit 1; }
done

fail() {
  echo "bongos: $*" >&2
  exit 1
}

CONFIG_DIR="$HOME/$BONGOS_CONFIG_PATH"
SETTINGS_FILE="$CONFIG_DIR/settings.json"
LOGS_DIR="$HOME/${BONGOS_LOG_PATH%/*}"
LOG_FILE="$LOGS_DIR/bongos.log"
CHAT_VIEW="$LOGS_DIR/chat-view.txt"
WORK_ROOT="$HOME/.bongos"
PROJECT_DIR="$WORK_ROOT/projects/legacy"
TASK_DIR="$PROJECT_DIR/tasks/legacy-notes"
FIXTURES="$BONGOS_ROOT/crates/bongos_chat/test-fixtures"
CHAT_BIN="$RUN/chat-bin-121"
CHAT_CWD="$RUN/legacy-src"
export FAKE_CLI_LOG="$RUN/fake-cli-121.log"
CHAT_ID="0196f3a0-7c1e-7d2a-9b1e-2f4d5c6b7a81"
CHAT_NAME="Old codex chat"
SESSION="0196f3a0-1111-7222-8333-444455556666"
RECORD="$PROJECT_DIR/chats/$CHAT_ID.toml"
TRANSCRIPT="$HOME/.codex/sessions/2026/11/08/rollout-2026-11-08T10-00-00-$SESSION.jsonl"
WORKFLOW_DIR="$WORK_ROOT/workflows/retired-codex"
RETIRED_MESSAGE="This chat ran on Codex, which bongos no longer supports. Its transcript stays readable; start a new chat to continue."
RETIRED_PROBLEM="the codex agent kind was retired; use claude"
# The chat and work toasts and the validate report are logged at debug. The directives name the crates: a
# module directive alone does not raise the logger's level. Unset again at the end.
export RUST_LOG="info,bongos_chat=debug,bongos_work=debug,bongos_workflow_ui=debug"

new_id() { cat /proc/sys/kernel/random/uuid; }

# --- Input -----------------------------------------------------------------------------------

choose() {
  act type_text "$1"
  act keys Return
}

palette() {
  act keys ctrl+shift+p
  choose "$1"
}

# Clicks the editor area left of the Chats dock, so the workspace has the keyboard focus.
focus_editor() {
  local WINDOW X Y WIDTH HEIGHT SCREEN
  eval "$(xdo getwindowgeometry --shell "$WIN")"
  xdo mousemove --window "$WIN" $((WIDTH / 5)) $((HEIGHT / 3)) click 1
  wait_for_settled
}

launch_drawn() {
  launch
  wait_for_window
  poll 60 "a rendered frame" ui_rendered
  wait_for_settled
}

# --- Reading ---------------------------------------------------------------------------------

# The Chats list with every task's chats (the dump format is described in scenario 04).
dump_chat_view() {
  rm -f "$CHAT_VIEW"
  palette "chat: dump view"
  assert_file "$CHAT_VIEW"
  cp "$CHAT_VIEW" "$RUN/chat-view-121-$1.txt"
}

dump_list() {
  keys ctrl+c c l
  wait_for_settled
  dump_chat_view "$1"
  if ! grep -q '^Scope: all tasks$' "$CHAT_VIEW"; then
    palette "chat: toggle all tasks"
    dump_chat_view "$1-all"
  fi
  grep -q '^Chats$' "$CHAT_VIEW" || fail "the Chats panel does not show the list: $(cat "$CHAT_VIEW")"
}

# The detail lines of the row named <name>, without their indent.
row_lines() {
  awk -v name="$1" '
    /^[A-Z]/ || /^$/ { hit = 0; next }
    substr($0, 1, 2) ~ /^[> ] $/ && substr($0, 3, 1) != " " { hit = (substr($0, 3) == name); next }
    hit { sub(/^ +/, ""); print }' "$CHAT_VIEW"
}

row_section() {
  awk -v name="$1" '
    /^Open \(/ { section = "open" }
    /^Archived \(/ { section = "archived" }
    substr($0, 1, 2) ~ /^[> ] $/ && substr($0, 3, 1) != " " && substr($0, 3) == name { print section; exit }' "$CHAT_VIEW"
}

row_has() { row_lines "$1" | grep -qE -- "$2"; }

row_selected() { grep -qxF -- "> $1" "$CHAT_VIEW"; }

# How many chat toasts said <text>, whole.
toast_count() { grep -cF -- "chat toast: $1" "$LOG_FILE" || true; }

toasts_at_least() { [ "$(toast_count "$1")" -ge "$2" ]; }

# 0 when the fake Claude was asked for anything but its version, help or login state.
claude_launched() {
  [ -f "$FAKE_CLI_LOG" ] && grep -vxE 'claude (--version|--help|-h|auth status)' "$FAKE_CLI_LOG" | grep -q .
}

claude_probed() { [ -f "$FAKE_CLI_LOG" ] && grep -qxF 'claude --version' "$FAKE_CLI_LOG"; }

records_in() { find "$1/chats" -maxdepth 1 -name '*.toml' 2>/dev/null | wc -l; }

validated() { grep -qF "$RETIRED_PROBLEM" "$LOG_FILE"; }

# ---------------------------------------------------------------------------------------------
step "Retired runtime setup: a Legacy project with a codex chat, its transcript, a codex workflow, stray codex settings"
mkdir -p "$RUN/config-backup" "$CHAT_BIN" "$CHAT_CWD" "$PROJECT_DIR/chats" "$TASK_DIR" "$(dirname "$TRANSCRIPT")" "$WORKFLOW_DIR"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-121.json"
: >"$FAKE_CLI_LOG"
cat >"$CHAT_BIN/claude" <<SH
#!/bin/sh
FAKE_CLI_LOG='$FAKE_CLI_LOG'
export FAKE_CLI_LOG
exec '$FIXTURES/fake-claude' "\$@"
SH
chmod +x "$CHAT_BIN/claude"

printf 'schema = 1\nid = "%s"\ntitle = "Legacy"\nrepositories = []\n' "$(new_id)" >"$PROJECT_DIR/project.toml"
cat >"$PROJECT_DIR/task.toml" <<TOML
schema = 1
id = "$(new_id)"
goal = "Legacy"
kind = "other"
status = "open"
created = 2026-11-08T09:00:00Z
TOML
cat >"$TASK_DIR/task.toml" <<TOML
schema = 1
id = "$(new_id)"
goal = "Legacy notes"
kind = "spike"
status = "open"
created = 2026-11-08T09:00:00Z
TOML
# The record as the retired Codex chat type wrote it: agent codex, its session id, prompted.
cat >"$RECORD" <<TOML
schema = 1
id = "$CHAT_ID"
agent = "codex"
session_id = "$SESSION"
type = "free"
name = "$CHAT_NAME"
named_by = "kyle"
cwd = "$CHAT_CWD"
layout = "chat-only"
created = 2026-11-08T10:00:00Z
last_active = 2026-11-08T10:30:00Z
prompted = true
TOML
cat >"$TRANSCRIPT" <<'JSONL'
{"type":"session_meta","payload":{"id":"legacy"}}
{"type":"message","payload":{"role":"user","content":"Summarize the ledger."}}
JSONL
cp "$RECORD" "$RUN/record-121.toml"
cp "$TRANSCRIPT" "$RUN/transcript-121.jsonl"

cat >"$WORKFLOW_DIR/workflow.toml" <<'TOML'
schema = 1
name = "retired-codex"
description = "A definition left over from the Codex runtime"
start = "work"

[inputs]
goal = { type = "text", from = "task.goal" }

[nodes.work]
kind = "agent"
purpose = "Do the work"
prompt = "work.md"
agent = "codex"
output = { summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
TOML
printf '{{inputs.goal}}\n' >"$WORKFLOW_DIR/work.md"
CODEX_LINE=$(grep -nxF 'agent = "codex"' "$WORKFLOW_DIR/workflow.toml" | cut -d: -f1)

cat >"$SETTINGS_FILE" <<JSON
{
  "base_keymap": "Emacs",
  "project_repository": { "enabled": false },
  "chats": {
    "enabled": true,
    "channels": false,
    "agents": {
      "claude": { "command": "$CHAT_BIN/claude", "extra_args": [] },
      "codex": { "command": "codex", "extra_args": ["--legacy"] }
    }
  },
  "confinement": {
    "agent_state_paths": {
      "claude": ["~/.claude", "~/.config/claude"],
      "codex": ["~/.codex"]
    }
  }
}
JSON
LOG_LINES_BEFORE=$(wc -l <"$LOG_FILE")
launch_drawn
focus_editor

# ---------------------------------------------------------------------------------------------
step "Retired 1: stray codex settings keys load; the Claude command is kept"
dump_list settings
poll 30 "the fake Claude to be probed" claude_probed
if ! grep -qE '^ *claude: ready \(' "$CHAT_VIEW"; then
  dump_list settings-again
fi
grep -qE '^ *claude: ready \(' "$CHAT_VIEW" || fail "the Claude CLI is not ready with the configured command: $(cat "$CHAT_VIEW")"
if grep -qE '^ *codex: ' "$CHAT_VIEW"; then fail "the Chats header has a codex line: $(cat "$CHAT_VIEW")"; fi
if tail -n +"$((LOG_LINES_BEFORE + 1))" "$LOG_FILE" | grep -qiE 'failed to (parse|load|migrate)|settings error|invalid settings|out of date'; then
  fail "the log reports a settings error: $(tail -n +"$((LOG_LINES_BEFORE + 1))" "$LOG_FILE" | grep -iE 'failed to (parse|load|migrate)|settings error|invalid settings|out of date' | head -n3)"
fi
say "smoke: settings with stray codex keys loaded; $(grep -E '^ *claude: ' "$CHAT_VIEW" | sed 's/^ *//')"

# ---------------------------------------------------------------------------------------------
step "Retired 2: the codex chat is listed with its retired label, and nothing on disk changed"
[ "$(row_section "$CHAT_NAME")" = open ] || fail "the codex chat is not under Open: $(cat "$CHAT_VIEW")"
row_has "$CHAT_NAME" '^agent: codex ' || fail "the codex chat's row does not read agent: codex: $(cat "$CHAT_VIEW")"
row_has "$CHAT_NAME" '^labels: .*retired agent: codex' || fail "the codex chat's row has no retired label: $(cat "$CHAT_VIEW")"
cmp -s "$RECORD" "$RUN/record-121.toml" || fail "listing changed the codex record: $(cat "$RECORD")"
cmp -s "$TRANSCRIPT" "$RUN/transcript-121.jsonl" || fail "listing changed the Codex transcript"
shot retired-chat-list
frame_has_ui retired-chat-list
say "smoke: the codex chat is listed: $(row_lines "$CHAT_NAME" | tr '\n' '|') ($RUN/retired-chat-list.png)"

# ---------------------------------------------------------------------------------------------
step "Retired 3: chat: open on the codex chat says it is retired and launches nothing"
focus_editor
palette "chat: open any"
choose "$CHAT_NAME"
poll 15 "the retirement message for chat: open" toasts_at_least "$RETIRED_MESSAGE" 1
shot retired-chat-open
frame_has_ui retired-chat-open
if claude_launched; then fail "chat: open on a codex chat ran the CLI: $(cat "$FAKE_CLI_LOG")"; fi
cmp -s "$RECORD" "$RUN/record-121.toml" || fail "chat: open changed the codex record: $(cat "$RECORD")"
say "smoke: chat: open refused with the retirement message ($RUN/retired-chat-open.png)"

# ---------------------------------------------------------------------------------------------
step "Retired 4: forking the codex chat from the list says it is retired and writes no record"
dump_list fork
if ! row_selected "$CHAT_NAME"; then
  keys Down
  wait_for_settled
  dump_chat_view fork-selected
fi
row_selected "$CHAT_NAME" || fail "the codex chat's row is not selected in the list: $(cat "$CHAT_VIEW")"
no_task_before=$(grep -cF 'work toast: There is no task' "$LOG_FILE" || true)
act keys f
# Typing into the list instead of the task picker would run its keys (a archives), so stop here.
[ "$(grep -cF 'work toast: There is no task' "$LOG_FILE" || true)" = "$no_task_before" ] ||
  fail "f on the codex row found no task to fork into: $(grep -F 'work toast' "$LOG_FILE" | tail -n3)"
choose "Legacy notes"
poll 15 "the retirement message for the fork" toasts_at_least "$RETIRED_MESSAGE" 2
shot retired-chat-fork
frame_has_ui retired-chat-fork
[ "$(records_in "$PROJECT_DIR")" = 1 ] || fail "the fork wrote a record under the project: $(ls "$PROJECT_DIR/chats")"
[ "$(records_in "$TASK_DIR")" = 0 ] || fail "the fork wrote a record under the task: $(ls "$TASK_DIR/chats")"
if claude_launched; then fail "forking a codex chat ran the CLI: $(cat "$FAKE_CLI_LOG")"; fi
say "smoke: the fork was refused with the retirement message and wrote nothing ($RUN/retired-chat-fork.png)"

# ---------------------------------------------------------------------------------------------
step "Retired 5: workflow: validate reports the codex node once, on its line"
focus_editor
palette "workflow: validate"
poll 60 "the validate report in the log" validated
problems=$(grep -cF "$RETIRED_PROBLEM" "$LOG_FILE" || true)
[ "$problems" = 1 ] || fail "validate reported the retired agent $problems times: $(grep -F "$RETIRED_PROBLEM" "$LOG_FILE")"
want="  error: [work] line $CODEX_LINE: $RETIRED_PROBLEM"
grep -qxF -- "$want" "$LOG_FILE" || fail "validate did not report '$want': $(grep -F "$RETIRED_PROBLEM" "$LOG_FILE")"
grep -qE "^retired-codex \(.*\) .*/workflow\.toml: 1 error, " "$LOG_FILE" ||
  fail "the retired-codex definition does not have exactly one error: $(grep -E '^retired-codex ' "$LOG_FILE")"
shot retired-workflow-validate
frame_has_ui retired-workflow-validate
say "smoke: workflow: validate:$want ($RUN/retired-workflow-validate.png)"

# ---------------------------------------------------------------------------------------------
step "Retired 6: nothing of Codex on disk was deleted or changed"
quit_app
cmp -s "$RECORD" "$RUN/record-121.toml" || fail "the codex record changed: $(cat "$RECORD" 2>&1)"
cmp -s "$TRANSCRIPT" "$RUN/transcript-121.jsonl" || fail "the Codex transcript changed or is gone"
[ -d "$HOME/.codex" ] || fail "~/.codex is gone"
say "smoke: the codex record, its transcript and ~/.codex are as written"

cp "$RUN/config-backup/settings-121.json" "$SETTINGS_FILE"
unset RUST_LOG
