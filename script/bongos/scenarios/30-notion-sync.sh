# Scenario for feature 30-notion-sync. Sourced by script/bongos/smoke after the base flow (the app is
# quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME, DISPLAY, the
# proxy and the helpers of lib.sh. script/bongos/fixtures/fake_notion.py is a stdlib Notion server on
# 127.0.0.1 (page "Smoke Notes" with a heading, paragraphs, a bullet with a nested child and a
# child_database placeholder; an unshared "Private Page"). It logs `<METHOD> <path> auth=<present|
# absent>` to $RUN/fake-notion.log, never the header value, and `--edit <block> <text>` simulates a
# teammate. The app is started with BONGOS_NOTION_API_URL at it and NO_PROXY=127.0.0.1, with
# ZED_RELEASE_CHANNEL=dev so the token store is the development credential file.
#   1. A git docs home refuses a notion command and sends nothing. `project: set docs home` to notion.
#   2. `notion: set token`, typed into the masked modal: one users/me call (auth present).
#   3. `notion: pull` of a linked page (its link record listed human-only in artifacts.toml): a
#      Markdown note and a hidden record of the page exist.
#   4. Two paragraphs are edited; `notion: push` asks (the note is human-only), `no` sends nothing,
#      `yes` sends two block updates and nothing else (the placeholder block is not touched).
#   5. A teammate edits a block; another local edit; push refuses. `notion: pull` asks to merge and
#      `yes` merges both; push succeeds (one more update).
#   6. A page the integration cannot see: pull says so and writes no note.
#   7. After a restart with a human-only text note open, `notion: new page` asks, then for a parent
#      page, and creates the page.
#   8. The token is found nowhere under the throwaway home and run directory (the credential file
#      aside), nor in the fake's log.
# The scenario reads the app only through files, the fake's log and screenshots (the echo area and
# the question have no dump).
# It leaves the app quit and restores settings.json.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 30-notion-sync skipped under BONGOS_STOCK=1: the stock run has no Notion sync"
  return 0
fi

CONFIG_DIR="$HOME/$BONGOS_CONFIG_PATH"
SETTINGS_FILE="$CONFIG_DIR/settings.json"
WORK_ROOT="$HOME/.bongos"
PROJECT_DIR="$WORK_ROOT/projects/docs"
NOTES="$PROJECT_DIR/notes"
FAKE_LOG="$RUN/fake-notion.log"
FAKE_PORT_FILE="$RUN/fake-notion.port"
FAKE_PID=""
TOKEN="ntn_SmokeToken0123456789abcdefghijkl"
SMOKE_URL="https://www.notion.so/Smoke-Notes-11111111111111111111111111111111"
PRIVATE_URL="https://www.notion.so/Private-Page-33333333333333333333333333333333"
NOTE="$NOTES/smoke-notes.md"
SIDECAR="$NOTES/.smoke-notes.md.notion.toml"

command -v python3 >/dev/null || { echo "bongos: python3 is not installed; the scenario needs it" >&2; exit 1; }

fail() {
  echo "bongos: $*" >&2
  exit 1
}

# The smoke trap waits for every child, so the fake must go first, with the exit status kept.
scenario_exit() {
  local rc=$?
  set +e
  [ -z "${FAKE_PID:-}" ] || kill "$FAKE_PID" 2>/dev/null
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
  launch "$RUN/project" "$@"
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
    keys Return
  fi
  if ! poll 30 "the app to quit after the prompt" pid_gone "$pid"; then
    kill -TERM "$pid"
    return 1
  fi
  wait "$pid"
}

# Focuses the project named <$1> (C-c w f), then the editor.
focus_task() {
  act keys ctrl+c w f
  act type_text zzz
  act keys BackSpace BackSpace BackSpace
  choose "$1"
  focus_editor
}

# Answers the open yes or no question with <$1>, then waits for the screen to settle.
answer() {
  act type_text "$1"
  act keys Return
  wait_for_settled
}

# --- The fake Notion server ----------------------------------------------------------------------

start_fake() {
  rm -f "$FAKE_PORT_FILE"
  python3 -I -u "$BONGOS_ROOT/script/bongos/fixtures/fake_notion.py" --port-file "$FAKE_PORT_FILE" \
    --log "$FAKE_LOG" >>"$RUN/fake-notion.out" 2>&1 &
  FAKE_PID=$!
  poll 15 "the fake Notion server" test -s "$FAKE_PORT_FILE"
  FAKE_PORT=$(cat "$FAKE_PORT_FILE")
}

# The number of lines of the fake's log that match the extended pattern <$1>.
fake_count() { grep -c -E -- "$1" "$FAKE_LOG" || true; }

fake_has_count() { [ "$(fake_count "$1")" = "$2" ]; }

fake_at_least() { [ "$(fake_count "$1")" -ge "$2" ]; }

# A block update is `PATCH .../blocks/<id>`; appends end in /children and are not matched.
UPDATE='^PATCH (/v1)?/blocks/[0-9a-fA-F-]+ auth=present$'

# The id of the block of the sidecar whose markdown is <$1>.
block_id_of() {
  python3 -I -c 'import sys, tomllib
d = tomllib.load(open(sys.argv[1], "rb"))
for b in d["block"]:
    if b["markdown"] == sys.argv[2]:
        print(b["id"])
        break' "$SIDECAR" "$1"
}

replace_in_note() {
  python3 -I -c 'import sys
p = sys.argv[1]
t = open(p).read()
if sys.argv[2] not in t:
    sys.exit("no %r in %s" % (sys.argv[2], p))
open(p, "w").write(t.replace(sys.argv[2], sys.argv[3], 1))' "$NOTE" "$1" "$2"
}

note_has() { grep -qF -- "$1" "$NOTE"; }

# Lists <$1> (a path under the project) as human-only in the project's artifacts.toml. A new project
# shares new files, and a pulled note takes its link record's visibility.
hide_artifact() {
  python3 -I -c 'import os, sys
p = sys.argv[1]
head = "" if os.path.exists(p) else "schema = 1\n"
with open(p, "a") as f:
    f.write("%s\n[[artifact]]\npath = \"%s\"\nvisibility = \"human-only\"\n" % (head, sys.argv[2]))' \
    "$PROJECT_DIR/artifacts.toml" "$1"
}

# Fails when the fake has a request that is not an expected one: <$1> is the number of lines the
# log may have.
log_has_lines() { [ "$(grep -c . "$FAKE_LOG" || true)" = "$1" ]; }

# ---------------------------------------------------------------------------------------------
step "Notion 1: a git docs home refuses, then project: set docs home to notion"
mkdir -p "$RUN/config-backup"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-30.json"
cat >"$SETTINGS_FILE" <<JSON
{
  "base_keymap": "Emacs",
  "project_repository": { "enabled": false }
}
JSON
start_fake
[ ! -s "$FAKE_LOG" ] || fail "the fake has a request before the app started: $(cat "$FAKE_LOG")"
export BONGOS_NOTION_API_URL="http://127.0.0.1:$FAKE_PORT"
export NO_PROXY=127.0.0.1
export ZED_RELEASE_CHANNEL=dev
launch_drawn
focus_editor
mkdir -p "$WORK_ROOT/oneoffs"
palette "project: new"
choose Docs
assert_file "$PROJECT_DIR/task.toml"
assert_file "$PROJECT_DIR/project.toml"
focus_task Docs
# The default docs home is git: the command only says so.
palette "notion: pull"
wait_for_settled
shot notion-git-home
frame_has_ui notion-git-home
[ ! -s "$FAKE_LOG" ] || fail "a notion command in a git home sent a request: $(cat "$FAKE_LOG")"
palette "project: set docs home"
choose notion
wait_for_settled
act keys Return
wait_for_settled
assert_file "$PROJECT_DIR/project.toml" 'notion'
[ ! -s "$FAKE_LOG" ] || fail "setting the docs home sent a request: $(cat "$FAKE_LOG")"
say "smoke: the git home refused and sent nothing; the docs home is notion ($RUN/notion-git-home.png)"

# ---------------------------------------------------------------------------------------------
step "Notion 2: notion: set token (masked modal): one users/me call, and the token is nowhere"
palette "notion: set token"
act type_text "$TOKEN"
shot notion-token-modal
frame_has_ui notion-token-modal
act keys Return
poll 30 "the token check" fake_has_count '^GET (/v1)?/users/me auth=present$' 1
wait_for_settled
log_has_lines 1 || fail "the token check made other requests: $(cat "$FAKE_LOG")"
assert_file "$CONFIG_DIR/development_credentials"
for proc_file in cmdline environ; do
  if tr '\0' '\n' <"/proc/$APP_PID/$proc_file" | grep -qF -- "$TOKEN"; then
    fail "the token is in the app's $proc_file"
  fi
done
say "smoke: one users/me call with the Authorization header present"

# ---------------------------------------------------------------------------------------------
step "Notion 3: notion: pull of a linked page writes a note and a record of the page"
mkdir -p "$NOTES"
cat >"$NOTES/smoke-notes.link.toml" <<TOML
schema = 1
url = "$SMOKE_URL"
title = "Smoke Notes"
kind = "page"
TOML
hide_artifact notes/smoke-notes.link.toml
focus_task Docs
palette "notion: pull"
choose "Smoke Notes"
assert_file "$NOTE" 'First paragraph'
assert_file "$SIDECAR" 'page_id'
note_has "Smoke heading" || fail "the pulled note has no heading: $(cat "$NOTE")"
note_has "Second paragraph" || fail "the pulled note has no second paragraph: $(cat "$NOTE")"
[ ! -e "$NOTES/smoke-notes.link.toml" ] || fail "the link record is still in the notes folder"
shot notion-pulled
frame_has_ui notion-pulled
say "smoke: smoke-notes.md and its record exist ($RUN/notion-pulled.png)"

# ---------------------------------------------------------------------------------------------
step "Notion 4: edit two paragraphs; push asks, no sends nothing, yes sends two updates"
replace_in_note "First paragraph" "First paragraph edited here"
replace_in_note "Second paragraph" "Second paragraph edited here"
UPDATES_BEFORE=$(fake_count "$UPDATE")
focus_task Docs
palette "notion: push"
choose "Smoke Notes"
wait_for_settled
shot notion-human-only-question
frame_has_ui notion-human-only-question
answer no
fake_has_count "$UPDATE" "$UPDATES_BEFORE" || fail "a block was updated after the answer no: $(cat "$FAKE_LOG")"
focus_task Docs
palette "notion: push"
choose "Smoke Notes"
wait_for_settled
answer yes
poll 30 "two block updates" fake_has_count "$UPDATE" $((UPDATES_BEFORE + 2))
wait_for_settled
fake_has_count "$UPDATE" $((UPDATES_BEFORE + 2)) || fail "more than two block updates: $(cat "$FAKE_LOG")"
if grep -qE '^DELETE ' "$FAKE_LOG"; then fail "a block was deleted, the placeholder included: $(cat "$FAKE_LOG")"; fi
[ "$(fake_count '^PATCH (/v1)?/blocks/[0-9a-fA-F-]+/children ')" = 0 ] || fail "a block was appended: $(cat "$FAKE_LOG")"
shot notion-pushed
frame_has_ui notion-pushed
say "smoke: no sent nothing; yes sent two block updates, no delete and no append ($RUN/notion-pushed.png)"

# ---------------------------------------------------------------------------------------------
step "Notion 5: a teammate edit makes push refuse; pull merges; push succeeds"
TEAM_BLOCK=$(block_id_of "Last paragraph")
[ -n "$TEAM_BLOCK" ] || fail "no Last paragraph block in $SIDECAR"
python3 -I "$BONGOS_ROOT/script/bongos/fixtures/fake_notion.py" --port-file "$FAKE_PORT_FILE" \
  --edit "$TEAM_BLOCK" "Last paragraph from a teammate" >/dev/null
replace_in_note "First paragraph edited here" "First paragraph edited again"
UPDATES_BEFORE=$(fake_count "$UPDATE")
PAGE_GETS_BEFORE=$(fake_count '^GET [^ ]*1111')
focus_task Docs
palette "notion: push"
choose "Smoke Notes"
wait_for_settled
answer yes
poll 30 "the push to check the page" fake_at_least '^GET [^ ]*1111' $((PAGE_GETS_BEFORE + 1))
wait_for_settled
shot notion-push-refused
frame_has_ui notion-push-refused
fake_has_count "$UPDATE" "$UPDATES_BEFORE" || fail "a push went through over a teammate's edit: $(cat "$FAKE_LOG")"
focus_task Docs
palette "notion: pull"
choose "Smoke Notes"
wait_for_settled
shot notion-merge-question
frame_has_ui notion-merge-question
answer yes
assert_file "$NOTE" 'Last paragraph from a teammate'
note_has "First paragraph edited again" || fail "the merge lost the local edit: $(cat "$NOTE")"
shot notion-merged
frame_has_ui notion-merged
focus_task Docs
palette "notion: push"
choose "Smoke Notes"
wait_for_settled
answer yes
poll 30 "one more block update" fake_has_count "$UPDATE" $((UPDATES_BEFORE + 1))
wait_for_settled
fake_has_count "$UPDATE" $((UPDATES_BEFORE + 1)) || fail "more than one update after the merge: $(cat "$FAKE_LOG")"
if grep -qE '^DELETE ' "$FAKE_LOG"; then fail "a block was deleted, the placeholder included: $(cat "$FAKE_LOG")"; fi
say "smoke: push refused over the teammate edit; pull merged both; push sent one update ($RUN/notion-push-refused.png, $RUN/notion-merge-question.png)"

# ---------------------------------------------------------------------------------------------
step "Notion 6: a page that is not shared: the error names the page and nothing is written"
cat >"$NOTES/private-page.link.toml" <<TOML
schema = 1
url = "$PRIVATE_URL"
title = "Private Page"
kind = "page"
TOML
focus_task Docs
palette "notion: pull"
choose "Private Page"
poll 30 "the request for the private page" fake_at_least '^GET [^ ]*3333' 1
wait_for_settled
shot notion-not-shared
frame_has_ui notion-not-shared
[ ! -e "$NOTES/private-page.md" ] || fail "a note was written for a page that is not shared"
[ -e "$NOTES/private-page.link.toml" ] || fail "the link record of the unshared page is gone"
say "smoke: the unshared page wrote nothing; the toast names it ($RUN/notion-not-shared.png)"

# ---------------------------------------------------------------------------------------------
step "Notion 7: notion: new page asks about the human-only note, then for a parent, and creates the page"
quit_any
printf '# Fresh note\n\nWritten in bongos.\n' >"$NOTES/fresh.md"
hide_artifact notes/fresh.md
launch_drawn "$NOTES/fresh.md"
focus_editor
palette "notion: new page"
wait_for_settled
shot notion-new-page-question
frame_has_ui notion-new-page-question
answer yes
poll 30 "the parent search" fake_at_least '^POST (/v1)?/search ' 1
act type_text "Smoke Notes"
wait_for_settled
shot notion-new-page-parent
frame_has_ui notion-new-page-parent
act keys Return
poll 30 "the page creation" fake_has_count '^POST (/v1)?/pages auth=present$' 1
assert_file "$NOTES/.fresh.md.notion.toml" 'page_id'
say "smoke: the page was created under Smoke Notes and fresh.md has a record ($RUN/notion-new-page-parent.png)"

# ---------------------------------------------------------------------------------------------
step "Notion 8: the token is nowhere on disk"
if grep -v '^[A-Z]* /__control' "$FAKE_LOG" | grep -q 'auth=absent'; then fail "a request had no Authorization header: $(cat "$FAKE_LOG")"; fi
if grep -qF -- "$TOKEN" "$FAKE_LOG"; then fail "the fake's log has the token"; fi
leaks=$(grep -rIlF -- "$TOKEN" "$HOME" "$RUN" --exclude=development_credentials 2>/dev/null || true)
[ -z "$leaks" ] || fail "the token is in: $leaks"
cp "$FAKE_LOG" "$RUN/fake-notion-final.log"
say "smoke: the fake logged $(grep -c . "$FAKE_LOG") requests, all with the header present and none with its value; no file under the home holds the token ($RUN/fake-notion-final.log)"
quit_any

cp "$RUN/config-backup/settings-30.json" "$SETTINGS_FILE"
unset BONGOS_NOTION_API_URL NO_PROXY ZED_RELEASE_CHANNEL
# The smoke trap waits for every child: stop the fake before handing the trap back.
kill "$FAKE_PID" 2>/dev/null || true
wait "$FAKE_PID" 2>/dev/null || true
FAKE_PID=
trap cleanup EXIT
