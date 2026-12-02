#!/usr/bin/env python3
"""Unit tests for fork-analyze.py's duplicate detection."""
import os
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import importlib.util

spec = importlib.util.spec_from_file_location(
    "fork_analyze", os.path.join(os.path.dirname(os.path.abspath(__file__)), "fork-analyze.py")
)
fork_analyze = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fork_analyze)


class DuplicateDetectionTest(unittest.TestCase):
    def _write(self, tmp, name, body):
        with open(os.path.join(tmp, name), "w") as fh:
            fh.write(body)

    def test_shared_values_are_reported_as_duplicates(self):
        """The expected failure signature: forks that mint identical values."""
        with tempfile.TemporaryDirectory() as tmp:
            same = "GEN 5 uuid=11111111-2222-3333-4444-555555555555 urand=" + "ab" * 16 + "\n"
            for i in range(1, 4):
                self._write(tmp, f"fork-{i:02d}.txt", same)
            result = fork_analyze.analyze(tmp, 3)
            self.assertEqual(result["with_data"], 3)
            self.assertEqual(len(result["per"]["uuid"]), 1)
            # Every value collided across all three forks: one uuid key, one
            # urand key, so exactly two duplicated values.
            self.assertEqual(
                result["per"]["uuid"]["11111111-2222-3333-4444-555555555555"], 3
            )
            self.assertEqual(fork_analyze.report(result), 2)

    def test_distinct_values_report_no_duplicates(self):
        with tempfile.TemporaryDirectory() as tmp:
            for i in range(1, 4):
                body = (
                    f"GEN {i} uuid={i}{i}{i}{i}{i}{i}{i}{i}-1111-2222-3333-444444444444"
                    f" urand={i:032x}\n"
                )
                self._write(tmp, f"fork-{i:02d}.txt", body)
            result = fork_analyze.analyze(tmp, 3)
            self.assertEqual(result["with_data"], 3)
            self.assertEqual(fork_analyze.report(result), 0)

    def test_shared_identity_fields_are_detected(self):
        """boot_id/machine_id/mac/ip constant across forks = inherited state."""
        with tempfile.TemporaryDirectory() as tmp:
            for i in range(1, 4):
                body = (
                    f"GEN {i} crng=seeded uuid={i:08d}-1111-2222-3333-555555555555"
                    f" urand={i:032x} boot_id=shared-boot machine_id=shared-mid"
                    f" mac=aa:fc:0a:2a:00:02 ip=10.42.0.2/16 prng=0.5\n"
                )
                self._write(tmp, f"fork-{i:02d}.txt", body)
            result = fork_analyze.analyze(tmp, 3)
            for key in ("boot_id", "machine_id", "mac", "ip"):
                self.assertEqual(
                    len(result["per"][key]), 1, f"{key} should be a single shared value"
                )
            # prng is sampled per iteration and identical, so it must show as
            # duplicated rather than shared (it is a stream position, not an id).
            self.assertGreaterEqual(len(result["per"]["prng"]), 1)

    def test_empty_fork_files_are_ignored(self):
        """A fork that never started must not be counted as sampled."""
        with tempfile.TemporaryDirectory() as tmp:
            self._write(tmp, "fork-01.txt", "")
            self._write(tmp, "fork-02.txt", "GEN 1 uuid=aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee urand=" + "cd" * 16 + "\n")
            result = fork_analyze.analyze(tmp, 2)
            self.assertEqual(result["with_data"], 1)
            self.assertEqual(fork_analyze.report(result), 0)


if __name__ == "__main__":
    unittest.main()
