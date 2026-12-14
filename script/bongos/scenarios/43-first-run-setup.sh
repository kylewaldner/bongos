# Scenario for feature 43-first-run-setup. Sourced by script/bongos/smoke after the base flow (the app
# is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME, DISPLAY, the
# proxy and the helpers of lib.sh.
#
#   1. On a machine that never ran the app (fresh_home), a start with no path shows the first-run
#      flow: the keymap page (Emacs is chosen), the prompt style page, the repositories page, where
#      a typed path to a git repository is added, and the summary. Finish writes settings.json,
#      records the repository and opens the Work panel. Screenshots are taken only while no text
#      field has focus (a blinking cursor would make them differ): setup-keymap.png,
#      setup-prompt.png, setup-repos.png, setup-summary.png and work-panel.png.
#   2. The start-up requests go only to the agent registry CDN (cdn.agentclientprotocol.com) and
#      127.0.0.1/localhost; the flow itself, from a settled start to Finish, adds no proxy line, and
#      the app log has no `bongos_net: blocked` line. No manifest is fetched without a .kt file.
#   3. settings.json names the fixture repository by its canonical path.
#   4. A second start with the seeded settings logs that no flow opened (and the first start's one
#      "flow opened" line is the only one); `settings: open general` opens the
#      settings editor at its General section; with the minibuffer style chosen there and applied with
#      `settings: apply`, ctrl-shift-p (the seed's VS Code pin) opens the strip at the bottom of the
#      window.
#   5. With the fixture moved away, the repository card in the General section says "Folder not found".
# The scenario leaves the app quit.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 43-first-run-setup skipped under BONGOS_STOCK=1: the stock run has no first-run setup"
  return 0
fi

command -v import >/dev/null || { echo "bongos: ImageMagick is not installed; the scenario needs it" >&2; exit 1; }

CONFIG_DIR="$HOME/$BONGOS_CONFIG_PATH"
SETTINGS_FILE="$CONFIG_DIR/settings.json"
LOG_FILE="$HOME/$BONGOS_LOG_PATH"
FIXTURE="$RUN/setup-repo"
STRIP_ROWS=40
# Where the Minibuffer style dropdown stands in the editor opened at the General section.
STYLE_DROPDOWN_X=367
STYLE_DROPDOWN_Y=265
# The first tab of the pane, which is not the editor's.
OTHER_TAB_X=425
OTHER_TAB_Y=48
# The editor's tab, which opens second.
SETTINGS_TAB_X=523
SETTINGS_TAB_Y=48
# Its second choice, "Minibuffer", in the menu that opens below it.
STYLE_CHOICE_X=430
STYLE_CHOICE_Y=321

fail() {
  echo "bongos: $*" >&2
  exit 1
}

# The editor's own commands stay gated by settings_editor.enabled; the scenario turns the gate on
# in the settings file the first run wrote.
enable_settings_editor() {
  sed -i '0,/{/s//{\n  "settings_editor": { "enabled": true },/' "$SETTINGS_FILE"
  grep -qF '"settings_editor"' "$SETTINGS_FILE" || fail "could not enable the settings editor in $SETTINGS_FILE"
}

proxy_lines() { wc -l <"$RUN/proxy.log"; }

blocked_lines() { { grep -c 'bongos_net: blocked' "$LOG_FILE" 2>/dev/null || true; } | head -n1; }

# The md5 of the bottom STRIP_ROWS rows of the app window, where the minibuffer strip opens.
bottom_hash() {
  local WINDOW X Y WIDTH HEIGHT SCREEN
  eval "$(xdo getwindowgeometry --shell "$WIN")"
  DISPLAY="$BONGOS_DISPLAY" import -window root \
    -crop "${WIDTH}x${STRIP_ROWS}+${X}+$((Y + HEIGHT - STRIP_ROWS))" rgb:- | md5sum
}

# click_window <x> <y>: a click at a point of the app window.
click_window() { xdo mousemove --window "$WIN" "$1" "$2" click 1; }

# slow_act <command...>: act for the settings editor page. Drawing all its rows takes several
# seconds a frame in a debug build, and the first frame after it opens takes half a minute, so an
# input shows on the screen late; the screen looks settled while that frame is still being drawn.
slow_act() {
  LAST_SCREEN=$(screen_hash)
  "$@"
  poll 120 "the screen to change after: $*" screen_changed
  wait_for_settled
}

# The first-run flow's own page is up when the screen has stopped changing and shows UI.
settle() {
  wait_for_settled
  poll 30 "a rendered frame" ui_rendered
  wait_for_settled
}

# The proxy log has stopped growing: its line count is the same on two polls a second apart.
PROXY_PREV=-1
proxy_quiet() {
  local now
  now=$(proxy_lines)
  if [ "$now" = "$PROXY_PREV" ]; then
    return 0
  fi
  PROXY_PREV=$now
  sleep 1
  return 1
}
wait_proxy_quiet() {
  PROXY_PREV=-1
  poll 60 "the proxy log to stop growing" proxy_quiet
}

# ---------------------------------------------------------------------------------------------
step "First run: the flow on a machine that never ran the app"
mkdir -p "$FIXTURE"
git -C "$FIXTURE" init -q
git -C "$FIXTURE" -c user.name=smoke -c user.email=smoke@example.invalid commit -q --allow-empty -m init
FIXTURE_CANON=$(cd -P "$FIXTURE" && pwd)

quit_check_app_gone() { [ -z "${APP_PID:-}" ] || ! kill -0 "$APP_PID" 2>/dev/null; }
quit_check_app_gone || fail "the app is still running before the scenario"

fresh_home
proxy_before=$(proxy_lines)

launch
wait_for_window
poll 60 "a rendered frame" ui_rendered
settle

# The Setup tab is the only tab and has the focus: the keys below go straight to the flow.
grep -qF 'first-run setup: flow opened' "$LOG_FILE" || fail "the first start did not open the flow: $(tail -n 20 "$LOG_FILE")"

# The "Start bongos at login?" question waits until the flow closes, so it is not asked yet.
wait_proxy_quiet
[ "$(grep -c 'start at login: asked' "$LOG_FILE")" = 0 ] || fail "the login question came up while the flow was open"
proxy_settled=$(proxy_lines)

shot setup-keymap
frame_has_ui setup-keymap || fail "setup-keymap.png is blank"

# Emacs is the preselected row: Enter chooses it and moves on to the prompt style page.
act keys Return
shot setup-prompt
frame_has_ui setup-prompt || fail "setup-prompt.png is blank"

# The modal dialog is preselected: Enter chooses it and moves on to the repositories page.
act keys Return

# Down to "Type a path", Enter opens the prompt for it.
act keys Down
act keys Return
act type_text "$FIXTURE_CANON"
act keys Return
settle
shot setup-repos
frame_has_ui setup-repos || fail "setup-repos.png is blank"

# The cursor is clamped to the last row, which is Next; Enter goes on to the summary.
keys Down Down Down Down Down
wait_for_settled
act keys Return
shot setup-summary
frame_has_ui setup-summary || fail "setup-summary.png is blank"

# Finish: writes the settings and opens the Work panel.
act keys Return
poll 30 "settings.json to name the fixture" file_has "$SETTINGS_FILE" "$FIXTURE_CANON"
settle

# Once the flow has closed, the first start asks "Start bongos at login?": wait for it to be shown,
# then answer no.
poll 60 "the start at login question" file_has "$LOG_FILE" 'start at login: asked'
wait_for_settled
act keys n
settle
shot work-panel
frame_has_ui work-panel || fail "work-panel.png is blank"

# The flow itself makes no request: no proxy line appeared between the settled start and Finish. The
# start-up requests before that go only to the agent registry CDN and the local host, and no
# manifest is fetched, since no .kt file was opened.
wait_proxy_quiet
[ "$(proxy_lines)" = "$proxy_settled" ] || fail "the first-run flow made a request: $(tail -n +$((proxy_settled + 1)) "$RUN/proxy.log")"
startup_hosts=$(head -n "$proxy_settled" "$RUN/proxy.log" | tail -n +$((proxy_before + 1)) | awk '{print $2}' | sort -u)
for host in $startup_hosts; do
  case "$host" in
    cdn.agentclientprotocol.com | 127.0.0.1 | localhost | 127.0.0.1:* | localhost:*) ;;
    *) fail "the first start reached the host $host" ;;
  esac
done
assert_no_zed_hosts
assert_no_marketplace_host
assert_no_manifest_host
[ "$(blocked_lines)" = 0 ] || fail "the first-run flow made a blocked request: $(grep 'bongos_net: blocked' "$LOG_FILE")"
grep -qF -- "\"path\": \"$FIXTURE_CANON\"" "$SETTINGS_FILE" || fail "settings.json lacks the repository path $FIXTURE_CANON: $(cat "$SETTINGS_FILE")"
[ -d "$HOME/.bongos" ] || fail "no $HOME/.bongos after Finish: $(ls -a "$HOME")"
quit_app

# ---------------------------------------------------------------------------------------------
step "Second start: no flow; General settings; the minibuffer style"
seed_settings
# `settings: open general` works with the gate off; `settings: apply` needs it on.
enable_settings_editor
launch
wait_for_window
poll 60 "a rendered frame" ui_rendered
settle
shot second-start
assert_file "$LOG_FILE" 'first-run setup: no flow on this start'
[ "$(grep -c 'first-run setup: flow opened' "$LOG_FILE")" = 1 ] || fail "the second start opened the flow again"

open_general() {
  act keys ctrl+shift+p
  act type_text "settings: open general"
  LAST_SCREEN=$(screen_hash)
  keys Return
  # The first open builds the schema of every setting, which takes almost a minute in a debug build.
  poll 150 "the settings editor to open" screen_changed
  settle
  sleep 45
}

# The repository cards of the General section of the editor: where "Folder not found" shows.
repos_hash() {
  local WINDOW X Y WIDTH HEIGHT SCREEN
  eval "$(xdo getwindowgeometry --shell "$WIN")"
  DISPLAY="$BONGOS_DISPLAY" import -window root -crop "940x110+$((X + 336))+$((Y + 640))" rgb:- | md5sum
}

open_general
shot general-settings
frame_has_ui general-settings || fail "general-settings.png is blank"

# Choose the minibuffer prompt style in the editor: open the Minibuffer style dropdown of the
# General section with a click, click its second choice, then run `settings: apply` (the command
# the header's Apply button runs). Nothing is written before it.
slow_act click_window "$STYLE_DROPDOWN_X" "$STYLE_DROPDOWN_Y"
settle
slow_act click_window "$STYLE_CHOICE_X" "$STYLE_CHOICE_Y"
settle
! grep -qF '"style": "minibuffer"' "$SETTINGS_FILE" || fail "the style was written before Apply"
# The editor's page does not take the key that opens the palette, so the command runs from the
# other tab.
slow_act click_window "$OTHER_TAB_X" "$OTHER_TAB_Y"
act keys ctrl+shift+p
act type_text "settings: apply"
act keys Return
settle
poll 120 "$SETTINGS_FILE to match style minibuffer" file_has "$SETTINGS_FILE" '"style": "minibuffer"'

# The seed pins VS Code, so ctrl-shift-p now opens the strip at the bottom, not the palette.
strip_before=$(bottom_hash)
slow_act keys ctrl+shift+p
[ "$(bottom_hash)" != "$strip_before" ] || fail "ctrl-shift-p did not open the minibuffer strip"
shot strip-open
keys Escape
settle
# The repository cards, as the editor's page shows them while the folder is there.
slow_act click_window "$SETTINGS_TAB_X" "$SETTINGS_TAB_Y"
sleep 45
repos_ok=$(repos_hash)
shot repositories-ok
slow_act click_window "$OTHER_TAB_X" "$OTHER_TAB_Y"
quit_app

# ---------------------------------------------------------------------------------------------
step "A moved repository: the General section of the editor says Folder not found"
mv "$FIXTURE" "$FIXTURE.moved"
launch
wait_for_window
poll 60 "a rendered frame" ui_rendered
settle
open_general
shot repositories-missing
[ "$(repos_hash)" != "$repos_ok" ] || fail "the repository row did not change after the folder moved (no Folder not found)"
# The editor's page does not take the quit key either: leave it for the other tab.
slow_act click_window "$OTHER_TAB_X" "$OTHER_TAB_Y"
quit_app
