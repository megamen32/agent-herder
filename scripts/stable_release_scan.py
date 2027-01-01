#!/usr/bin/env python3
"""Public package and notes scan of the stable release workflow.

No secret, private address or personal data may leave in the first public stable package or its notes.
Patterns and pure scans live here; downloading the bundle is the thin edge.
"""
import collections
import hashlib
import pathlib
import re
import subprocess
import tarfile

import release_channel

ALLOWED_HOME_NAMES = {"runner", "user", "ubuntu", "test", "owner", "u", "me", "example", "vagrant", "node"}
SECRET_PATTERNS = [
    rb"gh[pousr]_[A-Za-z0-9]{20,}", rb"github_pat_[A-Za-z0-9_]{20,}",
    rb"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----", rb"AKIA[0-9A-Z]{16}", rb"ASIA[0-9A-Z]{16}",
    rb"xox[baprs]-[0-9A-Za-z-]{10,}", rb"sk-(?:ant-|proj-|svcacct-)[A-Za-z0-9_-]{20,}",
    rb"sk-[A-Za-z0-9]{20}T3BlbkFJ[A-Za-z0-9]{20}",
    rb"eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}",
]
PRIVATE_IP = re.compile(
    rb"(?<![\d.])(?:10\.\d{1,3}\.\d{1,3}\.\d{1,3}|192\.168\.\d{1,3}\.\d{1,3}"
    rb"|172\.(?:1[6-9]|2\d|3[01])\.\d{1,3}\.\d{1,3}|100\.(?:6[4-9]|[7-9]\d|1[01]\d|12[0-7])\.\d{1,3}\.\d{1,3}"
    rb"|169\.254\.\d{1,3}\.\d{1,3})(?![\d.])"
)
HOME_PATH = re.compile(rb"/(?:home|Users)/([A-Za-z0-9._-]+)")
PRIVATE_AUDIT = re.compile(rb"/var/lib/bezbrowser/[A-Za-z0-9._-]+/")
FREE_MAIL = re.compile(
    rb"[A-Za-z0-9._%+-]+@(?:gmail|googlemail|yandex|yahoo|hotmail|outlook|mail\.ru|inbox\.ru|proton\.me|protonmail)\.[A-Za-z]{2,}",
    re.I,
)
PHONE = re.compile(rb"(?<![\d.+])(?:\+7|8)[\s-]?\(?\d{3}\)?[\s-]?\d{3}[\s-]?\d{2}[\s-]?\d{2}(?!\d)")


def changes(data, text_only=False):
    """What a public file or notes text shows: secrets, private addresses, personal data."""
    hits = collections.Counter()
    for pattern in SECRET_PATTERNS:
        found = sum(1 for _ in re.finditer(pattern, data))
        if found:
            hits["secret"] += found
    found = sum(1 for _ in PRIVATE_IP.finditer(data))
    if found:
        hits["private address"] += found
    for match in HOME_PATH.finditer(data):
        if match.group(1).decode("ascii", "replace") not in ALLOWED_HOME_NAMES:
            hits["personal path"] += 1
    found = sum(1 for _ in PRIVATE_AUDIT.finditer(data))
    if found:
        hits["personal path"] += found
    found = sum(1 for _ in FREE_MAIL.finditer(data))
    if found:
        hits["personal email"] += found
    if text_only:
        found = sum(1 for _ in PHONE.finditer(data))
        if found:
            hits["personal phone"] += found
    return hits


def scan_notes(text):
    return changes(text.encode("utf-8"), text_only=True)


def scan_public_package(bundle, sha):
    """Errors found in a public release bundle, or an empty list."""
    errors, saw_sha = [], False
    try:
        with tarfile.open(bundle, "r:gz") as archive:
            for member in archive:
                if not member.isfile():
                    continue
                stream = archive.extractfile(member)
                data = stream.read(100 * 1024 * 1024 + 1) if stream else b""
                if len(data) > 100 * 1024 * 1024:
                    errors.append(f"{member.name}: file is too large to scan")
                    continue
                if member.name.endswith("/SOURCE_SHA"):
                    saw_sha = data.decode("utf-8", "replace").strip() == sha
                for category, count in changes(data, text_only=b"\0" not in data[:4096]).items():
                    errors.append(f"{member.name}: {category} x{count}")
    except (OSError, tarfile.TarError) as error:
        return [f"bundle unreadable: {type(error).__name__}"]
    if not saw_sha:
        errors.append("SOURCE_SHA does not name the candidate commit")
    return sorted(set(errors))


def _gh(args):
    done = subprocess.run(["gh", *args], capture_output=True, text=True, timeout=180)
    if done.returncode:
        raise RuntimeError(f"gh {' '.join(args[:3])}: {done.stderr.strip()[:300]}")


def fetch_dev_bundle(args, sha, folder):
    name = release_channel.bundle_name()
    out = folder / "dev"
    out.mkdir()
    try:
        _gh(["release", "download", "dev", "-R", args.repo, "--pattern", name + "*", "-D", str(out), "--clobber"])
        bundle = out / name
        if not bundle.is_file():
            return None
        sums = out / (name + ".sha256")
        if sums.is_file():
            wanted = sums.read_text().split()[0]
            if hashlib.sha256(bundle.read_bytes()).hexdigest() != wanted:
                return "dev bundle checksum mismatch"
        with tarfile.open(bundle, "r:gz") as archive:
            source = next((m for m in archive if m.name.endswith("/SOURCE_SHA")), None)
            if source is None or archive.extractfile(source).read().decode().strip() != sha:
                return None
        return bundle
    except (RuntimeError, OSError, tarfile.TarError):
        return None


def fetch_ci_bundle(args, sha, run_id, folder):
    inp, out = folder / "run", folder / "out"
    (inp / "bin").mkdir(parents=True, exist_ok=True)
    (inp / "web").mkdir(parents=True, exist_ok=True)
    out.mkdir()
    try:
        _gh(["run", "download", str(run_id), "-R", args.repo, "-n", "release-binaries", "-D", str(inp)])
        _gh(["run", "download", str(run_id), "-R", args.repo, "-n", "web-static", "-D", str(inp / "web")])
        archive = inp / "release-binaries.tar.zst"
        done = subprocess.run(["tar", "--zstd", "-C", str(inp / "bin"), "-xf", str(archive)], capture_output=True, text=True)
        if done.returncode:
            return "CI binaries could not be unpacked"
        if (inp / "bin" / "SOURCE_SHA").read_text().strip() != sha:
            return "CI binaries belong to another commit"
        marker = inp / "bin" / "VERSION"
        version = marker.read_text().strip() if marker.is_file() else "v0.0.0-scan"
        release_channel.pack(inp / "bin", inp / "web", version, sha, out)
        return out / release_channel.bundle_name()
    except (RuntimeError, OSError, ValueError) as error:
        return f"CI package unavailable: {type(error).__name__}"
