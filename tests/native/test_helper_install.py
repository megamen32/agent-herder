"""Acceptance proof for installer-managed helper registration and updates."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]


@unittest.skipUnless(sys.platform == "linux", "Linux helper installer")
class HelperInstallAcceptance(unittest.TestCase):
    def test_registers_and_updates_helpers_outside_tmp(self):
        # The installer deliberately rejects temporary release roots. Keep the
        # fixture below HOME, like the real per-user installation authority.
        with tempfile.TemporaryDirectory(prefix="herder-helper-install-", dir=Path.home()) as folder:
            root = Path(folder)
            home = root / "herder-home"
            config = root / "config"
            bin_dir = root / "bin"
            releases = root / "releases"
            for path in (home, config, bin_dir, releases):
                path.mkdir()

            systemctl = bin_dir / "systemctl"
            systemctl.write_text('''#!/bin/sh
set -eu
[ "$1" = --user ]
[ "$2" = daemon-reload ]
printf '%s\n' "$*" >> "$HERDER_SYSTEMCTL_LOG"
''')
            systemctl.chmod(0o700)

            def release(name: str, marker: str) -> Path:
                path = releases / name
                units = path / "helpers" / "units"
                units.mkdir(parents=True)
                (units / "herder-helper-fixture.service").write_text(
                    "# Managed by Agent Herder: helper unit\n"
                    "[Unit]\nDescription=Fixture helper\n"
                    f"X-Release={marker}\n"
                )
                return path

            first = release("one", "one")
            second = release("two", "two")
            unmanaged = config / "systemd" / "user" / "herder-helper-local.service"
            unmanaged.parent.mkdir(parents=True)
            unmanaged.write_text("local unit, never replace\n")
            env = {
                **os.environ,
                "HOME": str(root),
                "PATH": f"{bin_dir}:{os.environ['PATH']}",
                "XDG_CONFIG_HOME": str(config),
                "AGENT_HERDER_HOME": str(home),
                "HERDER_SYSTEMCTL_LOG": str(root / "systemctl.log"),
            }
            command = ["sh", str(ROOT / "scripts/install.sh"), "--helpers-from"]

            subprocess.run([*command, str(first)], env=env, check=True, capture_output=True, text=True)
            unit = config / "systemd" / "user" / "herder-helper-fixture.service"
            release_link = config / "agent-herder" / "helpers" / "release"
            self.assertEqual(unit.read_text().split("X-Release=", 1)[1].strip(), "one")
            self.assertEqual(release_link.resolve(), (first / "helpers").resolve())
            self.assertNotIn("/tmp", str(release_link.resolve()))
            self.assertEqual(unmanaged.read_text(), "local unit, never replace\n")

            subprocess.run([*command, str(second)], env=env, check=True, capture_output=True, text=True)
            self.assertEqual(unit.read_text().split("X-Release=", 1)[1].strip(), "two")
            self.assertEqual(release_link.resolve(), (second / "helpers").resolve())
            self.assertNotIn("/tmp", str(release_link.resolve()))
            self.assertEqual(unmanaged.read_text(), "local unit, never replace\n")
            self.assertNotIn("/tmp", unit.read_text())
            self.assertEqual(
                (root / "systemctl.log").read_text().splitlines(),
                ["--user daemon-reload", "--user daemon-reload"],
            )


if __name__ == "__main__":
    unittest.main()
