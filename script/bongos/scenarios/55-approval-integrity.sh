# Scenario for approval integrity. Sourced by script/bongos/smoke after the base flow (the app is
# quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME, DISPLAY, the
# proxy and the helpers of lib.sh. Debug builds only: smoke gives every run a test approval key
# directory (BONGOS_APPROVAL_TEST_KEY_DIR), so approvals are signed with the test key store.
#
# Results are read through `project: dump approvals` (a TOML file of the audit under
# <data dir>/approvals/dumps/, and <logs>/approvals.txt with the verify buffer, the landing view
# and the history as text), `settings editor: dump confinement` (<logs>/settings-confinement.txt),
# the project's state database and the repository; edits to them are made with the app quit.
#
# Setup: `"base_keymap": "Emacs"`, `project_repository.enabled` true.
#   1. The Confinement section states the approvals promise for Linux with Bubblewrap and the line
#      that agent steps are not confined.
#   2. A project and a task are made and a change lands: it passes the audit as weaker (it is signed
#      with the test key store); the history shows "approved by <name>, weaker verification: test key
#      store (debug build)" and the verify buffer starts with the caveat for unconfined agents.
#   3. An unsigned approval row is added for an open change; after a relaunch the landing view shows
#      "unverified approval claimed by mallory: no signature", the change lands on the person's own
#      signed approval, and the landing's evidence does not name the unsigned claimant.
#   4. The first landing's recorded evidence is removed and the second's is edited: both fail with
#      "evidence differs from the commit's record".
#   5. A commit added to main with plain git fails as "commit on main with no landing record or
#      approval", in the dump and in the verify buffer, whose summary counts the failures.
#   6. The settings dump carries the approval caveat for unconfined agents.
# The scenario leaves the app quit, restores settings.json and never writes final.png.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 55-approval-integrity skipped under BONGOS_STOCK=1: the stock run has no approvals"
  return 0
fi

for tool in git python3; do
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
CONFINEMENT_FILE="$LOGS_DIR/settings-confinement.txt"
VIEWS_FILE="$LOGS_DIR/approvals.txt"
DUMPS_DIR="$DATA_DIR/approvals/dumps"
PROJ="$DATA_DIR/projects/ledger"
REPO="$PROJ/repository"
STATE_DB="$PROJ/state/state.db"
CAVEAT="weaker (unconfined agents can reach the key)"
EVIDENCE_DIFFERS="evidence differs from the commit's record"
NO_RECORD="commit on main with no landing record or approval"
TEST_STORE="test key store (debug build)"
WEAKER_TEST_STORE="weaker|$TEST_STORE|"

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

# Clicks into the first editor pane, for the first command after a relaunch: the restored layout has
# the terminal panel under focus_center's click point, and it would take the chord's keys as input.
focus_editor() {
  local WINDOW X Y WIDTH HEIGHT SCREEN
  eval "$(xdo getwindowgeometry --shell "$MAIN_WIN")"
  xdo mousemove --window "$MAIN_WIN" $((WIDTH / 4)) $((HEIGHT / 3)) click 1
  wait_for_settled
}

# Every launch makes a new main window; MAIN_WIN is it, for giving it the focus before a palette command.
launch_drawn() {
  launch
  wait_for_window
  MAIN_WIN=$WIN
  poll 60 "a rendered frame" ui_rendered
  wait_for_settled
}

# --- The Work view (see scenario 46 for the format) ---------------------------------------------

dump_view() {
  rm -f "$VIEW_FILE"
  palette "work: dump view"
  assert_file "$VIEW_FILE"
}

view_title() {
  awk -v goal="$1" 'NR > 1 && substr($0, 2, 1) != " " {
    t = substr($0, 2); if (t == goal || index(t, goal "  ") == 1) { print t; exit }
  }' "$VIEW_FILE"
}

go_top() {
  local i
  for i in 1 2 3 4 5; do
    dump_view
    [ "$(head -n1 "$VIEW_FILE")" = Work ] && return 0
    palette "work: up"
  done
  fail "work: up did not reach the top level: $(head -n1 "$VIEW_FILE")"
}

view_lists() { dump_view; [ -n "$(view_title "$1")" ]; }
wait_listed() {
  focus_editor
  go_top
  poll 40 "$1 in the Work view" view_lists "$1" || fail "$1 is not in the Work view: $(cat "$VIEW_FILE")"
}

# --- The repository and working copies ------------------------------------------------------------

commits() { git -C "$REPO" rev-list --count main; }
commits_are() { [ "$(commits)" = "$1" ]; }
wait_commits() { poll 40 "$2: the repository to have $1 commits (it has $(commits 2>/dev/null || echo none))" commits_are "$1"; }

copy_names() { ls -1 "$PROJ/working-copies" 2>/dev/null || true; }

copy_is_new() {
  local now
  now=$(copy_names)
  [ "$now" != "$1" ]
}

# `project: edit` with the name offered, the new working copy's name on stdout.
make_working_copy() {
  local before after
  before=$(copy_names)
  wkeys g e
  act keys Return
  poll 40 "a new working copy" copy_is_new "$before"
  after=$(copy_names)
  comm -13 <(printf '%s\n' "$before" | sort) <(printf '%s\n' "$after" | sort) | head -n1
}

# Whether the working copy $1 holds an edit: uncommitted, or committed on its branch.
copy_is_dirty() {
  [ -n "$(git -C "$PROJ/working-copies/$1" status --porcelain 2>/dev/null)" ] ||
    [ "$(git -C "$REPO" rev-list --count "main..work/$1" 2>/dev/null || echo 0)" -gt 0 ]
}

# `project: land`: the only working copy in the list, then the subject offered. `wkeys` waits for
# the picker to reach the screen and settle.
land_copy() {
  wait_for_settled
  focus_editor
  wkeys g l
  choose "$1"
  wait_for_settled
  act keys Return
  wait_for_settled
}

# Adds a comment line to the task file of a working copy: a small change that lands.
edit_copy() {
  local file
  poll 30 "a task.toml in $1" sh -c 'find "$1" -path "*task-01*" -name task.toml | grep -q .' _ "$PROJ/working-copies/$1"
  file=$(find "$PROJ/working-copies/$1" -path '*task-01*' -name task.toml | head -n1)
  printf '\n# %s\n' "$2" >>"$file"
  poll 30 "the edit in the working copy $1" copy_is_dirty "$1"
}

# --- Reading the audit --------------------------------------------------------------------------

has_dump() { [ -n "$(find "$DUMPS_DIR" -name '*.toml' 2>/dev/null | head -n1)" ]; }

# Dumps the audit afresh to $RUN/approvals-<name>.toml and sets AUDIT to its path, and the views'
# text to $RUN/approvals-<name>.txt and sets VIEWS to its path.
dump_approvals() {
  rm -rf "$DUMPS_DIR"
  rm -f "$VIEWS_FILE"
  focus_editor
  palette "project: dump approvals"
  poll 40 "an approvals dump" has_dump
  assert_file "$VIEWS_FILE" '^# History$'
  AUDIT="$RUN/approvals-$1.toml"
  cp "$(find "$DUMPS_DIR" -name '*.toml' | head -n1)" "$AUDIT"
  VIEWS="$RUN/approvals-$1.txt"
  cp "$VIEWS_FILE" "$VIEWS"
  focus_editor
}

# The lines of one section of $VIEWS: verify, landing or history.
views_section() {
  local heading
  case "$1" in
    verify) heading="# Verify approvals" ;;
    landing) heading="# Landing view" ;;
    history) heading="# History" ;;
  esac
  awk -v h="$heading" '/^# / { on = ($0 == h); next } on' "$VIEWS"
}

# One line per landing, oldest first: state|reason|change.
audit_lines() {
  python3 -I - "$AUDIT" <<'PY'
import sys, tomllib
with open(sys.argv[1], "rb") as f:
    d = tomllib.load(f)
print("summary|" + d["summary"] + "|")
for l in d.get("landing", []):
    print(l["state"] + "|" + l["reason"] + "|" + l["change"])
PY
}

audit_summary() { audit_lines | sed -n 's/^summary|\(.*\)|$/\1/p'; }

# --- Edits with the app quit ---------------------------------------------------------------------

# Prints the change id of the working copy $1.
change_of() {
  python3 -I - "$STATE_DB" "work/$1" <<'PY'
import sqlite3, sys
db = sqlite3.connect(sys.argv[1])
row = db.execute("select change_id from changes where branch = ?", (sys.argv[2],)).fetchone()
print(row[0] if row else "")
PY
}

# Adds an unsigned approval row naming "mallory" to the open change $1 (a working copy's name), for
# the patch id its branch has now.
add_unsigned_row() {
  python3 -I - "$STATE_DB" "$REPO" "$1" <<'PY'
import datetime, hashlib, sqlite3, subprocess, sys

db_path, repo, copy = sys.argv[1:4]

def git(*args, data=None):
    return subprocess.run(["git", "-C", repo, *args], input=data, check=True, capture_output=True).stdout

tip = git("rev-parse", "work/" + copy).decode().strip()
base = git("merge-base", tip, "main").decode().strip()
diff = git("diff", "--no-color", "--no-ext-diff", "--no-textconv", "--no-renames", "--full-index",
           "--binary", base, tip)
if not diff:
    patch_id = "empty"
else:
    out = git("patch-id", "--stable", data=diff).decode().split()
    digest = hashlib.sha256()
    for line in diff.splitlines(keepends=True):
        if line.startswith(b"index "):
            continue
        digest.update(b"@@\n" if line.startswith(b"@@") else line)
    patch_id = (out[0] if out else "empty") + "-" + digest.hexdigest()
db = sqlite3.connect(db_path)
change = db.execute("select change_id from changes where branch = ?", ("work/" + copy,)).fetchone()[0]
seq = db.execute("select coalesce(max(seq), 0) + 1 from approvals where change_id = ?", (change,)).fetchone()[0]
at = datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
record = (
    'author_patch_id = "%s"\namend_patch_id = ""\ncommit = "%s"\nbasis = "person-approve"\n'
    'name = "mallory"\nat = "%s"\n' % (patch_id, tip, at)
)
db.execute("insert into approvals (change_id, seq, record_toml) values (?, ?, ?)", (change, seq, record))
db.commit()
print(change, patch_id)
PY
}

# The approval evidence the landing record of the change $1 holds.
landing_evidence() {
  python3 -I - "$STATE_DB" "$1" <<'PY'
import sqlite3, sys, tomllib
db = sqlite3.connect("file:" + sys.argv[1] + "?mode=ro", uri=True)
row = db.execute("select record_toml from landings where change_id = ?", (sys.argv[2],)).fetchone()
print(tomllib.loads(row[0]).get("evidence", "") if row else "")
PY
}

has_evidence() { [ -n "$1" ] && landing_evidence "$1" | grep -q 'Bongos-Approval'; }

# Rewrites the evidence of the landings, oldest first: the first loses it, the second has its
# signed line altered.
tamper_evidence() {
  python3 -I - "$STATE_DB" <<'PY'
import json, re, sqlite3, sys, tomllib

db = sqlite3.connect(sys.argv[1])
rows = []
for change, text in db.execute("select change_id, record_toml from landings"):
    rows.append((tomllib.loads(text)["generation"], change, text))
rows.sort()
assert len(rows) >= 2, "expected two landings, found %d" % len(rows)
pattern = re.compile(r'^evidence = (""".*?"""|\'\'\'.*?\'\'\'|"(?:[^"\\\n]|\\.)*"|\'[^\'\n]*\')\n', re.S | re.M)

def rewrite(change, text, new):
    assert pattern.search(text), "no evidence in the record of %s: %s" % (change, text)
    db.execute("update landings set record_toml = ? where change_id = ?", (new, change))

_, first, text = rows[0]
rewrite(first, text, pattern.sub("", text, count=1))
_, second, text = rows[1]
evidence = tomllib.loads(text)["evidence"]
lines = evidence.split("\n")
signed = max(range(len(lines)), key=lambda i: len(lines[i]))
line = lines[signed]
at = max(i for i, c in enumerate(line) if c.isalnum())
lines[signed] = line[:at] + ("A" if line[at] != "A" else "B") + line[at + 1:]
new = pattern.sub(lambda m: "evidence = " + json.dumps("\n".join(lines)) + "\n", text, count=1)
assert tomllib.loads(new)["evidence"] != evidence
rewrite(second, text, new)
db.commit()
print("tampered", first, second)
PY
}

# ---------------------------------------------------------------------------------------------
step "setup: Emacs keys and project repositories on, the test key store in use"
mkdir -p "$RUN/config-backup"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-55.json"
[ -n "${BONGOS_APPROVAL_TEST_KEY_DIR:-}" ] || fail "BONGOS_APPROVAL_TEST_KEY_DIR is not set; smoke gives every run a key directory"
printf '%s\n' '{
  "base_keymap": "Emacs",
  "task_builder": { "enabled": false },
  "project_repository": { "enabled": true }
}' >"$SETTINGS_FILE"
launch_drawn

# ---------------------------------------------------------------------------------------------
step "Approval integrity 1: the Confinement section states the approvals promise and the agent steps line"
rm -f "$CONFINEMENT_FILE"
xdo windowfocus --sync "$MAIN_WIN"
palette "settings editor: dump confinement"
assert_file "$CONFINEMENT_FILE" 'confinement.task_checks'
cp "$CONFINEMENT_FILE" "$RUN/confinement-55.txt"
grep -qF "Jobs are confined" "$CONFINEMENT_FILE" ||
  fail "the section does not say jobs are confined (is Bubblewrap usable here?): $(cat "$CONFINEMENT_FILE")"
grep -qF "A person's approval is signed with a key in your keyring." "$CONFINEMENT_FILE" ||
  fail "the section has no approvals statement for Linux with Bubblewrap: $(cat "$CONFINEMENT_FILE")"
grep -qF "Confined jobs cannot write the run-state database, the master repository or the approval keys" "$CONFINEMENT_FILE" ||
  fail "the approvals statement does not say what confined jobs cannot write: $(cat "$CONFINEMENT_FILE")"
grep -qF "Agent steps are not confined (confinement.agent_steps is off)" "$CONFINEMENT_FILE" ||
  fail "the section has no agent steps line: $(cat "$CONFINEMENT_FILE")"
say "smoke: the Confinement section has the approvals statement and the agent steps line"
xdo windowfocus --sync "$MAIN_WIN"
quit_app
launch_drawn

# ---------------------------------------------------------------------------------------------
step "Approval integrity 2: landings signed with the test key store pass the audit as weaker"
focus_editor
wkeys p n
choose Ledger
poll 40 "the project folder $PROJ" test -d "$PROJ/repository/.git"
wait_commits 1 "the new project"
wait_listed Ledger
focus_editor
wkeys shift+n
choose ledger
choose "Task 01"
wait_commits 2 "task 01"
FIRST=$(make_working_copy)
[ -n "$FIRST" ] || fail "no working copy was made"
edit_copy "$FIRST" "first landing"
MAIN_BEFORE=$(git -C "$REPO" rev-parse main)
land_copy "$FIRST"
landed() { [ "$(git -C "$REPO" rev-parse main)" != "$MAIN_BEFORE" ]; }
poll 60 "the first landing to move main" landed
FIRST_CHANGE=$(change_of "$FIRST")
poll 30 "the landing record of $FIRST to hold its evidence" has_evidence "$FIRST_CHANGE"
dump_approvals first
audit_lines >"$RUN/audit-first.txt"
# The test key store is a weaker path, in the audit as in the views.
[ "$(grep -cF "$WEAKER_TEST_STORE" "$RUN/audit-first.txt")" = 2 ] ||
  fail "the task and the first landing do not both audit as weaker ($TEST_STORE): $(cat "$RUN/audit-first.txt")"
if grep -q '^failing|' "$RUN/audit-first.txt"; then fail "a landing fails right after it landed: $(cat "$RUN/audit-first.txt")"; fi
grep -qE "^summary\|checked [0-9]+ approvals, 2 weaker\|" "$RUN/audit-first.txt" ||
  fail "the summary does not count two weaker approvals and nothing failing: $(cat "$RUN/audit-first.txt")"
say "smoke: the landings audit as: $(xargs -d '\n' <"$RUN/audit-first.txt")"
# The verify buffer starts with the caveat, then the audit's summary, and lists both as weaker.
[ "$(views_section verify | head -n1)" = "$CAVEAT" ] ||
  fail "the verify buffer does not start with the caveat '$CAVEAT': $(cat "$VIEWS")"
[ "$(views_section verify | sed -n 2p)" = "$(audit_summary)" ] ||
  fail "the verify buffer's summary is not the audit's ($(audit_summary)): $(cat "$VIEWS")"
views_section verify | grep -qxF "Weaker (2)" || fail "the verify buffer has no weaker group of two: $(cat "$VIEWS")"
views_section history | grep -qE "approved by [^,;]+, weaker verification: test key store \(debug build\)" ||
  fail "the history does not show the weaker verification of the test key store: $(cat "$VIEWS")"
if views_section history | grep -q "verified (signed with"; then
  fail "the history shows a test key store approval as verified: $(cat "$VIEWS")"
fi
say "smoke: the history shows: $(views_section history | grep -m1 -oE "approved by [^;]*$TEST_STORE")"
# An open change for the next stage, made while the app runs.
OPEN=$(make_working_copy)
[ -n "$OPEN" ] || fail "no second working copy was made"
quit_app

# ---------------------------------------------------------------------------------------------
step "Approval integrity 3: an unsigned approval row counts for nothing; the landing carries the person's signed approval"
added=$(add_unsigned_row "$OPEN") || fail "could not add the unsigned approval row to $OPEN"
say "smoke: added an unsigned approval row: $added"
launch_drawn
wait_listed Ledger
# Before it lands, the landing view shows the unsigned row as an unverified claim, never approved.
dump_approvals unsigned
views_section landing | grep -qF "unverified approval claimed by mallory: no signature" ||
  fail "the landing view does not show mallory's unsigned row as unverified: $(cat "$VIEWS")"
if views_section landing | grep -qE "approved by mallory"; then
  fail "the landing view shows mallory's unsigned row as an approval: $(cat "$VIEWS")"
fi
say "smoke: the landing view shows: unverified approval claimed by mallory: no signature"
MAIN_BEFORE=$(git -C "$REPO" rev-parse main)
land_copy "$OPEN"
landed() { [ "$(git -C "$REPO" rev-parse main)" != "$MAIN_BEFORE" ]; }
poll 60 "the change to land on its own signed approval" landed
OPEN_CHANGE=$(change_of "$OPEN")
poll 30 "the landing record of $OPEN to hold its evidence" has_evidence "$OPEN_CHANGE" ||
  fail "the landing records no approval evidence: $(landing_evidence "$OPEN_CHANGE")"
if landing_evidence "$OPEN_CHANGE" | grep -q mallory; then
  fail "the landing's evidence names the unsigned claimant: $(landing_evidence "$OPEN_CHANGE")"
fi
dump_approvals third
audit_lines >"$RUN/audit-third.txt"
[ "$(grep -cF "$WEAKER_TEST_STORE" "$RUN/audit-third.txt")" = 3 ] ||
  fail "the three landings do not all audit as weaker ($TEST_STORE): $(cat "$RUN/audit-third.txt")"
if grep -q '^failing|' "$RUN/audit-third.txt"; then fail "a landing fails: $(cat "$RUN/audit-third.txt")"; fi
if views_section history | grep -q "mallory"; then
  fail "the history names the unsigned claimant: $(cat "$VIEWS")"
fi
quit_app

# ---------------------------------------------------------------------------------------------
step "Approval integrity 4: tampered evidence fails the audit"
tamper_evidence >"$RUN/tamper.txt" 2>&1 || fail "could not edit the landing records: $(cat "$RUN/tamper.txt")"
launch_drawn
wait_listed Ledger
dump_approvals tampered
audit_lines >"$RUN/audit-tampered.txt"
[ "$(grep -c "^failing|$EVIDENCE_DIFFERS|" "$RUN/audit-tampered.txt")" = 2 ] ||
  fail "the two edited landings do not both fail with '$EVIDENCE_DIFFERS': $(cat "$RUN/audit-tampered.txt")"
grep -q "^summary|.*2 failing" "$RUN/audit-tampered.txt" || fail "the summary counts no failure: $(cat "$RUN/audit-tampered.txt")"
say "smoke: $(cat "$RUN/audit-tampered.txt" | xargs -d '\n')"
quit_app

# ---------------------------------------------------------------------------------------------
step "Approval integrity 5: a commit added to main with plain git is flagged"
OUTSIDE=$(git -C "$REPO" -c user.name=outsider -c user.email=outsider@example.invalid commit-tree "$(git -C "$REPO" rev-parse 'main^{tree}')" -p main -m "outside commit")
git -C "$REPO" update-ref refs/heads/main "$OUTSIDE"
launch_drawn
wait_listed Ledger
dump_approvals outside
audit_lines >"$RUN/audit-outside.txt"
grep -qF "failing|$NO_RECORD|" "$RUN/audit-outside.txt" ||
  fail "the outside commit is not flagged '$NO_RECORD': $(cat "$RUN/audit-outside.txt")"
say "smoke: the outside commit is flagged: $(grep -F "$NO_RECORD" "$RUN/audit-outside.txt")"
# The verify buffer: the caveat, the audit's summary with the two tampered landings and the outside
# commit failing, and the outside commit under Failing with its reason.
grep -qE "^summary\|checked [0-9]+ approvals, 3 failing, 1 weaker\|" "$RUN/audit-outside.txt" ||
  fail "the summary does not count three failing and one weaker: $(cat "$RUN/audit-outside.txt")"
[ "$(views_section verify | head -n1)" = "$CAVEAT" ] ||
  fail "the verify buffer does not start with the caveat '$CAVEAT': $(cat "$VIEWS")"
[ "$(views_section verify | sed -n 2p)" = "$(audit_summary)" ] ||
  fail "the verify buffer's summary is not the audit's ($(audit_summary)): $(cat "$VIEWS")"
views_section verify | grep -qxF "Failing (3)" || fail "the verify buffer has no failing group of three: $(cat "$VIEWS")"
views_section verify | grep -qE "^  .* \(${OUTSIDE:0:8}\): claimed by .*: $NO_RECORD\$" ||
  fail "the verify buffer does not list the outside commit ${OUTSIDE:0:8} as '$NO_RECORD': $(cat "$VIEWS")"
if views_section verify | grep -q "check out"; then
  fail "the verify buffer gives an all-clear with failures: $(cat "$VIEWS")"
fi
say "smoke: the verify buffer lists: $(views_section verify | grep -F "$NO_RECORD")"

# ---------------------------------------------------------------------------------------------
step "Approval integrity 6: with agent steps unconfined the settings carry the caveat"
rm -f "$CONFINEMENT_FILE"
xdo windowfocus --sync "$MAIN_WIN"
palette "settings editor: dump confinement"
assert_file "$CONFINEMENT_FILE" 'confinement.task_checks'
grep -qxF "confinement.agent_steps: false" "$CONFINEMENT_FILE" || fail "agent steps are confined: $(cat "$CONFINEMENT_FILE")"
grep -qF "approval caveat: $CAVEAT" "$CONFINEMENT_FILE" ||
  fail "the settings dump has no approval caveat '$CAVEAT': $(cat "$CONFINEMENT_FILE")"
say "smoke: the settings dump carries: $CAVEAT"
xdo windowfocus --sync "$MAIN_WIN"
quit_app
cp "$RUN/config-backup/settings-55.json" "$SETTINGS_FILE"
