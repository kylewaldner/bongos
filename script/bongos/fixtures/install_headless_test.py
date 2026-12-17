#!/usr/bin/env python3
"""Self-test of script/bongos/install-headless and of bundle-linux's archives and library check
(standard library only). The installer tests use archives this test builds itself with tarfile."""
import hashlib
import http.server
import io
import os
import platform
import shutil
import stat
import subprocess
import sys
import tarfile
import tempfile
import threading
import unittest

sys.dont_write_bytecode = True

HERE = os.path.dirname(os.path.abspath(__file__))
SCRIPTS = os.path.dirname(HERE)
ROOT = os.path.dirname(os.path.dirname(SCRIPTS))
INSTALLER = os.path.join(SCRIPTS, "install-headless")
BUNDLE = os.path.join(SCRIPTS, "bundle-linux")
STUBS = os.path.join(SCRIPTS, "make-stub-binaries")
ARCH = platform.machine()
NOTICES = ["LICENSE", "LICENSE-GPL", "LICENSE-APACHE", "NOTICE", "ORIGIN.md", "licenses.md"]

# The stand-in binary: `--version` records where it ran from in $STUB_MARKER, then prints its version.
STUB = b"""#!/bin/sh
if [ "$1" = --version ]; then
  [ -n "$STUB_MARKER" ] && echo "$0" >>"$STUB_MARKER"
  echo "bongos-headless %s-test"
fi
"""


def archive_name(version):
    return "bongos-headless-%s-linux-%s.tar.gz" % (version, ARCH)


def tar_bytes(entries):
    """entries: (name, bytes or None for a directory, mode, link or None), where a link is a symlink target
    or ("hard", target) for a hardlink."""
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode="w:gz") as tar:
        for name, data, mode, link in entries:
            info = tarfile.TarInfo(name)
            info.mode = mode
            if isinstance(link, tuple):
                info.type = tarfile.LNKTYPE
                info.linkname = link[1]
                tar.addfile(info)
            elif link is not None:
                info.type = tarfile.SYMTYPE
                info.linkname = link
                tar.addfile(info)
            elif data is None:
                info.type = tarfile.DIRTYPE
                tar.addfile(info)
            else:
                info.size = len(data)
                tar.addfile(info, io.BytesIO(data))
    return buffer.getvalue()


def good_entries(version):
    top = "bongos-headless-%s" % version
    entries = [(top, None, 0o755, None), (top + "/bin", None, 0o755, None)]
    entries.append((top + "/bin/bongos-headless", STUB % version.encode(), 0o755, None))
    entries += [(top + "/" + notice, b"notice\n", 0o644, None) for notice in NOTICES]
    return entries


class InstallerTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory(prefix="install-headless-test-")
        self.addCleanup(tmp.cleanup)
        self.root = tmp.name
        self.source = os.path.join(self.root, "source")
        self.tmpdir = os.path.join(self.root, "tmp")
        self.parent = os.path.join(self.root, "installs")
        self.dest = os.path.join(self.parent, "headless")
        self.marker = os.path.join(self.root, "ran")
        for path in (self.source, self.tmpdir):
            os.makedirs(path)

    def publish(self, version="1.2.3", data=None, sums=None):
        data = tar_bytes(good_entries(version)) if data is None else data
        name = archive_name(version)
        with open(os.path.join(self.source, name), "wb") as handle:
            handle.write(data)
        if sums is None:
            sums = "%s  %s\n" % (hashlib.sha256(data).hexdigest(), name)
        with open(os.path.join(self.source, "SHA256SUMS"), "a") as handle:
            handle.write(sums)
        return data

    def run_installer(self, *args, source=None):
        env = dict(os.environ, TMPDIR=self.tmpdir, STUB_MARKER=self.marker)
        command = [sys.executable, "-I", INSTALLER, "--from", source or self.source, "--dest", self.dest]
        return subprocess.run(command + list(args), env=env, capture_output=True, text=True, timeout=120)

    def leftovers(self):
        found = os.listdir(self.tmpdir)
        if os.path.isdir(self.parent):
            found += [e for e in os.listdir(self.parent) if e.startswith(".install-headless-")]
        return found

    def assert_failed_cleanly(self, result, text):
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertEqual(len(result.stderr.splitlines()), 1, result.stderr)
        self.assertIn(text, result.stderr)
        self.assertFalse(os.path.exists(self.dest))
        self.assertFalse(os.path.exists(self.marker))
        self.assertEqual(self.leftovers(), [])

    def assert_installed(self, result, version="1.2.3"):
        self.assertEqual(result.returncode, 0, result.stderr)
        lines = result.stdout.splitlines()
        self.assertEqual(lines[-1], "APP_DIR=%s" % self.dest)
        self.assertIn("bongos-headless %s-test" % version, lines)
        with open(os.path.join(self.dest, "bin", "bongos-headless"), "rb") as handle:
            self.assertEqual(handle.read(), STUB % version.encode())
        for notice in NOTICES:
            self.assertTrue(os.path.isfile(os.path.join(self.dest, notice)), notice)
        self.assertEqual(self.leftovers(), [])

    def ran_from(self):
        with open(self.marker) as handle:
            return handle.read().splitlines()

    def test_good_archive_installs_then_runs_version(self):
        self.publish()
        result = self.run_installer("--version", "1.2.3")
        self.assert_installed(result)
        # The binary ran once, from its installed place, so after the install.
        self.assertEqual(self.ran_from(), [os.path.join(self.dest, "bin", "bongos-headless")])

    def test_one_byte_change_fails_with_nothing_unpacked(self):
        data = self.publish()
        changed = bytearray(data)
        changed[len(changed) // 2] ^= 1
        with open(os.path.join(self.source, archive_name("1.2.3")), "wb") as handle:
            handle.write(bytes(changed))
        result = self.run_installer("--version", "1.2.3")
        self.assert_failed_cleanly(result, "does not match SHA256SUMS")

    def test_missing_sums_line_fails(self):
        self.publish(sums="%s  %s\n" % ("0" * 64, archive_name("9.9.9")))
        result = self.run_installer("--version", "1.2.3")
        self.assert_failed_cleanly(result, "SHA256SUMS has no line for " + archive_name("1.2.3"))

    def test_missing_sums_file_fails(self):
        self.publish()
        os.remove(os.path.join(self.source, "SHA256SUMS"))
        result = self.run_installer("--version", "1.2.3")
        self.assert_failed_cleanly(result, "SHA256SUMS")

    def test_missing_archive_fails(self):
        self.publish()
        os.remove(os.path.join(self.source, archive_name("1.2.3")))
        result = self.run_installer("--version", "1.2.3")
        self.assert_failed_cleanly(result, "cannot copy")

    def test_unreachable_url_fails(self):
        result = self.run_installer("--version", "1.2.3", source="http://127.0.0.1:1/releases")
        self.assert_failed_cleanly(result, "cannot download http://127.0.0.1:1/releases/SHA256SUMS")

    def test_plain_http_to_another_machine_is_refused(self):
        self.publish()
        for source in ["http://example.invalid/releases", "http://10.0.0.1/releases"]:
            with self.subTest(source=source):
                result = self.run_installer("--version", "1.2.3", source=source)
                self.assert_failed_cleanly(result, "refusing %s: a download must use https" % source)

    def serve(self, redirect_to=None):
        """A loopback http server whose /source is the source directory (or one that redirects every request
        to <redirect_to>); returns the source's URL."""
        root = self.root

        class Handler(http.server.SimpleHTTPRequestHandler):
            def __init__(self, *args, **kwargs):
                super().__init__(*args, directory=root, **kwargs)

            def do_GET(self):
                if redirect_to is None:
                    return super().do_GET()
                self.send_response(302)
                self.send_header("Location", redirect_to + self.path)
                self.end_headers()

            def log_message(self, *args):
                pass

        server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        self.addCleanup(thread.join, 60)
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        return "http://127.0.0.1:%d/source" % server.server_address[1]

    def test_plain_http_to_this_machine_installs(self):
        self.publish()
        self.assert_installed(self.run_installer("--version", "1.2.3", source=self.serve()))

    def test_redirect_to_plain_http_elsewhere_is_refused(self):
        self.publish()
        source = self.serve(redirect_to="http://example.invalid")
        result = self.run_installer("--version", "1.2.3", source=source)
        self.assert_failed_cleanly(result, "refusing http://example.invalid/source/SHA256SUMS")

    def test_empty_source_fails(self):
        result = self.run_installer("--version", "1.2.3")
        self.assert_failed_cleanly(result, "is empty")

    def test_malformed_arguments_fail(self):
        self.publish()
        cases = [
            ("--version", "1.2"),
            ("--version", "v1.2.3"),
            ("--version", "1.2.3", "--project", self.root),
            (),
            ("--version", "1.2.3", "--bogus"),
            ("--version",),
        ]
        for args in cases:
            with self.subTest(args=args):
                self.assert_failed_cleanly(self.run_installer(*args), "install-headless: ")

    def write_project(self, text):
        checkout = os.path.join(self.root, "checkout")
        os.makedirs(os.path.join(checkout, "definitions"), exist_ok=True)
        with open(os.path.join(checkout, "definitions", "project.toml"), "w") as handle:
            handle.write(text)
        return checkout

    def test_project_pin_installs_that_version(self):
        self.publish("1.2.3")
        self.publish("2.0.1")
        checkout = self.write_project('name = "demo"\n\n[release]\nversion = "2.0.1"\n')
        result = self.run_installer("--project", checkout)
        self.assert_installed(result, "2.0.1")

    def test_project_without_pin_fails(self):
        self.publish()
        checkout = self.write_project('name = "demo"\n')
        self.assert_failed_cleanly(self.run_installer("--project", checkout), "has no release pin")

    def test_project_with_malformed_pin_fails_naming_the_file(self):
        self.publish()
        for text in ['[release]\nversion = "01.2.3"\n', "[release]\nversion = 1\n", "[release\n"]:
            with self.subTest(text=text):
                checkout = self.write_project(text)
                result = self.run_installer("--project", checkout)
                self.assert_failed_cleanly(result, os.path.join(checkout, "definitions", "project.toml"))

    def test_absent_dest_is_created(self):
        self.publish()
        self.dest = os.path.join(self.parent, "a", "b", "headless")
        self.parent = os.path.dirname(self.dest)
        self.assert_installed(self.run_installer("--version", "1.2.3"))

    def test_existing_install_is_replaced(self):
        self.publish("1.2.3")
        self.publish("2.0.1")
        self.assert_installed(self.run_installer("--version", "1.2.3"))
        self.assert_installed(self.run_installer("--version", "2.0.1"), "2.0.1")
        self.assertEqual(sorted(os.listdir(self.parent)), [".install-headless.lock", "headless"])

    def test_non_empty_foreign_dest_is_refused(self):
        self.publish()
        os.makedirs(self.dest)
        with open(os.path.join(self.dest, "keep"), "w") as handle:
            handle.write("mine")
        result = self.run_installer("--version", "1.2.3")
        self.assertEqual(result.returncode, 1)
        self.assertIn("refusing to replace", result.stderr)
        self.assertEqual(os.listdir(self.dest), ["keep"])
        self.assertFalse(os.path.exists(self.marker))
        self.assertEqual(self.leftovers(), [])

    def test_stale_temp_dir_is_removed_and_not_used(self):
        self.publish()
        stale = os.path.join(self.parent, ".install-headless-stale")
        os.makedirs(os.path.join(stale, "unpack", "bongos-headless-1.2.3", "bin"))
        with open(os.path.join(stale, "unpack", "bongos-headless-1.2.3", "bin", "bongos-headless"), "w") as handle:
            handle.write("#!/bin/sh\necho planted\n")
        result = self.run_installer("--version", "1.2.3")
        self.assert_installed(result)
        self.assertNotIn("planted", result.stdout)
        self.assertFalse(os.path.exists(stale))

    def test_concurrent_installers_leave_a_verified_tree(self):
        self.publish()
        results = []
        threads = [threading.Thread(target=lambda: results.append(self.run_installer("--version", "1.2.3"))) for _ in range(4)]
        for thread in threads:
            thread.start()
        for thread in threads:
            thread.join()
        self.assertEqual(len(results), 4)
        for result in results:
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(result.stdout.splitlines()[-1], "APP_DIR=%s" % self.dest)
        with open(os.path.join(self.dest, "bin", "bongos-headless"), "rb") as handle:
            self.assertEqual(handle.read(), STUB % b"1.2.3")
        self.assertEqual(sorted(os.listdir(self.dest)), sorted(["bin"] + NOTICES))
        self.assertEqual(self.leftovers(), [])

    def test_path_traversal_members_are_rejected(self):
        top = "bongos-headless-1.2.3"
        bad = [
            [(top + "/../escaped", b"x", 0o644, None)],
            [("/abs/escaped", b"x", 0o644, None)],
            [(top + "/bin/link", None, 0o777, "../../outside")],
            [(top + "/bin/link", None, 0o777, "/etc/passwd")],
            [(top + "/bin/hard", None, 0o644, ("hard", "../x"))],
        ]
        for extra in bad:
            with self.subTest(extra=extra[0][0]):
                shutil.rmtree(self.source)
                os.makedirs(self.source)
                self.publish(data=tar_bytes(good_entries("1.2.3") + extra))
                result = self.run_installer("--version", "1.2.3")
                self.assert_failed_cleanly(result, "outside" if extra[0][3] else "leaves the install directory")
                self.assertFalse(os.path.exists(os.path.join(self.root, "escaped")))


def bundle_env(work):
    """bundle-linux's environment, all of it under <work>. A `cargo` stand-in answers generate-licenses's two
    cargo-about calls, so the bundle runs with no network and no build."""
    workspace = os.path.join(work, "workspace")
    for sub in ("bin", "tmp", "smoke", "logs"):
        os.makedirs(os.path.join(workspace, sub))
    cargo = os.path.join(workspace, "bin", "cargo")
    # Each call also records the BONGOS_RELEASE_VERSION it inherited (or "<unset>") in <work>/cargo-env: what a
    # real build would see.
    record = os.path.join(work, "cargo-env")
    with open(cargo, "w") as handle:
        handle.write(
            "#!/bin/sh\n"
            'if [ "${BONGOS_RELEASE_VERSION+set}" = set ]; then echo "set:$BONGOS_RELEASE_VERSION"; '
            'else echo "<unset>"; fi >>"$BUNDLE_TEST_CARGO_RECORD"\n'
            'case "$1 $2" in\n'
            '  "about --version") echo "cargo-about 0.8.2" ;;\n'
            '  "about generate") echo "stand-in licenses" ;;\n'
            '  *) echo "unexpected cargo $*" >&2; exit 1 ;;\nesac\n'
        )
    os.chmod(cargo, 0o755)
    env = {k: v for k, v in os.environ.items() if not k.startswith(("BONGOS_", "CARGO_", "RUSTUP_"))}
    env.update(
        BONGOS_WORKSPACE=workspace,
        BONGOS_ROOT=ROOT,
        BONGOS_TMPDIR=os.path.join(workspace, "tmp"),
        BONGOS_SMOKE_SCRATCH=os.path.join(workspace, "smoke"),
        BONGOS_LOG_DIR=os.path.join(workspace, "logs"),
        BUNDLE_TEST_CARGO_RECORD=record,
    )
    return env


class BundleTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory(prefix="install-headless-bundle-test-")
        self.addCleanup(tmp.cleanup)
        self.root = tmp.name

    def check_libs(self, ldd, strings):
        ldd_path = os.path.join(self.root, "ldd.txt")
        strings_path = os.path.join(self.root, "strings.txt")
        with open(ldd_path, "w") as handle:
            handle.write(ldd)
        with open(strings_path, "w") as handle:
            handle.write(strings)
        return subprocess.run([BUNDLE, "--check-libs", ldd_path, strings_path], capture_output=True, text=True, timeout=60)

    CLEAN_LDD = (
        "\tlinux-vdso.so.1 (0x00007ffd)\n"
        "\tlibssl.so.3 => /lib/x86_64-linux-gnu/libssl.so.3 (0x00007f01)\n"
        "\tlibgcc_s.so.1 => /lib/x86_64-linux-gnu/libgcc_s.so.1 (0x00007f02)\n"
        "\tlibm.so.6 => /lib/x86_64-linux-gnu/libm.so.6 (0x00007f03)\n"
        "\tlibc.so.6 => /lib/x86_64-linux-gnu/libc.so.6 (0x00007f04)\n"
        "\t/lib64/ld-linux-x86-64.so.2 (0x00007f05)\n"
    )

    def test_clean_list_passes(self):
        result = self.check_libs(self.CLEAN_LDD, "GLIBC_2.34\nlibc.so.6\nlibgcc_s.so.1\nlibGLOBAL\n")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(result.stdout + result.stderr, "")

    def test_indirect_xkbcommon_in_ldd_fails(self):
        ldd = self.CLEAN_LDD + "\tlibxkbcommon.so.0 => /lib/x86_64-linux-gnu/libxkbcommon.so.0 (0x00007f06)\n"
        result = self.check_libs(ldd, "libc.so.6\n")
        self.assertEqual(result.returncode, 1)
        self.assertEqual(result.stderr.splitlines(), ["bundle-linux: the headless binary needs the display library libxkbcommon.so.0 (from ldd)"])

    def test_vulkan_in_strings_fails(self):
        result = self.check_libs(self.CLEAN_LDD, "some text\nlibvulkan.so.1\nlibGLESv2.so.2\n")
        self.assertEqual(result.returncode, 1)
        self.assertEqual(
            result.stderr.splitlines(),
            [
                "bundle-linux: the headless binary needs the display library libGLESv2.so.2 (from strings)",
                "bundle-linux: the headless binary needs the display library libvulkan.so.1 (from strings)",
            ],
        )

    def test_each_denied_family_fails(self):
        cases = [
            ("ldd", "libwayland-client.so.0"),
            ("strings", "libX11.so.6"),
            ("ldd", "libxcb.so.1"),
            ("strings", "libEGL.so.1"),
            ("ldd", "libfontconfig.so.1"),
            ("strings", "libfreetype.so.6"),
        ]
        for source, lib in cases:
            with self.subTest(lib=lib):
                if source == "ldd":
                    result = self.check_libs(self.CLEAN_LDD + "\t%s => /lib/x86_64-linux-gnu/%s (0x00007f06)\n" % (lib, lib), "libc.so.6\n")
                else:
                    result = self.check_libs(self.CLEAN_LDD, "text\n%s\n" % lib)
                self.assertEqual(result.returncode, 1)
                self.assertEqual(
                    result.stderr.splitlines(),
                    ["bundle-linux: the headless binary needs the display library %s (from %s)" % (lib, source)],
                )

    def test_denied_name_after_a_word_character_in_strings_fails(self):
        result = self.check_libs(self.CLEAN_LDD, "libc.so.6\nso.0libxkbcommon-x11.so.0\n")
        self.assertEqual(result.returncode, 1)
        self.assertEqual(
            result.stderr.splitlines(),
            ["bundle-linux: the headless binary needs the display library libxkbcommon-x11.so.0 (from strings)"],
        )

    @unittest.skipUnless(shutil.which("cc") and shutil.which("llvm-objcopy"), "needs cc and llvm-objcopy")
    def test_bundle_from_stub_binaries(self):
        env = bundle_env(self.root)
        bins = os.path.join(self.root, "bins")
        out = os.path.join(self.root, "out")
        subprocess.run([STUBS, bins], env=env, check=True, capture_output=True, timeout=120)
        # An earlier dev run's outputs: this run rewrites the plain copy and removes the rest.
        os.makedirs(out)
        for stale in ["bongos-headless-linux-%s.tar.gz" % ARCH, "bongos-0.0.1-linux-%s.tar.gz" % ARCH, "unrelated.txt"]:
            with open(os.path.join(out, stale), "w") as handle:
                handle.write("old")
        env.update(BONGOS_BUNDLE_BIN_DIR=bins, BONGOS_RELEASE_VERSION="1.2.3")
        result = subprocess.run([BUNDLE, "--out", out], env=env, capture_output=True, text=True, timeout=600)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

        app = "bongos-1.2.3-linux-%s.tar.gz" % ARCH
        headless = archive_name("1.2.3")
        plain = "bongos-linux-%s.tar.gz" % ARCH
        self.assertEqual(sorted(os.listdir(out)), sorted(["SHA256SUMS", app, headless, plain, "unrelated.txt"]))
        with open(os.path.join(out, "SHA256SUMS")) as handle:
            sums = handle.read().splitlines()
        self.assertEqual([line.split("  ")[1] for line in sums], [app, headless])
        self.assertEqual(set(cargo_env(self.root)), {"set:1.2.3"})
        for line in sums:
            digest, name = line.split("  ")
            with open(os.path.join(out, name), "rb") as handle:
                self.assertEqual(hashlib.sha256(handle.read()).hexdigest(), digest)
        with open(os.path.join(out, app), "rb") as a, open(os.path.join(out, plain), "rb") as b:
            self.assertEqual(a.read(), b.read())
        self.assertFalse(os.stat(os.path.join(out, plain)).st_ino == os.stat(os.path.join(out, app)).st_ino)
        with tarfile.open(os.path.join(out, app)) as tar:
            names = tar.getnames()
        self.assertTrue(any(name.endswith(".app/bin/bongos-headless") for name in names), names)
        with tarfile.open(os.path.join(out, headless)) as tar:
            names = set(tar.getnames())
        for member in ["bin/bongos-headless"] + NOTICES:
            self.assertIn("bongos-headless-1.2.3/" + member, names)

        # The standalone archive installs with the installer, and the stand-in reports its version.
        dest = os.path.join(self.root, "installed")
        installer_tmp = os.path.join(self.root, "installer-tmp")
        os.makedirs(installer_tmp)
        result = subprocess.run(
            [sys.executable, "-I", INSTALLER, "--from", out, "--version", "1.2.3", "--dest", dest],
            env=dict(os.environ, TMPDIR=installer_tmp),
            capture_output=True,
            text=True,
            timeout=120,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.splitlines(), ["bongos-headless 0.0.0-stub", "APP_DIR=%s" % dest])
        self.assertTrue(os.stat(os.path.join(dest, "bin", "bongos-headless")).st_mode & stat.S_IXUSR)

    @unittest.skipUnless(shutil.which("cc") and shutil.which("llvm-objcopy"), "needs cc and llvm-objcopy")
    def test_bundle_without_a_version_uses_the_dev_names(self):
        env = bundle_env(self.root)
        bins = os.path.join(self.root, "bins")
        out = os.path.join(self.root, "out")
        subprocess.run([STUBS, bins], env=env, check=True, capture_output=True, timeout=120)
        os.makedirs(out)
        stale = archive_name("1.2.3")
        with open(os.path.join(out, stale), "w") as handle:
            handle.write("old")
        env.update(BONGOS_BUNDLE_BIN_DIR=bins)
        result = subprocess.run([BUNDLE, "--out", out], env=env, capture_output=True, text=True, timeout=600)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        app = "bongos-linux-%s.tar.gz" % ARCH
        headless = "bongos-headless-linux-%s.tar.gz" % ARCH
        self.assertEqual(sorted(os.listdir(out)), sorted(["SHA256SUMS", app, headless]))
        with open(os.path.join(out, "SHA256SUMS")) as handle:
            self.assertEqual([line.split("  ")[1] for line in handle.read().splitlines()], [app, headless])
        with tarfile.open(os.path.join(out, headless)) as tar:
            tops = {name.split("/")[0] for name in tar.getnames()}
        self.assertEqual(len(tops), 1)
        self.assertRegex(tops.pop(), r"^bongos-headless-[0-9]+\.[0-9]+\.[0-9]+$")
        # The committed version names the archive's top directory but never reaches the build, so the
        # binaries of a dev bundle print the dev version line.
        self.assertEqual(set(cargo_env(self.root)), {"<unset>"})

    @unittest.skipUnless(shutil.which("cc") and shutil.which("llvm-objcopy"), "needs cc and llvm-objcopy")
    def test_bundle_with_an_empty_version_does_not_export_it(self):
        env = bundle_env(self.root)
        bins = os.path.join(self.root, "bins")
        out = os.path.join(self.root, "out")
        subprocess.run([STUBS, bins], env=env, check=True, capture_output=True, timeout=120)
        env.update(BONGOS_BUNDLE_BIN_DIR=bins, BONGOS_RELEASE_VERSION="")
        result = subprocess.run([BUNDLE, "--out", out], env=env, capture_output=True, text=True, timeout=600)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(set(cargo_env(self.root)), {"<unset>"})

    def test_bundle_refuses_a_version_with_a_leading_zero(self):
        env = bundle_env(self.root)
        for version in ["01.2.3", "1.02.3", "1.2.03", "1.2", "v1.2.3"]:
            with self.subTest(version=version):
                env.update(BONGOS_BUNDLE_BIN_DIR=os.path.join(self.root, "absent"), BONGOS_RELEASE_VERSION=version)
                out = os.path.join(self.root, "out")
                result = subprocess.run([BUNDLE, "--out", out], env=env, capture_output=True, text=True, timeout=120)
                self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
                # bundle-linux writes its messages to its log.
                with open(os.path.join(env["BONGOS_LOG_DIR"], "bundle-linux-latest.log")) as handle:
                    self.assertIn("BONGOS_RELEASE_VERSION must be X.Y.Z, got `%s`" % version, handle.read())


def cargo_env(work):
    """What each `cargo` call of a bundle run in <work> inherited (see bundle_env)."""
    with open(os.path.join(work, "cargo-env")) as handle:
        return handle.read().splitlines()


if __name__ == "__main__":
    unittest.main()
