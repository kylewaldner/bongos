# Scenario for feature 82-everything-is-a-buffer. Sourced by script/bongos/smoke after the base flow
# (the app is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME,
# DISPLAY, the proxy and the helpers of lib.sh. Debug builds only (the chat is read through
# `chat: dump view`). Emacs keymap (settings.json); the chat is a fake claude (the fixtures of
# bongos_chat), made on a task as scenario 04 does.
#
#   1. A file, a terminal, a chat, the Work view and Runs are each shown; the mode indicator is in
#      mode-indicator.png (file) and mode-indicator-<surface>.png.
#   2. In each of them C-x 2, C-x 0 and C-x b back leave the app alive with the surface shown again.
#   3. A long command in the terminal (`seq 1 200000`, then a marker written to a file) keeps running
#      while C-x 1 and C-x b come and go; the marker file is polled.
#   4. C-x k on the terminal with a running process asks first; the answer no keeps it, yes kills it.
#   5. C-x 3 in a file shows it twice; in a terminal it moves the terminal.
#   6. C-x b from a chat opens the switcher.
#   7. C-h m shows the help buffer (describe-mode.png).
#   8. A hidden chat's bell reaches the inbox: with the chat behind prompts.txt, a BEL written to the
#      chat's terminal (the tty of the fake claude the app runs) makes one chat-waiting item.
#   9. Hidden file, note and scratch buffers are listed by C-x b (switcher-hidden.png), the app is
#      quit and started again, and the switcher lists them again (switcher-restored.png) next to a
#      new shell. After the second quit no saved hidden buffer is a `*scratch-2*` (the scratch came
#      back once, as `*scratch*`). Which buffers are saved hidden depends on the tabs the panes
#      keep, so the note and chat rows are only logged; their restore is covered by unit tests.
# The scenario leaves the app quit and restores settings.json.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 82-everything-is-a-buffer skipped under BONGOS_STOCK=1: the stock run has no buffer registry"
  return 0
fi

for tool in python3 git; do
  command -v "$tool" >/dev/null || { echo "bongos: $tool is not installed; the scenario needs it" >&2; exit 1; }
done

CONFIG_DIR="$HOME/$BONGOS_CONFIG_PATH"
SETTINGS_FILE="$CONFIG_DIR/settings.json"
LOGS_DIR="$HOME/${BONGOS_LOG_PATH%/*}"
CHAT_VIEW="$LOGS_DIR/chat-view.txt"
WORK_ROOT="$HOME/.bongos"
PROJECT_DIR="$WORK_ROOT/projects/billing"
TASK_DIR="$PROJECT_DIR/tasks/prorate-invoices"
FIXTURES="$BONGOS_ROOT/crates/bongos_chat/test-fixtures"
CHAT_BIN="$RUN/buffers-chat-bin"
REPO=/tmp/buffers-src/billing
DONE_FILE="$RUN/done-82.txt"
export FAKE_CLI_LOG="$RUN/buffers-fake-cli.log"
GIT_ID=(-c user.name=bongos -c user.email=bongos@example.invalid)

fail() {
  echo "bongos: $*" >&2
  exit 1
}

window_title() { xdo getwindowname "$WIN" 2>/dev/null || true; }

in_title() {
  wait_for_title "$1" || fail "$2: the window title is '$(window_title)'"
}

INBOX="$WORK_ROOT/inbox"

# app_process <is|has> <text>: prints the tty (pts/N) of the first process under the app (APP_PID)
# on a terminal whose command line is <text> (is) or contains it (has); fails when there is none.
# Processes of other scenarios or of the machine never match.
app_process() {
  ps -eo pid=,ppid=,tty=,args= | python3 -I -c '
import sys
root, mode, text = sys.argv[1:4]
children = {}
for line in sys.stdin:
    fields = line.rstrip("\n").split(None, 3)
    if len(fields) == 4:
        children.setdefault(fields[1], []).append(fields)
todo = [root]
while todo:
    for pid, _, tty, args in children.get(todo.pop(), []):
        matches = args == text if mode == "is" else text in args
        if matches and tty.startswith("pts/"):
            print(tty)
            sys.exit(0)
        todo.append(pid)
sys.exit(1)' "$APP_PID" "$1" "$2"
}

sleep_running() { app_process is "sleep 600" >/dev/null; }
sleep_gone() { ! sleep_running; }

# chat_waiting_items: how many chat-waiting items the inbox holds, read or not.
chat_waiting_items() {
  { grep -rlx -- 'kind: chat-waiting' "$INBOX/new" "$INBOX/cur" 2>/dev/null || true; } | wc -l
}
has_chat_waiting_item() { [ "$(chat_waiting_items)" -ge 1 ]; }

# hidden_rows: the saved hidden buffers of the app's database, one `<kind> <record>` line each.
hidden_rows() {
  python3 -I - "$HOME" <<'PY'
import glob, sqlite3, sys
for path in glob.glob(sys.argv[1] + "/.local/share/*/db/0-*/db.sqlite"):
    db = sqlite3.connect("file:" + path + "?mode=ro", uri=True)
    try:
        rows = db.execute("select kind, record from hidden_buffers order by position").fetchall()
    except sqlite3.OperationalError:
        continue
    for kind, record in rows:
        print(kind, record)
PY
}

app_alive() { kill -0 "$APP_PID" 2>/dev/null; }

wkeys() { act keys ctrl+c w "$@"; }
cpick() { act keys ctrl+c c "$@"; }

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
  xdo mousemove --window "$WIN" $((WIDTH / 5)) $((HEIGHT / 3)) click 1
  wait_for_settled
}

# The restored layout has the file on the left and a terminal on the right.
focus_terminal() {
  local WINDOW X Y WIDTH HEIGHT SCREEN
  eval "$(xdo getwindowgeometry --shell "$WIN")"
  xdo mousemove --window "$WIN" $((WIDTH * 3 / 4)) $((HEIGHT / 3)) click 1
  wait_for_settled
}

launch_drawn() {
  launch
  wait_for_window
  poll 60 "a rendered frame" ui_rendered
  wait_for_settled
}

quit_with_prompt() {
  local pid=$APP_PID
  focus_editor
  keys ctrl+q
  wait_for_settled
  keys Return
  APP_PID=
  if ! poll 30 "the app to quit after the prompt" pid_gone "$pid"; then
    kill -TERM "$pid"
    return 1
  fi
  wait "$pid"
}

toml() {
  python3 -I -c 'import sys, tomllib; d = tomllib.load(open(sys.argv[1], "rb")); print(eval(sys.argv[2]))' "$1" "$2"
}
toml_is() { [ -f "$1" ] && [ "$(toml "$1" "$2" 2>/dev/null)" = "$3" ]; }
wait_toml() { poll 15 "$1: $2 == $3" toml_is "$1" "$2" "$3"; }

# switch_to <text>: C-x b, the text, Return.
switch_to() {
  act keys ctrl+x b
  act type_text "$1"
  act keys Return
  wait_for_settled
}

# mark <name>: a screenshot that must show the app's UI.
mark() {
  shot "$1"
  frame_has_ui "$1" || fail "$1.png shows no UI"
}

# roundtrip <name> <switcher text>: C-x 2 changes the screen, C-x 0 and C-x b bring the surface back.
roundtrip() {
  local before split closed back
  wait_for_settled
  before=$(screen_hash)
  act keys ctrl+x 2
  wait_for_settled
  split=$(screen_hash)
  [ "$split" != "$before" ] || fail "$1: C-x 2 changed nothing on screen"
  mark "split-$1"
  act keys ctrl+x 0
  wait_for_settled
  closed=$(screen_hash)
  [ "$closed" != "$split" ] || fail "$1: C-x 0 changed nothing on screen"
  switch_to "$2"
  app_alive || fail "$1: the app died after C-x 2, C-x 0, C-x b"
  mark "back-$1"
  back=$(screen_hash)
  say "smoke: $1: split, closed and switched back (screen hashes $before $split $closed $back)"
}

# ---------------------------------------------------------------------------------------------
step "buffers setup: a repository, the fake claude, base_keymap Emacs, the work settings"
mkdir -p "$RUN/config-backup" "$CHAT_BIN" /tmp/buffers-src
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-82.json"
: >"$FAKE_CLI_LOG"
cat >"$CHAT_BIN/claude" <<SH
#!/bin/sh
FAKE_CLI_LOG='$FAKE_CLI_LOG'
export FAKE_CLI_LOG
exec '$FIXTURES/fake-claude' "\$@"
SH
chmod +x "$CHAT_BIN/claude"
git init -q -b main "$REPO"
printf '# billing\n' >"$REPO/README.md"
git -C "$REPO" add README.md
git -C "$REPO" "${GIT_ID[@]}" commit -qm "first commit"
cat >"$SETTINGS_FILE" <<JSON
{
  "base_keymap": "Emacs",
  "project_repository": { "enabled": false },
  "chats": {
    "enabled": true,
    "channels": false,
    "agents": { "claude": { "command": "$CHAT_BIN/claude" } }
  },
  "work": {
    "repositories": [
      { "name": "billing", "path": "$REPO", "deployments": true, "merge_is_ship": true, "branch_template": "{slug}" }
    ]
  }
}
JSON
mkdir -p "$WORK_ROOT/oneoffs"
launch_drawn
wait_for_terminal
focus_editor
in_title 'Main\.kt' "the project did not restore"

# ---------------------------------------------------------------------------------------------
step "buffers 1: a file, a terminal, a chat, Work and Runs each show the mode indicator"
mark mode-indicator
say "smoke: the file view with the mode indicator: $(window_title)"
focus_terminal
mark mode-indicator-terminal
focus_editor
wkeys p n
choose Billing
assert_file "$PROJECT_DIR/task.toml"
# No command names a project's repository; edit project.toml in place, as scenario 04 does.
python3 -I -c 'import re, sys
p = sys.argv[1]
t = open(p).read()
line = "repositories = [\"billing\"]"
if re.search(r"^repositories = .*$", t, re.M):
    t = re.sub(r"^repositories = .*$", line, t, count=1, flags=re.M)
else:
    t = re.sub(r"^(title = .*)$", lambda m: m.group(1) + "\n" + line, t, count=1, flags=re.M)
open(p, "w").write(t)' "$PROJECT_DIR/project.toml"
wait_toml "$PROJECT_DIR/project.toml" 'd["repositories"]' "['billing']"
wkeys shift+n
choose billing
choose "Prorate invoices"
assert_file "$TASK_DIR/task.toml"
wkeys s
choose prorate
wait_worktree_line "$TASK_DIR" || fail "no worktree line: $(cat "$TASK_DIR/task.toml")"
poll 10 "the task worktree" test -d "$(worktree_of "$TASK_DIR")"
wkeys f
choose prorate
focus_editor
cpick n
choose claude
choose "implement:"
wait_for_settled
poll 15 "the fake claude to start" grep -qx "claude start" "$FAKE_CLI_LOG"
mark mode-indicator-chat
wkeys w
wait_for_settled
mark mode-indicator-work
act keys ctrl+c f w
wait_for_settled
mark mode-indicator-runs

# ---------------------------------------------------------------------------------------------
step "buffers 2: C-x 2, C-x 0 and C-x b bring each surface back"
# Focusing the task moved the window to the task's workspace: its file is prompts.txt, and its terminal
# is opened here.
act keys ctrl+grave
wait_for_settled
switch_to "prompts.txt"
in_title 'prompts\.txt' "C-x b prompts.txt"
roundtrip file "prompts.txt"
switch_to "bash"
roundtrip terminal "bash"
switch_to "implement claude"
roundtrip chat "implement claude"
switch_to "Work"
roundtrip work "Work"
switch_to "Runs"
roundtrip runs "Runs"

# ---------------------------------------------------------------------------------------------
step "buffers 3: a running terminal command survives C-x 1 and C-x b, and its marker arrives"
rm -f "$DONE_FILE"
switch_to "bash"
type_text "seq 1 200000; echo done-82 | tee '$DONE_FILE'"
keys Return
act keys ctrl+x 1
wait_for_settled
switch_to "prompts.txt"
switch_to "bash"
poll 120 "the marker line of the terminal command" grep -qx "done-82" "$DONE_FILE" || fail "the terminal command never finished"
wait_for_settled
mark terminal-done
say "smoke: the terminal ran to its marker after C-x 1 and C-x b"

# ---------------------------------------------------------------------------------------------
step "buffers 4: C-x k on a terminal with a running process asks first"
type_text "sleep 600"
keys Return
wait_for_settled
before=$(screen_hash)
act keys ctrl+x k
wait_for_settled
[ "$(screen_hash)" != "$before" ] || fail "C-x k on a running terminal asked nothing"
mark kill-terminal-prompt
act keys n
wait_for_settled
app_alive || fail "the app died after answering no"
sleep_running || fail "answering no to the kill prompt ended the running command"
# The tab is named after the foreground command now.
switch_to "sleep 600"
before=$(screen_hash)
act keys ctrl+x k
wait_for_settled
act keys y
wait_for_settled
[ "$(screen_hash)" != "$before" ] || fail "C-x k then y changed nothing on screen"
mark kill-terminal-done
poll 30 "the killed terminal's command to end" sleep_gone || fail "answering yes to the kill prompt left the command running"
app_alive || fail "the app died after killing the terminal"

# ---------------------------------------------------------------------------------------------
step "buffers 5: C-x 3 shows a file twice and moves a terminal"
switch_to "prompts.txt"
in_title 'prompts\.txt' "C-x b prompts.txt before C-x 3"
wait_for_settled
before=$(screen_hash)
act keys ctrl+x 3
wait_for_settled
[ "$(screen_hash)" != "$before" ] || fail "C-x 3 in a file changed nothing on screen"
mark split-right-file
act keys ctrl+x 0
act keys ctrl+grave
wait_for_terminal
wait_for_settled
before=$(screen_hash)
act keys ctrl+x 3
wait_for_settled
[ "$(screen_hash)" != "$before" ] || fail "C-x 3 in a terminal changed nothing on screen"
mark split-right-terminal
act keys ctrl+x 0
wait_for_settled
app_alive || fail "the app died after C-x 3 in the terminal"

# ---------------------------------------------------------------------------------------------
step "buffers 6: C-x b works from a chat"
switch_to "implement claude"
wait_for_settled
before=$(screen_hash)
act keys ctrl+x b
wait_for_settled
[ "$(screen_hash)" != "$before" ] || fail "C-x b from the chat opened no switcher"
mark chat-switcher
act keys ctrl+g
wait_for_settled

# ---------------------------------------------------------------------------------------------
step "buffers 7: C-h m shows the help buffer"
switch_to "prompts.txt"
before=$(screen_hash)
act keys ctrl+h m
wait_for_settled
[ "$(screen_hash)" != "$before" ] || fail "C-h m changed nothing on screen"
mark describe-mode
say "smoke: describe-mode.png; title: $(window_title)"
act keys ctrl+x k
wait_for_settled

# ---------------------------------------------------------------------------------------------
step "buffers 8: a hidden chat's bell reaches the inbox"
# The chat is shown, then prompts.txt takes its place in the same window: no window shows the chat.
switch_to "implement claude"
switch_to "prompts.txt"
in_title 'prompts\.txt' "C-x b prompts.txt before the bell"
before_bell=$(chat_waiting_items)
CHAT_TTY=$(app_process has "test-fixtures/fake-claude") || fail "no fake claude runs under the app"
# A BEL written to the chat's terminal reaches the app as the CLI's own bell would.
printf '\007' >"/dev/$CHAT_TTY"
chat_bell_posted() { [ "$(chat_waiting_items)" -gt "$before_bell" ]; }
poll 30 "the hidden chat's bell in the inbox" chat_bell_posted || fail "the hidden chat's bell made no inbox item"
wait_for_settled
[ "$(chat_waiting_items)" -eq $((before_bell + 1)) ] || fail "one bell made $(($(chat_waiting_items) - before_bell)) inbox items"
app_alive || fail "the app died after the chat's bell"
say "smoke: the hidden chat's bell made one chat-waiting inbox item"

# ---------------------------------------------------------------------------------------------
step "buffers 9: hidden buffers are listed, and come back after a restart with a new shell"
focus_editor
act keys ctrl+c s n
wait_for_settled
act type_text "hidden note 82"
mark hidden-note
palette "buffer: scratch"
wait_for_settled
act type_text "hidden scratch 82"
mark hidden-scratch
switch_to "prompts.txt"
in_title 'prompts\.txt' "C-x b prompts.txt before the switcher shot"
act keys ctrl+x b
wait_for_settled
mark switcher-hidden
act keys ctrl+g
quit_app || fail "the app did not quit"
launch_drawn
wait_for_terminal
focus_editor
act keys ctrl+x b
wait_for_settled
mark switcher-restored
act keys ctrl+g
say "smoke: switcher-restored.png lists the hidden buffers after the restart"
quit_app || fail "the app did not quit the second time"
saved=$(hidden_rows)
say "smoke: the hidden buffers saved after the restart: $(printf '%s\n' "$saved" | cut -c1-120 | tr '\n' ';')"
# The restart brings the scratch buffer back once, under its own name.
if printf '%s\n' "$saved" | grep -qF '"*scratch-2*"'; then
  fail "the scratch buffer came back as *scratch-2* after the restart"
fi

say "smoke: scenario 82-everything-is-a-buffer passed"
cp "$RUN/config-backup/settings-82.json" "$SETTINGS_FILE"
