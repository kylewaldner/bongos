#!/usr/bin/env python3
"""Self-test of script/bongos/headless-verify and of fixtures/headless-project.sh (standard library only).
The binaries are tiny shell scripts in a per-test directory; none needs a display or a network, and none runs
a real engine, so the run through the fixture itself is left to the release scenario."""
import json
import os
import shutil
import sqlite3
import stat
import subprocess
import sys
import tempfile
import tomllib
import unittest

sys.dont_write_bytecode = True

HERE = os.path.dirname(os.path.abspath(__file__))
SCRIPTS = os.path.dirname(HERE)
VERIFY = os.path.join(SCRIPTS, "headless-verify")
FIXTURE = os.path.join(HERE, "headless-project.sh")


def stand_in(marker, version_exit=0, extra=""):
    """A stand-in binary: records where it ran and with what environment, answers `--version`, and fails any
    other command with exit 5."""
    return (
        "#!/bin/sh\n"
        'echo "$0|$HOME|${DISPLAY-unset}|${WAYLAND_DISPLAY-unset}|$XDG_DATA_HOME|$*" >>%s\n' % marker
        + extra
        + 'if [ "$1" = --version ]; then\n'
        + ("  echo 'bongos-headless 1.2.3'\n  exit %d\n" % version_exit)
        + "fi\n"
        "exit 5\n"
    )


AUTHORITY_REFUSAL = "hosted lanes need GitHub authority; run project: hand over authority first"

# The body of the generated `Install bongos-headless` step, as crates/bongos_hosted_model/src/generate/steps.rs
# writes it (the golden file bongos-dispatch.yml shows it indented in a workflow).
INSTALL_BODY = r"""url="$(curl --fail --silent --show-error --location --proto '=https' --proto-redir '=https' \
    --retry 3 --retry-delay 5 --max-time 300 \
    --output /dev/null --write-out '%{url_effective}' 'https://example.com/owner/repo/releases/latest')"
tag="${url##*/}"
if ! printf '%s' "$tag" | grep -Eq '^v[0-9]+\.[0-9]+\.[0-9]+$'; then
  echo "::error::the latest release of https://example.com/owner/repo/releases has no vX.Y.Z tag"
  exit 1
fi
base='https://example.com/owner/repo/releases/download'"/$tag"
version="${tag#v}"
dest='/tmp/bongos-hosted/headless'
download="$(mktemp -d)"
fetch() {
  curl --fail --silent --show-error --location --proto '=https' --proto-redir '=https' \
    --retry 3 --retry-delay 5 --max-time 300 \
    --output "$download/$1" "$base/$1"
}
fetch SHA256SUMS
archive="bongos-headless-$version-linux-x86_64.tar.gz"
awk -v archive="$archive" 'length($1) == 64 && ($2 == archive || $2 == "*" archive)' \
  "$download/SHA256SUMS" > "$download/expected"
if [ "$(wc -l < "$download/expected")" -ne 1 ]; then
  echo "::error::SHA256SUMS needs exactly one line for $archive"
  exit 1
fi
fetch "$archive"
(cd "$download" && sha256sum --check --strict expected)
rm -rf "$dest"
mkdir -p "$dest"
tar -xzf "$download/$archive" -C "$dest" --strip-components=1
"$dest/bin/bongos-headless" --version
rm -rf "$download"
"""


def workflow_yaml(body=INSTALL_BODY, name="Install bongos-headless"):
    """A workflow file with one step whose `run: |` block holds `body`, indented ten spaces as in the golden file."""
    indented = "".join(("          " + line if line.strip() else line) + "\n" for line in body.splitlines())
    return (
        "name: bongos dispatch\n"
        "jobs:\n"
        "  dispatch:\n"
        "    steps:\n"
        "      - name: 'Clone the project repository'\n"
        "        run: |\n"
        "          git clone x\n"
        "      - name: '%s'\n"
        "        run: |\n" % name
    ) + indented + "      - name: Dispatch\n        run: |\n          echo dispatch\n"


def hosted_stand_in(marker, generate_exit=0, github=None):
    """A stand-in `bongos-headless` that also answers `github generate-files <owner/name> <dir>` (it copies
    generated.yml, which sits beside it, to <dir>/bongos-dispatch.yml and prints the path) and refuses
    `github dispatch|job|verify-job` as a project under local authority does, unless `github` overrides a
    command with (exit code, text)."""
    answers = {name: (1, AUTHORITY_REFUSAL) for name in ("dispatch", "job", "verify-job")}
    answers.update(github or {})
    cases = "".join(
        "    %s) echo '%s'; exit %d ;;\n" % (name, text, code) for name, (code, text) in answers.items()
    )
    return (
        "#!/bin/sh\n"
        'echo "$0|$HOME|${DISPLAY-unset}|${WAYLAND_DISPLAY-unset}|$XDG_DATA_HOME|$*" >>%s\n' % marker
        + "if [ \"$1\" = --version ]; then\n  echo 'bongos-headless 1.2.3'\n  exit 0\nfi\n"
        'if [ "$1" = github ]; then\n'
        # As the real command selects a project: a path that no location record names is a checkout (its main holds
        # a project.toml with an id); a registered project is not, and would start an engine host.
        '  if [ "$2" != generate-files ]; then\n'
        '    p=""; for a in "$@"; do [ "$prev" = --project ] && p=$a; prev=$a; done\n'
        '    [ -n "$p" ] && [ -d "$p/.git" ] || { echo "probe: --project is not a git checkout: $p"; exit 3; }\n'
        '    git -C "$p" show main:definitions/project.toml | grep -q "^id = " ||\n'
        '      { echo "probe: the checkout has no project id"; exit 3; }\n'
        '    git -C "$p" show main:definitions/project.toml | grep -q authority &&\n'
        '      { echo "probe: the checkout names an authority"; exit 3; }\n'
        '    [ ! -e "$XDG_STATE_HOME/bongos/project-repositories.toml" ] ||\n'
        '      { echo "probe: a project is registered"; exit 3; }\n'
        "  fi\n"
        '  case "$2" in\n'
        "    generate-files)\n"
        "      if [ %d -ne 0 ]; then echo 'boom: cannot generate'; exit %d; fi\n"
        '      mkdir -p "$4"\n'
        '      cp "$(dirname "$0")/generated.yml" "$4/bongos-dispatch.yml"\n'
        '      echo "$4/bongos-dispatch.yml"\n'
        "      exit 0 ;;\n" % (generate_exit, generate_exit) + cases + "  esac\nfi\nexit 5\n"
    )


class VerifyTest(unittest.TestCase):
    def setUp(self):
        cache = os.path.expanduser("~/.cache")  # headless-verify never uses a scratch base under /tmp
        os.makedirs(cache, exist_ok=True)
        self.root = tempfile.mkdtemp(prefix="headless-verify-test-", dir=cache)
        self.addCleanup(shutil.rmtree, self.root, True)
        self.home = os.path.join(self.root, "caller-home")
        self.tmp = os.path.join(self.root, "tmp")
        self.marker = os.path.join(self.root, "marker")
        os.makedirs(self.home)
        os.makedirs(self.tmp)
        with open(os.path.join(self.home, "keep"), "w") as handle:
            handle.write("mine")

    def app_dir(self, name="app", headless=True, app=True, mode=0o755, text=None, sub=None):
        """An APP_DIR with stand-ins; `sub` puts them inside that directory of it."""
        top = os.path.join(self.root, name)
        place = os.path.join(top, sub) if sub else top
        os.makedirs(os.path.join(place, "bin"))
        text = stand_in(self.marker) if text is None else text
        for present, binary in ((headless, "bongos-headless"), (app, "bongos")):
            if present:
                path = os.path.join(place, "bin", binary)
                with open(path, "w") as handle:
                    handle.write(text)
                os.chmod(path, mode)
        return top

    def run_verify(self, *args, **env):
        environment = dict(
            os.environ,
            HOME=self.home,
            TMPDIR=self.tmp,
            DISPLAY=":99",
            WAYLAND_DISPLAY="wayland-99",
            HEADLESS_VERIFY_START_SECONDS="0",
            HEADLESS_VERIFY_JOB_SECONDS="0",
            HEADLESS_VERIFY_SOCKET_LIMIT="100000",  # the base here is the caller's ~/.cache, which may be long
        )
        environment.update(env)
        return subprocess.run([VERIFY, *args], env=environment, capture_output=True, text=True, timeout=120)

    def test_socket_path_fits_with_a_runner_temp_base(self):
        # MAX_SOCKET_PATH_BYTES in crates/bongos_mcp_model/src/socket.rs; longer unix socket paths are refused.
        limit = 100
        base = "/home/runner/work/_temp"  # RUNNER_TEMP on the hosted runners
        shown = self.run_verify(self.app_dir(), HEADLESS_VERIFY_PRINT_SOCKET_PATH="1", TMPDIR=self.tmp).stdout.strip()
        self.assertTrue(shown.startswith(self.tmp + "/hv."), shown)
        suffix = shown[len(self.tmp):]
        self.assertLessEqual(len(base) + len(suffix), limit, base + suffix)
        refused = self.run_verify(self.app_dir("long"), HEADLESS_VERIFY_SOCKET_LIMIT="10")
        self.assertEqual(refused.returncode, 1)
        self.assertIn("socket path too long (", refused.stderr)

    def assert_clean(self):
        self.assertEqual(os.listdir(self.tmp), [], "the scratch directory is removed")
        self.assertEqual(os.listdir(self.home), ["keep"], "the caller's HOME is untouched")

    def ran(self):
        with open(self.marker) as handle:
            return [line.split("|") for line in handle.read().splitlines()]

    def test_missing_headless_binary_is_named(self):
        app = self.app_dir(headless=False)
        result = self.run_verify(app)
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("no bongos-headless in %s" % app, result.stderr)
        self.assertNotIn("no bongos in", result.stderr)
        self.assertFalse(os.path.exists(self.marker))
        self.assert_clean()

    def test_missing_app_binary_is_named(self):
        app = self.app_dir(app=False)
        result = self.run_verify(app)
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("no bongos in %s" % app, result.stderr)
        self.assertNotIn("no bongos-headless in", result.stderr)
        self.assertFalse(os.path.exists(self.marker))
        self.assert_clean()

    def test_non_executable_binary_is_reported(self):
        app = self.app_dir(mode=0o644)
        result = self.run_verify(app)
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("no bongos-headless in %s" % app, result.stderr)
        self.assertIn("no bongos in %s" % app, result.stderr)
        self.assertFalse(os.path.exists(self.marker))
        self.assert_clean()

    def test_empty_and_absent_app_dirs_are_reported(self):
        empty = os.path.join(self.root, "empty")
        os.makedirs(empty)
        for app in (empty, os.path.join(self.root, "absent")):
            with self.subTest(app=app):
                result = self.run_verify(app)
                self.assertEqual(result.returncode, 1, result.stderr)
                self.assertIn("no bongos-headless in %s" % app, result.stderr)

    def test_binary_that_exits_at_start_fails_with_one_never_its_own_code(self):
        app = self.app_dir(text=stand_in(self.marker, version_exit=3))
        result = self.run_verify(app)
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("bongos-headless --version exited 3", result.stderr)
        self.assertIn("bongos --version exited 3", result.stderr)
        self.assert_clean()

    def test_the_app_dir_with_one_app_directory_is_found(self):
        app = self.app_dir(sub="bongos-1.2.3.app")
        result = self.run_verify(app)
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertNotIn("no bongos", result.stderr)
        binaries = {line[0] for line in self.ran()}
        self.assertEqual(
            binaries,
            {os.path.join(app, "bongos-1.2.3.app", "bin", name) for name in ("bongos-headless", "bongos")},
        )
        # The stand-ins answer --version and refuse everything else, so each run ends at `lanes start`.
        self.assertEqual(result.stderr.count("lanes start failed (exit 5)"), 2, result.stderr)
        self.assert_clean()

    def test_two_app_directories_are_not_guessed(self):
        app = self.app_dir(sub="bongos-1.app")
        shutil.copytree(os.path.join(app, "bongos-1.app"), os.path.join(app, "bongos-2.app"))
        result = self.run_verify(app)
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("no bongos-headless in %s" % app, result.stderr)
        self.assertFalse(os.path.exists(self.marker))

    def test_binaries_run_with_their_own_environment(self):
        app = self.app_dir()
        result = self.run_verify(app, XDG_DATA_HOME=os.path.join(self.home, "data"))
        self.assertEqual(result.returncode, 1, result.stderr)
        lines = self.ran()
        self.assertTrue(lines)
        for _, home, display, wayland, data, _ in lines:
            self.assertEqual((display, wayland), ("unset", "unset"))
            self.assertTrue(home.startswith(self.tmp + os.sep), home)
            self.assertTrue(data.startswith(self.tmp + os.sep), data)
        self.assert_clean()

    def test_the_exit_code_is_zero_or_one_whatever_the_binary_does(self):
        cases = {
            "killed": stand_in(self.marker, extra="kill -9 $$\n"),
            "exit 130": stand_in(self.marker, version_exit=130),
            "exit 255": stand_in(self.marker, version_exit=255),
            "exit 2": stand_in(self.marker, version_exit=2),
            "no output": "#!/bin/sh\nexit 0\n",
            "not a program": "this is not a program\n",
        }
        for name, text in cases.items():
            with self.subTest(case=name):
                result = self.run_verify(self.app_dir(name=name.replace(" ", "-"), text=text))
                self.assertEqual(result.returncode, 1, result.stderr)
                self.assertTrue(result.stderr.strip(), "a failure says why")
                self.assert_clean()
        for args in ((), ("one", "two"), ("",)):
            with self.subTest(args=args):
                self.assertEqual(self.run_verify(*args).returncode, 1)

    def test_help_exits_zero(self):
        result = self.run_verify("--help")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("headless-verify <APP_DIR>", result.stdout)

    def hosted_app(self, yaml=None, **kwargs):
        """An APP_DIR whose stand-ins answer the `github` commands; generated.yml sits beside them."""
        app = self.app_dir(text=hosted_stand_in(self.marker, **kwargs))
        with open(os.path.join(app, "bin", "generated.yml"), "w") as handle:
            handle.write(workflow_yaml() if yaml is None else yaml)
        return app

    def check_hosted_run(self, result):
        self.assertEqual(result.returncode, 1, result.stderr)  # the stand-ins never run a lane
        self.assertEqual(result.stderr.count("lanes start failed (exit 5)"), 2, result.stderr)
        lines = self.ran()
        for _, home, display, wayland, data, _ in lines:
            self.assertEqual((display, wayland), ("unset", "unset"))
            self.assertTrue(home.startswith(self.tmp + os.sep), home)
            self.assertTrue(data.startswith(self.tmp + os.sep), data)
        self.assert_clean()
        return lines

    def test_the_generated_install_step_runs_against_a_release_shaped_archive(self):
        result = self.run_verify(self.hosted_app())
        lines = self.check_hosted_run(result)
        self.assertNotIn("install step", result.stderr)
        self.assertNotIn("github ", result.stderr)
        # The step ran, and what it unpacked answered --version.
        installed = [line for line in lines if line[0].endswith("/bin/bongos-headless") and "/hv." in line[0]]
        self.assertTrue(any(line[5].strip() == "--version" and "/dest/" in line[0] for line in installed), lines)
        generated = [line[5] for line in lines if line[5].startswith("github generate-files")]
        self.assertEqual(len(generated), 1, lines)
        for command in ("github dispatch", "github job", "github verify-job"):
            self.assertTrue(any(line[5].startswith(command) for line in lines), command)

    def test_a_failing_generate_files_is_named(self):
        result = self.run_verify(self.hosted_app(generate_exit=2))
        self.check_hosted_run(result)
        self.assertIn("headless-verify: install step: generate-files exited 2: boom: cannot generate", result.stderr)

    def test_a_workflow_without_the_install_step_is_named(self):
        result = self.run_verify(self.hosted_app(yaml=workflow_yaml(name="Something else")))
        self.check_hosted_run(result)
        self.assertIn("headless-verify: install step: ", result.stderr)
        self.assertIn("Install bongos-headless", result.stderr)

    def test_an_install_step_that_exits_nonzero_is_named_with_its_output(self):
        body = INSTALL_BODY.replace("fetch SHA256SUMS\n", 'echo "::error::the step is broken"\nexit 7\n', 1)
        result = self.run_verify(self.hosted_app(yaml=workflow_yaml(body)))
        self.check_hosted_run(result)
        self.assertIn("headless-verify: install step: exited 7: ", result.stderr)
        self.assertIn("::error::the step is broken", result.stderr)

    def test_an_install_step_that_rejects_the_archive_layout_is_named(self):
        body = INSTALL_BODY.replace("--strip-components=1", "--strip-components=2")
        result = self.run_verify(self.hosted_app(yaml=workflow_yaml(body)))
        self.check_hosted_run(result)
        self.assertIn("headless-verify: install step: exited ", result.stderr)

    def test_a_github_command_that_fails_at_startup_is_named_with_its_output(self):
        cases = {
            "dispatch": (101, "thread main panicked at startup"),
            "job": (2, "error: unrecognized subcommand job"),
            "verify-job": (1, "something else is wrong"),
        }
        for name, answer in cases.items():
            with self.subTest(command=name):
                self.reset_run()
                result = self.run_verify(self.hosted_app(github={name: answer}))
                self.check_hosted_run(result)
                self.assertIn("headless-verify: github %s: " % name, result.stderr)
                self.assertIn(answer[1], result.stderr)
                self.assertNotIn("install step", result.stderr)
                others = [other for other in cases if other != name]
                for other in others:
                    self.assertNotIn("github %s: exited" % other, result.stderr)

    def reset_run(self):
        for path in (self.marker, os.path.join(self.root, "app")):
            if os.path.isdir(path):
                shutil.rmtree(path)
            elif os.path.exists(path):
                os.remove(path)


class FixtureTest(unittest.TestCase):
    def setUp(self):
        self.root = tempfile.mkdtemp(prefix="headless-project-test-")
        self.addCleanup(shutil.rmtree, self.root, True)
        self.dir = os.path.join(self.root, "fixture")
        self.env = dict(os.environ, HOME=os.path.join(self.root, "home"))
        os.makedirs(self.env["HOME"])

    def build(self, *args):
        return subprocess.run(
            [FIXTURE, *(args or (self.dir,))], env=self.env, capture_output=True, text=True, timeout=120
        )

    def test_builds_the_project_with_its_started_task(self):
        result = self.build()
        self.assertEqual(result.returncode, 0, result.stderr)
        for path in (
            "code/README.md",
            "project/definitions/project.toml",
            "project/definitions/lanes/lanes.toml",
            "project/definitions/tasks/add-greeting/task.toml",
            "project/definitions/workflows/headless-check/workflow.toml",
            "project/definitions/workflows/headless-check/write.py",
            "project/definitions/workflows/headless-check/ask.md",
            "parts/state/state.db",
            "xdg/config/bongos/settings.json",
            "xdg/state/bongos/project-repositories.toml",
            "fake-agent",
        ):
            self.assertTrue(os.path.isfile(os.path.join(self.dir, path)), path)
        self.assertTrue(os.stat(os.path.join(self.dir, "fake-agent")).st_mode & stat.S_IXUSR)

        # The task's worktree is a worktree of the code repository, on the task's branch.
        worktree = os.path.join(self.dir, "worktrees", "add-greeting")
        listing = subprocess.run(
            ["git", "-C", os.path.join(self.dir, "code"), "worktree", "list", "--porcelain"],
            capture_output=True, text=True, check=True,
        ).stdout
        self.assertIn("worktree " + os.path.realpath(worktree), listing)
        self.assertIn("branch refs/heads/add-greeting", listing)
        self.assertTrue(os.path.isfile(os.path.join(worktree, "README.md")))

        # The project's main holds the definitions; its id is the location record's.
        shown = subprocess.run(
            ["git", "-C", os.path.join(self.dir, "project"), "show", "main:definitions/project.toml"],
            capture_output=True, text=True, check=True,
        ).stdout
        project = tomllib.loads(shown)
        self.assertNotIn("authority", project, "no [authority] table: local authority")
        with open(os.path.join(self.dir, "xdg", "state", "bongos", "project-repositories.toml"), "rb") as handle:
            record = tomllib.load(handle)
        self.assertEqual(record["schema"], 1)
        [location] = record["project"]
        self.assertEqual(location["id"], project["id"])
        checkout = os.path.realpath(os.path.join(self.dir, "project"))
        self.assertEqual(os.path.realpath(location["repository"]), checkout)
        self.assertEqual(os.path.realpath(location["folder"]), checkout)
        for key in ("working_copies", "state", "files"):
            self.assertTrue(os.path.isdir(location[key]), key)

        # The task as `task: start` records it: branch, base, worktree and a started first todo.
        with open(os.path.join(self.dir, "project", "definitions", "tasks", "add-greeting", "task.toml"), "rb") as handle:
            task = tomllib.load(handle)
        self.assertNotIn("worktree", task)
        db = sqlite3.connect(os.path.join(location["state"], "state.db"))
        self.addCleanup(db.close)
        row = db.execute("select state_toml from tasks where id = ?", (task["id"],)).fetchone()
        state = tomllib.loads(row[0])
        self.assertEqual((state["status"], state["branch"], state["base"]), ("open", "add-greeting", "main"))
        self.assertEqual(os.path.realpath(state["worktree"]), os.path.realpath(worktree))
        todos = db.execute("select state, started from todos where task_id = ?", (task["id"],)).fetchall()
        self.assertEqual(len(todos), 1)
        self.assertEqual(todos[0][0], "open")
        self.assertTrue(todos[0][1])

        # The settings allow unsandboxed programs and name the stand-in as the agent command.
        with open(os.path.join(self.dir, "xdg", "config", "bongos", "settings.json")) as handle:
            settings = json.load(handle)
        self.assertEqual(settings["workflows"]["programs"]["unsandboxed"], "allow")
        self.assertEqual(settings["chats"]["agents"]["claude"]["command"], os.path.join(self.dir, "fake-agent"))
        self.assertEqual(settings["work"]["repositories"][0]["path"], os.path.join(self.dir, "code"))

        # One lane kind, one workflow of two nodes (and the merge).
        with open(os.path.join(self.dir, "project", "definitions", "lanes", "lanes.toml"), "rb") as handle:
            lanes = tomllib.load(handle)
        self.assertEqual([kind["name"] for kind in lanes["kind"]], ["build"])
        with open(os.path.join(self.dir, "project", "definitions", "workflows", "headless-check", "workflow.toml"), "rb") as handle:
            workflow = tomllib.load(handle)
        self.assertEqual(workflow["nodes"]["write"]["kind"], "program")
        self.assertEqual(workflow["nodes"]["ask"]["kind"], "agent")
        self.assertEqual(lanes["rules"]["build"]["workflow"], workflow["name"])

    def test_two_builds_give_the_same_project(self):
        other = os.path.join(self.root, "other")
        self.assertEqual(self.build().returncode, 0)
        self.assertEqual(self.build(other).returncode, 0)
        names = ("definitions/project.toml", "definitions/tasks/add-greeting/task.toml")
        for name in names:
            with open(os.path.join(self.dir, "project", name)) as a, open(os.path.join(other, "project", name)) as b:
                self.assertEqual(a.read(), b.read(), name)

    def test_a_non_empty_directory_is_refused(self):
        os.makedirs(self.dir)
        with open(os.path.join(self.dir, "mine"), "w") as handle:
            handle.write("keep")
        result = self.build()
        self.assertEqual(result.returncode, 1)
        self.assertEqual(os.listdir(self.dir), ["mine"])
        self.assertEqual(self.build().returncode, 1)
        self.assertEqual(self.build("").returncode, 1)

    def test_the_fake_agent_runs_the_bridge_it_is_given(self):
        self.assertEqual(self.build().returncode, 0)
        agent = os.path.join(self.dir, "fake-agent")
        version = subprocess.run([agent, "--version"], capture_output=True, text=True, timeout=60)
        self.assertEqual(version.stdout.strip(), "2.1.322 (Claude Code)")
        helped = subprocess.run([agent, "--help"], capture_output=True, text=True, timeout=60).stdout
        for flag in ("--mcp-config", "--json-schema", "--append-system-prompt-file", "--max-turns"):
            self.assertIn(flag, helped)

        work = os.path.join(self.root, "node")
        subprocess.run(["git", "init", "-q", "-b", "run", work], check=True, env=self.env)
        bridge = os.path.join(self.root, "bridge")
        with open(bridge, "w") as handle:
            handle.write(
                "#!/usr/bin/env python3\n"
                "import json, os, sys\n"
                "assert os.environ.get('BONGOS_MCP_TOKEN') == 'secret'\n"
                "for line in sys.stdin:\n"
                "    message = json.loads(line)\n"
                "    if 'id' not in message:\n"
                "        continue\n"
                "    result = {'tools': [{'name': 'one'}, {'name': 'two'}]} if message['method'] == 'tools/list' else {}\n"
                "    print(json.dumps({'jsonrpc': '2.0', 'id': message['id'], 'result': result}), flush=True)\n"
            )
        os.chmod(bridge, 0o755)
        config = os.path.join(self.root, "mcp-config.json")
        with open(config, "w") as handle:
            json.dump({"mcpServers": {"bongos": {"command": bridge, "args": ["--mcp-bridge"], "env": {"BONGOS_MCP_TOKEN": "secret"}}}}, handle)

        ran = subprocess.run(
            [agent, "-p", "--mcp-config", config], input="prompt", cwd=work, env=self.env,
            capture_output=True, text=True, timeout=120,
        )
        self.assertEqual(ran.returncode, 0, ran.stderr)
        last = json.loads(ran.stdout.splitlines()[-1])
        self.assertEqual(last["type"], "result")
        self.assertEqual(last["structured_output"], {"tools": "2 tools"})
        with open(os.path.join(work, "tools-list.json")) as handle:
            self.assertEqual(len(json.load(handle)["result"]["tools"]), 2)
        log = subprocess.run(["git", "-C", work, "log", "--format=%s"], capture_output=True, text=True, check=True).stdout
        self.assertEqual(log.strip(), "headless-check: agent")

    def test_the_fake_agent_fails_without_a_bridge(self):
        self.assertEqual(self.build().returncode, 0)
        agent = os.path.join(self.dir, "fake-agent")
        work = os.path.join(self.root, "node")
        os.makedirs(work)
        without = subprocess.run([agent, "-p"], input="", cwd=work, capture_output=True, text=True, timeout=60)
        self.assertEqual(without.returncode, 1)
        self.assertIn("no --mcp-config", without.stderr)
        config = os.path.join(self.root, "mcp-config.json")
        with open(config, "w") as handle:
            json.dump({"mcpServers": {"bongos": {"command": os.path.join(self.root, "absent"), "args": []}}}, handle)
        broken = subprocess.run([agent, "-p", "--mcp-config", config], input="", cwd=work, capture_output=True, text=True, timeout=60)
        self.assertEqual(broken.returncode, 1)
        self.assertIn("cannot start the MCP bridge", broken.stderr)
        self.assertFalse(os.path.exists(os.path.join(work, "tools-list.json")))


if __name__ == "__main__":
    unittest.main()
