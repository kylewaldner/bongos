# Scenario for feature 89-project-view. Sourced by script/bongos/smoke after the base flow (the app
# is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME, DISPLAY,
# the proxy and the helpers of lib.sh. Debug builds only: it reads the project view and the projects
# list through `project view: dump` (<logs>/project-view.txt and <logs>/projects-list.txt).
#
# Setup: `"base_keymap": "Emacs"`, three repositories in `work.repositories` (one good git
# repository, one whose path is missing, one folder that is not a git repository), and three
# projects in a temporary home: Alpha (added with `project: add existing` from a local bare
# repository: three tasks, and a landing check that holds while a file exists), Beta (`project: new`
# and one task) and Gamma (`project: new`, no tasks). The stages:
#   1. `C-c w p a` lists the three projects with a rollup each; `/` filters; `RET` opens Alpha, whose
#      graph lists its tasks. A new project shows its name and "has no tasks yet", never an id.
#   2. In Alpha: `3` shows the repositories view (`a` adds the three repositories, one problem state
#      each); Gamma's shows the no-repository line; `2` shows the notes groups.
#   3. `project: code` on the row of the missing repository only says why (no new workspace).
#   4. A change to a task of Alpha is held by the landing check: `2` shows the refused group.
# Deviations: the echo area has no text surface, so what `project: code` says is read from the log.
# The scenario leaves the app quit and restores settings.json.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 89-project-view skipped under BONGOS_STOCK=1: the stock run has no project view"
  return 0
fi

for tool in git python3 awk; do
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
SEED="$RUN/seed-89"
BARE="$RUN/remote-89/alpha.git"
SCRATCH="$RUN/view-89"
GOOD="$RUN/code-89/good"
MISSING="$RUN/code-89/gone"
PLAIN="$RUN/code-89/plain"
GIT_ID=(-c user.name=bongos -c user.email=bongos@example.invalid)
VIEW_TXT="$LOGS_DIR/project-view.txt"
LIST_TXT="$LOGS_DIR/projects-list.txt"
UUID_RE='[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}'
export RUST_LOG="info,bongos_project_view=debug"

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

# dump_view: the visible text of the focused project view (or projects list) in $1.
dump_to() {
  rm -f "$1"
  palette "project view: dump"
  assert_file "$1"
}
dump_view() { dump_to "$VIEW_TXT"; }
dump_list() { dump_to "$LIST_TXT"; }

view_has() { dump_view; grep -qE -- "$1" "$VIEW_TXT"; }
list_has() { dump_list; grep -qE -- "$1" "$LIST_TXT"; }

windows_now() { xdo search --all --onlyvisible --class "$BONGOS_CLASS" 2>/dev/null | wc -l; }

# --- The projects as files ---------------------------------------------------------------------

new_id() { cat /proc/sys/kernel/random/uuid; }
iso_now() { date -u +%Y-%m-%dT%H:%M:%SZ; }

write_task() {
  local dir="$SEED/definitions/tasks/$1"
  mkdir -p "$dir"
  cat >"$dir/task.toml" <<TOML
schema = 1
id = "$(new_id)"
goal = "$2"
kind = "pr-ship"
work_kind = "docs"
areas = []
created = $(iso_now)

[[todos]]
name = "implement"
TOML
}

build_seed() {
  rm -rf "$SEED"
  mkdir -p "$SEED/definitions/checks" "$SCRATCH"
  git init -q -b main "$SEED"
  printf '* text=auto\n' >"$SEED/.gitattributes"
  : >"$SEED/definitions/plan.md"
  printf 'schema = 1\nid = "%s"\ntitle = "Alpha"\nrepositories = []\n\n' "$(new_id)" >"$SEED/definitions/project.toml"
  cat >>"$SEED/definitions/project.toml" <<'TOML'
[rebalance]
on_landing = false

[[landing.checks]]
name = "hold"
phase = "before-queue"
applies = "always"
run = { script = "checks/hold" }
TOML
  cat >"$SEED/definitions/task.toml" <<TOML
schema = 1
id = "$(new_id)"
goal = "Alpha"
kind = "other"
created = $(iso_now)
TOML
  # A landing script check: it passes once the hold file is gone, so a change stays "landing" while
  # the scenario wants it to.
  printf '#!/bin/sh\nwhile [ -e "%s/hold" ]; do sleep 0.2; done\n' "$SCRATCH" >"$SEED/definitions/checks/hold"
  chmod +x "$SEED/definitions/checks/hold"
  write_task write-first-note "Write first note"
  write_task write-second-note "Write second note"
  write_task write-third-note "Write third note"
  git -C "$SEED" add -A
  git -C "$SEED" "${GIT_ID[@]}" commit -qm "the alpha project"
  mkdir -p "$(dirname "$BARE")"
  git init -q --bare -b main "$BARE"
  git -C "$SEED" push -q "$BARE" main
}

# ---------------------------------------------------------------------------------------------
step "setup: three repositories, the Alpha repository, settings"
mkdir -p "$RUN/config-backup"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-89.json"
printf '[user]\n\tname = bongos\n\temail = bongos@example.invalid\n' >"$HOME/.gitconfig"
git init -q -b main "$GOOD"
printf '# good\n' >"$GOOD/README.md"
git -C "$GOOD" add README.md
git -C "$GOOD" "${GIT_ID[@]}" commit -qm "first commit"
mkdir -p "$PLAIN"
build_seed
cat >"$SETTINGS_FILE" <<JSON
{
  "base_keymap": "Emacs",
  "task_builder": { "enabled": false },
  "project_repository": { "enabled": true },
  "work": {
    "repositories": [
      { "name": "good", "path": "$GOOD" },
      { "name": "gone", "path": "$MISSING" },
      { "name": "plain", "path": "$PLAIN" }
    ]
  }
}
JSON
printf 'a note the editor holds focus in\n' >"$HOME/note-89.txt"
launch_drawn "$HOME/note-89.txt"
focus_center
wkeys g a
choose "$BARE"
poll 90 "the Alpha repository" test -d "$DATA_DIR/projects/alpha/repository/.git"
wkeys p n
choose Beta
wait_for_settled
wkeys shift+n
choose beta
choose "Beta only task"
wait_for_settled
wkeys p n
choose Gamma
wait_for_settled
wkeys p h
choose Gamma
wait_for_settled

# ---------------------------------------------------------------------------------------------
step "a new project shows its name and the empty state, never an id"
poll 40 "Gamma's empty state" view_has 'Gamma has no tasks yet' || fail "Gamma's view: $(cat "$VIEW_TXT")"
cp "$VIEW_TXT" "$RUN/view-89-gamma.txt"
! grep -qE "$UUID_RE" "$VIEW_TXT" || fail "an id is shown in the new project's view: $(cat "$VIEW_TXT")"
say "smoke: Gamma shows its name and 'has no tasks yet', no uuid"

# ---------------------------------------------------------------------------------------------
step "C-c w p a lists the projects with rollups; RET shows the graph"
wkeys p a
poll 60 "three rows" list_has 'Alpha' || fail "the list: $(cat "$LIST_TXT")"
cp "$LIST_TXT" "$RUN/list-89.txt"
for name in Alpha Beta Gamma; do
  grep -qE "^.?.?$name.*[0-9]+/[0-9]+" "$LIST_TXT" || fail "no row with a rollup for $name: $(cat "$LIST_TXT")"
done
[ "$(grep -cE '[0-9]+/[0-9]+' "$LIST_TXT")" = 3 ] || fail "the list has not three rows: $(cat "$LIST_TXT")"
! grep -qE "$UUID_RE" "$LIST_TXT" || fail "an id is shown in the list: $(cat "$LIST_TXT")"
shot projects-list
frame_has_ui projects-list
act type_text "/"
choose Alpha
dump_list
grep -q Alpha "$LIST_TXT" && ! grep -q Beta "$LIST_TXT" || fail "the filter did not narrow the list: $(cat "$LIST_TXT")"
act keys Return
poll 40 "Alpha's graph" view_has 'write-first-note' || fail "Alpha's graph: $(cat "$VIEW_TXT")"
cp "$VIEW_TXT" "$RUN/view-89-graph.txt"
grep -q 'write-second-note' "$VIEW_TXT" || fail "the graph lacks a task: $(cat "$VIEW_TXT")"
! grep -qE "$UUID_RE" "$VIEW_TXT" || fail "an id is shown in the graph: $(cat "$VIEW_TXT")"
shot project-view
frame_has_ui project-view
say "smoke: the list has three rows with rollups; RET opened Alpha's graph"

# ---------------------------------------------------------------------------------------------
step "the repositories view: one row per state, none for a project with no repository"
act keys 3
poll 40 "the no-repository line" view_has 'no repository: press .a. to add one' || fail "repositories of a project with none: $(cat "$VIEW_TXT")"
for name in good gone plain; do
  act keys a
  choose "$name"
  poll 60 "the $name row" view_has "^$name( |$)" || fail "repositories after adding $name: $(cat "$VIEW_TXT")"
done
cp "$VIEW_TXT" "$RUN/view-89-repos.txt"
grep -qE 'path .*gone is missing' "$VIEW_TXT" || fail "no missing-path row: $(cat "$VIEW_TXT")"
grep -qE 'plain is not a git repository' "$VIEW_TXT" || fail "no not-a-git row: $(cat "$VIEW_TXT")"
say "smoke: the repositories view shows a good row, a missing path and a folder that is not a git repository"

# ---------------------------------------------------------------------------------------------
step "the notes view, and project: code on a bad row only says why"
act keys 2
poll 40 "the notes view" view_has 'no notes yet' || fail "notes: $(cat "$VIEW_TXT")"
cp "$VIEW_TXT" "$RUN/view-89-notes.txt"
BEFORE=$(windows_now)
wkeys p e
choose gone
wait_for_settled
poll 30 "the echo of the missing path" sh -c 'cat "$1"/*.log 2>/dev/null | grep -qE "project: path .*gone is missing"' _ "$LOGS_DIR" ||
  fail "project: code on the missing row did not say why"
[ "$(windows_now)" = "$BEFORE" ] || fail "project: code on a bad row opened a window"
dump_view
grep -q 'no notes yet' "$VIEW_TXT" || fail "the view changed after project: code: $(cat "$VIEW_TXT")"
say "smoke: project: code on the missing row echoed the reason and opened nothing"

# ---------------------------------------------------------------------------------------------
step "a task with a change in flight refuses new notes"
act keys 1
printf 'hold\n' >"$SCRATCH/hold"
wkeys e
choose "second note"
choose "first note"
choose after
act keys Return
act keys 2
poll 90 "the refused group" view_has "new notes wait until this task's changes land" || fail "notes while a change is held: $(cat "$VIEW_TXT")"
cp "$VIEW_TXT" "$RUN/view-89-refused.txt"
rm -f "$SCRATCH/hold"
say "smoke: the group of the task with a change in flight says new notes wait"
wait_for_settled
quit_app
cp "$RUN/config-backup/settings-89.json" "$SETTINGS_FILE"
