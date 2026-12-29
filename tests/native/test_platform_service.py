"""Platform service plans stay visible and windowless on Windows."""
from pathlib import Path
import subprocess
import sys
import unittest


ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / 'scripts' / 'platform_service.py'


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


if __name__ == '__main__':
    unittest.main()
