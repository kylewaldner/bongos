# Scenario for feature 52-graph-edits-and-rebalancer. Sourced by script/bongos/smoke after the base
# flow (the app is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME,
# DISPLAY, the proxy and the helpers of lib.sh. Debug builds only. Modelled on scenario 48.
#
# Setup: `"base_keymap": "Emacs"`, `graph_edits.enabled`, one code repository $HOME/src/storefront, and
# a new-format project "storefront" (a two-kind lane table, fake workflows, four tasks) added with
# `project: add existing` from a local bare remote. Every fake workflow is a Python program node that
# returns a graph edit in its `edit` output; no model runs. The window stays open as the writer, and
# `bongos run "<workflow>" --task <id>` reaches it.
#   1. "plan feature" (own-subtree, [graph_edits]) runs on "Search index": eight children with edges
#      and sizes land in master and the rebalancer takes the fast path (the stamp is refreshed);
#      `graph: show edits` (C-c f L e) is drawn.
#   2. "cleanup" (no declaration) returns an edit and is refused; "tangle" (declared) returns a cycle
#      and the failure names the chain; neither leaves a working copy.
#   4. (second half) the rebalance check is turned off, a hand edit lands, `bongos lanes dry-run`
#      says "graph changed since the stamp"; `graph: rebalance` (C-c f L b) lands; the dry run picks.
#   3. (last, because `graph: rebalance` needs exactly one project open) a second project "website"
#      is added; "sync website" (scope projects, projects = ["website"]) shows the summary line, Enter
#      confirms, and the edit lands in "website".
# Gaps, each forced by what the build offers today (reported, no workaround stage added):
# - Stage 4, first half (a hand edit with an untagged task runs the fake rebalancer agent) and stage 5
#   (a fake conflict in `docs`, "partly landed", `workflow: retry step`): no fixture fakes the
#   rebalancer's proposal or a merge conflict in one of several repositories.
# - `graph: show edits` and `repository: show trees` are read-only buffers with no dump; they are
#   checked from a screenshot and the landed result is checked in master.
# The scenario leaves the app quit and restores settings.json.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 52-graph-edits-and-rebalancer skipped under BONGOS_STOCK=1: the stock run has no graph edits"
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
PROJECTS="$DATA_DIR/projects"
PROJ="$PROJECTS/storefront"
REPO="$PROJ/repository"
CODE="$HOME/src/storefront"
SEED="$RUN/seed-52"
BARE="$RUN/remote-52/storefront.git"
WSEED="$RUN/seed-52-website"
WBARE="$RUN/remote-52/website.git"
WPROJ="$PROJECTS/website"
WREPO="$WPROJ/repository"
GIT_ID=(-c user.name=bongos -c user.email=bongos@example.invalid)

# --- Input -----------------------------------------------------------------------------------

wkeys() { act keys ctrl+c w "$@"; }
lkeys() { act keys ctrl+c f shift+l "$@"; }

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

click_confirm() {
  local WINDOW X Y WIDTH HEIGHT SCREEN
  eval "$(xdo getwindowgeometry --shell "$WIN")"
  xdo mousemove --window "$WIN" $((WIDTH / 2)) $((HEIGHT - 12)) click 1
  wait_for_settled
}

# --- The command line, with no display -------------------------------------------------------------

BONGOS_CLI=${BONGOS_CLI:-$(dirname "$BONGOS_BIN")/cli}
CLI_OUT="$RUN/cli-52.out"
CLI_ERR="$RUN/cli-52.err"
CLI_CODE=0

cli() {
  CLI_CODE=0
  env -u DISPLAY -u WAYLAND_DISPLAY "$BONGOS_CLI" "$@" >"$CLI_OUT" 2>"$CLI_ERR" || CLI_CODE=$?
}

cli_ok() {
  cli "$@"
  [ "$CLI_CODE" = 0 ] || fail "bongos $* exited $CLI_CODE: $(cat "$CLI_ERR") $(cat "$CLI_OUT")"
}

show() { cat "$CLI_OUT"; cat "$CLI_ERR"; }

# --- The Work view and the state store (see scenarios 03 and 48) -----------------------------------

VIEW_FILE="$LOGS_DIR/work-view.txt"
STATE_DB="$PROJ/state/state.db"

dump_view() {
  rm -f "$VIEW_FILE"
  palette "work: dump view"
  assert_file "$VIEW_FILE"
}

breadcrumb() { head -n1 "$VIEW_FILE"; }

view_title() {
  awk -v goal="$1" 'NR > 1 && substr($0, 2, 1) != " " {
    t = substr($0, 2); if (t == goal || index(t, goal "  ") == 1) { print t; exit }
  }' "$VIEW_FILE"
}

go_top() {
  local i
  for i in 1 2 3 4 5; do
    dump_view
    [ "$(breadcrumb)" = Work ] && return 0
    palette "work: up"
  done
  fail "work: up did not reach the top level: $(breadcrumb)"
}

view_lists() { dump_view; [ -n "$(view_title "$1")" ]; }
wait_listed() {
  go_top
  poll 40 "$1 in the Work view" view_lists "$1" || fail "$1 is not in the Work view: $(cat "$VIEW_FILE")"
}

worktree_in_state() {
  python3 -I - "$STATE_DB" "$1" <<'PY'
import sqlite3, sys, tomllib
db = sqlite3.connect("file:" + sys.argv[1] + "?mode=ro", uri=True)
row = db.execute("select state_toml from tasks where id = ?", (sys.argv[2],)).fetchone()
path = tomllib.loads(row[0]).get("worktree", "") if row else ""
if not path:
    sys.exit(1)
print(path)
PY
}

start_task() {
  focus_center
  wkeys s
  choose "$1"
  poll 40 "the worktree of $1 in the state store" worktree_in_state "$2" ||
    fail "$1 was not started: no worktree in the state store"
  poll 20 "the worktree directory of $1" test -d "$(worktree_in_state "$2")"
}

# --- Working copies and landing (see scenario 47) --------------------------------------------------

copy_names() { ls -1 "$PROJ/working-copies" 2>/dev/null || true; }
copy_is_new() {
  local now
  now=$(copy_names)
  [ "$now" != "$1" ]
}

make_working_copy() {
  local before after
  before=$(copy_names)
  wkeys g e
  act keys Return
  poll 40 "a new working copy" copy_is_new "$before"
  after=$(copy_names)
  comm -13 <(printf '%s\n' "$before" | sort) <(printf '%s\n' "$after" | sort) | head -n1
}

land_copy() {
  sleep 4
  wait_for_settled
  focus_center
  wkeys g l
  sleep 2
  wait_for_settled
  choose "$1"
  wait_for_settled
  act keys Return
  wait_for_settled
}

# land_file <path under the project> <source file>: a working copy with the file, landed; waits for
# master to move.
land_file() {
  local before copy target
  before=$(git -C "$REPO" rev-parse main)
  focus_center
  copy=$(make_working_copy)
  [ -n "$copy" ] || fail "no working copy was made"
  target="$PROJ/working-copies/$copy/$1"
  mkdir -p "$(dirname "$target")"
  [ ! -e "$target" ] || chmod u+w "$target"
  cp "$2" "$target"
  land_copy "$copy"
  main_moved() { [ "$(git -C "$REPO" rev-parse main)" != "$before" ]; }
  poll 90 "master to move after landing $copy" main_moved || fail "the landing of $copy did not move master"
}

# --- The project as files ------------------------------------------------------------------------

new_id() { cat /proc/sys/kernel/random/uuid; }
iso_now() { date -u +%Y-%m-%dT%H:%M:%SZ; }

# write_task <seed dir> <folder under definitions/tasks> <goal>; the id goes to $LAST_ID.
write_task() {
  local dir="$1/definitions/tasks/$2"
  LAST_ID=$(new_id)
  mkdir -p "$dir"
  cat >"$dir/task.toml" <<TOML
schema = 1
id = "$LAST_ID"
goal = "$3"
kind = "pr-ship"
work_kind = "code"
areas = ["editor"]
size = 3
created = $(iso_now)

[[todos]]
name = "implement"
TOML
}

LANE_TABLE='schema = 1
owner = "top"

[[kind]]
name = "build"
count = 1
rules = ["build"]

[[kind]]
name = "design"
count = 1
areas = false
rules = ["prepare"]

[rules.prepare]
workflow = "plan feature"

[rules.build]
work_kind = "code"
state = ["ready", "in-progress"]
workflow = "plan feature"
'

# write_workflow <seed dir> <folder> <name> <declaration toml or empty> <ops json>: a workflow of one
# program node that returns the edit in its `edit` output, then ends.
write_workflow() {
  local dir="$1/definitions/workflows/$2"
  mkdir -p "$dir"
  cat >"$dir/workflow.toml" <<TOML
schema = 1
name = "$3"
description = "Returns a graph edit and ends"
start = "edit"

$4

[nodes.edit]
kind = "program"
purpose = "Return the graph edit"
script = "edit.py"
language = "python"
permissions = { commands = [], network = [], mcp = [] }
output = { edit = { type = "graph_edits" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
TOML
  cat >"$dir/edit.py" <<PY
import json
import os

with open(os.environ["BONGOS_RESULT"], "w") as out:
    json.dump({"edit": $5}, out)
PY
}

# children_ops <parent task id>: eight creates with sizes and a chain of `after` edges.
children_ops() {
  python3 -I - "$1" <<'PY'
import json, sys
ops = [{"op": "create", "ref": f"c{i}", "parent": sys.argv[1], "goal": f"Index part {i}",
        "work_kind": "code", "areas": ["editor"], "size": 2} for i in range(1, 9)]
ops += [{"op": "add_edge", "from": f"@c{i + 1}", "to": f"@c{i}", "kind": "after"} for i in range(1, 8)]
print(json.dumps({"ops": ops}))
PY
}

build_website_seed() {
  rm -rf "$WSEED"
  mkdir -p "$WSEED/definitions"
  git init -q -b main "$WSEED"
  printf '* text=auto\n' >"$WSEED/.gitattributes"
  : >"$WSEED/definitions/plan.md"
  WEBSITE_ID=$(new_id)
  printf 'schema = 1\nid = "%s"\ntitle = "Website"\nrepositories = []\n' "$WEBSITE_ID" >"$WSEED/definitions/project.toml"
  cat >"$WSEED/definitions/task.toml" <<TOML
schema = 1
id = "$WEBSITE_ID"
goal = "Website"
kind = "other"
created = $(iso_now)
TOML
  git -C "$WSEED" add -A
  git -C "$WSEED" "${GIT_ID[@]}" commit -qm "the website project"
  mkdir -p "$(dirname "$WBARE")"
  git init -q --bare -b main "$WBARE"
  git -C "$WSEED" push -q "$WBARE" main
}

build_seed() {
  rm -rf "$SEED"
  mkdir -p "$SEED/definitions"
  git init -q -b main "$SEED"
  printf '* text=auto\n' >"$SEED/.gitattributes"
  : >"$SEED/definitions/plan.md"
  PROJECT_ID=$(new_id)
  printf 'schema = 1\nid = "%s"\ntitle = "Storefront"\nrepositories = ["storefront"]\n' "$PROJECT_ID" >"$SEED/definitions/project.toml"
  cat >"$SEED/definitions/task.toml" <<TOML
schema = 1
id = "$PROJECT_ID"
goal = "Storefront"
kind = "other"
created = $(iso_now)
TOML
  write_task "$SEED" search-index "Search index"
  SEARCH_ID=$LAST_ID
  write_task "$SEED" tidy-up "Tidy up"
  TIDY_ID=$LAST_ID
  write_task "$SEED" tangle-target "Tangle target"
  TANGLE_ID=$LAST_ID
  write_task "$SEED" sync-target "Sync target"
  SYNC_ID=$LAST_ID
  mkdir -p "$SEED/definitions/lanes"
  printf '%s' "$LANE_TABLE" >"$SEED/definitions/lanes/lanes.toml"
  write_workflow "$SEED" plan-feature "plan feature" $'[graph_edits]\nscope = "own-subtree"' "$(children_ops "$SEARCH_ID")"
  write_workflow "$SEED" cleanup "cleanup" "" "{\"ops\": [{\"op\": \"remove\", \"task\": \"$SEARCH_ID\"}]}"
  write_workflow "$SEED" tangle "tangle" $'[graph_edits]\nscope = "own-subtree"' \
    "{\"ops\": [{\"op\": \"create\", \"ref\": \"a\", \"parent\": \"$TANGLE_ID\", \"goal\": \"Loop a\"}, {\"op\": \"create\", \"ref\": \"b\", \"parent\": \"$TANGLE_ID\", \"goal\": \"Loop b\"}, {\"op\": \"add_edge\", \"from\": \"@a\", \"to\": \"@b\", \"kind\": \"after\"}, {\"op\": \"add_edge\", \"from\": \"@b\", \"to\": \"@a\", \"kind\": \"after\"}]}"
  git -C "$SEED" add -A
  git -C "$SEED" "${GIT_ID[@]}" commit -qm "the storefront project"
  mkdir -p "$(dirname "$BARE")"
  git init -q --bare -b main "$BARE"
  git -C "$SEED" push -q "$BARE" main
}

# said <text>: the text is in a run record or the state store of the project.
said() { grep -rqaF -- "$1" "$PROJ/files" "$PROJ/state" 2>/dev/null; }
# in_master <text>: the text is in a file of master of the storefront project.
in_master() { git -C "$REPO" grep -qF -- "$1" main -- definitions; }

# ---------------------------------------------------------------------------------------------
step "setup: the code repository, the project as a repository, the project added in a window"
mkdir -p "$RUN/config-backup"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-52.json"
printf '[user]\n\tname = bongos\n\temail = bongos@example.invalid\n' >"$HOME/.gitconfig"
git init -q -b main "$CODE"
printf '# storefront\n' >"$CODE/README.md"
git -C "$CODE" add README.md
git -C "$CODE" "${GIT_ID[@]}" commit -qm "first commit"
build_seed
build_website_seed
# The smoke sandbox is itself a bubblewrap sandbox: a `bwrap` that always fails makes the engine run a
# program node under the audit hook alone (see scenario 48).
mkdir -p "$RUN/no-bwrap"
printf '#!/bin/sh\necho "bwrap is not available in this scenario" >&2\nexit 1\n' >"$RUN/no-bwrap/bwrap"
chmod +x "$RUN/no-bwrap/bwrap"
export PATH="$RUN/no-bwrap:$PATH"
cat >"$SETTINGS_FILE" <<'JSON'
{
  "base_keymap": "Emacs",
  "task_builder": { "enabled": false },
  "project_repository": { "enabled": true },
  "graph_edits": { "enabled": true },
  "work": {
    "repositories": [
      { "name": "storefront", "path": "~/src/storefront", "deployments": true, "merge_is_ship": true, "branch_template": "{slug}" }
    ]
  }
}
JSON
launch_drawn
focus_center
wkeys g a
choose "$BARE"
poll 90 "the clone in $PROJ" test -d "$PROJ/repository/.git"
poll 30 "the project list" test -s "$HOME/.local/state/bongos/project-repositories.toml"
wait_listed Storefront
for pair in "search index:$SEARCH_ID" "tidy up:$TIDY_ID" "tangle target:$TANGLE_ID"; do
  start_task "${pair%%:*}" "${pair#*:}"
done
say "smoke: project added from $BARE; the tasks are started; the window stays open as the writer"

# ---------------------------------------------------------------------------------------------
step "Graph edits 1: plan feature adds eight children with edges and sizes; the rebalancer takes the fast path"
cli_ok run "plan feature" --task "$SEARCH_ID"
grep -q '^Started the run ' "$CLI_OUT" || fail "bongos run said: $(show)"
for i in 1 2 3 4 5 6 7 8; do
  poll 120 "Index part $i in master" in_master "Index part $i" || fail "Index part $i did not land: $(show)"
done
fast_path_stamp() { git -C "$REPO" cat-file -e main:definitions/lanes/stamp.toml 2>/dev/null; }
poll 60 "the stamp refreshed by the fast path" fast_path_stamp || fail "the rebalancer fast path wrote no stamp.toml"
focus_center
lkeys e
sleep 2
wait_for_settled
shot graph-show-edits
frame_has_ui graph-show-edits
say "smoke: plan feature landed eight children; stamp.toml written without an agent; graph: show edits drawn"
act keys ctrl+g

# ---------------------------------------------------------------------------------------------
step "Graph edits 2: an undeclared edit and a cycle are refused and leave no working copy"
COPIES_BEFORE=$(copy_names)
cli_ok run "cleanup" --task "$TIDY_ID"
poll 60 "the refusal of cleanup" said "graph edits not declared" ||
  poll 5 "the load refusal of cleanup" said "declares no graph edits" ||
  fail "cleanup was not refused as undeclared"
cli_ok run "tangle" --task "$TANGLE_ID"
poll 60 "the cycle refusal" said "cycle: " || fail "the cycle edit was not refused with a chain"
[ "$(copy_names)" = "$COPIES_BEFORE" ] || fail "a refused edit left a working copy: $(copy_names)"
in_master "Loop a" && fail "the cycle edit landed"
say "smoke: cleanup refused (not declared); tangle refused naming the chain; no working copy left"

# ---------------------------------------------------------------------------------------------
step "Graph edits 4: with the check off a hand edit makes the graph stale; graph: rebalance lands; the dry run picks"
git -C "$REPO" show main:definitions/project.toml >"$RUN/project-52.toml"
printf '\n[rebalance]\non_landing = false\n' >>"$RUN/project-52.toml"
land_file definitions/project.toml "$RUN/project-52.toml"
printf 'schema = 1\nid = "%s"\ngoal = "Hand edit"\nkind = "pr-ship"\nwork_kind = "code"\nareas = ["editor"]\nsize = 1\ncreated = %s\n\n[[todos]]\nname = "implement"\n' \
  "$(new_id)" "$(iso_now)" >"$RUN/hand-52.toml"
land_file definitions/tasks/hand-edit/task.toml "$RUN/hand-52.toml"
cli_ok lanes dry-run
show
grep -q 'graph changed since the stamp: ' "$CLI_OUT" "$CLI_ERR" || fail "the dry run does not say the graph is stale: $(show)"
focus_center
lkeys b
sleep 2
wait_for_settled
shot graph-rebalance
stale_gone() { cli lanes dry-run; ! grep -q 'graph changed since the stamp' "$CLI_OUT" "$CLI_ERR"; }
poll 120 "graph: rebalance to land" stale_gone || fail "the graph is still stale after graph: rebalance: $(show)"
grep -qE ' would pick: ' "$CLI_OUT" || fail "the dry run picks nothing after the rebalance: $(show)"
say "smoke: stale-graph dry run answered; graph: rebalance landed; the dry run picks again"

# ---------------------------------------------------------------------------------------------
step "Graph edits 3: sync website edits another project after a confirmation"
focus_center
wkeys g a
choose "$WBARE"
poll 90 "the clone in $WPROJ" test -d "$WPROJ/repository/.git"
SYNC_OPS="{\"project\": \"$WEBSITE_ID\", \"ops\": [{\"op\": \"create\", \"parent\": \"$WEBSITE_ID\", \"goal\": \"Publish changelog\", \"work_kind\": \"code\", \"size\": 1}]}"
mkdir -p "$RUN/sync-52"
write_workflow "$RUN/sync-52" sync-website "sync website" $'[graph_edits]\nscope = "projects"\nprojects = ["website"]' "$SYNC_OPS"
git -C "$REPO" show main:definitions/project.toml >/dev/null
land_file definitions/workflows/sync-website/workflow.toml "$RUN/sync-52/definitions/workflows/sync-website/workflow.toml"
land_file definitions/workflows/sync-website/edit.py "$RUN/sync-52/definitions/workflows/sync-website/edit.py"
cli_ok run "sync website" --task "$SYNC_ID"
sleep 2
wait_for_settled
shot sync-website-summary
click_confirm
act keys Return
website_has() { git -C "$WREPO" grep -qF -- "Publish changelog" main -- definitions; }
poll 120 "the edit in website" website_has || fail "the edit did not land in website"
say "smoke: sync website confirmed with Enter; Publish changelog landed in website"

quit_app
cp "$RUN/config-backup/settings-52.json" "$CONFIG_DIR/settings.json"
