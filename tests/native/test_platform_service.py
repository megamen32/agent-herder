"""Platform service plans stay visible and windowless on Windows."""
from pathlib import Path
import importlib.util
import os
import subprocess
import sys
import tempfile
import unittest
import unittest.mock


ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / 'scripts' / 'platform_service.py'
SPEC = importlib.util.spec_from_file_location('platform_service', SCRIPT)
MODULE = importlib.util.module_from_spec(SPEC)
assert SPEC and SPEC.loader
SPEC.loader.exec_module(MODULE)


class PlatformService(unittest.TestCase):
    def test_windows_dry_run_prints_hidden_logon_task(self):
        result = subprocess.run(
            [sys.executable, str(SCRIPT), 'install', '--dry-run', '--platform', 'windows',
             '--windows-dir', r'C:\Users\owner\AppData\Local\AgentHerder', '--distro', 'Ubuntu'],
            capture_output=True, text=True, check=True)
        self.assertIn('Task: Agent Herder WSL', result.stdout)
        self.assertIn(
            r'Action: wscript.exe //B //Nologo "C:\Users\owner\AppData\Local\AgentHerder\hidden.vbs" "C:\Users\owner\AppData\Local\AgentHerder\hold-wsl.cmd"',
            result.stdout)
        self.assertNotIn('powershell.exe', result.stdout)

    def test_wsl_update_restarts_the_running_user_service_without_a_visible_task(self):
        # Mock only; the current link already points at the new release, but
        # an active systemd unit is still running the previous release.
        running = "previous"
        calls = []

        def run(argv, *, check):
            nonlocal running
            self.assertTrue(check)
            calls.append(argv)
            if argv == ["systemctl", "--user", "restart", MODULE.SERVICE]:
                running = "current"
            # enable --now does not restart an already running unit.
            return subprocess.CompletedProcess(argv, 0)

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            home = root / "install"
            user = root / "user"
            windows = root / "windows"
            with unittest.mock.patch.dict(MODULE.os.environ, {"WSL_DISTRO_NAME": "Ubuntu"}), \
                 unittest.mock.patch.object(MODULE.Path, "home", return_value=user), \
                 unittest.mock.patch.object(MODULE, "windows_local_appdata", return_value=r"C:\Users\owner\AgentHerder"), \
                 unittest.mock.patch.object(MODULE, "wsl_path", return_value=windows), \
                 unittest.mock.patch.object(MODULE.subprocess, "run", side_effect=run):
                MODULE.install_wsl(home)
            self.assertEqual(running, "current")
            self.assertEqual(calls[:3], [
                ["systemctl", "--user", "daemon-reload"],
                ["systemctl", "--user", "enable", MODULE.SERVICE],
                ["systemctl", "--user", "restart", MODULE.SERVICE],
            ])
            self.assertEqual(calls[3], [
                "schtasks.exe", "/Create", "/TN", MODULE.TASK, "/SC", "ONLOGON",
                "/TR", MODULE.windows_plan(r"C:\Users\owner\AgentHerder")["action"], "/F",
            ])
            self.assertTrue((windows / "hidden.vbs").is_file())
            self.assertTrue((windows / "hold-wsl.cmd").is_file())

    def test_wsl_unit_persists_the_installation_environment(self):
        environment = {'PATH': '/usr/local/bin:/usr/bin:/bin',
                       'AGENT_HERDER_CODEX_EXECUTABLE': '/opt/codex/bin/codex',
                       'AGENT_HERDER_MAIL_HOME': '/home/owner/mail'}
        with unittest.mock.patch.dict(os.environ, environment):
            unit = MODULE.systemd_unit(Path('/home/owner/agent-herder'), '/usr/bin/python3')
        self.assertIn('Environment=PATH="/usr/local/bin:/usr/bin:/bin"', unit)
        self.assertIn('Environment=AGENT_HERDER_CODEX_EXECUTABLE="/opt/codex/bin/codex"', unit)
        self.assertIn('Environment=AGENT_HERDER_MAIL_HOME="/home/owner/mail"', unit)


if __name__ == '__main__':
    unittest.main()
