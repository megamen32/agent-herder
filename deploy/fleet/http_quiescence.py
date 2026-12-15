"""Evidence required before changing the managed HTTP release."""
import os
from pathlib import Path
import socket


def unit_may_be_stopped(status: dict[str, str], cgroup_v2: bool) -> bool:
    return (
        cgroup_v2
        and status.get("LoadState") == "loaded"
        and status.get("TriggeredBy") == ""
        and (
            bool(status.get("ControlGroup", ""))
            or (status.get("ActiveState"), status.get("MainPID"))
            in {("inactive", "0"), ("failed", "0")}
        )
    )


def unit_is_stopped(status: dict[str, str], cgroup_v2: bool) -> bool:
    return (unit_may_be_stopped(status, cgroup_v2)
            and status.get("MainPID") == "0"
            and (status.get("ActiveState") == "inactive"
                 or (status.get("ActiveState"), status.get("Result")) == ("failed", "timeout")))


def confirm_stopped(after: dict[str, str], previous_group: str, cgroup_root: Path,
                    ports: tuple[int, ...]) -> None:
    groups = {previous_group, after.get("ControlGroup", "")} - {""}
    if (not unit_is_stopped(after, (cgroup_root / "cgroup.controllers").is_file())
            or (after["ActiveState"] == "failed" and (not groups or not ports))):
        raise ValueError("unit_not_stoppable")
    for name in groups:
        path = cgroup_root / name.lstrip("/") / "cgroup.events"
        try:
            events = path.read_text().splitlines()
        except FileNotFoundError:
            # A removed cgroup cannot contain descendants.
            if path.parent.exists():
                raise ValueError("unit_not_stoppable")
        else:
            if "populated 0" not in events:
                raise ValueError("unit_not_stoppable")
    for port in set(ports):
        if type(port) is not int or not 1 <= port <= 65535:
            raise ValueError("unit_port_invalid")
        # Match the loopback listener. TIME_WAIT alone must not block a restart.
        with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as probe:
            probe.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
            try:
                probe.bind(("127.0.0.1", port))
                probe.listen(1)
            except OSError as error:
                raise ValueError("unit_port_unavailable") from error


def release_state(paths: dict[str, Path]) -> tuple[bytes, bytes | None, str | None]:
    link = paths["current"]
    if not link.is_symlink() and link.exists():
        raise ValueError("rust_current_link_invalid")
    dropin = paths["dropin"]
    return (paths["config"].read_bytes(), dropin.read_bytes() if dropin.exists() else None,
            os.readlink(link) if link.is_symlink() else None)


def require_unchanged(paths, expected) -> None:
    if release_state(paths) != expected:
        raise RuntimeError("current_release_changed")


def rollback_quiescence_action(quiesced: bool, stop_attempted: bool, candidate_started: bool) -> str:
    if candidate_started:
        return "stop_candidate"
    if quiesced:
        return "restore"
    if stop_attempted:
        return "confirm_previous_stop"
    return "unchanged"
