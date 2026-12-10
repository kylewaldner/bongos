# Scenario for feature 24-server-and-windows. Sourced by script/bongos/smoke after the base flow (the
# app is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME,
# DISPLAY, the proxy and the helpers of lib.sh.
#
# It drives the long-lived app through the command line client (target/debug/cli) and the Emacs
# window keys. Emacs is the default base keymap, so the scenario drops the base flow's VSCode pin
# from global_settings.json, as 14 does. Every stage is checked on disk, by the client's output or by
# the process table, never by a screenshot alone.
#   1. `cli --daemon` starts the app with no window; `cli --status` reports it running.
#   2. A second `cli --daemon` does nothing: same process, still no window.
#   3. `cli <dir> <file>` opens the project and the file in the running app, in a window.
#   4. C-x 5 2 opens a second window; an edit typed in one window and an edit typed in the other
#      both land in the one shared buffer (the saved file holds both).
#   5. A line killed in one window is yanked in the other.
#   6. C-x 5 o moves between the windows (the typed marker lands in the file of the window it
#      should), and C-x 5 l picks a window from the list.
#   7. `git commit` with EDITOR="cli --wait": C-c C-c finishes (git commits), then again with
#      C-c C-k (git aborts, no commit).
#   8. C-x 5 1 leaves one window; C-x 5 0 closes the last window and the process stays alive.
#   9. `cli <file>` opens a new window on the kept project: it shows the buffer again, with the
#      edit typed before the window was closed.
#  10. With two windows and an unsaved buffer, C-x C-c asks; c cancels, s saves all and quits.
#  11. The next start restores both windows.
# The scenario leaves the app quit and restores global_settings.json.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 24-server-and-windows skipped under BONGOS_STOCK=1: the stock run has no server"
  return 0
fi

GLOBAL_FILE="$HOME/$BONGOS_CONFIG_PATH/global_settings.json"
MAIN="$RUN/project/Main.kt"
SECOND="$RUN/project/w2.txt"
CLI="$CARGO_TARGET_DIR/debug/cli"

fail() {
  echo "bongos: $*" >&2
  exit 1
}

[ -x "$CLI" ] || fail "no client binary at $CLI: build it first (script/bongos/build)"

# The ids of the visible app windows, one per line.
wins() { xdo search --onlyvisible --class "$BONGOS_CLASS" 2>/dev/null | sort -n || true; }
win_count() { wins | wc -l; }
window_count_is() { [ "$(win_count)" = "$1" ]; }

focus() {
  WIN=$1
  xdo windowfocus --sync "$WIN"
}

# status_is <pattern>: `cli --status` prints a line matching the pattern.
status_is() {
  local out
  out=$("$CLI" --status 2>&1) || true
  grep -qE -- "$1" <<<"$out"
}

status_pid() {
  local out
  out=$("$CLI" --status 2>&1) || true
  sed -n 's/^.*(pid \([0-9][0-9]*\),.*$/\1/p' <<<"$out" | head -n1
}

# The app was not started by this shell (the client started it), so it is no child: it is gone when
# its /proc entry is, or when it is a zombie nobody reaped yet.
proc_gone() { [ ! -d "/proc/$1" ] || grep -q '^State:.*Z' "/proc/$1/status" 2>/dev/null; }

file_lacks() { ! grep -qE -- "$2" "$1"; }

# focus_title <pattern>: focus the window whose title matches.
find_title() {
  local id
  for id in $(wins); do
    if xdo getwindowname "$id" 2>/dev/null | grep -qE -- "$1"; then
      FOUND=$id
      return 0
    fi
  done
  return 1
}
focus_title() {
  poll 60 "a window titled $1" find_title "$1"
  focus "$FOUND"
}

# A window other than $1.
other_window() {
  local id
  FOUND=""
  for id in $(wins); do
    [ "$id" != "$1" ] && FOUND=$id
  done
  [ -n "$FOUND" ]
}

# save_and_check <file> <pattern>: C-x C-s in the focused window, then the file holds the pattern.
save_and_check() {
  keys ctrl+x ctrl+s
  assert_file "$1" "$2"
}

# ---------------------------------------------------------------------------------------------
step "Server and windows: setup"
mkdir -p "$RUN/config-backup"
cp "$GLOBAL_FILE" "$RUN/config-backup/global-24.json"
grep -v '"base_keymap"' "$RUN/config-backup/global-24.json" >"$GLOBAL_FILE"
printf 'second\n' >"$SECOND"
export GIT_AUTHOR_NAME=smoke GIT_AUTHOR_EMAIL=smoke@example.com
export GIT_COMMITTER_NAME=smoke GIT_COMMITTER_EMAIL=smoke@example.com

# 1. The daemon: no window, and --status says it runs.
step "Server and windows 1: cli --daemon starts the app with no window"
if "$CLI" --status >"$RUN/status-before.txt" 2>&1; then
  fail "cli --status found an app before the daemon started: $(cat "$RUN/status-before.txt")"
fi
grep -q 'not running' "$RUN/status-before.txt" || fail "cli --status did not say 'not running': $(cat "$RUN/status-before.txt")"
"$CLI" --daemon
poll 120 "cli --status to report the daemon running" status_is 'is running \(pid [0-9]+, 0 windows\)'
DAEMON_PID=$(status_pid)
[ -n "$DAEMON_PID" ] || fail "no pid in the status line"
APP_PID=$DAEMON_PID
[ "$(win_count)" = 0 ] || fail "the daemon has a visible window: $(wins | xargs)"
say "smoke: daemon running as pid $DAEMON_PID with no window"

# 2. A second --daemon is a no-op.
step "Server and windows 2: a second cli --daemon is a no-op"
second_out=$("$CLI" --daemon 2>&1) || fail "the second cli --daemon failed: $second_out"
[ -z "$second_out" ] || fail "the second cli --daemon printed: $second_out"
[ "$(status_pid)" = "$DAEMON_PID" ] || fail "the second cli --daemon changed the running process"
status_is '0 windows' || fail "the second cli --daemon opened a window"

# 3. A file opened from the client goes to the running app.
step "Server and windows 3: cli <dir> <file> opens the project and the file in the running app"
# The window is on the project folder, as a user opens a project, so its session can be restored
# (a window on a lone file is not). Later `cli <file>` calls open the file in that project.
"$CLI" "$RUN/project" "$MAIN"
wait_for_window
wait_for_title 'Main\.kt'
poll 60 "a rendered frame" ui_rendered
wait_for_settled
WIN1=$WIN
[ "$(status_pid)" = "$DAEMON_PID" ] || fail "cli <file> started another app"
status_is 'pid [0-9]+, 1 window\)' || fail "expected one window: $("$CLI" --status 2>&1)"

# 4. C-x 5 2: a second window, one shared buffer.
step "Server and windows 4: C-x 5 2 opens a second window sharing the buffer"
keys ctrl+End
type_text AAA
keys ctrl+x 5 2
poll 60 "a second window" window_count_is 2
other_window "$WIN1" || fail "no second window"
WIN2=$FOUND
status_is 'pid [0-9]+, 2 windows\)' || fail "expected two windows: $("$CLI" --status 2>&1)"
focus "$WIN2"
poll 60 "a rendered frame" ui_rendered
wait_for_settled
wait_for_title 'Main\.kt'
keys ctrl+End
type_text BBB
save_and_check "$MAIN" 'AAABBB'
shot two-windows
say "smoke: screenshot $RUN/two-windows.png"

# 5. Kill in one window, yank in the other.
step "Server and windows 5: a line killed in one window is yanked in the other"
type_text KILLME
save_and_check "$MAIN" 'KILLME'
# the save ends the file with a newline: the last line is empty, KILLME is the one above it
keys ctrl+End ctrl+p ctrl+a ctrl+k
keys ctrl+x ctrl+s
poll 30 "KILLME to leave Main.kt" file_lacks "$MAIN" KILLME
focus "$WIN1"
keys ctrl+End
keys ctrl+y
save_and_check "$MAIN" 'KILLME'

# 6. C-x 5 o and C-x 5 l. The second window shows w2.txt, the first Main.kt, so a marker typed
#    and saved shows which window got the keys.
step "Server and windows 6: C-x 5 o and C-x 5 l move between windows"
focus "$WIN2"
"$CLI" "$SECOND"
poll 60 "a window titled w2.txt" find_title 'w2\.txt'
[ "$FOUND" = "$WIN2" ] || fail "cli <file> opened w2.txt in window $FOUND, not in the focused window $WIN2"
wait_for_settled
keys ctrl+x 5 o
keys ctrl+End
type_text OTHERONE
save_and_check "$MAIN" 'OTHERONE'
file_lacks "$SECOND" OTHERONE || fail "C-x 5 o left the keys in the second window"
keys ctrl+x 5 o
keys ctrl+End
type_text OTHERTWO
save_and_check "$SECOND" 'OTHERTWO'
file_lacks "$MAIN" OTHERTWO || fail "the second C-x 5 o left the keys in the first window"
act keys ctrl+x 5 l
shot window-list
say "smoke: screenshot $RUN/window-list.png"
act keys Return
keys ctrl+End
type_text LISTONE
save_and_check "$MAIN" 'LISTONE'
file_lacks "$SECOND" LISTONE || fail "C-x 5 l did not move to the first window"

# 7. git commit with EDITOR="cli --wait".
step "Server and windows 7: git commit with EDITOR='cli --wait', finished then aborted"
git -C "$RUN/project" add Main.kt
(
  unset VISUAL GIT_EDITOR
  EDITOR="$CLI --wait" exec timeout 240 git -C "$RUN/project" commit
) >"$RUN/commit-1.out" 2>&1 &
GIT_PID=$!
focus_title 'COMMIT_EDITMSG'
poll 30 "the commit message to render" ui_rendered
keys ctrl+Home
type_text 'wait buffer finish'
keys ctrl+c ctrl+c
rc=0
wait "$GIT_PID" || rc=$?
[ "$rc" = 0 ] || fail "git commit exited $rc after C-c C-c: $(cat "$RUN/commit-1.out")"
[ "$(git -C "$RUN/project" log -1 --format=%s)" = "wait buffer finish" ] ||
  fail "C-c C-c did not commit: $(git -C "$RUN/project" log --oneline 2>&1)"
commits_before=$(git -C "$RUN/project" rev-list --count HEAD)

git -C "$RUN/project" add w2.txt
(
  unset VISUAL GIT_EDITOR
  EDITOR="$CLI --wait" exec timeout 240 git -C "$RUN/project" commit
) >"$RUN/commit-2.out" 2>&1 &
GIT_PID=$!
focus_title 'COMMIT_EDITMSG'
poll 30 "the commit message to render" ui_rendered
keys ctrl+c ctrl+k
rc=0
wait "$GIT_PID" || rc=$?
[ "$rc" != 0 ] || fail "git commit succeeded after C-c C-k: $(cat "$RUN/commit-2.out")"
[ "$(git -C "$RUN/project" rev-list --count HEAD)" = "$commits_before" ] || fail "C-c C-k still committed"
[ "$(status_pid)" = "$DAEMON_PID" ] || fail "the app died during the wait stage"
git -C "$RUN/project" reset -q

# 8. One window, then none, the process alive.
step "Server and windows 8: C-x 5 0 on the last window keeps the process alive"
window_ids=$(wins)
[ -n "$window_ids" ] || fail "no window left before closing"
focus "$(wins | head -n1)"
keys ctrl+x 5 1
poll 30 "one window after C-x 5 1" window_count_is 1
status_is 'pid [0-9]+, 1 window\)' || fail "expected one window: $("$CLI" --status 2>&1)"
focus "$(wins | head -n1)"
"$CLI" "$MAIN"
poll 60 "the window to show Main.kt" title_matches 'Main\.kt'
wait_for_settled
keys ctrl+End
type_text KEEPMARK
keys ctrl+x 5 0
poll 30 "no window after C-x 5 0" window_count_is 0
poll 30 "cli --status with no window" status_is 'is running \(pid [0-9]+, 0 windows\)'
kill -0 "$DAEMON_PID" || fail "the app exited when its last window closed"
[ "$(status_pid)" = "$DAEMON_PID" ] || fail "another process answers --status"

# 9. A new window has the buffer, with the unsaved edit.
step "Server and windows 9: reopening shows the buffer with its unsaved edit"
file_lacks "$MAIN" KEEPMARK || fail "KEEPMARK was saved before the window closed"
"$CLI" "$MAIN"
wait_for_window
wait_for_title 'Main\.kt'
poll 60 "a rendered frame" ui_rendered
wait_for_settled
save_and_check "$MAIN" 'KEEPMARK'

# 10. The quit prompt.
step "Server and windows 10: C-x C-c asks, c cancels, s saves all and quits"
WIN1=$WIN
keys ctrl+x 5 2
poll 60 "a second window" window_count_is 2
other_window "$WIN1" || fail "no second window"
poll 60 "a rendered frame" ui_rendered
wait_for_settled
# C-x 5 o makes the first window the one used last, which is where the quit question appears
keys ctrl+x 5 o
WIN=$WIN1
poll 10 "the first window to hold the X focus" test "$(xdo getwindowfocus)" = "$WIN1"
# Xvfb has no window manager, so focusing a window never raises it: the second window, opened
# later, stays on top of the first. Raise the first, or the screen shows none of its question.
xdo windowraise "$WIN1"
keys ctrl+End
type_text QUITMARK
act keys ctrl+x ctrl+c
shot quit-prompt
say "smoke: screenshot $RUN/quit-prompt.png"
file_lacks "$MAIN" QUITMARK || fail "QUITMARK was saved before the prompt was answered"
act keys c
sleep 1
kill -0 "$DAEMON_PID" || fail "cancelling the quit prompt quit the app"
status_is 'pid [0-9]+, 2 windows\)' || fail "the windows did not survive a cancelled quit: $("$CLI" --status 2>&1)"
act keys ctrl+x ctrl+c
keys s
poll 60 "the app to quit after s" proc_gone "$DAEMON_PID"
APP_PID=
assert_file "$MAIN" 'QUITMARK'
if "$CLI" --status >"$RUN/status-after.txt" 2>&1; then
  fail "cli --status still finds an app: $(cat "$RUN/status-after.txt")"
fi

# 11. Both windows come back.
step "Server and windows 11: the restart restores both windows"
launch
poll 120 "two restored windows" window_count_is 2
poll 60 "cli --status to report two windows" status_is 'pid [0-9]+, 2 windows\)'
wait_for_window
poll 60 "a rendered frame" ui_rendered
wait_for_settled
# Exactly the two windows open at the quit: no window closed earlier comes back with them.
sleep 2
window_count_is 2 || fail "the restart opened $(win_count) windows, not the two open at the quit"
shot restored-windows
say "smoke: screenshot $RUN/restored-windows.png"
quit_app
cp "$RUN/config-backup/global-24.json" "$GLOBAL_FILE"
