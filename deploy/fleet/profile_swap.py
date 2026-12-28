"""Edge of the owner-profile swap: operator flags and the facts read from the named profile files.

The decision stays in ``http_process_pair`` (pure); this module only reads the files once and hands over
plain values. A swap needs a private regular file, a content-addressed name and the same instance as the old one.
"""
from __future__ import annotations

import hashlib
import json
import os
from pathlib import Path
import re
import stat

import http_process_pair as pair

CONTENT_NAME = re.compile(r"profile-[a-z0-9][a-z0-9-]*-([0-9a-f]{64})\.json")


def add_arguments(parser) -> None:
    parser.add_argument("--add-owner-profile", dest="add_owner_profiles", action="append", type=Path)
    parser.add_argument("--swap-owner-profile", dest="swap_owner_profiles", action="append", metavar="OLD=NEW",
                        help="replace one owner profile by a content-addressed one of the same instance (named pair only)")
    parser.add_argument("--drop-owner-profile", dest="drop_owner_profiles", action="append",
                        help="leave this owner profile out of the start; its files stay (named path only)")


def instance_of(data: bytes) -> str | None:
    owner = json.loads(data).get("owner")
    return owner.get("instance") if isinstance(owner, dict) else None


def read_private(path: str) -> bytes:
    try:
        info = os.lstat(path)
    except OSError as error:
        raise ValueError("process_pair_swap_profile_unreadable") from error
    if not stat.S_ISREG(info.st_mode) or info.st_uid != os.geteuid() or info.st_mode & 0o077:
        raise ValueError("process_pair_swap_profile_not_private")
    return Path(path).read_bytes()


def swap_facts(old: str, new: str) -> pair.ProfileSwap:
    old_data, new_data = read_private(old), read_private(new)
    named = CONTENT_NAME.fullmatch(Path(new).name)
    return pair.ProfileSwap(
        old, new,
        name_matches_content=bool(named) and named[1] == hashlib.sha256(new_data).hexdigest(),
        same_instance=instance_of(old_data) is not None and instance_of(old_data) == instance_of(new_data))


def allowances(args) -> tuple[list[str], list[pair.ProfileSwap], list[str]]:
    """What the operator explicitly allowed to differ in the owner-profile list: (appended, swapped, dropped)."""
    swaps = [swap_facts(old, new) for old, new in pair.parse_swaps(getattr(args, "swap_owner_profiles", None))]
    return pair.named_additions(args), swaps, list(getattr(args, "drop_owner_profiles", None) or [])
