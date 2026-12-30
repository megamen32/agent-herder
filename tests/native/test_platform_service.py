"""Platform service plans stay visible and windowless on Windows."""
from pathlib import Path
import importlib.util
import os
import subprocess
import sys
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
