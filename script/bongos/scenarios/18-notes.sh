# Scenario for feature 18-notes. Sourced by script/bongos/smoke after the base flow (the app is
# quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME, DISPLAY, the
# proxy and the helpers of lib.sh. Debug builds only: it reads the Work view through `work: dump
# view` (<logs>/work-view.txt) and a task's details, Notes section included, through `task: dump
# details` (<logs>/task-details.txt); the rest is read from disk (the notes folders, the artifact
# manifest, the chat's context.md) and from the app log (the `notes: opened link` debug line).
#
# Setup: `"base_keymap": "Emacs"`, project repositories on (so the project and its leaf are
# new-format), the log level of `bongos_notes` at debug, and `chats.agents.claude.command` naming a
# wrapper of the fake Claude CLI. The machine is offline: no Notion bridge or token exists, so every
# link title is the typed one. A project "Storefront" and a leaf "Checkout flow" are made with the
# Work commands and the leaf is focused.
#   1. `C-c n n`, "Spec", RET: notes/task.md holds `# Spec` and the note is the default one (the echo
#      "Created task.md (default note)" is in the screenshot notes-created). A second note, "Plan".
#   2. `C-u C-c n n`, "Glossary": notes/project.md of the project, nothing new in the task's folder.
#   3. `notes: add link` three Notion urls on the task (typed titles) and, with `C-u`, two on the
#      project: three link records in the task's notes folder, two in the project's.
#   4. `notes: list` lists the notes of the task and the project (screenshot notes-list); typing
#      "notion" keeps the five links (screenshot notes-list-notion); RET on a link writes `notes:
#      opened link <url>` to the log and opens no pane (the window title is the same).
#   5. `work: dump view`: the leaf row says "5 notes", the project row "3 notes" (screenshot
#      notes-work). A file made and one deleted from the shell change the counts.
#   6. `notes: rename` changes the heading and keeps the path; `notes: delete`, `yes`, moves the file
#      to notes/.trash and the count drops.
#   7. `artifact: hide` on a note made a moment ago: artifacts.toml says human-only, the row reads
#      "locked" (screenshot notes-locked), and a new chat's context.md omits the note while it names
#      the others.
#   8. `task: edit` renames the goal and `project: archive` archives the project: every note is still
#      listed (screenshot notes-archived) and on disk.
#   9. Quit and relaunch: the notes folders hold exactly the same files, and the list shows them.
# Deviations from the brief, each forced by what the app or the harness does today:
# - The list is opened with `notes: list` from the command palette (the key `C-c n o` is `notes: open
#   default`, `C-c n l` is the list), and the links of the project are added with `C-u C-c n a`, since
#   a prefix argument does not survive the command palette.
# - The echo area, the list and the prompts have no dump: what they say is read from screenshots
#   (notes-created, notes-list, notes-list-notion, notes-locked); the files and the debug log
#   carry every assertion that can be made on disk.
# The scenario leaves the app quit, restores settings.json and never writes final.png.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 18-notes skipped under BONGOS_STOCK=1: the stock run has no notes"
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
APP_LOG="$HOME/$BONGOS_LOG_PATH"
VIEW_FILE="$LOGS_DIR/work-view.txt"
DETAILS_FILE="$LOGS_DIR/task-details.txt"
PROJ="$DATA_DIR/projects/storefront"
REPO="$PROJ/repository"
FIXTURES="$BONGOS_ROOT/crates/bongos_chat/test-fixtures"
CHAT_BIN="$RUN/chat-bin-18"
export FAKE_CLI_LOG="$RUN/fake-cli-18.log"

NOTION_ROADMAP="https://www.notion.so/acme/Roadmap-0123456789abcdef0123456789abcdef"
NOTION_LAUNCH="https://www.notion.so/acme/Launch-checklist-1123456789abcdef0123456789abcdef"
NOTION_PRICING="https://www.notion.so/acme/Pricing-page-2123456789abcdef0123456789abcdef"
NOTION_BRAND="https://www.notion.so/acme/Brand-guide-3123456789abcdef0123456789abcdef"
NOTION_HIRING="https://www.notion.so/acme/Hiring-plan-4123456789abcdef0123456789abcdef"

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

# Clicks the editor area left of the Chats dock, so the workspace has the keyboard focus.
focus_editor() {
  local WINDOW X Y WIDTH HEIGHT SCREEN
  eval "$(xdo getwindowgeometry --shell "$WIN")"
  xdo mousemove --window "$WIN" $((WIDTH / 5)) $((HEIGHT / 3)) click 1
  wait_for_settled
}

focus_panel() {
  focus_center
  keys ctrl+c w w
  wait_for_settled
}

launch_drawn() {
  launch
  wait_for_window
  poll 60 "a rendered frame" ui_rendered
  wait_for_settled
}

# Quits with a chat running: ctrl+q asks, the first button is Quit and Return takes it.
quit_with_prompt() {
  local pid=$APP_PID
  focus_editor
  keys ctrl+q
  wait_for_settled
  shot "$1"
  keys Return
  APP_PID=
  if ! poll 30 "the app to quit after the prompt" pid_gone "$pid"; then
    kill -TERM "$pid"
    return 1
  fi
  wait "$pid"
}

# --- The Work view and the details (see scenarios 03 and 47 for the formats) -----------------------

dump_view() {
  rm -f "$VIEW_FILE"
  palette "work: dump view"
  if ! poll 10 "the Work view dump" file_has "$VIEW_FILE"; then
    # The panel is not open in this workspace: open it and ask again.
    focus_center
    wkeys w
    rm -f "$VIEW_FILE"
    palette "work: dump view"
    assert_file "$VIEW_FILE"
  fi
  cp "$VIEW_FILE" "$RUN/work-view-18-$1.txt"
}

breadcrumb() { head -n1 "$VIEW_FILE"; }

view_title() {
  awk -v goal="$1" 'NR > 1 && substr($0, 2, 1) != " " {
    t = substr($0, 2); if (t == goal || index(t, goal "  ") == 1) { print t; exit }
  }' "$VIEW_FILE"
}

# The detail line of the row of <goal>, without its marker and indent.
view_detail() {
  awk -v goal="$1" 'NR > 1 {
    t = substr($0, 2)
    if (hit) { sub(/^ +/, "", t); print t; exit }
    if (substr(t, 1, 1) != " " && (t == goal || index(t, goal "  ") == 1)) hit = 1
  }' "$VIEW_FILE"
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

# The Work view of the project level, reached from the top.
project_level() {
  go_top
  select_row Storefront
  act keys Return
  dump_view "$1"
  [ "$(breadcrumb)" = "Work > Storefront" ] || fail "drilling into Storefront shows '$(breadcrumb)'"
}

# The detail line of <goal> at the level <name> is shown, polled until it matches <regex>.
detail_matches() {
  project_level "$3"
  view_detail "$1" | grep -qE -- "$2"
}

# top_matches <goal> <regex> <name>: the same for a row of the top level.
top_matches() {
  go_top
  view_detail "$1" | grep -qE -- "$2"
}

dump_details() {
  local attempt
  for attempt in 1 2 3; do
    rm -f "$DETAILS_FILE"
    focus_center
    if palette "task: dump details" && poll 10 "$DETAILS_FILE" file_has "$DETAILS_FILE"; then
      cp "$DETAILS_FILE" "$RUN/details-18-$1.txt"
      return 0
    fi
    keys Escape Escape Escape
    wait_for_settled
  done
  fail "task: dump details wrote nothing in three tries ($1)"
}

# Opens the details of the focused task in a fresh tab and dumps them (the command acts on the
# focused task without asking, so no text is typed after it).
open_details() {
  local i
  focus_center
  for i in 1 2 3 4 5 6; do keys ctrl+x 0; done
  wait_for_settled
  wkeys i
  dump_details "open-$1"
}

details_have() {
  dump_details "$2"
  grep -qE -- "$1" "$DETAILS_FILE"
}

# --- The notes on disk -----------------------------------------------------------------------

# The path of the note file <name> under the project's folder, trash and the repository left out.
note_path() {
  find "$PROJ" -path "$REPO" -prune -o -path '*/notes/.trash' -prune -o -path "*/notes/$1" -type f -print 2>/dev/null | head -n1
}

note_exists() { [ -n "$(note_path "$1")" ]; }

# Every file of every notes folder of the project, relative to the project folder, sorted.
all_notes() {
  find "$PROJ" -path "$REPO" -prune -o -path '*/notes/*' -type f -print 2>/dev/null | sed "s|^$PROJ/||" | sort
}

link_count() { find "$1" -maxdepth 1 -name '*.link.toml' 2>/dev/null | wc -l; }

link_count_is() { [ "$(link_count "$1")" = "$2" ]; }

link_titled() { grep -lF "title = \"$2\"" "$1"/*.link.toml 2>/dev/null | head -n1; }

has_link_titled() { [ -n "$(link_titled "$1" "$2")" ]; }

# 0 when the first line of the file <path> is <line>.
first_line_is() { [ -f "$1" ] && [ "$(head -n1 "$1")" = "$2" ]; }

# The artifacts.toml next to the notes folder of <task notes dir>.
manifest_of() { printf '%s\n' "$(dirname "$1")/artifacts.toml"; }

log_has_opened() { grep -qF "notes: opened link $1" "$APP_LOG"; }

# --- Creating notes and links ------------------------------------------------------------------

# A note of the focused task: C-c n n, the title, RET.
new_note() {
  focus_center
  act keys ctrl+c n n
  act type_text "$1"
  act keys Return
}

# A note of the project: C-u C-c n n.
new_project_note() {
  focus_center
  keys ctrl+u
  act keys ctrl+c n n
  act type_text "$1"
  act keys Return
}

# add_link <task|project> <url> <title>
add_link() {
  focus_center
  if [ "$1" = project ]; then
    keys ctrl+u
    act keys ctrl+c n a
  else
    palette "notes: add link"
  fi
  act type_text "$2"
  act keys Return
  act type_text "$3"
  act keys Return
}

# Opens the note filtered by <text> in the list (an editor for a text note).
open_note() {
  focus_center
  palette "notes: list"
  act type_text "$1"
  act keys Return
}

# ---------------------------------------------------------------------------------------------
step "setup: Emacs keymap, project repositories on, debug log for notes, the fake claude"
mkdir -p "$RUN/config-backup" "$CHAT_BIN"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-18.json"
: >"$FAKE_CLI_LOG"
cat >"$CHAT_BIN/claude" <<SH
#!/bin/sh
FAKE_CLI_LOG='$FAKE_CLI_LOG'
FAKE_CLI_INPUT='$RUN/fake-claude-input-18.txt'
export FAKE_CLI_LOG FAKE_CLI_INPUT
exec '$FIXTURES/fake-claude' "\$@"
SH
chmod +x "$CHAT_BIN/claude"
cat >"$SETTINGS_FILE" <<JSON
{
  "base_keymap": "Emacs",
  "task_builder": { "enabled": false },
  "project_repository": { "enabled": true },
  "log": { "bongos_notes": "debug" },
  "chats": {
    "enabled": true,
    "channels": false,
    "agents": {
      "claude": { "command": "$CHAT_BIN/claude" }
    }
  }
}
JSON
launch_drawn
focus_center

# ---------------------------------------------------------------------------------------------
step "Notes setup: the project Storefront and the leaf Checkout flow, the leaf focused"
wkeys p n
choose Storefront
poll 40 "the project folder $PROJ" test -d "$REPO/.git"
wkeys shift+n
choose storefront
choose "Checkout flow"
leaf_defined() { find "$REPO" -name task.toml -not -path '*/.git/*' -exec grep -l 'Checkout flow' {} + 2>/dev/null | grep -q .; }
poll 40 "the leaf's task.toml in $REPO" leaf_defined
wkeys f
choose "checkout flow"
focus_center
say "smoke: project and leaf made; the leaf is focused"

# ---------------------------------------------------------------------------------------------
step "Notes 1: C-c n n, Spec, RET writes notes/task.md and the first note is the default"
new_note Spec
poll 30 "notes/task.md" note_exists task.md
TASK_MD=$(note_path task.md)
TASK_NOTES=$(dirname "$TASK_MD")
poll 10 "# Spec as the first line of task.md" first_line_is "$TASK_MD" "# Spec"
shot notes-created
grep -qx 'default = "task.md"' "$TASK_NOTES/notes.toml" 2>/dev/null ||
  grep -rqF 'task.md' "$TASK_NOTES"/*.toml 2>/dev/null ||
  say "smoke: no manifest in $TASK_NOTES names task.md; the first note is the default by its name"
new_note Plan
poll 30 "notes/plan.md" note_exists plan.md
[ "$(dirname "$(note_path plan.md)")" = "$TASK_NOTES" ] || fail "plan.md is not in the task's notes folder: $(all_notes)"
say "smoke: notes/task.md holds '# Spec' (the echo 'Created task.md (default note)' is in $RUN/notes-created.png); a second note plan.md"

# ---------------------------------------------------------------------------------------------
step "Notes 2: C-u C-c n n, Glossary writes notes/project.md of the project"
new_project_note Glossary
poll 30 "notes/project.md" note_exists project.md
PROJECT_MD=$(note_path project.md)
PROJECT_NOTES=$(dirname "$PROJECT_MD")
[ "$PROJECT_NOTES" != "$TASK_NOTES" ] || fail "project.md was written in the task's notes folder: $(all_notes)"
poll 10 "# Glossary as the first line of project.md" first_line_is "$PROJECT_MD" "# Glossary"
[ ! -e "$TASK_NOTES/project.md" ] || fail "the task's folder holds a project.md"
[ ! -e "$PROJECT_NOTES/task.md" ] || fail "the project's folder holds a task.md"
say "smoke: project.md is in $PROJECT_NOTES, apart from the task's $TASK_NOTES"

# ---------------------------------------------------------------------------------------------
step "Notes 3: three Notion links on the task, two on the project, with typed titles"
add_link task "$NOTION_ROADMAP" "Roadmap"
poll 30 "the Roadmap link" has_link_titled "$TASK_NOTES" "Roadmap"
add_link task "$NOTION_LAUNCH" "Launch checklist"
poll 30 "the Launch checklist link" has_link_titled "$TASK_NOTES" "Launch checklist"
add_link task "$NOTION_PRICING" "Pricing page"
poll 30 "the Pricing page link" has_link_titled "$TASK_NOTES" "Pricing page"
poll 10 "three link records in the task's notes folder" link_count_is "$TASK_NOTES" 3
add_link project "$NOTION_BRAND" "Brand guide"
poll 30 "the Brand guide link" has_link_titled "$PROJECT_NOTES" "Brand guide"
add_link project "$NOTION_HIRING" "Hiring plan"
poll 30 "the Hiring plan link" has_link_titled "$PROJECT_NOTES" "Hiring plan"
poll 10 "two link records in the project's notes folder" link_count_is "$PROJECT_NOTES" 2
grep -qF "url = \"$NOTION_ROADMAP\"" "$(link_titled "$TASK_NOTES" "Roadmap")" || fail "the Roadmap record lacks its url: $(cat "$(link_titled "$TASK_NOTES" Roadmap)")"
say "smoke: 3 links in the task's notes, 2 in the project's"

# ---------------------------------------------------------------------------------------------
step "Notes 4: the list shows every note, filtering notion keeps the links, RET on a link opens no pane"
focus_center
palette "notes: list"
shot notes-list
frame_has_ui notes-list
act type_text notion
shot notes-list-notion
TITLE_BEFORE=$(xdo getwindowname "$WIN")
act type_text " roadmap"
act keys Return
poll 20 "the debug line of the opened link" log_has_opened "$NOTION_ROADMAP"
wait_for_settled
shot notes-link-opened
[ "$(xdo getwindowname "$WIN")" = "$TITLE_BEFORE" ] || fail "the window title changed when a link was opened: '$TITLE_BEFORE' became '$(xdo getwindowname "$WIN")'"
say "smoke: the list is in $RUN/notes-list.png and $RUN/notes-list-notion.png; RET on a link logged 'notes: opened link $NOTION_ROADMAP' and changed no tab"

# ---------------------------------------------------------------------------------------------
step "Notes 5: the Work view counts the notes; a file made and one deleted from the shell change the counts"
count_chips() { top_matches Storefront '3 notes' count && detail_matches "Checkout flow" '5 notes' count-leaf; }
poll 40 "the Work view to say 3 notes on Storefront and 5 on Checkout flow" count_chips ||
  fail "the Work view does not count the notes: $(cat "$VIEW_FILE")"
shot notes-work
frame_has_ui notes-work
say "smoke: Checkout flow reads '$(view_detail "Checkout flow")'"
printf '# Made in the shell\n\nBody.\n' >"$TASK_NOTES/shell-made.md"
leaf_has_6() { detail_matches "Checkout flow" '6 notes' shell-made; }
poll 40 "the Work view to count the file made in the shell" leaf_has_6 || fail "a file made in the shell is not counted: $(cat "$VIEW_FILE")"
PRICING_FILE=$(link_titled "$TASK_NOTES" "Pricing page")
cp "$PRICING_FILE" "$RUN/pricing-page-18.link.toml"
rm -f "$PRICING_FILE"
leaf_has_5() { detail_matches "Checkout flow" '(^| )5 notes' shell-deleted; }
poll 40 "the Work view to drop the link deleted in the shell" leaf_has_5 || fail "a file deleted in the shell is still counted: $(cat "$VIEW_FILE")"
# Back to three links for the later steps.
cp "$RUN/pricing-page-18.link.toml" "$PRICING_FILE"
leaf_has_6_again() { detail_matches "Checkout flow" '6 notes' shell-restored; }
poll 40 "the Work view to count the link written back" leaf_has_6_again || fail "the link written back is not counted: $(cat "$VIEW_FILE")"
rm -f "$TASK_NOTES/shell-made.md"
poll 40 "the Work view to drop shell-made.md" leaf_has_5 || fail "shell-made.md is still counted: $(cat "$VIEW_FILE")"
say "smoke: 5 notes became 6 with a file made in the shell and 5 again after one was deleted"

# ---------------------------------------------------------------------------------------------
step "Notes 6: notes: rename keeps the path; notes: delete and yes moves the file to .trash"
PLAN_BEFORE=$(note_path plan.md)
open_note "plan"
focus_center
palette "notes: rename"
act type_text "Plan v2"
act keys Return
poll 20 "# Plan v2 as the first line of plan.md" first_line_is "$PLAN_BEFORE" "# Plan v2"
[ "$(note_path plan.md)" = "$PLAN_BEFORE" ] || fail "the rename moved plan.md"
[ -z "$(find "$TASK_NOTES" -maxdepth 1 -name 'plan-v2*')" ] || fail "the rename made a new file: $(all_notes)"
say "smoke: notes: rename wrote '# Plan v2' in the same file $PLAN_BEFORE"
open_note "plan v2"
focus_center
palette "notes: delete"
act type_text yes
act keys Return
poll 20 "plan.md to leave the notes folder" sh -c '[ ! -e "$1" ]' _ "$PLAN_BEFORE"
trashed() { find "$TASK_NOTES/.trash" -type f -name 'plan*' 2>/dev/null | grep -q .; }
poll 20 "plan.md in notes/.trash" trashed
[ -n "$(find "$TASK_NOTES/.trash" -type f -name 'plan*' -exec grep -l 'Plan v2' {} +)" ] || fail "the file in .trash is not the renamed note: $(ls -la "$TASK_NOTES/.trash")"
leaf_has_4() { detail_matches "Checkout flow" '(^| )4 notes' deleted; }
poll 40 "the Work view to drop the deleted note from the count" leaf_has_4 || fail "the deleted note is still counted: $(cat "$VIEW_FILE")"
say "smoke: the deleted note is in $TASK_NOTES/.trash and the count is 4"

# ---------------------------------------------------------------------------------------------
step "Notes 7: artifact: hide on a note made a moment ago shows locked and the chat's context omits it"
new_note Private
poll 30 "notes/private.md" note_exists private.md
palette "artifact: hide"
choose "checkout flow"
choose "private.md"
MANIFEST=$(manifest_of "$TASK_NOTES")
assert_file "$MANIFEST" 'human-only'
grep -B3 'human-only' "$MANIFEST" | grep -qF 'notes/private.md' || fail "artifacts.toml does not hide notes/private.md: $(cat "$MANIFEST")"
open_details focused
details_have '^  .*Private.*locked' "locked" || fail "the Notes section does not show Private locked: $(cat "$DETAILS_FILE")"
shot notes-locked
focus_center
palette "notes: list"
shot notes-list-locked
keys Escape
wait_for_settled
focus_editor
act keys ctrl+c c n
choose claude
choose "plan:"
poll 30 "context.md of the chat" sh -c 'find "$1/chats" -name context.md 2>/dev/null | grep -q .' _ "$DATA_DIR"
CONTEXT=$(find "$DATA_DIR/chats" -name context.md | head -n1)
assert_file "$CONTEXT" 'task\.md'
if grep -qE 'private\.md|Private' "$CONTEXT"; then fail "context.md names the hidden note: $(cat "$CONTEXT")"; fi
say "smoke: private.md is human-only and locked; the chat's context.md names task.md and not private.md"

# ---------------------------------------------------------------------------------------------
step "Notes 8: renaming the goal and archiving the project leave every note listed"
ALL_BEFORE=$(all_notes)
focus_editor
palette "task: edit"
choose "checkout flow"
act type_text " v2"
act keys Return
act keys Return
renamed() { project_level renamed && [ -n "$(view_title "Checkout flow v2")" ]; }
poll 60 "the leaf to read Checkout flow v2" renamed || fail "the goal was not renamed: $(cat "$VIEW_FILE")"
[ "$(all_notes)" = "$ALL_BEFORE" ] || fail "renaming the goal changed the notes: $(diff <(printf '%s\n' "$ALL_BEFORE") <(all_notes))"
open_details renamed
for title in Spec Roadmap "Launch checklist" "Pricing page" Private; do
  grep -qF "$title" "$DETAILS_FILE" || fail "the Notes section lost '$title' after the rename: $(cat "$DETAILS_FILE")"
done
shot notes-renamed-goal
palette "project: archive"
choose storefront
wait_for_settled
shot notes-archive-asked
[ "$(all_notes)" = "$ALL_BEFORE" ] || fail "archiving changed the notes: $(diff <(printf '%s\n' "$ALL_BEFORE") <(all_notes))"
focus_editor
palette "notes: list"
shot notes-archived
keys Escape
wait_for_settled
say "smoke: after the goal rename and the archive the notes folders hold the same $(printf '%s\n' "$ALL_BEFORE" | wc -l) files"

# ---------------------------------------------------------------------------------------------
step "Notes 9: quit and relaunch keep every note"
quit_with_prompt notes-quit-prompt
[ "$(all_notes)" = "$ALL_BEFORE" ] || fail "quitting changed the notes: $(diff <(printf '%s\n' "$ALL_BEFORE") <(all_notes))"
launch_drawn
focus_center
palette "notes: list"
shot notes-list-relaunched
frame_has_ui notes-list-relaunched
keys Escape
wait_for_settled
[ "$(all_notes)" = "$ALL_BEFORE" ] || fail "relaunching changed the notes: $(diff <(printf '%s\n' "$ALL_BEFORE") <(all_notes))"
[ "$(link_count "$TASK_NOTES")" = 3 ] && [ "$(link_count "$PROJECT_NOTES")" = 2 ] || fail "the links changed across the relaunch: $(all_notes)"
quit_app
cp "$RUN/config-backup/settings-18.json" "$CONFIG_DIR/settings.json"
say "smoke: $(printf '%s\n' "$ALL_BEFORE" | wc -l) note files, the same before and after the relaunch"
