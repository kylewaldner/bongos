# Scenario for feature 92-bongos-menu-bar. Sourced by script/bongos/smoke after the base flow (the app
# is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME, DISPLAY, the
# proxy and the helpers of lib.sh. Linux only: the menus are the title-bar menus (`title_bar.show_menus`).
#
# The bar has no dump, so the scenario reads it through its effects: a menu is opened with a click on
# its name, and every open menu is a different screen (screenshots menu-<name>-off.png and so on are
# kept for a person to read). Emacs is the base keymap (the base flow's VSCode pin is dropped from
# global_settings.json); settings.json carries the scenario's settings and is rewritten in place while
# the app runs.
#   1. chats, lanes and inbox are off. The ten menus (bongos, File, Edit, View, Go, Work, Chat, Notes,
#      Window, Help) open one by one, each a different screen.
#   2. Edit > Find and Replace > Search Forward (the Linux popup lists the submenu's entries inline,
#      so Down seven times reaches it) starts isearch: the strip at the bottom of the window changes,
#      the typed `fun` is found, RET leaves the cursor after it (a `#` typed there and saved shows
#      it), and the rows under the tab bar did not change, so no search bar opened.
#   3. chats, lanes and inbox turn on in settings.json. The Linux platform redraws no window when the
#      menus change, so the check moves the pointer (a redraw) between looks: the Work menu gains
#      Lanes and Inbox and the Chat menu changes. Chat > New Chat runs (chat-new.png).
#   4. base_keymap goes to VSCode: the Edit menu's binding text is different.
# The scenario leaves the app quit and restores settings.json, global_settings.json and Main.kt.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 92-bongos-menu-bar skipped under BONGOS_STOCK=1: the stock run has no bongos menus"
  return 0
fi

CONFIG_DIR="$HOME/$BONGOS_CONFIG_PATH"
SETTINGS_FILE="$CONFIG_DIR/settings.json"
GLOBAL_FILE="$CONFIG_DIR/global_settings.json"
MAIN="$RUN/project/Main.kt"
STRIP_ROWS=40
# Buffer lines 2 and 3 (no `fun` on them, no cursor, in the 1280x800 window): a search bar opening above
# the text would push them down, while the match highlights on lines 1 and 4 leave them alone.
# The band is a fixed place: a window of another size would need other numbers.
UNDER_TABS_FROM=160
UNDER_TABS_ROWS=45
MENU_NAMES=(bongos File Edit View Go Work Chat Notes Window Help)

command -v import >/dev/null || { echo "bongos: ImageMagick is not installed; the scenario needs it" >&2; exit 1; }

fail() {
  echo "bongos: $*" >&2
  exit 1
}

# crop_hash <first row> <row count>: the md5 of a band of the app window.
crop_hash() {
  local X Y WIDTH HEIGHT
  eval "$(xdo getwindowgeometry --shell "$WIN")"
  DISPLAY="$BONGOS_DISPLAY" import -window root \
    -crop "${WIDTH}x$2+${X}+$((Y + $1))" rgb:- | md5sum
}

bottom_hash() {
  local X Y WIDTH HEIGHT
  eval "$(xdo getwindowgeometry --shell "$WIN")"
  crop_hash $((HEIGHT - STRIP_ROWS)) "$STRIP_ROWS"
}

# popup_hash <menu name>: the md5 of the popup's top-left area, which the opaque popup alone paints.
popup_hash() {
  local X Y WIDTH HEIGHT
  eval "$(xdo getwindowgeometry --shell "$WIN")"
  DISPLAY="$BONGOS_DISPLAY" import -window root \
    -crop "260x220+$((X + ${MENU_X[$1]} - 10))+$((Y + 32))" rgb:- | md5sum
}

under_tabs_hash() { crop_hash "$UNDER_TABS_FROM" "$UNDER_TABS_ROWS"; }

write_settings() {
  # <$1> base keymap, <$2> chats, lanes and inbox enabled (true or false). In place: a rename over
  # the file would end the app's watch on it.
  cat >"$SETTINGS_FILE" <<JSON
{
  "base_keymap": "$1",
  "title_bar": { "show_menus": true },
  "minibuffer": { "style": "minibuffer" },
  "search": { "style": "emacs" },
  "chats": { "enabled": $2 },
  "lanes": { "enabled": $2 },
  "inbox": { "enabled": $2 }
}
JSON
}

# close_menu: Escape, then wait for the screen to settle.
close_menu() {
  act keys Escape
}

# The x of each menu's name in the title bar, at the default font (the bar's text is fixed).
declare -A MENU_X=([bongos]=30 [File]=67 [Edit]=95 [View]=126 [Go]=155 [Work]=185 [Chat]=219 [Notes]=254 [Window]=298 [Help]=340)

# open_menu <name>: a click on the name in the title bar opens the menu.
open_menu() {
  act xdo mousemove --window "$WIN" "${MENU_X[$1]}" 16 click 1
}

# ---------------------------------------------------------------------------------------------
step "menu bar: setup, Emacs keymap, menus in the title bar, chats, lanes and inbox off"
mkdir -p "$RUN/config-backup"
cp "$GLOBAL_FILE" "$RUN/config-backup/global-92.json"
cp "$MAIN" "$RUN/config-backup/Main-92.kt"
[ ! -f "$SETTINGS_FILE" ] || cp "$SETTINGS_FILE" "$RUN/config-backup/settings-92.json"
grep -v '"base_keymap"' "$RUN/config-backup/global-92.json" >"$GLOBAL_FILE"
printf 'fun main() {\n    println("hello")\n}\nfun other() {}\n' >"$MAIN"
write_settings Emacs false
launch
wait_for_window
wait_for_title 'Main\.kt'
poll 60 "a rendered frame" ui_rendered
wait_for_settled
xdo mousemove 700 500 click 1
wait_for_settled

# ---------------------------------------------------------------------------------------------
step "menu bar 1: every menu opens, one screen each"
declare -A seen=()
for name in "${MENU_NAMES[@]}"; do
  open_menu "$name"
  shot "menu-$name-off"
  h=$(screen_hash)
  [ -z "${seen[$h]:-}" ] || fail "menu $name looks like ${seen[$h]}"
  seen[$h]=$name
  close_menu
done

# ---------------------------------------------------------------------------------------------
step "menu bar 2: Edit > Find and Replace > Search Forward is isearch, with no search bar"
keys ctrl+Home
sleep 1
tabs_before=$(under_tabs_hash)
strip_before=$(bottom_hash)
open_menu Edit
# Undo, Redo, Cut, Copy, Paste, Select All, then Search Forward.
for _ in 1 2 3 4 5 6 7; do keys Down; done
shot menu-edit-selected
act keys Return
type_text fun
poll 30 "the isearch prompt in the strip" test "$(bottom_hash)" != "$strip_before"
wait_for_settled
shot menu-isearch
[ "$(under_tabs_hash)" = "$tabs_before" ] || fail "the rows under the tab bar changed while isearch was open: a search bar may have opened (menu-isearch.png)"
keys Return
sleep 1
type_text '#'
keys ctrl+x ctrl+s
poll 30 "the cursor after the found fun" test "$(cat "$MAIN")" = "$(printf 'fun# main() {\n    println("hello")\n}\nfun other() {}\n')" ||
  fail "Main.kt is $(od -c "$MAIN" | head -n8)"
[ "$(under_tabs_hash)" = "$tabs_before" ] || fail "the rows under the tab bar changed: a search bar may have opened (menu-isearch.png)"

# ---------------------------------------------------------------------------------------------
step "menu bar 3: chats, lanes and inbox on: the Work and Chat menus grow"
# The off baselines are taken here, after the editing above, in the same state the on menus are
# read in: only the settings change can make the popups differ.
open_menu Work
work_off=$(popup_hash Work)
close_menu
open_menu Chat
chat_off=$(popup_hash Chat)
close_menu
write_settings Emacs true
# Linux set_menus redraws no window: a pointer move gives the bar its next frame. The check is on
# the menus an open popup shows, with a redraw in between.
work_grew() {
  xdo mousemove $((600 + RANDOM % 80)) $((300 + RANDOM % 80))
  sleep 0.3
  open_menu Work
  local now
  now=$(popup_hash Work)
  close_menu
  [ "$now" != "$work_off" ]
}
poll 60 "the Work menu to gain Lanes and Inbox" work_grew
open_menu Work
shot menu-Work-on
close_menu
open_menu Chat
shot menu-Chat-on
[ "$(popup_hash Chat)" != "$chat_off" ] || fail "the Chat menu did not change when chats came on"
# New Chat is the first entry (Down skips disabled entries, so a disabled New Chat would select
# another one). The project has no task, so chat: new answers "There is no task" in the minibuffer
# strip, which was blank: that is the signal the entry ran (chat-new.png). Without a task there is
# no chat tab to look for.
close_menu
strip_pre_chat=$(bottom_hash)
open_menu Chat
keys Down
act keys Return
sleep 1
wait_for_settled
shot chat-new
[ "$(bottom_hash)" != "$strip_pre_chat" ] || fail "Chat > New Chat did not answer in the strip (chat-new.png)"
open_menu Notes
shot menu-Notes-on
close_menu

# ---------------------------------------------------------------------------------------------
step "menu bar 4: the VSCode keymap changes the binding text of the Edit menu"
open_menu Edit
edit_emacs=$(popup_hash Edit)
shot menu-Edit-emacs
close_menu
write_settings VSCode true
# The menus are rebuilt on the keymap reload; a popup reads the current menu, so reopen until the
# Edit menu is different, with a redraw in between.
edit_differs() {
  xdo mousemove $((600 + RANDOM % 80)) $((300 + RANDOM % 80))
  sleep 0.3
  open_menu Edit
  local now
  now=$(popup_hash Edit)
  close_menu
  [ "$now" != "$edit_emacs" ]
}
poll 60 "the Edit menu to show the VSCode bindings" edit_differs
open_menu Edit
shot menu-Edit-vscode
close_menu
quit_app

# ---------------------------------------------------------------------------------------------
step "menu bar: restore settings"
cp "$RUN/config-backup/global-92.json" "$GLOBAL_FILE"
cp "$RUN/config-backup/Main-92.kt" "$MAIN"
if [ -f "$RUN/config-backup/settings-92.json" ]; then
  cp "$RUN/config-backup/settings-92.json" "$SETTINGS_FILE"
else
  rm -f "$SETTINGS_FILE"
fi
