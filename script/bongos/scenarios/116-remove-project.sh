# Scenario for feature 116-remove-project. Sourced by script/bongos/smoke after the base flow (the
# app is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME,
# DISPLAY, the proxy and the helpers of lib.sh. Debug builds only. The temporary home is the
# smoke run's own; `bongos-headless project remove` reads the same machine record the app wrote.
#
# Setup: a bare repository holding one project (Remove Sample); the app registers it with
# `project: add` (`C-c w g a`), then the app is quit (no writer is held) and everything below runs
# through `bongos-headless project remove`.
#   1. A working copy (a git worktree in the project's working copies folder) with an uncommitted
#      edit: `remove <id> --yes` exits 1 and the edit, the working copy and the record are still there.
#   2. `remove <id> --discard --yes` exits 0: the working copy folder and the record are gone, the
#      repository is kept, and `git worktree list` of the repository lists no working copy.
#   3. The project is added again from its repository; a working copy is added and its folder is
#      deleted on disk; `git worktree list` shows the stale entry. `remove <folder> --yes` exits 0,
#      lists the missing working copies as already missing, forgets the project, and the repository
#      has no stale worktree entry.
# The `project: remove` palette entry has no text surface to read here; the unit test
# `project_remove_is_in_the_palette_and_the_headless_usage` covers it.
# The scenario leaves the app quit and restores settings.json.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 116-remove-project skipped under BONGOS_STOCK=1: the stock run has no project removal"
  return 0
fi

for tool in git python3 timeout; do
  command -v "$tool" >/dev/null || { echo "bongos: $tool is not installed; the scenario needs it" >&2; exit 1; }
done

fail() {
  echo "bongos: $*" >&2
  exit 1
}

CONFIG_DIR="$HOME/$BONGOS_CONFIG_PATH"
SETTINGS_FILE="$CONFIG_DIR/settings.json"
HEADLESS="$(dirname "$BONGOS_BIN")/bongos-headless"
[ -x "$HEADLESS" ] || fail "no bongos-headless at $HEADLESS"
WORK_116="$RUN/remove-116"
SEED="$WORK_116/seed"
BARE="$WORK_116/remote/remove-sample.git"
OUT="$WORK_116/out"
NOTE="$HOME/note-116.txt"
RECORD="$HOME/.local/state/bongos/project-repositories.toml"
GIT_ID=(-c user.name=bongos -c user.email=bongos@example.invalid)

new_id() { cat /proc/sys/kernel/random/uuid; }
iso_now() { date -u +%Y-%m-%dT%H:%M:%SZ; }

# --- The record ------------------------------------------------------------------------------

# location_field <field>: that field of the one registered project, empty when none is.
location_field() {
  [ -f "$RECORD" ] || return 0
  python3 -I - "$RECORD" "$1" <<'PY'
import sys, tomllib

found = []
def walk(value):
    if isinstance(value, dict):
        if "id" in value and "folder" in value:
            found.append(value)
        for item in value.values():
            walk(item)
    elif isinstance(value, list):
        for item in value:
            walk(item)

walk(tomllib.load(open(sys.argv[1], "rb")))
if len(found) > 1:
    sys.exit("more than one project is registered: %r" % [item["id"] for item in found])
if found:
    print(found[0][sys.argv[2]])
PY
}

registered() { [ -n "$(location_field id)" ]; }
repository_cloned() { local repo; repo=$(location_field repository); [ -n "$repo" ] && [ -e "$repo/.git" ]; }

# --- The command -----------------------------------------------------------------------------

CODE_116=0
# remove_run <name> <args...>: `bongos-headless project remove <args>` with this run's own home;
# output to $OUT/<name>.out and .err, the exit code to CODE_116.
remove_run() {
  local name=$1
  shift
  CODE_116=0
  timeout 120 "$HEADLESS" project remove "$@" >"$OUT/$name.out" 2>"$OUT/$name.err" </dev/null || CODE_116=$?
}

expect_code() {
  [ "$CODE_116" = "$2" ] || fail "$1: project remove exited $CODE_116, not $2: $(cat "$OUT/$1.err") $(head -c 800 "$OUT/$1.out")"
}

# --- The fixture -----------------------------------------------------------------------------

build_remote() {
  rm -rf "$SEED"
  mkdir -p "$SEED/definitions" "$(dirname "$BARE")"
  git init -q -b main "$SEED"
  printf '* text=auto\n' >"$SEED/.gitattributes"
  printf 'a plan\n' >"$SEED/definitions/plan.md"
  printf 'schema = 1\nid = "%s"\ntitle = "Remove Sample"\nrepositories = []\n\n[rebalance]\non_landing = false\n' "$(new_id)" >"$SEED/definitions/project.toml"
  printf 'schema = 1\nid = "%s"\ngoal = "Remove Sample"\nkind = "other"\ncreated = %s\n' "$(new_id)" "$(iso_now)" >"$SEED/definitions/task.toml"
  git -C "$SEED" add -A
  git -C "$SEED" "${GIT_ID[@]}" commit -qm "the sample project"
  git init -q --bare -b main "$BARE"
  git -C "$SEED" push -q "$BARE" main
}

# --- Input -----------------------------------------------------------------------------------

choose() {
  act type_text "$1"
  act keys Return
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

# add_project <source>: registers the project at <source> in a window, then quits the app.
add_project() {
  launch_drawn "$NOTE"
  focus_center
  act keys ctrl+c w g a
  choose "$1"
  poll 90 "the project's repository" repository_cloned
  quit_app
}

# --- 1. A refused remove ---------------------------------------------------------------------

step "Remove 1: a working copy with an uncommitted edit refuses the remove"
mkdir -p "$RUN/config-backup"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-116.json"
printf '[user]\n\tname = bongos\n\temail = bongos@example.invalid\n' >"$HOME/.gitconfig"
rm -rf "$WORK_116"
mkdir -p "$OUT"
build_remote
printf 'a note the editor holds focus in\n' >"$NOTE"
cat >"$SETTINGS_FILE" <<'JSON'
{
  "base_keymap": "Emacs",
  "task_builder": { "enabled": false },
  "project_repository": { "enabled": true },
  "lanes": { "on_last_window_close": "stop" }
}
JSON
add_project "$BARE"
ID=$(location_field id)
REPO=$(location_field repository)
COPIES=$(location_field working_copies)
STATE=$(location_field state)
[ -n "$ID" ] && [ -n "$COPIES" ] && [ -n "$STATE" ] || fail "the project is not registered: $(cat "$RECORD" 2>/dev/null)"
mkdir -p "$COPIES"
git -C "$REPO" worktree add -q -b edit "$COPIES/edit"
printf 'an edit nobody committed\n' >>"$COPIES/edit/definitions/plan.md"

remove_run refused "$ID" --yes
expect_code refused 1
grep -qw "edit" "$OUT/refused.out" "$OUT/refused.err" || fail "the refusal does not name the working copy: $(cat "$OUT/refused.out" "$OUT/refused.err")"
[ "$(tail -n 1 "$COPIES/edit/definitions/plan.md")" = 'an edit nobody committed' ] || fail "the edit was lost by a refused remove"
[ "$(location_field id)" = "$ID" ] || fail "a refused remove changed the record"
[ -d "$STATE" ] || fail "a refused remove deleted the state folder $STATE"
[ -d "$REPO/.git" ] || fail "a refused remove touched the repository"
say "smoke: remove refused with exit 1; the edit and the record are untouched"

# --- 2. Remove with --discard ----------------------------------------------------------------

step "Remove 2: --discard --yes removes the working copy and the record, and keeps the repository"
remove_run discarded "$ID" --discard --yes
expect_code discarded 0
[ ! -e "$STATE" ] && [ ! -L "$STATE" ] || fail "the state folder is still on disk: $STATE"
[ ! -e "$STATE.removing" ] && [ ! -L "$STATE.removing" ] || fail "the state folder's tombstone remains: $STATE.removing"
[ ! -e "$COPIES/edit" ] || fail "the working copy is still on disk: $(ls -A "$COPIES")"
registered && fail "the project is still registered: $(cat "$RECORD")"
[ -d "$REPO/.git" ] || fail "the repository was deleted without --delete-repository"
[ "$(git -C "$REPO" worktree list | wc -l)" = 1 ] || fail "a working copy is still a worktree of the repository: $(git -C "$REPO" worktree list)"
say "smoke: remove --discard exited 0; the working copy and record are gone, the repository is kept"

# --- 3. Re-add, then a stale entry -----------------------------------------------------------

step "Remove 3: the project is added again from its repository; a stale entry is forgotten"
add_project "$REPO"
ID=$(location_field id)
FOLDER=$(location_field folder)
REPO2=$(location_field repository)
COPIES=$(location_field working_copies)
STATE2=$(location_field state)
[ -n "$ID" ] && [ -n "$STATE2" ] || fail "the project was not added again from its repository"
mkdir -p "$COPIES"
git -C "$REPO2" worktree add -q -b stale "$COPIES/stale"
rm -rf "$COPIES"
[ "$(git -C "$REPO2" worktree list | wc -l)" = 2 ] || fail "the stale worktree entry is not there to remove: $(git -C "$REPO2" worktree list)"

remove_run stale "$FOLDER" --yes
expect_code stale 0
[ ! -e "$STATE2" ] && [ ! -L "$STATE2" ] || fail "the state folder is still on disk: $STATE2"
[ ! -e "$STATE2.removing" ] && [ ! -L "$STATE2.removing" ] || fail "the state folder's tombstone remains: $STATE2.removing"
grep -q "Already missing: $COPIES" "$OUT/stale.out" || fail "the missing working copies are not listed: $(cat "$OUT/stale.out")"
registered && fail "the stale project is still registered: $(cat "$RECORD")"
[ -d "$REPO2/.git" ] || fail "the repository was deleted without --delete-repository"
[ "$(git -C "$REPO2" worktree list | wc -l)" = 1 ] || fail "a stale worktree entry remains: $(git -C "$REPO2" worktree list)"
say "smoke: the stale project was forgotten, its missing parts listed, and no stale git worktree entry remains"

cp "$RUN/config-backup/settings-116.json" "$SETTINGS_FILE"
rm -rf "$WORK_116"
say "smoke: scenario 116-remove-project passed"
