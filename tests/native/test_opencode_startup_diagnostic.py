import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch
from urllib.error import URLError

import opencode_recovery_stand as stand


class OpenCodeStartupDiagnosticTest(unittest.TestCase):
    def test_child_exit_reports_status_and_combined_output_tail(self):
        with tempfile.TemporaryDirectory() as root:
            directory = Path(root)
            binary = directory / "fixture-child"
            binary.write_text(
                "#!/bin/sh\n"
                "printf 'old-line\\n'\n"
                "i=0; while [ \"$i\" -lt 40 ]; do printf 'tail-%s\\n' \"$i\"; i=$((i+1)); done\n"
                "printf 'fixture stdout\\n'\n"
                "printf 'fixture stderr\\n' >&2\n"
                "exit 3\n"
            )
            binary.chmod(0o700)
            with patch.object(stand, "api", side_effect=URLError("synthetic not ready")):
                with self.assertRaises(RuntimeError) as failed:
                    with stand.opencode(binary, directory, "http://127.0.0.1:0", {"PATH": os.defpath}, directory / "fixture.log"):
                        self.fail("exited child unexpectedly became ready")
            message = str(failed.exception)
            self.assertIn("exit code 3", message)
            self.assertIn("fixture stdout", message)
            self.assertIn("fixture stderr", message)
            self.assertIn("tail-39", message)
            self.assertNotIn("old-line", message)
            self.assertNotIn("tail-0\n", message)
            self.assertNotIn("tail-1\n", message)
            self.assertIn("tail-2\n", message)
