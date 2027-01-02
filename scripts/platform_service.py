#!/usr/bin/env python3
"""Install the local cabinet as a user service on macOS or WSL."""
import argparse
import os
from pathlib import Path
import plistlib
import shlex
import subprocess
import sys


LABEL = 'com.megamen32.agent-herder'
SERVICE = 'agent-herder.service'
TASK = 'Agent Herder WSL'
SERVICE_ENV = ('PATH', 'AGENT_HERDER_CODEX_EXECUTABLE', 'AGENT_HERDER_LOCAL_PORT',
               'AGENT_HERDER_MESHD_SOCKET', 'AGENT_HERDER_MESHD_SERVICE_SOCKET',
               'AGENT_HERDER_MESHD_ALLOWED_PEERS', 'AGENT_HERDER_MAIL_HOME')


def forwarded_environment(environment=None):
    source = os.environ if environment is None else environment
    return {key: source[key] for key in SERVICE_ENV if key in source}


def launch_agent(home, python, environment=None):
    values = forwarded_environment(environment)
    values['AGENT_HERDER_HOME'] = str(home)
    return {
        'Label': LABEL,
        'ProgramArguments': [python, str(home / 'current' / 'start-local.py'), str(home)],
        'EnvironmentVariables': values,
        'RunAtLoad': True,
        'KeepAlive': True,
        'ProcessType': 'Interactive',
        'StandardOutPath': str(home / 'local' / 'herder-http.log'),
        'StandardErrorPath': str(home / 'local' / 'herder-http.log'),
    }


def systemd_unit(home, python, environment=None):
    lines = [
        '[Unit]',
        'Description=Agent Herder local cabinet',
        'After=default.target',
        '',
        '[Service]',
        'Type=simple',
        f'ExecStart={shlex.quote(python)} {shlex.quote(str(home / "current" / "start-local.py"))} {shlex.quote(str(home))}',
        'Restart=on-failure',
        'RestartSec=2',
    ]
    for key, value in forwarded_environment(environment).items():
        escaped = value.replace('\\', '\\\\').replace('"', '\\"')
        lines.append(f'Environment={key}="{escaped}"')
    lines.extend(['', '[Install]', 'WantedBy=default.target', ''])
    return '\n'.join(lines)


def windows_plan(windows_dir=r'%LOCALAPPDATA%\AgentHerder', distro='Ubuntu'):
    hidden = windows_dir.rstrip('\\/') + r'\hidden.vbs'
    script = windows_dir.rstrip('\\/') + r'\hold-wsl.cmd'
    action = f'wscript.exe //B //Nologo "{hidden}" "{script}"'
    return {'task': TASK, 'action': action, 'distro': distro}


def windows_files(distro):
    hold = (
        '@echo off\n'
        f'wsl.exe --distribution "{distro}" --exec bash -lc '
        '"systemctl --user start agent-herder.service; exec sleep infinity"\n'
    )
    hidden = (
        'Set shell = CreateObject("WScript.Shell")\n'
        'shell.Run "cmd.exe /d /c """ & WScript.Arguments(0) & """", 0, False\n'
    )
    return hold, hidden


def windows_local_appdata():
    raw = subprocess.check_output(['cmd.exe', '/c', 'echo %LOCALAPPDATA%'], text=True).strip()
    if not raw or '%' in raw:
        raise RuntimeError('Windows LOCALAPPDATA is unavailable from WSL')
    return raw.rstrip('\\/') + r'\AgentHerder'


def wsl_path(windows_path):
    return Path(subprocess.check_output(['wslpath', '-u', windows_path], text=True).strip())


def install_macos(home):
    (home / 'local').mkdir(mode=0o700, parents=True, exist_ok=True)
    folder = Path.home() / 'Library' / 'LaunchAgents'
    folder.mkdir(parents=True, exist_ok=True)
    plist = folder / f'{LABEL}.plist'
    plist.write_bytes(plistlib.dumps(launch_agent(home, sys.executable)))
    domain = f'gui/{os.getuid()}'
    subprocess.run(['launchctl', 'bootout', domain, str(plist)], check=False)
    subprocess.run(['launchctl', 'bootstrap', domain, str(plist)], check=True)
    subprocess.run(['launchctl', 'enable', f'{domain}/{LABEL}'], check=True)
    subprocess.run(['launchctl', 'kickstart', '-k', f'{domain}/{LABEL}'], check=True)
    print(f'Installed LaunchAgent {LABEL}; /health is http://127.0.0.1:{os.environ.get("AGENT_HERDER_LOCAL_PORT", "18787")}/health')


def install_wsl(home):
    (home / 'local').mkdir(mode=0o700, parents=True, exist_ok=True)
    unit_folder = Path.home() / '.config' / 'systemd' / 'user'
    unit_folder.mkdir(parents=True, exist_ok=True)
    (unit_folder / SERVICE).write_text(systemd_unit(home, sys.executable))
    subprocess.run(['systemctl', '--user', 'daemon-reload'], check=True)
    # A running unit keeps its old executable even after current is replaced.
    # restart also starts an inactive unit, so fresh installation starts once.
    subprocess.run(['systemctl', '--user', 'enable', SERVICE], check=True)
    subprocess.run(['systemctl', '--user', 'restart', SERVICE], check=True)

    windows_dir = windows_local_appdata()
    linux_dir = wsl_path(windows_dir)
    linux_dir.mkdir(parents=True, exist_ok=True)
    distro = os.environ.get('WSL_DISTRO_NAME', 'Ubuntu')
    hold, hidden = windows_files(distro)
    (linux_dir / 'hold-wsl.cmd').write_text(hold)
    (linux_dir / 'hidden.vbs').write_text(hidden)
    plan = windows_plan(windows_dir, distro)
    subprocess.run(['schtasks.exe', '/Create', '/TN', plan['task'], '/SC', 'ONLOGON',
                    '/TR', plan['action'], '/F'], check=True)
    print(f'Installed {SERVICE} and Windows task {plan["task"]}')
    print(f'Action: {plan["action"]}')


def dry_run(platform, windows_dir, distro):
    if platform == 'windows':
        plan = windows_plan(windows_dir, distro)
        print(f'Task: {plan["task"]}')
        print(f'Action: {plan["action"]}')
    elif platform == 'macos':
        print(f'LaunchAgent: {LABEL}')
    else:
        print(f'Service: {SERVICE}')


def main(argv=None):
    parser = argparse.ArgumentParser()
    parser.add_argument('command', choices=('install',))
    parser.add_argument('home', nargs='?', type=Path)
    parser.add_argument('--dry-run', action='store_true')
    parser.add_argument('--platform', choices=('macos', 'windows', 'wsl'), default='wsl')
    parser.add_argument('--windows-dir', default=r'%LOCALAPPDATA%\AgentHerder')
    parser.add_argument('--distro', default=os.environ.get('WSL_DISTRO_NAME', 'Ubuntu'))
    args = parser.parse_args(argv)
    if args.dry_run:
        dry_run(args.platform, args.windows_dir, args.distro)
        return 0
    if args.home is None:
        parser.error('install needs the Agent Herder home')
    if args.platform == 'macos' or sys.platform == 'darwin':
        install_macos(args.home)
    elif args.platform in ('wsl', 'windows'):
        install_wsl(args.home)
    else:
        raise RuntimeError('autostart is supported on macOS and WSL only')
    return 0


if __name__ == '__main__':
    try:
        raise SystemExit(main())
    except (OSError, subprocess.CalledProcessError, RuntimeError) as error:
        print(f'platform-service: {error}', file=sys.stderr)
        raise SystemExit(1)
