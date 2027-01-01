# Scenario for feature 136-supervision-checks-seams. Sourced by script/bongos/smoke after the base
# flow (the app is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN,
# HOME, DISPLAY, the proxy and the helpers of lib.sh. Debug builds only (it reads a task's Checks
# section through `task: dump details`). The project setup is that of scenario 101 (a fake test
# runner, a fix queue `fixes`, a registry with one seeded entry).
#
# The stage:
#   1. A first-time flake: `billing::retry` fails the whole run and passes alone at the tip and at
#      the base commit. The row passes "first time"; one registry entry lands on master. The
#      registry file names no `platform` (the default platform is never written), and every key of
#      each entry is one the committed registry fixture of the checks model uses
#      (check, key, group, first_seen, evidence, item).
# Not shown, because this build cannot drive it:
# - a watcher alert raised with no client window giving one alert row and today's notices.md:
#   no command of the app or of bongos-headless raises a watcher alert without a hosted run, and
#   notices.md carries no date in its path (each row carries its own time), so there is nothing to
#   drive and nothing to derive from the calendar. The router's unit tests cover it.
# The scenario leaves the app quit and restores settings.json.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 136-supervision-checks-seams skipped under BONGOS_STOCK=1: the stock run has no checks"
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
VIEW_FILE="$LOGS_DIR/work-view.txt"
DETAILS_FILE="$LOGS_DIR/task-details.txt"
PROJECTS="$DATA_DIR/projects"
PROJ="$PROJECTS/storefront"
REPO="$PROJ/repository"
STATE_DB="$PROJ/state/state.db"
CODE="$HOME/src/storefront"
SEED="$RUN/seed-136"
BARE="$RUN/remote-136/storefront.git"
SCRATCH="$RUN/flaky-136"
NOTE="$HOME/note-136.txt"
RUNS_LOG="$SCRATCH/runs.log"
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

launch_drawn() {
  launch "$NOTE"
  wait_for_window
  poll 60 "a rendered frame" ui_rendered
  wait_for_settled
}

# --- The command line, with no display -------------------------------------------------------------

BONGOS_CLI=${BONGOS_CLI:-$(dirname "$BONGOS_BIN")/cli}
CLI_OUT="$RUN/cli-136.out"
CLI_ERR="$RUN/cli-136.err"
CLI_CODE=0

# cli <args>: `bongos <args> --project storefront` with no display; the output goes to $CLI_OUT and
# $CLI_ERR and the exit code to $CLI_CODE.
cli() {
  CLI_CODE=0
  env -u DISPLAY -u WAYLAND_DISPLAY "$BONGOS_CLI" "$@" --project "$PROJ" >"$CLI_OUT" 2>"$CLI_ERR" || CLI_CODE=$?
}

cli_ok() {
  cli "$@"
  [ "$CLI_CODE" = 0 ] || fail "bongos $* exited $CLI_CODE: $(cat "$CLI_ERR") $(cat "$CLI_OUT")"
}

cliq() { cli "$@"; [ "$CLI_CODE" = 0 ]; }

# The JSON document in $CLI_OUT, read by an expression: `I` the queue items, `Q` the items by ref,
# `R` the flaky rows by key, `d` the document, `A` the extra arguments.
PYJ='import json, sys
d = json.load(open(sys.argv[1]))
I = d.get("items", [])
Q = {i["ref"]: i for i in I}
R = {r["key"]: r for r in d.get("rows", [])}
A = sys.argv[3:]
def count(i):
    return (i.get("healing") or {}).get("count", 0)
'
jq_get() { python3 -I -c "$PYJ"'print(eval(sys.argv[2]))' "$CLI_OUT" "$@"; }
jq_true() { python3 -I -c "$PYJ"'sys.exit(0 if eval(sys.argv[2]) else 1)' "$CLI_OUT" "$@" 2>/dev/null; }

queue_true() { local expr=$1; shift; cliq queue list --json && jq_true "$expr" "$@"; }
flaky_true() { local expr=$1; shift; cliq checks flaky --json && jq_true "$expr" "$@"; }
item_is() { queue_true 'Q[A[0]]["state"] == A[1]' "$1" "$2"; }

# The signature of a test of check `tests`, as the registry and the fix queue name it.
signature() {
  python3 -I -c 'import hashlib, sys; print("flaky-" + hashlib.sha256(b"tests\0" + sys.argv[1].encode()).hexdigest()[:16])' "$1"
}

# --- Master's registry ---------------------------------------------------------------------------

# The keys of master's registry, one a line.
master_keys() {
  git -C "$REPO" show "main:definitions/checks/flaky.toml" 2>/dev/null | python3 -I -c '
import sys, tomllib
for test in tomllib.loads(sys.stdin.read()).get("test", []):
    print(test["key"])'
}
master_has() { master_keys | grep -qxF -- "$1"; }

# --- The Work view and task details (see scenario 47) ----------------------------------------------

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

dump_details() {
  local attempt
  for attempt in 1 2 3; do
    rm -f "$DETAILS_FILE"
    focus_center
    if palette "task: dump details" && poll 10 "$DETAILS_FILE" file_has "$DETAILS_FILE"; then
      cp "$DETAILS_FILE" "$RUN/details-136-$1.txt"
      return 0
    fi
    keys Escape Escape Escape
    wait_for_settled
  done
  fail "task: dump details wrote nothing in three tries ($1)"
}

details_have() {
  dump_details "$2"
  grep -qE -- "$1" "$DETAILS_FILE"
}

wait_details() {
  poll 120 "the details of $2 to match $1" details_have "$1" "$2" ||
    fail "the details never matched $1 ($2): $(cat "$DETAILS_FILE")"
}

open_details() {
  local i
  focus_center
  for i in 1 2 3 4 5 6; do keys ctrl+x 0; done
  wait_for_settled
  wkeys i
  choose "$1"
  dump_details open
}

row_of() { grep -E -- "^  $1 \| " "$DETAILS_FILE" | head -n1; }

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

copy_names() { ls -1 "$PROJ/working-copies" 2>/dev/null || true; }
copy_is_new() { [ "$(copy_names)" != "$1" ]; }

make_working_copy() {
  local before after
  before=$(copy_names)
  wkeys g e
  act keys Return
  poll 40 "a new working copy" copy_is_new "$before"
  after=$(copy_names)
  comm -13 <(printf '%s\n' "$before" | sort) <(printf '%s\n' "$after" | sort) | head -n1
}

# --- The fake test runner ------------------------------------------------------------------------

# set_list <name> [key...]: writes the control file <name> (aside, then renamed).
set_list() {
  local name=$1
  shift
  printf '%s\n' "$@" >"$SCRATCH/.$name"
  mv -f "$SCRATCH/.$name" "$SCRATCH/$name"
}

# new_tree <stage>: commits a file in the task's tree, so the next run is on a new tree and reuses
# nothing of an earlier one.
new_tree() {
  printf '%s\n' "$1" >"$WT/stage.txt"
  git -C "$WT" add stage.txt
  git -C "$WT" "${GIT_ID[@]}" commit -qm "stage $1"
  # A run reads its task's tree when it starts, so the commit is all it waits for.
  [ "$(git -C "$WT" log -1 --format=%s)" = "stage $1" ] || fail "the stage $1 commit is not the tip of $WT"
}

# run_tests: `task: run check` of `tests` on the task whose details have the focus.
run_tests() {
  : >"$RUNS_LOG"
  focus_center
  wkeys x r
  choose tests
}

runs_of() { grep -cE -- "$1" "$RUNS_LOG" || true; }

# no_filing_pending: the project state holds no pending flaky filing. A run writes what its outcome
# owes (`checks.flaky.pending`) before its row shows, and each row goes once its item is filed, so
# with the row shown and none pending every filing of the run has ended.
no_filing_pending() {
  python3 -I - "$STATE_DB" <<'PY'
import sqlite3, sys
db = sqlite3.connect("file:" + sys.argv[1] + "?mode=ro", uri=True)
count = db.execute("select count(*) from kv where namespace = 'checks.flaky.pending'").fetchone()[0]
sys.exit(1 if count else 0)
PY
}

# --- The project as files ------------------------------------------------------------------------

new_id() { cat /proc/sys/kernel/random/uuid; }
iso_now() { date -u +%Y-%m-%dT%H:%M:%SZ; }

build_seed() {
  rm -rf "$SEED"
  mkdir -p "$SEED/definitions" "$SCRATCH"
  git init -q -b main "$SEED"
  printf '* text=auto\n' >"$SEED/.gitattributes"
  : >"$SEED/definitions/plan.md"
  PROJECT_ID=$(new_id)
  printf 'schema = 1\nid = "%s"\ntitle = "Storefront"\nrepositories = ["storefront"]\n\n[rebalance]\non_landing = false\n' "$PROJECT_ID" >"$SEED/definitions/project.toml"
  printf 'schema = 1\nid = "%s"\ngoal = "Storefront"\nkind = "other"\ncreated = %s\n' "$PROJECT_ID" "$(iso_now)" >"$SEED/definitions/task.toml"
  TASK_ID=$(new_id)
  mkdir -p "$SEED/definitions/tasks/cart-totals"
  cat >"$SEED/definitions/tasks/cart-totals/task.toml" <<TOML
schema = 1
id = "$TASK_ID"
goal = "Cart totals"
kind = "pr-ship"
work_kind = "code"
areas = ["cart"]
created = $(iso_now)

[[todos]]
name = "implement"

[checks]
inherit = "none"

[[checks.check]]
name = "tests"
run = "checks/run-tests"
result_file = true
TOML
  mkdir -p "$SEED/definitions/checks" "$SEED/definitions/queues" "$SEED/definitions/triggers" \
    "$SEED/definitions/workflows/fix-flaky"
  # The registry, as a person wrote it: one known flaky test, tracked by fixes#1.
  cat >"$SEED/definitions/checks/flaky.toml" <<'TOML'
version = 1

[registry]
queue = "fixes"

[[test]]
check = "tests"
key = "cart::rounding"
group = "cart"
first_seen = "seeded"
item = "fixes#1"
TOML
  {
    printf '#!/usr/bin/env python3\nCONTROL = %s\n' "$(python3 -I -c 'import sys; print(repr(sys.argv[1]))' "$SCRATCH")"
    cat <<'PY'
# A fake test runner: it fails the keys the control files list, and honors the items list.
import json
import os
import sys


def listed(name):
    try:
        return [line.strip() for line in open(os.path.join(CONTROL, name)) if line.strip()]
    except OSError:
        return []


where = "tip" if os.path.exists("tip-marker") else "base"
alone = os.environ.get("BONGOS_CHECK_SCOPE") == "items"
if alone:
    keys = [line.strip() for line in open(os.environ["BONGOS_CHECK_ITEMS"]) if line.strip()]
    failing = [key for key in keys if key in listed("fail-alone-" + where)]
else:
    keys = ["*"]
    failing = listed("fail-full")
with open(os.path.join(CONTROL, "runs.log"), "a") as log:
    log.write("%s %s %s\n" % ("alone" if alone else "full", where, " ".join(keys)))
for key in failing:
    print("FAIL " + key)
summary = "%d failing" % len(failing) if failing else "all passed"
with open(os.environ["BONGOS_CHECK_RESULT"], "w") as out:
    json.dump({"summary": summary, "failing": failing}, out)
sys.exit(1 if failing else 0)
PY
  } >"$SEED/definitions/checks/run-tests"
  chmod +x "$SEED/definitions/checks/run-tests"
  cat >"$SEED/definitions/queues/queues.toml" <<'TOML'
schema = 1

[[queue]]
name = "fixes"
dedupe = "signature"
max_attempts = 3
unattended = false
item = { signature = { type = "text" }, kind = { type = "text", optional = true }, check = { type = "text", optional = true }, test = { type = "text", optional = true }, group = { type = "text", optional = true }, task = { type = "text", optional = true }, run = { type = "text", optional = true }, evidence = { type = "text", optional = true }, title = { type = "text", optional = true } }
TOML
  cat >"$SEED/definitions/triggers/triggers.toml" <<'TOML'
schema = 1

[[trigger]]
name = "fix-flaky"
on = { queue = "fixes", consume = true }
action = { workflow = "fix flaky", repo = "storefront" }
unattended = false
TOML
  cat >"$SEED/definitions/workflows/fix-flaky/workflow.toml" <<'TOML'
schema = 1
name = "fix flaky"
description = "A fake fix that holds while its hold file exists, then succeeds"
start = "work"

[inputs]

[nodes.work]
kind = "program"
purpose = "Hold, then succeed"
script = "job.py"
language = "python"
permissions = { commands = [], network = [], mcp = [] }
output = { result = { type = "choice", values = ["ok"] } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
TOML
  {
    printf 'HOLD = %s\n' "$(python3 -I -c 'import sys; print(repr(sys.argv[1]))' "$SCRATCH/hold-fix")"
    cat <<'PY'
import json
import os
import time

while os.path.exists(HOLD):
    time.sleep(0.2)
with open(os.environ["BONGOS_RESULT"], "w") as out:
    json.dump({"result": "ok"}, out)
PY
  } >"$SEED/definitions/workflows/fix-flaky/job.py"
  git -C "$SEED" add -A
  git -C "$SEED" "${GIT_ID[@]}" commit -qm "the storefront project"
  mkdir -p "$(dirname "$BARE")"
  git init -q --bare -b main "$BARE"
  git -C "$SEED" push -q "$BARE" main
}

# ---------------------------------------------------------------------------------------------
step "setup: the code repository, the project with a registry and a fix queue, one task started"
mkdir -p "$RUN/config-backup"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-136.json"
printf '[user]\n\tname = bongos\n\temail = bongos@example.invalid\n' >"$HOME/.gitconfig"
git init -q -b main "$CODE"
printf '# storefront\n' >"$CODE/README.md"
git -C "$CODE" add README.md
git -C "$CODE" "${GIT_ID[@]}" commit -qm "first commit"
build_seed
printf "a note the editor holds focus in\n" >"$NOTE"
: >"$SCRATCH/hold-fix"
# The smoke sandbox cannot nest a program node's own sandbox; a `bwrap` that always fails makes the
# engine run the fake fix under the audit hook alone (see scenario 51); the checks run unconfined.
mkdir -p "$RUN/no-bwrap"
printf '#!/bin/sh\necho "bwrap is not available in this scenario" >&2\nexit 1\n' >"$RUN/no-bwrap/bwrap"
chmod +x "$RUN/no-bwrap/bwrap"
export PATH="$RUN/no-bwrap:$PATH"
write_settings() {
  cat >"$SETTINGS_FILE" <<JSON
{
  "base_keymap": "Emacs",
  "task_builder": { "enabled": false },
  "project_repository": { "enabled": true },
  "work": {
    "repositories": [
      { "name": "storefront", "path": "~/src/storefront", "deployments": true, "merge_is_ship": true, "branch_template": "{slug}" }
    ]
  },
  "workflows": { "programs": { "unsandboxed": "allow" } },
  "confinement": { "task_checks": false },
  "task_checks": {
    $1
    "tree_key_debounce_ms": 200,
    "kill_grace_seconds": 1,
    "live_write_ms": 100
  }
}
JSON
}
# `task_checks.flaky_registry` is not named: its default is on.
write_settings ""
launch_drawn
focus_center
wkeys g a
choose "$BARE"
poll 90 "the clone in $PROJ" test -d "$REPO/.git"
wait_listed Storefront
start_task "cart totals" "$TASK_ID"
WT=$(worktree_in_state "$TASK_ID")
printf 'the task tree\n' >"$WT/tip-marker"
git -C "$WT" add tip-marker
git -C "$WT" "${GIT_ID[@]}" commit -qm "the tip marker"
# fixes#1, the item of the seeded entry, with the entry's signature.
ROUNDING_SIG=$(signature cart::rounding)
cli_ok queue push fixes --field "signature=$ROUNDING_SIG" --field kind=flaky-test --field check=tests \
  --field test=cart::rounding --field "title=flaky test cart::rounding"
grep -q 'fixes#1' "$CLI_OUT" || fail "the first push is not fixes#1: $(cat "$CLI_OUT")"
poll 90 "the fix-flaky trigger to take fixes#1" item_is fixes#1 claimed ||
  fail "the trigger did not take fixes#1: $(cat "$CLI_OUT")"
flaky_true 'd["schema"] == "flaky-tests 1" and list(R) == ["cart::rounding"] and R["cart::rounding"]["item"] == "fixes#1"' ||
  fail "checks flaky --json does not list the seeded entry: $(cat "$CLI_OUT") $(cat "$CLI_ERR")"
say "smoke: project added; Cart totals started in $WT; fixes#1 pushed and taken by the held fix run; checks flaky lists cart::rounding"


# ---------------------------------------------------------------------------------------------
step "1: a first-time flake lands one registry entry that names no platform"
new_tree first-time
set_list fail-full billing::retry
set_list fail-alone-tip
set_list fail-alone-base
open_details "cart totals"
run_tests
wait_details '^  tests \| .*first time' "the first-time flake"
row_of tests | grep -qE '\| pass' || fail "the row of tests does not pass: $(cat "$DETAILS_FILE")"
RETRY_SIG=$(signature billing::retry)
filed() { queue_true 'len(I) == 2 and sum(1 for i in I if i["fields"].get("signature") == A[0]) == 1' "$RETRY_SIG"; }
poll 60 "one item for billing::retry" filed || fail "billing::retry did not file exactly one item: $(cat "$CLI_OUT")"
poll 120 "the entry of billing::retry on master" master_has billing::retry ||
  fail "no entry for billing::retry landed on master: $(git -C "$REPO" log --oneline -3)"
poll 60 "the filing of the run to end" no_filing_pending || fail "a flaky filing is still pending"
[ "$(master_keys | grep -cxF billing::retry)" = 1 ] || fail "master has more than one entry for billing::retry: $(master_keys)"
REGISTRY=$(git -C "$REPO" show main:definitions/checks/flaky.toml)
! grep -q 'platform' <<<"$REGISTRY" || fail "the registry file names a platform: $REGISTRY"
python3 -I -c '
import sys, tomllib
allowed = {"check", "key", "group", "first_seen", "evidence", "item"}
doc = tomllib.loads(sys.stdin.read())
assert set(doc) <= {"version", "registry", "test"}, sorted(doc)
for test in doc["test"]:
    extra = set(test) - allowed
    assert not extra, (test, sorted(extra))
' <<<"$REGISTRY" || fail "the registry has a key the committed fixture does not use: $REGISTRY"
say "smoke: first-time flake landed billing::retry; the registry file names no platform and uses only the fixture's keys"

# Let the held fix runs go, so the app can quit.
rm -f "$SCRATCH/hold-fix"
quit_app
cp "$RUN/config-backup/settings-136.json" "$CONFIG_DIR/settings.json"
