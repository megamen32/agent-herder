"""Per-device I/O observations for the build lease (Linux)."""
import json
import os
from pathlib import Path
import subprocess
import time


def cargo_probe(args):
    """Forward Cargo options that can change its choice of output directories."""
    front, options, env = [], [], {}
    args = iter(args)
    for arg in args:
        if arg == "--":
            break
        if arg.startswith("+") and not front:
            front.append(arg)
        flag, equal, value = arg.partition("=")
        if flag in ("-C", "--config", "-Z", "--manifest-path", "--target-dir"):
            value = value if equal else next(args, None)
            if value is None:
                return None
            if flag == "--target-dir":
                env["CARGO_TARGET_DIR"] = value
            else:
                (front if flag == "-C" else options).extend((flag, value))
    return [*front, "metadata", "--format-version", "1", "--no-deps", "--frozen", *options], env


def outputs(name, program, args, folder, env):
    if name != "cargo":
        return [folder]  # Best effort for tools without an output-directory probe.
    probe = cargo_probe(args)
    if probe is None:
        return []
    argv, override = probe
    try:
        # Cargo resolves workspace/config/env itself, including build-dir templates.
        result = subprocess.run([program, *argv], env={**env, **override}, capture_output=True,
                                check=True, timeout=3)
        metadata = json.loads(result.stdout)
        return [metadata["target_directory"], metadata.get("build_directory") or metadata["target_directory"]]
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError):
        return []


def device(path):
    """Find the backing device of an existing output or its nearest existing parent."""
    try:
        at = Path(path).resolve()
        while True:
            try:
                dev = at.stat().st_dev
                break
            except FileNotFoundError:
                if at == at.parent:
                    return None
                at = at.parent
        sysdev = Path(f"/sys/dev/block/{os.major(dev)}:{os.minor(dev)}").resolve(strict=True)
        # Activity on sibling partitions can also saturate the same physical disk.
        return (sysdev.parent if (sysdev / "partition").is_file() else sysdev) / "stat"
    except (OSError, RuntimeError, TypeError, ValueError):
        return None


def counters(text):
    """Completed reads+writes, cumulative read+write latency, and busy ms."""
    try:
        fields = [int(value) for value in text.split()]
        return fields[0] + fields[4], fields[3] + fields[7], fields[9]
    except (ValueError, IndexError):
        return None


def sample(devices):
    result = {}
    for dev in devices:
        if dev is not None:
            try:
                result[dev] = time.monotonic(), counters(dev.read_text())
            except OSError:
                pass
    return result


def load(before, after):
    """(util %, mean latency ms), or None for absent or invalid counters."""
    if not before or not after or before[1] is None or after[1] is None:
        return None
    elapsed = (after[0] - before[0]) * 1000
    count, latency, busy = (end - start for start, end in zip(before[1], after[1]))
    if elapsed <= 0 or min(count, latency, busy) < 0:
        return None
    return 100 * busy / elapsed, latency / count if count else None
