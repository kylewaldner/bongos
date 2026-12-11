# Scenario for feature 60-canonical-rows-and-badges. Sourced by script/bongos/smoke after the base flow
# (the app is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME,
# DISPLAY, the proxy and the helpers of lib.sh. Debug builds only: it reads the Work view through
# `work: dump view` (<logs>/work-view.txt, and <logs>/work-marks.txt beside it, one line per marked
# row: `<title> | dot <state> | <badge labels> | progress d/t`).
#
# Setup: `"base_keymap": "Emacs"`, theme "True Dark" (mode dark), one code repository in
# `work.repositories`, and a project "invoice refactor" built as a git repository and added with
# `project: add existing` from a local bare remote. Two groups:
#   "Totals rounding": "Round line amounts" (started, its result is pull request 941), "Half-even
#     totals" (waits for it, so it is blocked) and "Tax lines per line" (a started task whose required
#     check has not run, so `task: complete` leaves it held by checks).
#   "Tax rounding": three plain leaves.
# What is checked in the marks file: the project level shows both groups at progress 0/3; the group
# level shows `941` with the dot in-progress, `blocked` with the ring, and `checks N` on the held leaf.
# With "Round line amounts" selected the scenario captures the rows in dark (design-rows-dark), switches
# the theme to The Inner Light (mode light) and captures them again (design-rows-light), as full frames.
# Both frames must show a UI and differ in their most frequent color.
# Not driven: `needs you` (it comes from a workflow run waiting on the owner, and this scenario starts no
# run) and `stale` (it is a mark of idle projects at the top level and would move the project into the
# Stale section); the unit and panel tests cover both.
# The scenario leaves the app quit and restores settings.json; it never writes final.png.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 60-canonical-rows-and-badges skipped under BONGOS_STOCK=1: the stock run has no Work view"
  return 0
fi

for tool in git python3 awk convert; do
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
VIEW_FILE="$LOGS_DIR/work-view.txt"
MARKS_FILE="$LOGS_DIR/work-marks.txt"
PROJECTS="$DATA_DIR/projects"
CODE="$HOME/src/invoices"
SEED="$RUN/seed-60"
BARE="$RUN/remote-60/invoice-refactor.git"
GIT_ID=(-c user.name=bongos -c user.email=bongos@example.invalid)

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

# <$1> is the mode, "dark" or "light". Both theme names are explicit.
write_settings() {
  cat >"$SETTINGS_FILE" <<JSON
{
  "base_keymap": "Emacs",
  "theme": {"mode": "$1", "light": "The Inner Light", "dark": "True Dark"},
  "task_builder": { "enabled": false },
  "project_repository": { "enabled": true },
  "work": {
    "repositories": [
      { "name": "invoices", "path": "~/src/invoices", "deployments": true, "merge_is_ship": true, "branch_template": "{slug}" }
    ]
  }
}
JSON
}

# --- The Work view and its marks -------------------------------------------------------------

dump_view() {
  rm -f "$VIEW_FILE" "$MARKS_FILE"
  palette "work: dump view"
  assert_file "$VIEW_FILE"
  assert_file "$MARKS_FILE"
  cp "$VIEW_FILE" "$RUN/work-view-60-$1.txt"
  cp "$MARKS_FILE" "$RUN/work-marks-60-$1.txt"
}

breadcrumb() { head -n1 "$VIEW_FILE"; }

view_title() {
  awk -v goal="$1" 'NR > 1 && substr($0, 2, 1) != " " {
    t = substr($0, 2); if (t == goal || index(t, goal "  ") == 1) { print t; exit }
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

view_lists() { dump_view listed; [ -n "$(view_title "$1")" ]; }
wait_listed() {
  go_top
  poll 40 "$1 in the Work view" view_lists "$1" || fail "$1 is not in the Work view: $(cat "$VIEW_FILE")"
}

# marks_have <regex>: dumps the view again until a line of the marks matches.
marks_have() {
  dump_view marks
  grep -qE -- "$1" "$MARKS_FILE"
}

# --- The project as files --------------------------------------------------------------------

new_id() { cat /proc/sys/kernel/random/uuid; }
iso_now() { date -u +%Y-%m-%dT%H:%M:%SZ; }

# The todos of a leaf not begun, and of one whose implement todo has begun.
PR_TODOS='[[todos]]
name = "implement"
role = "produces-branch"

[[todos]]
name = "review"

[[todos]]
name = "ship"
role = "ships"'

# write_task <folder under definitions/> <goal> <kind> <extra toml: keys, then tables>
write_task() {
  local dir="$SEED/definitions/$1"
  mkdir -p "$dir"
  LAST_ID=$(new_id)
  {
    printf 'schema = 1\nid = "%s"\ngoal = "%s"\nkind = "%s"\ncreated = %s\n' "$LAST_ID" "$2" "$3" "$(iso_now)"
    if [ -n "${4:-}" ]; then printf '\n%s\n' "$4"; fi
  } >"$dir/task.toml"
}

build_seed() {
  rm -rf "$SEED"
  mkdir -p "$SEED/definitions"
  git init -q -b main "$SEED"
  printf '* text=auto\n' >"$SEED/.gitattributes"
  : >"$SEED/definitions/plan.md"
  printf 'schema = 1\nid = "%s"\ntitle = "invoice refactor"\nrepositories = ["invoices"]\n' "$(new_id)" >"$SEED/definitions/project.toml"
  write_task "" "invoice refactor" other

  write_task tasks/totals-rounding "Totals rounding" other
  # Started later with `task: start`; its pull request 941 is written to the state store.
  write_task tasks/totals-rounding/tasks/round-line-amounts "Round line amounts" pr-ship "$PR_TODOS"
  ROUND_ID=$LAST_ID
  # Blocked until the first leaf is merged.
  write_task tasks/totals-rounding/tasks/half-even-totals "Half-even totals" pr-ship "after = [{ task = \"round-line-amounts\", unblock = \"merged\" }]

$PR_TODOS"
  # Held by a required check that has not run.
  write_task tasks/totals-rounding/tasks/tax-lines-per-line "Tax lines per line" pr-ship "$PR_TODOS

[checks]
inherit = \"none\"

[[checks.check]]
name = \"format\"
run = \"checks/format\""

  write_task tasks/tax-rounding "Tax rounding" other
  write_task tasks/tax-rounding/tasks/tax-base "Tax base" pr-ship "$PR_TODOS"
  write_task tasks/tax-rounding/tasks/rate-lookup "Rate lookup" pr-ship "$PR_TODOS"
  write_task tasks/tax-rounding/tasks/tax-totals "Tax totals" pr-ship "$PR_TODOS"

  mkdir -p "$SEED/definitions/checks"
  printf '#!/bin/sh\necho "format: clean"\n' >"$SEED/definitions/checks/format"
  chmod +x "$SEED/definitions/checks/format"
  git -C "$SEED" add -A
  git -C "$SEED" "${GIT_ID[@]}" commit -qm "the invoice refactor project"
  mkdir -p "$(dirname "$BARE")"
  git init -q --bare -b main "$BARE"
  git -C "$SEED" push -q "$BARE" main
}

# The state store of the project, and the task rows in it.
state_db() { ls "$PROJECTS"/*/state/state.db | head -n1; }

in_state() {
  python3 -I - "$(state_db)" "$1" <<'PY'
import sqlite3, sys
db = sqlite3.connect("file:" + sys.argv[1] + "?mode=ro", uri=True)
rows = db.execute("select id, state_toml from tasks").fetchall()
sys.exit(0 if sum("worktree" in t for _, t in rows) >= int(sys.argv[2]) else 1)
PY
}

add_result() {
  python3 -I - "$(state_db)" "$ROUND_ID" <<'PY'
import sqlite3, sys
db = sqlite3.connect(sys.argv[1])
row = db.execute("select state_toml from tasks where id = ?", (sys.argv[2],)).fetchone()
if row is None:
    sys.exit("no state row for the first leaf")
text = row[0].rstrip("\n") + '\n\n[result]\nkind = "pr"\nurl = "https://github.com/acme/invoices/pull/941"\nstate = "open"\n'
db.execute("update tasks set state_toml = ? where id = ?", (text, sys.argv[2]))
db.commit()
PY
}

# --- Colors ----------------------------------------------------------------------------------

capture() {
  shot "$1"
  frame_has_ui "$1" || fail "$1 shows no UI"
  say "smoke: screenshot $RUN/$1.png"
}

top_color() {
  convert "$RUN/$1.png" -format %c histogram:info: |
    awk '{ n = $1; sub(/:/, "", n); if (match($0, /#[0-9A-Fa-f]+/)) print n, tolower(substr($0, RSTART, 7)) }' |
    sort -rn | awk 'NR == 1 { print $2 }'
}

# ---------------------------------------------------------------------------------------------
step "Canonical rows and badges: the Work panel rows in dark, then in light"
mkdir -p "$RUN/config-backup"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-60.json"
git init -q -b main "$CODE"
printf '# invoices\n' >"$CODE/README.md"
git -C "$CODE" add README.md
git -C "$CODE" "${GIT_ID[@]}" commit -qm "first commit"
build_seed
write_settings dark
launch_drawn
focus_center
wkeys g a
choose "$BARE"
poll 90 "the clone of the project" test -n "$(ls -d "$PROJECTS"/*/repository/.git 2>/dev/null | head -n1)"
wait_listed "invoice refactor"

# Start the two leaves that are begun.
focus_center
wkeys s
choose "round line amounts"
poll 40 "the worktree of round line amounts" in_state 1
focus_center
wkeys s
choose "tax lines per line"
poll 40 "the worktree of tax lines per line" in_state 2

# The pull request is a result, which lives in the state store, not in the definitions: write it with
# the app quit, then start the app again.
quit_app
add_result
launch_drawn
wait_listed "invoice refactor"

# Skip the three todos of the leaf that will be held: it looks done and owes its required check.
for i in 1 2 3; do
  focus_center
  wkeys d s
  choose "tax lines per line"
  act keys Return
done

# The project level: both groups at progress 0/3.
go_top
select_row "invoice refactor"
act keys Return
dump_view project
[ "$(breadcrumb)" = "Work > invoice refactor" ] || fail "drilling into the project shows '$(breadcrumb)'"
grep -qxF 'Totals rounding | dot - | - | progress 0/3' "$MARKS_FILE" || fail "Totals rounding is not at 0/3: $(cat "$MARKS_FILE")"
grep -qxF 'Tax rounding | dot - | - | progress 0/3' "$MARKS_FILE" || fail "Tax rounding is not at 0/3: $(cat "$MARKS_FILE")"
say "smoke: project level: both groups at progress 0/3"

# The group level: 941 in progress, blocked with the ring, checks N on the held leaf.
select_row "Totals rounding"
act keys Return
poll 60 "checks N on the held leaf" marks_have '^Tax lines per line \| dot [a-z-]+ \|.*checks [0-9]+ \| progress -$' ||
  fail "no checks badge on the held leaf: $(cat "$MARKS_FILE")"
grep -qE '^Round line amounts \| dot in-progress \| 941 \| progress -$' "$MARKS_FILE" || fail "Round line amounts is not in progress with 941: $(cat "$MARKS_FILE")"
grep -qE '^Half-even totals \| dot ring \| blocked \| progress -$' "$MARKS_FILE" || fail "Half-even totals is not blocked with a ring: $(cat "$MARKS_FILE")"
say "smoke: group level marks: $(tr '\n' ';' <"$MARKS_FILE")"

select_row "Round line amounts"
dump_view selected
focus_panel
capture rows-group-dark

# The design captures show the project level: the header and the group rows with their progress bars.
go_top
select_row "invoice refactor"
act keys Return
dump_view project-again
[ "$(breadcrumb)" = "Work > invoice refactor" ] || fail "drilling into the project again shows '$(breadcrumb)'"
select_row "Totals rounding"
focus_panel
capture design-rows-dark

write_settings light
wait_for_settled
dump_view light
capture design-rows-light

quit_app
cp "$RUN/config-backup/settings-60.json" "$SETTINGS_FILE"

dark=$(top_color design-rows-dark)
light=$(top_color design-rows-light)
[ "$dark" != "$light" ] || fail "the dark and light frames share the most frequent color $dark"
say "smoke: canonical rows: most frequent color dark $dark, light $light"
