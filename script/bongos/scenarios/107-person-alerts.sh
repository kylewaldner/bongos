# Scenario for feature 107-person-alerts. Sourced by script/bongos/smoke after the base flow (the app is
# quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME, DISPLAY, the
# proxy and the helpers of lib.sh. Debug builds only. Modelled on scenarios 65 and 99, whose project
# setup, hand over and verify job it reuses.
#
# Person alerts: with an `[alerts]` table in the project's hosted settings, a dispatcher pass opens a
# GitHub issue (assigned to a person, with evidence and the command that clears it) for each task that
# only a person can answer, through an alert token, and closes it when the need is gone.
#
# Setup: a project with one hosted lane kind `build`, one code repository (`app`, whose GitHub URL
# names a repository called quillcart) and the project repository itself, named quillmoor-ledger in
# the path of its remote. Three tasks (`halt-one`, `halt-two`, `halt-three`) are of a work kind no lane
# rule takes; the scenario writes their records as a hosted job leaves a task kept halted, by hand (the
# record and the evidence record of a stop), because the stops themselves are the business of the
# healing scenario. A fake `gh`, first on PATH, serves every call the passes make and keeps the alert
# repository's issues in a JSON file in the run directory. It never reaches the network. Its answer to
# the token probes depends on the token that makes the call (the alert token, or the wider token of the
# token stage) and on the repository, and on a stage word the scenario writes.
#
# The stages run in this order and the run stops at the first that fails:
#   1. off: with no `[alerts]` table, a halted task opens no issue, the pass makes no call with the
#      alert token and `github status` says `alerts: off`.
#   2. open: `[alerts]` pushed as a person's commit and the token secret in the dispatcher's
#      environment: the next `github dispatch` opens one issue, assigned, with the evidence and the
#      clearing command; three more passes open no second issue and say nothing new.
#   3. two needs: a second halted task opens a second issue; `bongos github release` of the first
#      clears it and the next pass closes its issue alone; releasing the second leaves none open.
#   4. scrub: a third halted task whose evidence record holds the secrets of the job, the private
#      project repository's name and a code repository's name: no text written to the host holds them.
#   5. unreachable: the fake fails every call of the alert token; a ready task is dispatched all the
#      same, nothing of the issues changes and `github status` says the repository is unreachable.
#   6. token: a token that can manage the alert repository's issues and write the project repository's
#      contents is refused (the pass and `github status` say so; nothing is written to the host) and the
#      fake refuses a push made with the alert token that has no such reach.
#   7. status: the lines of `github status` seen above were off, none open, open and unreachable.
# Not shown, because this build cannot drive it: a refusal that heals within the day (the token check
# holds for a day, and the scenario reads no clock), and the follow-up comment after a day.
# The scenario leaves the app quit and restores settings.json.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 107-person-alerts skipped under BONGOS_STOCK=1: the stock run has no hosted lanes"
  return 0
fi

for tool in git python3 pgrep timeout; do
  command -v "$tool" >/dev/null || { echo "bongos: $tool is not installed; the scenario needs it" >&2; exit 1; }
done

fail() {
  echo "bongos: $*" >&2
  if [ -n "${FAKE_DIR:-}" ] && [ -f "$FAKE_DIR/calls.log" ]; then
    echo "bongos: --- calls of the fake gh (tail)" >&2
    tail -n 40 "$FAKE_DIR/calls.log" >&2 || true
  fi
  local log
  for log in $(find "$RUN"/home2-107 "$RUN"/home-107-* -name 'engine-host-*.log' 2>/dev/null); do
    echo "bongos: --- $log (tail)" >&2
    tail -n 40 "$log" >&2 || true
  done
  exit 1
}

HOME_ONE=$HOME
HOME_TWO="$RUN/home2-107"
HOME_REL="$RUN/home-107-release"
mkdir -p "$HOME_TWO" "$HOME_REL"

CONFIG_DIR="$HOME_ONE/$BONGOS_CONFIG_PATH"
SETTINGS_FILE="$CONFIG_DIR/settings.json"
LOGS_DIR="$HOME_ONE/${BONGOS_LOG_PATH%/*}"
DATA_DIR="${LOGS_DIR%/logs}"
SEED="$RUN/seed-107"
# The project repository has an invented name that no issue may carry; its owner is another one.
PROJECT_NAME=quillmoor-ledger
PROJECT_OWNER=ledger-owner
PROJECT_REPO="$PROJECT_OWNER/$PROJECT_NAME"
BARE="$RUN/remote-107/$PROJECT_OWNER/$PROJECT_NAME.git"
CODE_BARE="$RUN/remote-107/quillcart.git"
CODE="$RUN/code-107/quillcart"
# The code repository's key (`app`) is not the name in its URL (quillcart).
CODE_KEY=app
CODE_NAME=quillcart
CODE_SLUG=bongos-smoke/$CODE_NAME
CODE_URL="https://github.com/$CODE_SLUG.git"
# The repository the pass's workflows run in (the fake does not care which).
SLUG=bongos/hosted-demo
ALERT_REPO=ops-owner/watch-desk
ASSIGNEE=night-owl
NOTE="$HOME_ONE/note-107.txt"
GIT_ID=(-c user.name=bongos -c user.email=bongos@example.invalid)
HEADLESS="$(dirname "$BONGOS_BIN")/bongos-headless"
ENGINE_ID=hosted-build-1
LABEL=bongos-smoke
STATE=refs/bongos/state/v1
FAKE_DIR="$RUN/fake-gh-107"
FAKE_RUNNER_DIR="$RUN/fake-runner-107"
# The secrets of the passes. The alert token and the wider one are the values the fake tells apart.
CODE_TOKEN_VALUE="code-token-$(cat /proc/sys/kernel/random/uuid)"
PROJECT_TOKEN_VALUE="project-token-$(cat /proc/sys/kernel/random/uuid)"
ALERT_TOKEN_VALUE="alert-token-$(cat /proc/sys/kernel/random/uuid)"
WIDE_TOKEN_VALUE="wide-token-$(cat /proc/sys/kernel/random/uuid)"
# The value of the alert token's secret in the dispatcher's environment.
ALERT_TOKEN_NOW=$ALERT_TOKEN_VALUE
PASS_N=0
STATUS_N=0

# --- Input -----------------------------------------------------------------------------------

wkeys() { act keys ctrl+c w "$@"; }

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

click_confirm() {
  local WINDOW X Y WIDTH HEIGHT SCREEN
  eval "$(xdo getwindowgeometry --shell "$WIN")"
  xdo mousemove --window "$WIN" $((WIDTH / 2)) 106 click 1
  wait_for_settled
}

launch_drawn() {
  launch "$@"
  wait_for_window
  poll 60 "a rendered frame" ui_rendered
  wait_for_settled
}

# --- The remote ------------------------------------------------------------------------------

new_id() { cat /proc/sys/kernel/random/uuid; }
iso_now() { date -u +%Y-%m-%dT%H:%M:%SZ; }
main_names() { git -C "$BARE" show main:definitions/project.toml 2>/dev/null | grep -qE "$1"; }
has_state() { [ -n "$(git -C "$BARE" for-each-ref --format='%(refname)' "$STATE/" 2>/dev/null)" ]; }

# plant <ref> <message> <body>: a record of shared state written by hand, as a job or a pass writes it
# (a FORMAT blob and a record.toml holding the handoff number and the body).
plant() {
  local ref=$1 message=$2 body=$3 text blob tree commit
  text=$(python3 -I -c 'import json, sys; print("schema = 1\nhandoff = %s\nbody = %s" % (sys.argv[1], json.dumps(sys.argv[2])))' "$HANDOFF" "$body")
  blob=$(printf '%s\n' "$text" | git -C "$BARE" hash-object -w --stdin)
  tree=$(printf '100644 blob %s\tFORMAT\n100644 blob %s\trecord.toml\n' "$FORMAT_BLOB" "$blob" | git -C "$BARE" mktree)
  commit=$(git -C "$BARE" "${GIT_ID[@]}" commit-tree "$tree" -m "$message")
  git -C "$BARE" update-ref "$ref" "$commit"
}

# halt <task id> <run id>: the record of a task a hosted job gave back kept halted, with no fix holding it.
halt() {
  plant "$STATE/task/$1" "task/$1" "state = \"halted\"

[note]
attempts = 2
class = \"runner-lost\"
tree = \"0000000000000000000000000000000000000000\"
cancels = 0
"
}

# task_halted <task id>: the task's record still says kept halted.
task_halted() {
  local text
  text=$(git -C "$BARE" show "$STATE/task/$1:record.toml" 2>/dev/null) || return 1
  python3 -I -c '
import sys, tomllib
body = tomllib.loads(sys.stdin.read()).get("body", "")
sys.exit(0 if tomllib.loads(body).get("state") == "halted" else 1)
' <<<"$text"
}

# --- The fake gh -----------------------------------------------------------------------------

# The issues of the alert repository as one line each: number, state, assignees and title.
issue_lines() {
  python3 -I - "$FAKE_DIR/issues.json" <<'PY'
import json, os, sys
issues = json.load(open(sys.argv[1])) if os.path.exists(sys.argv[1]) else []
for issue in issues:
    print("%d %s %s|%s" % (issue["number"], issue["state"], ",".join(issue["assignees"]) or "-", issue["title"]))
PY
}

# issue_part <number> <body|comments|labels>: one part of an issue as text.
issue_part() {
  python3 -I - "$FAKE_DIR/issues.json" "$1" "$2" <<'PY'
import json, sys
issue = [i for i in json.load(open(sys.argv[1])) if i["number"] == int(sys.argv[2])][0]
part = issue[sys.argv[3]]
print("\n".join(part) if isinstance(part, list) else part)
PY
}

# calls <pattern>: how many calls of the fake gh match the extended pattern.
calls() { grep -cE -- "$1" "$FAKE_DIR/calls.log" || true; }
call_count() { wc -l <"$FAKE_DIR/calls.log"; }
issues_fingerprint() { cat "$FAKE_DIR/issues.json" 2>/dev/null | md5sum; }

write_fake_gh() {
  mkdir -p "$FAKE_DIR"
  : >"$FAKE_DIR/calls.log"
  : >"$FAKE_DIR/texts.log"
  printf '%s' "$ALERT_TOKEN_VALUE" >"$FAKE_DIR/token-alert"
  printf '%s' "$WIDE_TOKEN_VALUE" >"$FAKE_DIR/token-wide"
  printf 'ok' >"$FAKE_DIR/mode"
  cat >"$FAKE_DIR/gh" <<'PY'
#!/usr/bin/env python3
# A fake gh: the alert repository's issues live in issues.json beside it. The token that makes a call
# says what it may do: the alert token manages the issues of the alert repository and nothing else; the
# wide token also writes the contents of the project repository. The word in `mode` is `ok` or
# `unreachable` (every call with either token fails as a network failure).
import base64, fcntl, hashlib, json, os, sys, time, urllib.parse

DIR = "@FAKE_DIR@"
ALERT_REPO = "@ALERT_REPO@"
PROJECT_REPO = "@PROJECT_REPO@"
args = sys.argv[1:]


def read(name):
    try:
        with open(os.path.join(DIR, name)) as handle:
            return handle.read().strip()
    except FileNotFoundError:
        return ""


def fail(text, code=1):
    sys.stderr.write(text + "\n")
    sys.exit(code)


def flag(name, default=""):
    return args[args.index(name) + 1] if name in args else default


token = os.environ.get("GH_TOKEN", "")
role = "none"
if token and token == read("token-alert"):
    role = "alert"
elif token and token == read("token-wide"):
    role = "wide"
elif token:
    role = "other"
lock = open(os.path.join(DIR, "lock"), "a")
fcntl.flock(lock, fcntl.LOCK_EX)
with open(os.path.join(DIR, "calls.log"), "a") as log:
    log.write(role + " " + " ".join(args) + "\n")
alert_role = role in ("alert", "wide")
if alert_role and read("mode") == "unreachable":
    fail("error connecting to api.github.com")


def texts(label, text):
    with open(os.path.join(DIR, "texts.log"), "a") as out:
        out.write("=== " + label + "\n" + text + "\n")


def load():
    path = os.path.join(DIR, "issues.json")
    return json.load(open(path)) if os.path.exists(path) else []


def save(issues):
    with open(os.path.join(DIR, "issues.json"), "w") as out:
        json.dump(issues, out)


def shown(issue):
    return {
        "number": issue["number"], "url": issue["url"], "title": issue["title"], "body": issue["body"],
        "state": issue["state"], "createdAt": issue["createdAt"],
        "labels": [{"name": name} for name in issue["labels"]],
        "assignees": [{"login": login} for login in issue["assignees"]],
    }


def find(issues, number):
    for issue in issues:
        if issue["number"] == int(number):
            return issue
    fail("gh: Could not resolve to an issue (HTTP 404)")


if args[:1] == ["issue"] or args[:1] == ["label"]:
    if not alert_role or flag("--repo") != ALERT_REPO:
        fail("gh: Resource not accessible by personal access token (HTTP 403)")
    if args[:1] == ["label"]:
        sys.exit(0)
    verb = args[1]
    issues = load()
    if verb == "list":
        label = flag("--label")
        print(json.dumps([shown(i) for i in issues if i["state"] == "OPEN" and (not label or label in i["labels"])]))
    elif verb == "create":
        body = sys.stdin.read()
        number = len(issues) + 1
        issue = {
            "number": number, "url": "https://github.com/%s/issues/%d" % (ALERT_REPO, number),
            "title": flag("--title"), "body": body, "state": "OPEN", "comments": [],
            "createdAt": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
            "labels": [a.split("=", 1)[1] for a in args if a.startswith("--label=")],
            "assignees": [args[i + 1] for i, a in enumerate(args) if a == "--assignee"],
        }
        issues.append(issue)
        save(issues)
        texts("create #%d title: %s" % (number, issue["title"]), body)
        print(issue["url"])
    elif verb == "view":
        print(json.dumps(shown(find(issues, args[2]))))
    elif verb == "edit":
        body = sys.stdin.read()
        find(issues, args[2])["body"] = body
        save(issues)
        texts("edit #%s" % args[2], body)
    elif verb == "comment":
        body = sys.stdin.read()
        find(issues, args[2])["comments"].append(body)
        save(issues)
        texts("comment #%s" % args[2], body)
    elif verb == "close":
        find(issues, args[2])["state"] = "CLOSED"
        save(issues)
    else:
        fail("fake gh: not scripted: " + " ".join(args))
    sys.exit(0)

if args[:1] == ["api"]:
    target = next((a for a in args[1:] if a.startswith("repos/")), "")
    parts = target.split("?", 1)[0].split("/")
    slug = "/".join(parts[1:3])
    rest = "/".join(parts[3:])
    with_headers = "-i" in args
    if alert_role:
        # A token's reach: the alert token sees only the alert repository (issues, nothing written); the
        # wide token also sees the project repository and may write its contents.
        sees = slug == ALERT_REPO or (role == "wide" and slug == PROJECT_REPO)
        if rest == "":
            if not sees:
                fail("gh: Not Found (HTTP 404)")
            info = json.dumps({"default_branch": "main", "private": True, "visibility": "private"})
            print(("HTTP/2.0 200 OK\r\nContent-Type: application/json\r\n\r\n" if with_headers else "") + info)
        elif rest == "git/refs":
            if role == "wide" and slug == PROJECT_REPO:
                fail("gh: Validation Failed (HTTP 422)")
            fail("gh: Resource not accessible by personal access token (HTTP 403)")
        elif rest in ("actions/secrets/public-key", "hooks"):
            fail("gh: Resource not accessible by personal access token (HTTP 403)")
        elif rest == "issues":
            if slug != ALERT_REPO:
                fail("gh: Not Found (HTTP 404)")
            print("[]")
        else:
            fail("fake gh: not scripted: " + " ".join(args))
        sys.exit(0)
    if "/actions/runs/" in target:
        # A run the scenario wrote down is answered as written; there is none.
        fail("gh: Not Found (HTTP 404)")
    if "/contents/" in target:
        path = urllib.parse.unquote(target.split("/contents/", 1)[1].split("?", 1)[0])
        name = path.rsplit("/", 1)[-1]
        body = "name: 'fake " + name + "'\non:\n  workflow_dispatch:\njobs:\n"
        if name == "bongos-fan.yml":
            body += "  branch:\n    runs-on: x\n    steps:\n      - name: Branch\n        id: bongos-branch\n        run: 'true'\n"
        else:
            body += "  lane:\n    runs-on: x\n    steps:\n      - name: Job\n        id: bongos-job\n        run: 'true'\n"
            body += "      - name: Finish\n        id: bongos-finish\n        if: always()\n        run: 'true'\n"
        text = "# Generated by bongos.\n# bongos-generated: sha256=" + hashlib.sha256(body.encode()).hexdigest() + "\n" + body
        print(json.dumps({"content": base64.b64encode(text.encode()).decode(), "sha": "0"}))
    elif rest == "":
        print(json.dumps({"default_branch": "main", "private": True, "visibility": "private"}))
    else:
        fail("fake gh: not scripted: " + " ".join(args))
elif args[:2] == ["run", "list"]:
    print("[]")
elif args[:2] == ["workflow", "run"]:
    pass
elif args[:2] == ["repo", "view"]:
    print(json.dumps({"defaultBranchRef": {"name": "main"}}))
else:
    fail("fake gh: not scripted: " + " ".join(args))
PY
  sed -i -e "s|@FAKE_DIR@|$FAKE_DIR|" -e "s|@ALERT_REPO@|$ALERT_REPO|" -e "s|@PROJECT_REPO@|$PROJECT_REPO|" "$FAKE_DIR/gh"
  chmod +x "$FAKE_DIR/gh"
  # The runner's agent CLI: a version, every flag the runner needs, no auth subcommand.
  mkdir -p "$FAKE_RUNNER_DIR"
  cat >"$FAKE_RUNNER_DIR/claude" <<'SH'
#!/bin/sh
case "$1" in
  --version) echo "2.1.400 (Claude Code)" ;;
  --help)
    for flag in --print --output-format --verbose --model --permission-mode --allowedTools \
      --max-turns --json-schema --append-system-prompt-file --session-id; do
      echo "  $flag <value>  a flag"
    done ;;
  *) exit 1 ;;
esac
SH
  # The runner's node sandbox starts (the smoke sandbox has none of its own).
  printf '#!/bin/sh\nexit 0\n' >"$FAKE_RUNNER_DIR/bwrap"
  chmod +x "$FAKE_RUNNER_DIR/claude" "$FAKE_RUNNER_DIR/bwrap"
}

# --- The project ---------------------------------------------------------------------------------

build_seed() {
  rm -rf "$SEED"
  mkdir -p "$SEED/definitions/lanes" "$SEED/definitions/github" "$SEED/definitions/profiles/runner" \
    "$SEED/definitions/workflows/fake-job"
  git init -q -b main "$SEED"
  printf '* text=auto\n' >"$SEED/.gitattributes"
  : >"$SEED/definitions/plan.md"
  PROJECT_ID=$(new_id)
  TASK_ONE=$(new_id)
  TASK_TWO=$(new_id)
  TASK_THREE=$(new_id)
  cat >"$SEED/definitions/project.toml" <<TOML
schema = 1
id = "$PROJECT_ID"
title = "Alerts Demo"
repositories = ["$CODE_KEY"]

[rebalance]
on_landing = false

[code_repository.$CODE_KEY]
url = "$CODE_URL"
token = "CODE_TOKEN"
merge_is_ship = true
TOML
  cat >"$SEED/definitions/task.toml" <<TOML
schema = 1
id = "$PROJECT_ID"
goal = "Alerts Demo"
kind = "other"
created = $(iso_now)
TOML
  write_task "$SEED" halt-one "Halt the first note" "$TASK_ONE" code
  write_task "$SEED" halt-two "Halt the second note" "$TASK_TWO" code
  write_task "$SEED" halt-three "Halt the third note" "$TASK_THREE" code
  cat >"$SEED/definitions/lanes/lanes.toml" <<TOML
schema = 1
owner = "top"

[[kind]]
name = "build"
runner = "$LABEL"
areas = false
rules = ["prepare"]
unattended = false

[rules.prepare]
work_kind = "docs"
state = ["ready", "in-progress"]
workflow = "fake job"
TOML
  cat >"$SEED/definitions/github/github.toml" <<'TOML'
schema = 1
trigger_kind = "build"

[switches]
dispatch = true

[tokens]
project = "PROJECT_TOKEN"
actions = "job"

[timing]
idle_exit_seconds = 10
TOML
  cat >"$SEED/definitions/profiles/runner/profile.toml" <<TOML
schema = 1
name = "runner"

[runner]
labels = ["$LABEL"]

[runner.settings.lanes]
reevaluate_interval = 2
on_interruption = "ask"

[runner.settings.lanes.host]
idle_exit_seconds = 600

[runner.settings.workflows.programs]
unsandboxed = "allow"

[runner.settings.project_authority]
enabled = true
fresh_seconds = 5
refresh_interval_seconds = 5
# The remote is a local bare repository: GitHub's six pushes a minute would hold each write behind
# whole minutes of the write budget.
max_writes_per_minute = 600
TOML
  cat >"$SEED/definitions/workflows/fake-job/workflow.toml" <<'TOML'
schema = 1
name = "fake job"
description = "A job that commits a note"
start = "work"

[inputs]
goal = { type = "text", from = "task.goal" }

[nodes.work]
kind = "program"
purpose = "Commit a note"
script = "job.py"
language = "python"
permissions = { commands = ["git"], network = [], mcp = [] }
output = { result = { type = "choice", values = ["ok"] } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
TOML
  cat >"$SEED/definitions/workflows/fake-job/job.py" <<'PY'
import json
import os

with open(os.environ["BONGOS_RESULT"], "w") as out:
    json.dump({"result": "ok"}, out)
PY
  git -C "$SEED" add -A
  git -C "$SEED" "${GIT_ID[@]}" commit -qm "the alerts demo project"
  mkdir -p "$(dirname "$BARE")"
  git init -q --bare -b main "$BARE"
  git -C "$SEED" push -q "$BARE" main
}

# write_task <dir> <folder> <goal> <id> <work kind>: a task of the given work kind.
write_task() {
  mkdir -p "$1/definitions/tasks/$2"
  cat >"$1/definitions/tasks/$2/task.toml" <<TOML
schema = 1
id = "$4"
goal = "$3"
kind = "pr-ship"
created = $(iso_now)
work_kind = "$5"
repositories = ["$CODE_KEY"]

[[todos]]
id = "$(new_id)"
name = "implement"
TOML
}

# The window's settings: the code repository as a checkout of this machine.
write_settings() {
  mkdir -p "$(dirname "$1")"
  cat >"$1" <<JSON
{
  "base_keymap": "Emacs",
  "task_builder": { "enabled": false },
  "project_repository": { "enabled": true },
  "workflows": { "programs": { "unsandboxed": "allow" } },
  "work": {
    "repositories": [
      { "name": "$CODE_KEY", "path": "$CODE", "deployments": true, "merge_is_ship": true, "branch_template": "{slug}" }
    ]
  },
  "project_authority": { "enabled": true, "fresh_seconds": 5, "refresh_interval_seconds": 5 },
  "lanes": { "reevaluate_interval": 2, "on_interruption": "ask", "host": { "idle_exit_seconds": 600 } }
}
JSON
}

# push_edit <message>: commits the working tree of $EDIT as a person's commit to the project's main.
push_edit() {
  git -C "$EDIT" add -A
  git -C "$EDIT" "${GIT_ID[@]}" commit -qm "$1"
  git -C "$EDIT" push -q origin HEAD:refs/heads/main
}

# --- The passes ------------------------------------------------------------------------------------

# hosts_gone <checkout>: no engine host runs for that checkout.
hosts_gone() {
  local real pid
  real=$(cd "$1" && pwd -P)
  for pid in $(pgrep -f -- '--engine-host' || true); do
    if tr '\0' '\n' <"/proc/$pid/cmdline" 2>/dev/null | grep -qxF -- "$real"; then
      return 1
    fi
  done
  return 0
}

# fresh_checkout: a clone of the project's main for the next passes, in $DISPATCH_CHECKOUT.
fresh_checkout() {
  CHECKOUT_N=$((${CHECKOUT_N:-0} + 1))
  DISPATCH_CHECKOUT="$RUN/checkout-107-$CHECKOUT_N"
  git clone -q "$BARE" "$DISPATCH_CHECKOUT"
}

# pass_env <command...>: runs a command as the dispatcher would run it, with the fake gh first on PATH.
pass_env() {
  env -u DISPLAY -u WAYLAND_DISPLAY -u XDG_RUNTIME_DIR HOME="$HOME_TWO" PATH="$FAKE_DIR:$PATH" \
    BONGOS_ENGINE_ID="$DISPATCHER_ENGINE_ID" BONGOS_RUNNER_LABEL="$LABEL" \
    GITHUB_REPOSITORY="$SLUG" DEFAULT_BRANCH=main \
    CODE_TOKEN="$CODE_TOKEN_VALUE" ALERT_TOKEN="$ALERT_TOKEN_NOW" "$@"
}

# status_env <command...>: runs a command as a person's machine would, with no runner label.
status_env() {
  env -u DISPLAY -u WAYLAND_DISPLAY -u XDG_RUNTIME_DIR -u BONGOS_RUNNER_LABEL HOME="$HOME_TWO" PATH="$FAKE_DIR:$PATH" \
    GITHUB_REPOSITORY="$SLUG" DEFAULT_BRANCH=main "$@"
}

# dispatch_pass: one `github dispatch` on $DISPATCH_CHECKOUT; its text is in $PASS_OUT.
dispatch_pass() {
  local out code=0
  PASS_N=$((PASS_N + 1))
  out="$RUN/pass-107-$PASS_N.out"
  pass_env timeout 240 "$HEADLESS" github dispatch --project "$DISPATCH_CHECKOUT" >"$out" 2>&1 </dev/null || code=$?
  PASS_OUT=$(cat "$out")
  [ "$code" = 0 ] || fail "github dispatch exited $code: $PASS_OUT"
  poll 120 "the dispatcher's engine host to exit" hosts_gone "$DISPATCH_CHECKOUT" || fail "the dispatcher's engine host still runs"
}

# alerts_status: the first `alerts:` line of `github status` on $DISPATCH_CHECKOUT. A checkout has no
# state of its own to read, so an engine host is started for it (under no runner label, so it takes no
# task) and stopped again.
alerts_status() {
  local out code=0 start
  STATUS_N=$((STATUS_N + 1))
  out="$RUN/status-107-$STATUS_N.out"
  start="$RUN/status-107-$STATUS_N.start"
  status_env timeout 120 "$HEADLESS" lanes start --project "$DISPATCH_CHECKOUT" >"$start" 2>&1 </dev/null || true
  status_env timeout 120 "$HEADLESS" github status --project "$DISPATCH_CHECKOUT" >"$out" 2>"$out.err" </dev/null || code=$?
  status_env timeout 120 "$HEADLESS" host stop --now --project "$DISPATCH_CHECKOUT" >>"$start" 2>&1 </dev/null || true
  poll 120 "the status command's engine host to exit" hosts_gone "$DISPATCH_CHECKOUT" || fail "the status command's engine host still runs: $(cat "$start")"
  [ "$code" = 0 ] || fail "github status exited $code: $(cat "$out") $(cat "$out.err") (lanes start said: $(cat "$start"))"
  grep -m1 '^alerts: ' "$out" || fail "github status printed no alerts line: $(cat "$out")"
}

# release_task <task id>: a person's `bongos github release` of a task kept halted, from a clone of its own.
release_task() {
  local checkout out code=0
  CHECKOUT_N=$((${CHECKOUT_N:-0} + 1))
  checkout="$RUN/checkout-107-$CHECKOUT_N"
  out="$RUN/release-107-$CHECKOUT_N.out"
  git clone -q "$BARE" "$checkout"
  env -u DISPLAY -u WAYLAND_DISPLAY -u XDG_RUNTIME_DIR HOME="$HOME_REL" PATH="$FAKE_DIR:$PATH" \
    BONGOS_ENGINE_ID="$ENGINE_ID" BONGOS_RUNNER_LABEL="$LABEL" \
    timeout 240 "$HEADLESS" github release "$1" --project "$checkout" >"$out" 2>&1 </dev/null || code=$?
  [ "$code" = 0 ] || fail "github release $1 exited $code: $(cat "$out")"
  grep -qF "task $1 is released" "$out" || fail "github release did not say the task is released: $(cat "$out")"
  poll 120 "the release's engine host to exit" hosts_gone "$checkout" || fail "the release's engine host still runs"
  ! task_halted "$1" || fail "the record of task $1 is still kept halted after its release"
}

# ---------------------------------------------------------------------------------------------
step "setup: a project with one hosted kind and a fake gh, handed over to github by keys"
mkdir -p "$RUN/config-backup"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-107.json"
for home in "$HOME_ONE" "$HOME_TWO" "$HOME_REL"; do
  printf '[user]\n\tname = bongos\n\temail = bongos@example.invalid\n' >"$home/.gitconfig"
  # A runner reaches the declared URL through the bare repository.
  printf '[url "%s"]\n\tinsteadOf = %s\n' "$CODE_BARE" "$CODE_URL" >>"$home/.gitconfig"
done
mkdir -p "$(dirname "$CODE_BARE")"
git init -q --bare -b main "$CODE_BARE"
git init -q -b main "$CODE"
printf '# quillcart\n' >"$CODE/README.md"
git -C "$CODE" add README.md
git -C "$CODE" "${GIT_ID[@]}" commit -qm "first commit"
git -C "$CODE" push -q "$CODE_BARE" main
build_seed
write_fake_gh
# A program node's own sandbox cannot see the run's files inside the smoke sandbox (see scenario 85).
mkdir -p "$RUN/no-bwrap"
printf '#!/bin/sh\necho "bwrap is not available in this scenario" >&2\nexit 1\n' >"$RUN/no-bwrap/bwrap"
chmod +x "$RUN/no-bwrap/bwrap"
export PATH="$RUN/no-bwrap:$PATH"
printf 'a note the editor holds focus in\n' >"$NOTE"
write_settings "$SETTINGS_FILE"
launch_drawn
focus_center
wkeys g a
choose "$BARE"
project_cloned() { compgen -G "$DATA_DIR/projects/*/repository/.git" >/dev/null; }
poll 90 "the project's clone under $DATA_DIR/projects" project_cloned
poll 30 "the project list" test -s "$HOME_ONE/.local/state/bongos/project-repositories.toml"
quit_app
launch_drawn "$NOTE"
focus_center
keys ctrl+c w g shift+h
wait_for_settled
act keys Return
wait_for_settled
click_confirm
act type_text Confirm
keys Return
poll 120 "the remote's main to name the github authority" main_names '^system = "github"$' || fail "the hand over did not reach the remote: $(git -C "$BARE" show main:definitions/project.toml)"
poll 60 "shared state on the remote" has_state || fail "no refs/bongos/state on the remote after the hand over"
quit_app
cp "$RUN/config-backup/settings-107.json" "$SETTINGS_FILE"
say "smoke: the alerts demo project is under github authority on $BARE"
EDIT="$RUN/edit-107"
git clone -q "$BARE" "$EDIT"
HANDOFF=$(git -C "$BARE" show main:definitions/project.toml | sed -n 's/^handoff = \([0-9]*\)$/\1/p')
[ -n "$HANDOFF" ] || fail "no handoff number in the remote's project.toml"
FORMAT_BLOB=$(printf 'bongos-state 1\n' | git -C "$BARE" hash-object -w --stdin)
# The engine id the generated dispatcher workflow sets, read from its golden file, not typed here.
DISPATCHER_ENGINE_ID=$(sed -n 's/^ *BONGOS_ENGINE_ID: *//p' \
  "$BONGOS_ROOT/crates/bongos_hosted_model/src/golden/host_is_project/bongos-dispatch.yml")
[ -n "$DISPATCHER_ENGINE_ID" ] || fail "the golden dispatcher workflow sets no BONGOS_ENGINE_ID"

# The hosted files are verified, so that the passes hold nothing back (a held dispatch is a need too).
fresh_checkout
NONCE="smoke-$(new_id)"
VERIFY_OUT=$(env -u DISPLAY -u WAYLAND_DISPLAY -u XDG_RUNTIME_DIR HOME="$HOME_TWO" PATH="$FAKE_RUNNER_DIR:$FAKE_DIR:$PATH" \
  BONGOS_ENGINE_ID=hosted-verify BONGOS_RUNNER_LABEL="$LABEL" GITHUB_REPOSITORY="$SLUG" DEFAULT_BRANCH=main \
  CODE_TOKEN="$CODE_TOKEN_VALUE" PROJECT_TOKEN="$PROJECT_TOKEN_VALUE" \
  timeout 300 "$HEADLESS" github verify-job --project "$DISPATCH_CHECKOUT" --nonce "$NONCE" </dev/null 2>&1) ||
  fail "github verify-job failed: $VERIFY_OUT"
poll 120 "the verify job's engine host to exit" hosts_gone "$DISPATCH_CHECKOUT" || fail "the verify job's engine host still runs"
say "smoke: github verify-job verified the hosted files for nonce $NONCE"

# ---------------------------------------------------------------------------------------------
step "off: with no [alerts] table a halted task opens no issue and status says alerts: off"
halt "$TASK_ONE"
plant "$STATE/hosted/evidence-8801" "hosted/evidence-8801" "run = \"8801\"
workflow = \"fake job\"
task = \"$TASK_ONE\"
reason = \"could not apply the note\"
class = \"runner-lost\"
events = [
    \"step note: the note could not be applied\",
    \"step note: gave up after two tries\",
]
"
fresh_checkout
dispatch_pass
dispatch_pass
[ "$(calls '^(alert|wide) ')" = 0 ] || fail "a pass made a call with the alert token with alerts off: $(grep -E '^(alert|wide) ' "$FAKE_DIR/calls.log")"
[ -z "$(issue_lines)" ] || fail "an issue exists with alerts off: $(issue_lines)"
! grep -qF "alerts:" <<<"$PASS_OUT" || fail "a pass spoke of alerts with alerts off: $PASS_OUT"
STATUS_OFF=$(alerts_status)
[ "$STATUS_OFF" = "alerts: off" ] || fail "github status does not say alerts: off: $STATUS_OFF"
say "smoke: with no [alerts] table the halted task opened no issue and made no call with the alert token; $STATUS_OFF"

# ---------------------------------------------------------------------------------------------
step "open: [alerts] set by a person opens one assigned issue with evidence and the command, once"
git -C "$EDIT" pull -q --ff-only origin main
cat >>"$EDIT/definitions/github/github.toml" <<TOML

[alerts]
issue_repository = "$ALERT_REPO"
assignees = ["$ASSIGNEE"]
token = "ALERT_TOKEN"
TOML
push_edit "turn person alerts on"
fresh_checkout
dispatch_pass
grep -qF "alerts: 1 needs, 1 open issues" <<<"$PASS_OUT" || fail "the pass did not say it opened an issue: $PASS_OUT"
[ "$(issue_lines)" = "1 OPEN $ASSIGNEE|Needs you: task $TASK_ONE" ] ||
  fail "the alert repository does not hold exactly the one assigned issue of task one: $(issue_lines)"
BODY=$(issue_part 1 body)
for text in "bongos github release $TASK_ONE" "Evidence:" "reason: could not apply the note" "class: runner-lost" \
  "step note: gave up after two tries" "<!-- bongos-alert v1 project="; do
  grep -qF -- "$text" <<<"$BODY" || fail "the issue's body does not hold \"$text\": $BODY"
done
grep -qx "bongos-alert" <<<"$(issue_part 1 labels)" || fail "the issue does not carry the alert label"
for _ in 1 2 3; do
  dispatch_pass
done
[ "$(issue_lines)" = "1 OPEN $ASSIGNEE|Needs you: task $TASK_ONE" ] || fail "three more passes changed the issues: $(issue_lines)"
[ "$(calls '^alert issue create ')" = 1 ] || fail "the passes made more than one issue create call: $(grep -E '^alert issue create ' "$FAKE_DIR/calls.log")"
STATUS_OPEN=$(alerts_status)
case "$STATUS_OPEN" in
  "alerts: 1 open ($ALERT_REPO, synced "*) ;;
  *) fail "github status does not say one issue is open: $STATUS_OPEN" ;;
esac
say "smoke: one issue opened for task one, assigned to $ASSIGNEE, with its evidence and its command, and four passes made one create call; $STATUS_OPEN"

# ---------------------------------------------------------------------------------------------
step "two needs: a second issue opens; releasing the first closes its issue alone, then the second's"
halt "$TASK_TWO"
dispatch_pass
LINES=$(issue_lines)
[ "$LINES" = "1 OPEN $ASSIGNEE|Needs you: task $TASK_ONE
2 OPEN $ASSIGNEE|Needs you: task $TASK_TWO" ] || fail "the second need did not open a second issue: $LINES"
grep -qF "bongos github release $TASK_TWO" <<<"$(issue_part 2 body)" || fail "the second issue does not hold its command"
release_task "$TASK_ONE"
dispatch_pass
LINES=$(issue_lines)
[ "$LINES" = "1 CLOSED $ASSIGNEE|Needs you: task $TASK_ONE
2 OPEN $ASSIGNEE|Needs you: task $TASK_TWO" ] || fail "the pass after the release did not close the first issue alone: $LINES"
grep -qF "Closed by bongos." <<<"$(issue_part 1 comments)" || fail "the closed issue holds no closing note: $(issue_part 1 comments)"
[ "$(calls '^alert issue close ')" = 1 ] || fail "the pass made more than one close call: $(grep -E '^alert issue close ' "$FAKE_DIR/calls.log")"
STATUS_ONE=$(alerts_status)
case "$STATUS_ONE" in
  "alerts: 1 open ($ALERT_REPO, synced "*) ;;
  *) fail "github status does not say one issue is open after the release: $STATUS_ONE" ;;
esac
release_task "$TASK_TWO"
dispatch_pass
LINES=$(issue_lines)
[ "$LINES" = "1 CLOSED $ASSIGNEE|Needs you: task $TASK_ONE
2 CLOSED $ASSIGNEE|Needs you: task $TASK_TWO" ] || fail "the pass after the second release did not close its issue: $LINES"
STATUS_NONE=$(alerts_status)
case "$STATUS_NONE" in
  "alerts: none open ($ALERT_REPO, synced "*) ;;
  *) fail "github status does not say none is open after both releases: $STATUS_NONE" ;;
esac
say "smoke: two needs opened two issues; each release closed its own issue on the next pass; $STATUS_NONE"

# ---------------------------------------------------------------------------------------------
step "scrub: secrets and the private repositories' names in an evidence record reach no issue text"
halt "$TASK_THREE"
plant "$STATE/hosted/evidence-8803" "hosted/evidence-8803" "run = \"8803\"
workflow = \"fake job\"
task = \"$TASK_THREE\"
reason = \"the push to https://github.com/$PROJECT_REPO.git was refused for $PROJECT_NAME\"
class = \"runner-lost\"
events = [
    \"step push: $PROJECT_REPO answered no to the token $CODE_TOKEN_VALUE\",
    \"step fetch: $CODE_SLUG and $CODE_NAME were read, and $ALERT_TOKEN_VALUE was echoed\",
    \"step done: gave up on $PROJECT_NAME\",
]
"
dispatch_pass
LINES=$(issue_lines)
[ "$(printf '%s\n' "$LINES" | tail -n1)" = "3 OPEN $ASSIGNEE|Needs you: task $TASK_THREE" ] || fail "the third need did not open a third issue: $LINES"
BODY=$(issue_part 3 body)
grep -qF "<secret>" <<<"$BODY" || fail "the third issue's body shows no replaced secret, so the evidence did not reach it: $BODY"
grep -qF "<repository " <<<"$BODY" || fail "the third issue's body shows no replaced repository: $BODY"
for private in "$CODE_TOKEN_VALUE" "$ALERT_TOKEN_VALUE" "$WIDE_TOKEN_VALUE" "$PROJECT_TOKEN_VALUE" "$PROJECT_NAME" "$PROJECT_REPO" "$CODE_NAME" "$CODE_SLUG"; do
  ! grep -qiF -- "$private" "$FAKE_DIR/texts.log" || fail "$private is in a text written to the alert repository: $(grep -iF -- "$private" "$FAKE_DIR/texts.log" | head -n3)"
  ! grep -qiF -- "$private" "$FAKE_DIR/issues.json" || fail "$private is in the issues of the alert repository"
done
say "smoke: the third issue holds <secret> and <repository N> where the evidence held the job's secrets and the private names, and no text written to the alert repository holds any of them"

# ---------------------------------------------------------------------------------------------
step "unreachable: every call of the alert token fails; the pass still dispatches and status says so"
git -C "$EDIT" pull -q --ff-only origin main
write_task "$EDIT" ready-note "Write the ready note" "$(new_id)" docs
push_edit "add a ready task"
printf 'unreachable' >"$FAKE_DIR/mode"
FINGERPRINT=$(issues_fingerprint)
fresh_checkout
dispatch_pass
grep -qF "build slot 1 (bongos-lane-build.yml): started" <<<"$PASS_OUT" || fail "the pass did not start build slot 1 while the alert repository was unreachable: $PASS_OUT"
[ "$(calls ' workflow run bongos-lane-build.yml --repo '"$SLUG"' --ref main -f slot=1$')" = 1 ] || fail "the lane workflow was not dispatched once: $(grep -F 'workflow run' "$FAKE_DIR/calls.log")"
grep -qF "alerts: the alert repository is unreachable: offline" <<<"$PASS_OUT" || fail "the pass did not say the alert repository is unreachable: $PASS_OUT"
[ "$(issues_fingerprint)" = "$FINGERPRINT" ] || fail "the issues changed while the alert repository was unreachable"
STATUS_DOWN=$(alerts_status)
case "$STATUS_DOWN" in
  "alerts: unreachable ($ALERT_REPO, since "*"): offline") ;;
  *) fail "github status does not say the alert repository is unreachable: $STATUS_DOWN" ;;
esac
printf 'ok' >"$FAKE_DIR/mode"
say "smoke: with every call of the alert token failing the pass dispatched build slot 1 and said so; $STATUS_DOWN"

# ---------------------------------------------------------------------------------------------
step "token: a token that writes the project repository's contents is refused and nothing is written"
# The token's check holds for a day, so a changed set of repositories asks for it again: a person adds a
# second code repository, and the dispatcher's secret now holds the wider token.
git -C "$EDIT" pull -q --ff-only origin main
sed -i "s|^repositories = \[\"$CODE_KEY\"\]\$|repositories = [\"$CODE_KEY\", \"docs\"]|" "$EDIT/definitions/project.toml"
cat >>"$EDIT/definitions/project.toml" <<TOML

[code_repository.docs]
url = "https://github.com/bongos-smoke/quillcart-docs.git"
token = "DOCS_TOKEN"
TOML
grep -qF 'repositories = ["app", "docs"]' "$EDIT/definitions/project.toml" || fail "the repositories edit did not apply: $(cat "$EDIT/definitions/project.toml")"
push_edit "add a second code repository"
ALERT_TOKEN_NOW=$WIDE_TOKEN_VALUE
FINGERPRINT=$(issues_fingerprint)
TEXT_BYTES=$(wc -c <"$FAKE_DIR/texts.log")
CALLS_BEFORE=$(call_count)
fresh_checkout
dispatch_pass
grep -qF "alerts: the alert token is refused: contents write on <repository 2>; nothing is written" <<<"$PASS_OUT" ||
  fail "the pass did not refuse the wide token: $PASS_OUT"
SLICE=$(tail -n +$((CALLS_BEFORE + 1)) "$FAKE_DIR/calls.log")
! grep -qE '^(alert|wide) (issue|label) ' <<<"$SLICE" || fail "the refused token made an issue call: $(grep -E '^(alert|wide) (issue|label) ' <<<"$SLICE")"
grep -qE '^wide api -X POST repos/'"$PROJECT_REPO"'/git/refs ' <<<"$SLICE" || fail "the probe did not try a push to the project repository with the wide token: $SLICE"
[ "$(issues_fingerprint)" = "$FINGERPRINT" ] && [ "$(wc -c <"$FAKE_DIR/texts.log")" = "$TEXT_BYTES" ] || fail "something was written to the alert repository with the refused token"
STATUS_REFUSED=$(alerts_status)
[ "$STATUS_REFUSED" = "alerts: refused ($ALERT_REPO): contents write on <repository 2>" ] || fail "github status does not say the token is refused: $STATUS_REFUSED"
# The fake refuses a push made with the alert token (Issues on the alert repository, nothing else) and lets
# the wide token's push through to its validation, which is how the probe told them apart.
PUSH_BODY='{"ref":"refs/heads/token-probe","sha":"0000000000000000000000000000000000000000"}'
PUSH_CODE=0
PUSH_ERR=$(GH_TOKEN="$ALERT_TOKEN_VALUE" "$FAKE_DIR/gh" api -X POST "repos/$PROJECT_REPO/git/refs" --input - <<<"$PUSH_BODY" 2>&1) || PUSH_CODE=$?
{ [ "$PUSH_CODE" != 0 ] && grep -qF "(HTTP 403)" <<<"$PUSH_ERR"; } || fail "the fake did not refuse a push made with the alert token: $PUSH_CODE $PUSH_ERR"
PUSH_CODE=0
PUSH_ERR=$(GH_TOKEN="$WIDE_TOKEN_VALUE" "$FAKE_DIR/gh" api -X POST "repos/$PROJECT_REPO/git/refs" --input - <<<"$PUSH_BODY" 2>&1) || PUSH_CODE=$?
{ [ "$PUSH_CODE" != 0 ] && grep -qF "(HTTP 422)" <<<"$PUSH_ERR"; } || fail "the fake did not let a push made with the wide token reach its validation: $PUSH_CODE $PUSH_ERR"
say "smoke: the wide token was refused on <repository 2>, nothing was written to the alert repository; $STATUS_REFUSED"

# ---------------------------------------------------------------------------------------------
step "status: off, none open, open and unreachable were each shown above"
for shown in "$STATUS_OFF" "$STATUS_NONE" "$STATUS_OPEN" "$STATUS_DOWN"; do
  say "smoke: github status said: $shown"
done
[ "$STATUS_OFF" = "alerts: off" ] || fail "the first status is not off: $STATUS_OFF"
case "$STATUS_NONE|$STATUS_OPEN|$STATUS_DOWN" in
  "alerts: none open ("*"|alerts: 1 open ("*"|alerts: unreachable ("*) ;;
  *) fail "the statuses are not none open, open and unreachable: $STATUS_NONE | $STATUS_OPEN | $STATUS_DOWN" ;;
esac

cp "$RUN/config-backup/settings-107.json" "$SETTINGS_FILE"
