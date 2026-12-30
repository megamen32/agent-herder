"""The project-files.toml rule reader used by the Cargo cache sweeper.

Imported from the host project-files-sweep program; no cleanup entry point.
"""
import re
from dataclasses import dataclass
from fnmatch import fnmatchcase

try:
    import tomllib
except ModuleNotFoundError:  # Python 3.10 support
    import tomli as tomllib

FILE_NAME = "project-files.toml"
# "always" still waits a day: something idle for a day is not work in progress.
ALWAYS_IDLE_SECONDS = 24 * 3600
TTL = re.compile(r"([1-9][0-9]*)([hd])")
UNIT_SECONDS = {"h": 3600, "d": 86400}


# --- pure decisions ---------------------------------------------------------

@dataclass(frozen=True)
class Rules:
    never: tuple = ()
    ttl: tuple = ()  # (pattern parts, seconds)


def split_pattern(text):
    """Path parts of a relative pattern, or ValueError."""
    if not isinstance(text, str):
        raise ValueError(f"path must be text: {text!r}")
    parts = text.rstrip("/").split("/")
    if text.startswith(("/", "~")) or any(p in ("", ".", "..", "**") for p in parts):
        raise ValueError(f"path must stay inside the project: {text!r}")
    return tuple(parts)


def ttl_seconds(text):
    match = TTL.fullmatch(text) if isinstance(text, str) else None
    if not match:
        raise ValueError(f"ttl must look like 12h or 14d: {text!r}")
    return int(match[1]) * UNIT_SECONDS[match[2]]


def parse_rules(data):
    """Rules from parsed TOML. Anything unexpected is an error, so nothing is cleaned."""
    if data.get("version") != 1:
        raise ValueError("version must be 1")
    clean = data.get("clean", {})
    if not isinstance(clean, dict):
        raise ValueError("clean must be a table")
    unknown = set(clean) - {"always", "never", "ttl"}
    if unknown:
        raise ValueError(f"unknown keys in clean: {sorted(unknown)}")
    always, never, ttl = clean.get("always", []), clean.get("never", []), clean.get("ttl", {})
    if not isinstance(always, list) or not isinstance(never, list) or not isinstance(ttl, dict):
        raise ValueError("always and never must be lists, ttl a table")
    return Rules(
        never=tuple(split_pattern(p) for p in never),
        ttl=tuple([(split_pattern(p), ALWAYS_IDLE_SECONDS) for p in always]
                  + [(split_pattern(p), ttl_seconds(t)) for p, t in ttl.items()]),
    )


def _prefix_matches(pattern, parts):
    return all(fnmatchcase(part, pat) for pat, part in zip(pattern, parts))


def protected(path, never):
    """True when `path` is, lies in, or contains something listed in never."""
    parts = tuple(path.split("/"))
    return any(_prefix_matches(pattern, parts) for pattern in never)
