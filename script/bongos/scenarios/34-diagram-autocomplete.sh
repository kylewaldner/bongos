# Scenario for feature 34-diagram-autocomplete. Sourced by script/bongos/smoke after the base flow
# (the app is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME,
# DISPLAY, the proxy and the helpers of lib.sh. Debug builds only: it reads the diagram tab through
# `diagram: dump state` (`C-c d j` from the user keymap of the scenario's home, <logs>/diagram-state.json;
# the ghosts are `view.ghosts` in it) and the canvas files.
#
# The world: a throwaway HOME with diagram.suggestions.enabled on, a git repository with two Kotlin
# files (Gateway.kt, PaymentGateway.kt) as the project Billing's repository, a task with a worktree, and
# a wrapper for `chats.agents.claude.command` that answers `claude -p` (the suggestion process) with
# fixtures/fake-claude-suggest, which logs every request to <world>/fake-suggest-requests.jsonl, and
# everything else with the fake CLI of the chat tests.
#   1. A freeform sketch: `b` "Orders API", Esc; idle, the ghost "Orders DB" (db) is in the dump (the
#      answer is held back for a moment so the status item can be looked at: a screenshot).
#   2. Tab accepts it: a real box and arrow, the title in edit mode; Esc, then C-/ undoes it in one step.
#   3. "Pay" typed in a title: the gray `mentGateway`; Tab accepts it, a second Tab makes the next box.
#   4. Three proposals: M-] and M-[ cycle them.
#   5. A ghost showing leaves the canvas file byte for byte as it is without it.
#   6. `C-c d s`: no further requests, even after edits; on again, the next idle shows a ghost.
#   7. A review diagram (a freeform sketch with one bound box, converted): a ghost edge, Tab accepts it.
#      Deviation: the world has no language server, so the status says the model-only origin, not `refs`,
#      and no bound box is proposed; the status text is a screenshot, not a dump.
#   8. A human-only sketch with a note: no request, and none of its text, reaches the request logs.
# The scenario leaves the app quit, restores settings.json and never writes final.png.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 34-diagram-autocomplete skipped under BONGOS_STOCK=1: the stock run has no diagrams"
  return 0
fi

for tool in git python3 find awk sed md5sum; do
  command -v "$tool" >/dev/null || { echo "bongos: $tool is not installed; the scenario needs it" >&2; exit 1; }
done

fail() {
  echo "bongos: $*" >&2
  exit 1
}

CONFIG_DIR="$HOME/$BONGOS_CONFIG_PATH"
SETTINGS_FILE="$CONFIG_DIR/settings.json"
LOGS_DIR="$HOME/${BONGOS_LOG_PATH%/*}"
DIAGRAM_STATE="$LOGS_DIR/diagram-state.json"
APP_REQUEST_LOG="$LOGS_DIR/suggest-requests.log"
FIXTURE_AGENT="$BONGOS_ROOT/script/bongos/fixtures/fake-claude-suggest"
CHAT_FAKE="$BONGOS_ROOT/crates/bongos_chat/test-fixtures/fake-claude"
GATEWAY=src/main/kotlin/com/acme/ingest/Gateway.kt
PAYMENT=src/main/kotlin/com/acme/pay/PaymentGateway.kt
GOAL="Ingest billing events"
SLUG=orders-api

export USER=kyle

mkdir -p "$RUN/config-backup"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-34.json"
ORIGINAL_HOME=$(readlink /tmp/h)
scenario_exit() {
  local rc=$?
  set +e
  ln -sfn "$ORIGINAL_HOME" /tmp/h
  cp "$RUN/config-backup/settings-34.json" "$SETTINGS_FILE"
  (exit "$rc")
  cleanup
}
trap scenario_exit EXIT

# --- Input -----------------------------------------------------------------------------------

wkeys() { act keys ctrl+c w "$@"; }

choose() {
  act type_text "$1"
  act keys Return
}

click_at() {
  local WINDOW X Y WIDTH HEIGHT SCREEN
  eval "$(xdo getwindowgeometry --shell "$WIN")"
  xdo mousemove --window "$WIN" $((WIDTH * $1 / $2)) $((HEIGHT * $3 / $4)) click 1
  wait_for_settled
}

focus_editor() { click_at 1 5 1 3; }

launch_drawn() {
  launch "$@"
  wait_for_window
  poll 60 "a rendered frame" ui_rendered
  wait_for_settled
}

quit_any() {
  local pid=$APP_PID
  [ "${1:-}" = noclick ] || focus_editor
  keys ctrl+q
  APP_PID=
  if ! poll 4 "the app to quit" pid_gone "$pid"; then
    keys Return
  fi
  if ! poll 30 "the app to quit after the prompt" pid_gone "$pid"; then
    kill -TERM "$pid"
    return 1
  fi
  wait "$pid" || true
}

click_xy() {
  xdo mousemove --window "$WIN" "$1" "$2" click 1
  wait_for_settled
}

# --- Reading ----------------------------------------------------------------------------------

DUMP_LAST="$RUN/diagram-dump-last.json"

# Writes the dump of the diagram in view to $DIAGRAM_STATE and keeps a copy named after <$1>.
ddump() {
  rm -f "$DIAGRAM_STATE"
  keys ctrl+c d j
  poll 10 "the diagram state dump" file_has "$DIAGRAM_STATE" || return 1
  cp "$DIAGRAM_STATE" "$RUN/diagram-dump-$1.json"
  cp "$DIAGRAM_STATE" "$DUMP_LAST"
}

# dval <python expression>: prints the expression over the last dump: `d` (all), `v` (the view), `bx`
# (the boxes by id).
dval() {
  python3 -I -c '
import json, sys
d = json.load(open(sys.argv[1]))
v = d.get("view") or {}
bx = {b["id"]: b for b in v.get("box_list", [])}
print(eval(sys.argv[2]))' "$DUMP_LAST" "$1"
}

dump_ok() {
  ddump "$1" && python3 -I -c '
import json, sys
d = json.load(open(sys.argv[1]))
v = d.get("view") or {}
bx = {b["id"]: b for b in v.get("box_list", [])}
sys.exit(0 if eval(sys.argv[2]) else 1)' "$DUMP_LAST" "$2" 2>/dev/null
}

wait_d() { poll "${3:-30}" "the diagram dump $1 to satisfy $2" dump_ok "$1" "$2"; }

check_d() {
  ddump "$1" || fail "no diagram dump ($1)"
  dump_ok "$1" "$2" || fail "the diagram dump $1 does not satisfy $2: $(cat "$DUMP_LAST")"
}

# box_xy <id>: the screen point of the middle of the box in the last dump, as two integers.
box_xy() { dval "' '.join(str(round(c)) for c in (bx['$1']['screen']['x'], bx['$1']['screen']['y']))"; }

# The canvas of the diagram <$1> as the python name `c`, evaluated by <$2>.
CANVAS_DIR=
canvas_val() {
  python3 -I -c '
import json, sys
c = json.load(open(sys.argv[1]))
nodes = {n["id"]: n for n in c["nodes"]}
edges = c["edges"]
print(eval(sys.argv[2]))' "$CANVAS_DIR/$1.canvas" "$2"
}

canvas_is() { [ "$(canvas_val "$1" "$2" 2>/dev/null)" = "$3" ]; }

wait_canvas() { poll "${4:-30}" "the canvas $1: $2 == $3" canvas_is "$1" "$2" "$3"; }

# idle: the writes of the canvas are done (nothing waits to be sent).
idle() { ddump idle && [ "$(dval "v['freeform']['unwritten']")" = "0" ]; }

settle_writes() { poll 30 "the canvas writes to finish" idle; }

# The canvas file of $SLUG as sorted JSON, and as the md5 of its bytes.
snap() { python3 -I -c 'import json, sys; print(json.dumps(json.load(open(sys.argv[1])), sort_keys=True))' "$CANVAS_DIR/${1:-$SLUG}.canvas"; }
raw_sum() { md5sum <"$CANVAS_DIR/${1:-$SLUG}.canvas"; }

# The requests the fake Claude process was sent, as a count and as text.
FAKE_LOG=
fake_count() { if [ -f "$FAKE_LOG" ]; then wc -l <"$FAKE_LOG"; else echo 0; fi; }
app_count() { if [ -f "$APP_REQUEST_LOG" ]; then wc -l <"$APP_REQUEST_LOG"; else echo 0; fi; }
# A fixed wait for something that must NOT happen (the idle time is 300 ms).
quiet() { sleep 2.5; }

# select_box <id>: the Select tool, then a click on the box.
select_box() {
  # Esc first: a click on the box already selected is no change of the selection, and so no request.
  keys Escape
  wait_for_settled
  keys v
  wait_d seltool "d['tool'] == 'Select'" 30
  ddump spot
  read -r PX PY < <(box_xy "$1")
  click_xy "$PX" "$PY"
  wait_d "sel-$1" "d['selection']['nodes'] == ['$1']" 30
}

# leave_title: Esc until the title editor is gone (the first Esc may only dismiss a ghost).
leave_title() {
  local tries=0
  while [ "$tries" -lt 3 ]; do
    keys Escape
    wait_for_settled
    ddump leave
    dump_ok leave "not any('DiagramTitleEdit' in c for c in d['keyboard']['contexts'])" && return 0
    tries=$((tries + 1))
  done
  fail "the title editor did not close: $(cat "$DUMP_LAST")"
}

# --- The world --------------------------------------------------------------------------------

task_dir_of() {
  python3 -I -c 'import os, sys, tomllib
for base, dirs, files in os.walk(sys.argv[1]):
    dirs[:] = [d for d in dirs if d not in (".git", "chats", "runs", "proposals")]
    if "task.toml" not in files:
        continue
    try:
        with open(os.path.join(base, "task.toml"), "rb") as f:
            d = tomllib.load(f)
    except Exception:
        continue
    if d.get("goal") == sys.argv[2]:
        print(base)
        break' "$HOME/.bongos" "$1"
}

task_exists() { [ -n "$(task_dir_of "$1")" ]; }

toml() {
  python3 -I -c 'import sys, tomllib; d = tomllib.load(open(sys.argv[1], "rb")); print(eval(sys.argv[2]))' "$1" "$2"
}

toml_is() { [ -f "$1" ] && [ "$(toml "$1" "$2" 2>/dev/null)" = "$3" ]; }

wait_toml() { poll 15 "$1: $2 == $3" toml_is "$1" "$2" "$3"; }

create_project() {
  mkdir -p "$HOME/.bongos/oneoffs"
  wkeys p n
  choose Billing
  PROJECT_DIR="$HOME/.bongos/projects/billing"
  poll 15 "$PROJECT_DIR/project.toml" test -f "$PROJECT_DIR/project.toml"
  python3 -I -c 'import re, sys
p = sys.argv[1]
t = open(p).read()
line = "repositories = [\"billing\"]"
if re.search(r"^repositories = .*$", t, re.M):
    t = re.sub(r"^repositories = .*$", line, t, count=1, flags=re.M)
else:
    t = re.sub(r"^(title = .*)$", lambda m: m.group(1) + "\n" + line, t, count=1, flags=re.M)
open(p, "w").write(t)' "$PROJECT_DIR/project.toml"
  wait_toml "$PROJECT_DIR/project.toml" 'd["repositories"]' "['billing']"
}

focus_task() {
  wkeys f
  act type_text zzz
  act keys BackSpace BackSpace BackSpace
  choose "$1"
  focus_editor
}

build_world() {
  WORLD=$1
  REPO=$WORLD/repos/billing
  BIN_DIR=$WORLD/bin
  FAKE_LOG=$WORLD/fake-suggest-requests.jsonl
  mkdir -p "$BIN_DIR" "$REPO/$(dirname "$GATEWAY")" "$REPO/$(dirname "$PAYMENT")"
  git init -q -b main "$REPO"
  printf '# billing\n' >"$REPO/README.md"
  cat >"$REPO/$GATEWAY" <<'KT'
package com.acme.ingest

/** The front door of the ingest pipeline. */
class Gateway(private val auth: Auth) {
    fun accept(request: Request): Response {
        auth.check(request.token)
        return Response.ok(request.body)
    }

    fun reject(request: Request): Response = Response.denied(request.id)

    fun health(): Response = Response.ok("up")
}
KT
  cat >"$REPO/$PAYMENT" <<'KT'
package com.acme.pay

/** Takes a payment from a customer. */
class PaymentGateway {
    fun charge(cents: Long): Boolean = cents > 0
}
KT
  git -C "$REPO" add README.md "$GATEWAY" "$PAYMENT"
  git -C "$REPO" -c user.name=mara -c user.email=mara@example.invalid commit -qm "start ingest"
  # `claude -p` is the suggestion process; every other call is the fake CLI of the chat tests.
  cat >"$BIN_DIR/claude" <<SH
#!/bin/sh
SUGGEST_WORLD='$WORLD'
export SUGGEST_WORLD
case "\${1:-}" in
  -p) exec python3 -I '$FIXTURE_AGENT' ;;
esac
exec '$CHAT_FAKE' "\$@"
SH
  chmod +x "$BIN_DIR/claude"
  cat >"$HOME/.gitconfig" <<GIT
[user]
	name = kyle
	email = kyle@example.invalid
GIT
  cat >"$SETTINGS_FILE" <<JSON
{
  "base_keymap": "Emacs",
  "project_repository": { "enabled": false },
  "theme": { "mode": "dark", "light": "The Inner Light", "dark": "True Dark" },
  "chats": {
    "enabled": true,
    "channels": false,
    "agents": { "claude": { "command": "$BIN_DIR/claude" } }
  },
  "diagram": {
    "rebind_debounce_ms": 300,
    "suggestions": { "enabled": true, "idle_ms": 300 }
  },
  "work": {
    "repositories": [
      { "name": "billing", "path": "$REPO", "deployments": true, "merge_is_ship": true, "branch_template": "{slug}" }
    ]
  }
}
JSON
}

fresh_home() {
  local home="$RUN/$1"
  rm -rf "$home"
  mkdir -p "$home/$BONGOS_CONFIG_PATH"
  cp "$CONFIG_DIR/global_settings.json" "$home/$BONGOS_CONFIG_PATH/"
  # `diagram: dump state` has no default key: this home's user keymap gives it one.
  printf '[{ "context": "Workspace", "bindings": { "ctrl-c d j": "diagram::DumpState" } }]\n' >"$home/$BONGOS_CONFIG_PATH/keymap.json"
  ln -sfn "$home" /tmp/h
}

reopen_sketch() {
  act keys ctrl+c d o
  act type_text "$1"
  act keys Return
  wait_d reopened "v['slug'] == '$1'" 30
}

new_sketch() {
  act keys ctrl+c d n
  act type_text "$1"
  act keys Return
  wait_d "created-$1" "v['slug'] == '$1' and v['freeform']['file'] and v['all_boxes'] == 0" 60
}

# ---------------------------------------------------------------------------------------------
step "Setup: the world, the fake suggestion process, the project Billing and a task with a code root"
fresh_home home-autocomplete
build_world "$RUN/autocomplete-world"
launch_drawn "$REPO"
focus_editor
create_project
wkeys shift+n
choose billing
choose "$GOAL"
poll 15 "the task '$GOAL'" task_exists "$GOAL"
TASK_DIR=$(task_dir_of "$GOAL")
CANVAS_DIR="$TASK_DIR/diagrams"
wkeys s
choose Ingest
poll 15 "the worktree line in $TASK_DIR/task.toml" worktree_of "$TASK_DIR" >/dev/null
TREE=$(worktree_of "$TASK_DIR")
poll 15 "the worktree $TREE" test -d "$TREE"
focus_task Ingest
say "smoke: the world is built; the task is $TASK_DIR"

# ---------------------------------------------------------------------------------------------
step "Autocomplete 1: a box, Esc, idle: the ghost Orders DB (db) shows, and the status item shows the fetch"
new_sketch "$SLUG"
act keys b
wait_d boxtool "d['tool'] == 'Box' and d['selection']['nodes'] != []" 30
act type_text "Orders API"
# The answer is held back for 2 seconds, so the status item (a dot while a request is in flight) is on screen.
printf '2\n' >"$WORLD/suggest-delay"
keys Escape
wait_for_settled
shot suggest-fetching
wait_d ghost1 "v['ghosts']['showing'] and v['ghosts']['index'] == 0 and v['ghosts']['proposals'][0]['op']['title'] == 'Orders DB' and v['ghosts']['proposals'][0]['op']['kind'] == 'db'" 60
rm -f "$WORLD/suggest-delay"
shot suggest-ghost
[ "$(fake_count)" -ge 1 ] || fail "the fake Claude process was sent nothing"
grep -qF 'Orders API' "$FAKE_LOG" || fail "the request does not carry the outline with Orders API: $(cat "$FAKE_LOG")"
canvas_is "$SLUG" "[n.get('text') for n in c['nodes']]" "['Orders API']" || fail "the ghost reached the canvas file: $(cat "$CANVAS_DIR/$SLUG.canvas")"
say "smoke: the ghost Orders DB (db) shows after $(fake_count) request(s); the canvas file still has one box"

# ---------------------------------------------------------------------------------------------
step "Autocomplete 2: Tab accepts it as a real box and arrow, the title in edit mode; C-/ undoes it in one step"
settle_writes
BEFORE_ACCEPT=$(snap)
keys Tab
wait_d accepted "len(bx) == 2 and v['edges'] == 1 and any('DiagramTitleEdit' in c for c in d['keyboard']['contexts'])" 30
shot suggest-accepted
leave_title
settle_writes
canvas_is "$SLUG" "sorted((n.get('text'), (n.get('bongos') or {}).get('kind')) for n in c['nodes'])" "[('Orders API', None), ('Orders DB', 'db')]" || fail "the accepted box is not on the canvas: $(cat "$CANVAS_DIR/$SLUG.canvas")"
canvas_is "$SLUG" "[(e['fromNode'], e['toNode'], e.get('label')) for e in edges]" "[('n1', 'n2', 'reads')]" || fail "the accepted arrow is not on the canvas: $(cat "$CANVAS_DIR/$SLUG.canvas")"
keys ctrl+slash
wait_for_settled
settle_writes
[ "$(snap)" = "$BEFORE_ACCEPT" ] || fail "one C-/ did not undo the accept: the canvas now has $(canvas_val "$SLUG" "[n.get('text') for n in c['nodes']]") and arrows $(canvas_val "$SLUG" "[(e['fromNode'], e['toNode']) for e in edges]")"
say "smoke: Tab made Orders DB and the arrow reads; Esc kept them; one C-/ restored the canvas as it was"

# ---------------------------------------------------------------------------------------------
step "Autocomplete 3: Pay typed in a title shows mentGateway; Tab accepts it, a second Tab makes the next box"
# Canvas ghosts are off for this diagram: a ghost that arrives between the two Tabs would take the second one.
keys ctrl+c d s
wait_d off "'off' in (v['notice'] or '')" 30
BOXES0=$(dval "v['all_boxes']")
act keys b
wait_d boxtool2 "d['tool'] == 'Box' and len(d['selection']['nodes']) == 1 and any('DiagramTitleEdit' in c for c in d['keyboard']['contexts'])" 30
act type_text "Pay"
wait_d titleghost "(v['ghosts']['title'] or {}).get('text') == 'mentGateway'" 60
shot suggest-title-ghost
keys Tab
wait_d titleaccepted "v['ghosts']['title'] is None and any('DiagramTitleEdit' in c for c in d['keyboard']['contexts'])" 30
keys Tab
wait_d nextbox "v['all_boxes'] == $BOXES0 + 2 and any('DiagramTitleEdit' in c for c in d['keyboard']['contexts'])" 30
leave_title
settle_writes
canvas_is "$SLUG" "any((n.get('text') or '') == 'PaymentGateway' for n in c['nodes'])" True || fail "the title was not completed to PaymentGateway: $(cat "$CANVAS_DIR/$SLUG.canvas")"
say "smoke: Pay got the gray mentGateway; Tab made the title PaymentGateway; the second Tab made the next box"

# ---------------------------------------------------------------------------------------------
step "Autocomplete 4: M-] and M-[ cycle three proposals"
keys ctrl+c d s
wait_d on "'on' in (v['notice'] or '') and 'off' not in (v['notice'] or '')" 30
select_box n3
wait_d three "v['ghosts']['showing'] and len(v['ghosts']['proposals']) == 3 and v['ghosts']['index'] == 0" 60
TITLES0=$(dval "[p['op']['title'] for p in v['ghosts']['proposals']]")
keys alt+bracketright
wait_d next1 "v['ghosts']['index'] == 1" 30
keys alt+bracketright
wait_d next2 "v['ghosts']['index'] == 2" 30
keys alt+bracketleft
wait_d prev1 "v['ghosts']['index'] == 1 and v['ghosts']['showing']" 30
shot suggest-cycled
say "smoke: three proposals $TITLES0; M-] M-] M-[ moved the ghost 0, 1, 2, 1"

# ---------------------------------------------------------------------------------------------
step "Autocomplete 5: saving with a ghost showing writes the same file as without it"
settle_writes
WITH_GHOST=$(raw_sum)
check_d withghost "v['ghosts']['showing']"
keys Escape
wait_d noghost "not v['ghosts']['showing']" 30
settle_writes
WITHOUT_GHOST=$(raw_sum)
[ "$WITH_GHOST" = "$WITHOUT_GHOST" ] || fail "the canvas file changed when the ghost went away: $WITH_GHOST then $WITHOUT_GHOST"
grep -qE 'Orders (Queue|Cache)' "$CANVAS_DIR/$SLUG.canvas" && fail "a ghost title reached the canvas file: $(cat "$CANVAS_DIR/$SLUG.canvas")"
say "smoke: the canvas file is byte for byte the same with and without the ghost ($WITH_GHOST)"

# ---------------------------------------------------------------------------------------------
step "Autocomplete 6: C-c d s makes no further requests; on again, the next idle shows a ghost"
keys ctrl+c d s
wait_d off2 "'off' in (v['notice'] or '')" 30
N_FAKE=$(fake_count)
N_APP=$(app_count)
select_box n3
keys b
wait_d boxtool3 "d['tool'] == 'Box' and any('DiagramTitleEdit' in c for c in d['keyboard']['contexts'])" 30
act type_text "Audit trail"
leave_title
settle_writes
quiet
check_d stayedoff "not v['ghosts']['showing']"
[ "$(fake_count)" = "$N_FAKE" ] || fail "suggestions were off but the fake Claude process was sent $(( $(fake_count) - N_FAKE )) more request(s)"
[ "$(app_count)" = "$N_APP" ] || fail "suggestions were off but the app's request log grew from $N_APP to $(app_count)"
keys ctrl+c d s
wait_d on2 "'on' in (v['notice'] or '') and 'off' not in (v['notice'] or '')" 30
select_box n3
wait_d backon "v['ghosts']['showing']" 60
[ "$(fake_count)" -gt "$N_FAKE" ] || fail "suggestions are on again but no request was made"
say "smoke: off: $N_FAKE requests before and after two edits and a selection; on: the next idle made $(( $(fake_count) - N_FAKE )) and showed a ghost"
keys Escape
wait_d clear6 "not v['ghosts']['showing']" 30

# ---------------------------------------------------------------------------------------------
step "Autocomplete 7: a review diagram (no language server): a ghost arrow, and Tab accepts it"
REVIEW=orders-review
new_sketch "$REVIEW"
keys ctrl+c d s
wait_d off3 "'off' in (v['notice'] or '')" 30
act keys b
wait_d rb1 "d['tool'] == 'Box' and len(d['selection']['nodes']) == 1" 30
act type_text "Gateway"
act keys Tab
act type_text "Auth"
act keys Tab
act type_text "Store"
leave_title
settle_writes
canvas_is "$REVIEW" "sorted((e['fromNode'], e['toNode']) for e in edges)" "[('n1', 'n2'), ('n2', 'n3')]" || fail "the review sketch has the wrong arrows: $(cat "$CANVAS_DIR/$REVIEW.canvas")"
select_box n1
act keys ctrl+x ctrl+f
act type_text "Gateway.kt"
act keys Return
wait_for_title 'Gateway\.kt'
wait_for_settled
act keys alt+g g
act type_text 5
act keys Return
act keys shift+Down shift+Down shift+Down
keys ctrl+c d b
wait_canvas "$REVIEW" "(nodes['n1'].get('bongos', {}).get('code') or {}).get('path')" "$GATEWAY" 30
reopen_sketch "$REVIEW"
keys ctrl+c d r
wait_canvas "$REVIEW" "c['bongos']['kind']" review 30
wait_d review "v['mode'] == 'review'" 30
N_REVIEW=$(fake_count)
keys ctrl+c d s
wait_d on3 "'on' in (v['notice'] or '') and 'off' not in (v['notice'] or '')" 30
keys Tab
wait_d reviewghost "v['ghosts']['showing'] and v['ghosts']['proposals'][0]['op']['op'] == 'add_edge'" 60
shot suggest-review-status
[ "$(fake_count)" -gt "$N_REVIEW" ] || fail "the review diagram made no request"
tail -n 1 "$FAKE_LOG" | grep -qF 'No code candidates are available' || fail "the review request does not say that no candidates are available (the model-only origin): $(tail -n 1 "$FAKE_LOG")"
EDGES_BEFORE=$(canvas_val "$REVIEW" "len(edges)")
keys Tab
wait_canvas "$REVIEW" "len(edges)" $((EDGES_BEFORE + 1)) 30
canvas_is "$REVIEW" "('n1', 'n3') in [(e['fromNode'], e['toNode']) for e in edges]" True || fail "Tab did not add the arrow n1 to n3: $(cat "$CANVAS_DIR/$REVIEW.canvas")"
say "smoke: the review diagram showed the ghost arrow n1 to n3 and Tab wrote it (no language server here: the status is the model-only one, not refs; see suggest-review-status.png)"

# ---------------------------------------------------------------------------------------------
step "Autocomplete 8: a human-only sketch and its note never reach a request"
SECRET=ZEBRA-SECRET-NOTE
HIDDEN=hidden-sketch
N_BEFORE_HIDDEN=$(fake_count)
new_sketch "$HIDDEN"
keys ctrl+c d h
poll 20 "$HIDDEN human-only in a manifest" sh -c 'grep -rqs "human-only" "$1" --include=artifacts.toml' _ "$TASK_DIR"
act keys b
wait_d hb1 "d['tool'] == 'Box' and len(d['selection']['nodes']) == 1" 30
act type_text "Vault box"
leave_title
settle_writes
act keys n
wait_d hnote "d['tool'] == 'Note'" 30
ddump hspot
read -r PX PY < <(box_xy n1)
click_xy "$PX" "$PY"
poll 30 "the note file of n1" test -f "$TASK_DIR/notes/$HIDDEN/n1.md"
act type_text "$SECRET"
act keys ctrl+x ctrl+s
assert_file "$TASK_DIR/notes/$HIDDEN/n1.md" "$SECRET"
quiet
[ "$(fake_count)" = "$N_BEFORE_HIDDEN" ] || fail "the human-only sketch made $(( $(fake_count) - N_BEFORE_HIDDEN )) request(s)"
for log in "$FAKE_LOG" "$APP_REQUEST_LOG"; do
  [ -f "$log" ] || fail "no request log $log"
  grep -qF "$SECRET" "$log" && fail "the human-only note text reached $log"
  grep -qF 'Vault box' "$log" && fail "the human-only box title reached $log"
done
say "smoke: the human-only sketch made no request; neither request log has its note text or title ($(fake_count) requests in all)"
quit_any
