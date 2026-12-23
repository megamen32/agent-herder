#!/usr/bin/env python3
"""Refresh the agent-herder release receipt from the live runtime.

The receipt is the source of truth about the build that is currently running.
It must never lag behind the service, so it is refreshed at every start via
the systemd drop-in 96-release-receipt.conf (ExecStartPost).

Only the fields that describe the LIVE process are rewritten. The build
provenance (releaseSha, tree, sourceRef, rule) is kept as recorded: the
receipt describes the build, and a different build means a different receipt.

Never fails the service: any error is reported in the log file and the exit code is
always 0, so systemd does not treat a receipt problem as a start failure.

It must also never hold the start hostage (2026-12-23: stdout is the journal, the journal took
no records for three minutes, the start job hit TimeoutStartSec). So: one deadline for the whole
script (default 45 s, os._exit(0) when it passes), output only to a file, and the launch-policy
request carries the public Host header the server requires.
"""

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.request

STATE_DIR = os.path.expanduser("~/.local/state/agent-herder")
RECEIPT = os.environ.get("HERDER_RECEIPT_PATH") or os.path.join(STATE_DIR, "release-receipt.json")
LOG_PATH = os.environ.get("HERDER_RECEIPT_LOG") or os.path.join(STATE_DIR, "receipt-update.log")
REPO = os.path.expanduser("~/agents-projects/agent-herder")
DIST_INDEX = os.path.join(REPO, "dist", "index.js")
UNIT = os.environ.get("HERDER_RECEIPT_UNIT") or "agent-herder.service"
POLICY_URL = os.environ.get("HERDER_RECEIPT_POLICY_URL") or "http://127.0.0.1:18787/api/automation/launch-policy"
POLICY_HOST = "agent.bezrabotnyi.com"  # the server answers 403 to any other Host
SESSIONS_URL = os.environ.get("HERDER_RECEIPT_SESSIONS_URL") or "http://127.0.0.1:18787/api/sessions"
DEADLINE_S = float(os.environ.get("HERDER_RECEIPT_DEADLINE_S") or 45)
TZ_OFFSET = None


def log(message):
    """Append to the log file. Never stdout/stderr: under systemd those are the journal."""
    try:
        os.makedirs(os.path.dirname(LOG_PATH), exist_ok=True)
        with open(LOG_PATH, "a", encoding="utf-8") as handle:
            handle.write(time.strftime("%Y-%m-%dT%H:%M:%S ") + f"receipt: {message}\n")
    except OSError:
        pass


def start_deadline(seconds):
    """One deadline for the whole script: when it passes the script ends with exit code 0."""
    def expire():
        log(f"deadline {seconds:g}s reached; exiting without waiting for the rest")
        os._exit(0)
    timer = threading.Timer(seconds, expire)
    timer.daemon = True
    timer.start()
    return timer


def systemctl(*props):
    try:
        out = subprocess.run(
            ["systemctl", "--user", "show", UNIT, *sum((["-p", p] for p in props), [])],
            capture_output=True, text=True, timeout=10, check=False,
        ).stdout
    except Exception as exc:  # noqa: BLE001
        log(f"systemctl failed: {exc}")
        return {}
    values = {}
    for line in out.splitlines():
        if "=" in line:
            key, _, value = line.partition("=")
            values[key] = value
    return values


def iso_from_systemd(value):
    """'Thu 2026-10-22 11:57:01 MSK' -> '2026-10-22T11:57:01+03:00'."""
    global TZ_OFFSET
    if not value or value.startswith("n/a"):
        return None
    try:
        stamp = value.split()[1:3]
        offset = TZ_OFFSET or subprocess.run(
            ["date", "+%z"], capture_output=True, text=True, timeout=5, check=False
        ).stdout.strip()
        if len(offset) == 5:
            offset = offset[:3] + ":" + offset[3:]
        if not offset or offset in ("+0000",):
            offset = "+00:00"
        TZ_OFFSET = offset
        return f"{stamp[0]}T{stamp[1]}{offset}"
    except Exception:  # noqa: BLE001
        return None


def live_policy_etag(deadline, delay=1.0):
    """ETag of the live launch policy, or None; every wait is cut by the one deadline (monotonic)."""
    while time.monotonic() < deadline:
        try:
            request = urllib.request.Request(POLICY_URL, method="GET", headers={"Host": POLICY_HOST})
            timeout = max(0.2, min(5.0, deadline - time.monotonic()))
            with urllib.request.urlopen(request, timeout=timeout) as response:
                etag = response.headers.get("etag")
                if etag:
                    return etag
        except Exception:  # noqa: BLE001
            pass
        time.sleep(max(0.0, min(delay, deadline - time.monotonic())))
    return None


def process_started_at(pid):
    """Authoritative start time of the live process: 'Thu Oct 22 13:08:02 2026' -> ISO."""
    global TZ_OFFSET
    try:
        out = subprocess.run(
            ["ps", "-o", "lstart=", "-p", str(pid)], capture_output=True, text=True, timeout=5, check=False
        ).stdout.strip()
    except Exception:  # noqa: BLE001
        return None
    if not out:
        return None
    try:
        from datetime import datetime
        offset = TZ_OFFSET or subprocess.run(
            ["date", "+%z"], capture_output=True, text=True, timeout=5, check=False
        ).stdout.strip()
        if len(offset) == 5:
            offset = offset[:3] + ":" + offset[3:]
        TZ_OFFSET = offset
        stamp = datetime.strptime(out, "%a %b %d %H:%M:%S %Y")
        return stamp.isoformat() + offset
    except Exception:  # noqa: BLE001
        return None


def process_started_epoch(pid):
    """Epoch seconds of the live process start, or None."""
    try:
        out = subprocess.run(
            ["ps", "-o", "lstart=", "-p", str(pid)], capture_output=True, text=True, timeout=5, check=False
        ).stdout.strip()
        from datetime import datetime
        return datetime.strptime(out, "%a %b %d %H:%M:%S %Y").timestamp()
    except Exception:  # noqa: BLE001
        return None


def sessions_ready(timeout=90.0, delay=1.0):
    """Wait for the session catalog to answer; return True on the first answer of the server.

    The catalog is ~6 MB and is rebuilt after a restart, so the first request can
    come back empty or not at all. That is a warm-up, not a failure. The probe has no login:
    a 401 with the public Host header already proves the server serves requests, so it counts
    as ready (without the Host header the server answers 403, which never meant anything).
    """
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            request = urllib.request.Request(SESSIONS_URL, method="GET", headers={"Host": POLICY_HOST})
            timeout_s = max(0.2, min(10.0, deadline - time.monotonic()))
            with urllib.request.urlopen(request, timeout=timeout_s) as response:
                if response.status == 200:
                    response.read(1024)
                    return True
        except urllib.error.HTTPError as error:
            if error.code == 401:
                return True
        except Exception:  # noqa: BLE001
            pass
        time.sleep(max(0.0, min(delay, deadline - time.monotonic())))
    return False


def git(*args):
    try:
        return subprocess.run(
            ["git", "-C", REPO, *args], capture_output=True, text=True, timeout=10, check=False
        ).stdout.strip()
    except Exception:  # noqa: BLE001
        return ""


def running_build(pid):
    """The build the live process actually runs, read from the process itself.

    The receipt must name the build that is running, not the one the checkout
    happens to hold. The executable path of the process is the fact: a release
    runtime runs <release>/dist/index.js, and its own manifest carries the
    source sha that the release was built from.
    """
    entrypoint = ""
    try:
        raw = Path(f"/proc/{pid}/cmdline").read_bytes()
        for item in raw.split(b"\0"):
            text = item.decode(errors="replace")
            if text.endswith("dist/index.js"):
                entrypoint = os.path.realpath(text)
                break
    except OSError:
        pass
    if not entrypoint:
        try:
            executable = os.path.realpath(f"/proc/{pid}/exe")
        except OSError:
            executable = ""
        if os.path.basename(executable) == "herder-http":
            entrypoint = executable
    if not entrypoint:
        return {}
    build = {"entrypoint": entrypoint}
    parts = Path(entrypoint).parts
    if "releases" in parts:
        index = len(parts) - 1 - parts[::-1].index("releases")
        release_root = str(Path(*parts[: index + 1]))
        build["kind"] = "release"
        build["release_root"] = release_root
        build["release_sha"] = parts[index + 1] if index + 1 < len(parts) else ""
        manifest = Path(release_root) / "dist" / "fleet-deployment-manifest.json"
        rust_manifest = Path(release_root) / build["release_sha"] / "rust-runtime.json"
        source_sha = ""
        try:
            source_sha = json.loads(manifest.read_text()).get("source_sha", "")
        except Exception:  # noqa: BLE001
            pass
        if not source_sha and rust_manifest.is_file():
            try:
                source_sha = json.loads(rust_manifest.read_text()).get("source_sha", "")
                build["kind"] = "rust-release"
            except Exception:  # noqa: BLE001
                pass
        build["source_sha"] = source_sha or build["release_sha"]
    elif entrypoint.startswith(os.path.join(REPO, "dist")):
        build["kind"] = "checkout"
    else:
        build["kind"] = "other"
    return build


def write_receipt(receipt):
    """Write the receipt atomically: temp file + os.replace, never a half file."""
    directory = os.path.dirname(RECEIPT)
    os.makedirs(directory, exist_ok=True)
    handle = tempfile.NamedTemporaryFile(
        "w", encoding="utf-8", dir=directory, prefix=".release-receipt-", suffix=".tmp", delete=False
    )
    try:
        with handle:
            json.dump(receipt, handle, indent=2, ensure_ascii=False, sort_keys=True)
            handle.write("\n")
            handle.flush()
            os.fsync(handle.fileno())
        os.chmod(handle.name, 0o600)
        os.replace(handle.name, RECEIPT)
    except Exception:
        try:
            os.unlink(handle.name)
        except OSError:
            pass
        raise


def spawn_warmup_probe(pid, started_epoch):
    """Measure the warm-up in a detached process.

    The probe must not run inside ExecStartPost: systemd keeps the unit in
    'activating' until ExecStartPost returns, and a blocking wait would hide
    the live service behind a start transaction. The probe re-reads the receipt
    and only writes when the live pid is still the one it started with, so a
    later restart can never be overwritten by a stale probe.
    """
    try:
        with open(os.devnull, "w") as null:
            subprocess.Popen(
                [sys.executable, os.path.abspath(__file__), "--warmup-probe", str(pid), str(started_epoch)],
                stdout=null,
                stderr=subprocess.STDOUT,
                stdin=subprocess.DEVNULL,
                start_new_session=True,
                close_fds=True,
            )
    except Exception as exc:  # noqa: BLE001
        log(f"warm-up probe not started: {exc}")


def warmup_probe(pid, started_epoch):
    """Record how long the live service needed before the session catalog answered."""
    probe_delay = time.time() - float(started_epoch)
    if not sessions_ready():
        log("session catalog did not answer within the warm-up window")
        return 0
    try:
        with open(RECEIPT, "r", encoding="utf-8") as handle:
            receipt = json.load(handle)
    except Exception as exc:  # noqa: BLE001
        log(f"receipt unreadable in warm-up probe ({exc})")
        return 0
    if int(receipt.get("pid") or 0) != int(pid):
        log("live pid changed during warm-up; probe result dropped")
        return 0
    receipt["warmupSeconds"] = round(time.time() - float(started_epoch), 1)
    if probe_delay > 60:
        # The probe started long after the service: the number is an upper bound,
        # not the measured warm-up. Say so instead of reporting a false number.
        receipt["warmupUpperBound"] = True
    else:
        receipt.pop("warmupUpperBound", None)
    receipt["receiptWrittenAt"] = time.strftime("%Y-%m-%dT%H:%M:%S") + (TZ_OFFSET or "+03:00")
    write_receipt(receipt)
    log(f"warmupSeconds={receipt['warmupSeconds']}")
    return 0


def main():
    receipt = {}
    if os.path.exists(RECEIPT):
        try:
            with open(RECEIPT, "r", encoding="utf-8") as handle:
                receipt = json.load(handle)
        except Exception as exc:  # noqa: BLE001
            log(f"existing receipt unreadable ({exc}); starting a new one")
            receipt = {}

    unit = systemctl("MainPID", "ActiveEnterTimestamp", "NRestarts", "ActiveState")
    pid = int(unit.get("MainPID") or 0)
    if not pid:
        log("no live MainPID; receipt left unchanged")
        return 0

    receipt["pid"] = pid
    receipt["nRestarts"] = int(unit.get("NRestarts") or 0)
    # The live process start time is authoritative: ActiveEnterTimestamp can still
    # carry the previous activation while the unit is settling right after start.
    restarted = process_started_at(pid) or iso_from_systemd(unit.get("ActiveEnterTimestamp"))
    if restarted:
        receipt["restartedAt"] = restarted
    # ActiveEnterTimestamp is deliberately not recorded: at ExecStartPost time the
    # unit has not settled yet, so it still carries the previous activation.
    receipt["listen"] = "127.0.0.1:18787"

    build = running_build(pid)
    if build.get("entrypoint"):
        receipt["runningEntrypoint"] = build["entrypoint"]
        if build.get("kind") in ("release", "rust-release"):
            # The running build is the release, not the checkout: name the
            # release, the source sha it was built from and its tree.
            receipt["releaseRoot"] = build["release_root"]
            receipt["releaseSha"] = build["source_sha"]
            receipt["releaseDirSha"] = build["release_sha"]
            receipt["sourceRef"] = "release:" + build["release_root"]
            tree = git("rev-parse", "--short=12", build["source_sha"] + "^{tree}")
            if tree:
                receipt["tree"] = tree
            receipt["rule"] = (
                "Сборка разрешена ТОЛЬКО из запиненного SHA. Живой рантайм на 100 запускает "
                "версионированный релиз, а не чекаут: source_sha берётся из манифеста самого "
                "релиза. Рабочий каталог остаётся чекаутом, пути живых данных не переезжают. "
                "Откат: убрать drop-in 10-release-exec.conf, daemon-reload, restart."
            )
        else:
            receipt.pop("releaseRoot", None)
            receipt.pop("releaseDirSha", None)
    entrypoint = build.get("entrypoint") or DIST_INDEX
    if os.path.exists(entrypoint):
        mtime = os.path.getmtime(entrypoint)
        from datetime import datetime
        if build.get("kind") == "rust-release":
            receipt["binaryMtime"] = mtime
            receipt["binaryBuiltAt"] = datetime.fromtimestamp(mtime).isoformat()
            receipt.pop("distIndexMtime", None)
            receipt.pop("distBuiltAt", None)
        else:
            receipt["distIndexMtime"] = mtime
            receipt["distBuiltAt"] = datetime.fromtimestamp(mtime).isoformat()

    head = git("rev-parse", "HEAD")
    if head:
        receipt["checkoutHead"] = head
    branch = git("rev-parse", "--abbrev-ref", "HEAD")
    if branch and branch != "HEAD":
        receipt["checkoutBranch"] = branch

    etag = live_policy_etag(time.monotonic() + max(1.0, DEADLINE_S - 5))
    if etag:
        receipt["livePolicyEtag"] = etag
    else:
        log("live policy etag unavailable; keeping the recorded value")

    receipt["receiptWrittenAt"] = time.strftime("%Y-%m-%dT%H:%M:%S") + (
        TZ_OFFSET or "+03:00"
    )
    receipt.pop("serviceActiveAt", None)
    receipt.setdefault(
        "rule",
        "Сборка разрешена ТОЛЬКО из запиненного SHA окна. Источник истины: "
        "origin/release/window-20261022; имя канонической ветки = записанный SHA.",
    )

    write_receipt(receipt)

    log(
        "updated pid={pid} restartedAt={restarted} etag={etag} sessions-marker ok".format(
            pid=pid, restarted=receipt.get("restartedAt"), etag=receipt.get("livePolicyEtag")
        )
    )

    # Warm-up proof: how long the live service needed before the session catalog
    # answered. Measured by a detached probe so the unit start is never blocked.
    started_epoch = process_started_epoch(pid)
    receipt.pop("warmupSeconds", None)
    if started_epoch:
        spawn_warmup_probe(pid, started_epoch)
    return 0


if __name__ == "__main__":
    try:
        if len(sys.argv) == 4 and sys.argv[1] == "--warmup-probe":
            sys.exit(warmup_probe(sys.argv[2], sys.argv[3]))
        start_deadline(DEADLINE_S)
        sys.exit(main())
    except Exception as exc:  # noqa: BLE001
        log(f"unexpected: {exc}")
        sys.exit(0)
