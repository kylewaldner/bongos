#!/usr/bin/env python3
"""Self-test of require_space in script/bongos/lib.sh (standard library only)."""
import os
import subprocess
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
SCRIPTS = os.path.dirname(HERE)
MARKER = "bongos: disk below floor:"


def run_require_space(floor, with_log=False):
    with tempfile.TemporaryDirectory() as target, tempfile.TemporaryDirectory() as workspace:
        env = dict(os.environ)
        env.update(
            BONGOS_WORKSPACE=workspace,
            CARGO_TARGET_DIR=target,
            BONGOS_NO_MOLD="1",
            BONGOS_HARD_FREE_GIB=floor,
        )
        for name in ("BONGOS_TMPDIR", "BONGOS_SMOKE_SCRATCH", "BONGOS_LOG_DIR", "BONGOS_LOG_ACTIVE"):
            env.pop(name, None)
        if with_log:
            env["BONGOS_LOG_DIR"] = os.path.join(workspace, "logs")
        init = 'log_init selftest\n' if with_log else ""
        script = f'. "{SCRIPTS}/env.sh"\n. "{SCRIPTS}/lib.sh"\n{init}require_space\n'
        return subprocess.run(
            ["bash", "-c", script], env=env, capture_output=True, text=True
        )


class RequireSpaceTest(unittest.TestCase):
    def test_below_floor_returns_75_with_marker(self):
        result = run_require_space("999999")
        self.assertEqual(result.returncode, 75, result.stderr)
        self.assertTrue(result.stderr.startswith(MARKER), result.stderr)
        self.assertIn("floor 999999 GB", result.stderr)

    def test_marker_reaches_the_real_stderr_after_log_init(self):
        # Real scripts call log_init first, which sends stderr to the log file.
        result = run_require_space("999999", with_log=True)
        self.assertEqual(result.returncode, 75, result.stderr)
        self.assertIn(MARKER, result.stderr)

    def test_floor_zero_passes(self):
        result = run_require_space("0")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotIn(MARKER, result.stderr)


if __name__ == "__main__":
    unittest.main()
