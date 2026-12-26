"""Release assembly and manifest helpers for packaging tests."""
import hashlib
import json
import os
import errno
import re
from pathlib import Path
import shutil
import stat
import subprocess
import sys
import time

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import release_rules  # noqa: E402

REPO = Path.home() / "agents-projects/agent-herder"
BUNDLE_MANIFEST = "build-manifest.json"


def run(command, cwd=None):
    return subprocess.run(command, cwd=cwd, capture_output=True, text=True, check=True).stdout.strip()


def sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def seal_runtime_tree(root: Path) -> None:
    """Make the runtime tree immutable for canonical scheduler readiness."""
    paths = [root, *(path for path in root.rglob("*") if not path.is_symlink())]
    for path in sorted(paths, key=lambda item: len(item.parts), reverse=True):
        path.chmod(0o500 if path.is_dir() else 0o400)


def snapshot_node_config(path: Path) -> bytes | None:
    """Capture exact live config bytes before the build can touch the catalog."""
    try:
        info = path.lstat()
    except FileNotFoundError:
        return None
    if not stat.S_ISREG(info.st_mode):
        raise RuntimeError(f"live node config is not a regular file: {path}")
    return path.read_bytes()


def node_config_matches_snapshot(path: Path, before: bytes | None) -> tuple[bool, str]:
    """Require the live node config bytes (including absence) to be unchanged."""
    try:
        after = snapshot_node_config(path)
    except (OSError, RuntimeError) as error:
        return False, f"could not read live node config after build: {error}"
    if after == before:
        digest = hashlib.sha256(after).hexdigest() if after is not None else "absent"
        return True, f"exact snapshot unchanged: {digest}"
    before_digest = hashlib.sha256(before).hexdigest() if before is not None else "absent"
    after_digest = hashlib.sha256(after).hexdigest() if after is not None else "absent"
    return False, f"live node config changed: {before_digest} -> {after_digest}"


def free_destination(path: Path) -> None:
    """The path is free: nothing that is there survives the next write.

    A file that is already there may be a hard link of another release. A
    write over it would keep that inode and change the bytes of the other
    release, so the path is removed first: the next write creates a file of
    its own.
    """
    if path.is_symlink() or path.is_file():
        path.unlink()
    elif path.is_dir():
        shutil.rmtree(path)


def move_release(source: Path, destination: Path) -> None:
    """Move a sealed release across filesystem devices without losing bytes."""
    try:
        shutil.move(str(source), str(destination))
        return
    except OSError as error:
        # shutil.move may complete the cross-device copy before failing while
        # removing a sealed source. Reconcile that durable destination below.
        if error.errno != errno.EXDEV and not destination.exists():
            raise
    before = release_rules.bundle_entries(source)
    if destination.exists():
        if release_rules.bundle_entries(destination) != before:
            raise RuntimeError("release_move_destination_conflict")
    else:
        shutil.copytree(source, destination, symlinks=True)
    if release_rules.bundle_entries(destination) != before:
        raise RuntimeError("release_move_payload_changed")
    for path in sorted((source, *source.rglob("*")), key=lambda item: len(item.parts), reverse=True):
        if not path.is_symlink():
            path.chmod(0o700 if path.is_dir() else 0o600)
    shutil.rmtree(source)


def fresh_release_dir(catalog: Path, sha: str) -> Path:
    """A rebuild starts from an empty directory.

    A file that the new head does not build any more must not survive in the
    release of the old one. The superseded bytes are not deleted: they move to
    trash/ next to the catalog.
    """
    release = catalog / "releases" / sha
    current = catalog / "current"
    if current.is_symlink() and current.resolve() == release.resolve():
        raise RuntimeError("cannot rebuild the active release; use a separate candidate catalog")
    if release.exists() or release.is_symlink():
        trash = catalog / "trash" / f"{sha[:8]}-{time.strftime('%Y%m%dT%H%M%SZ', time.gmtime())}"
        trash.mkdir(parents=True, exist_ok=True)
        kept = trash / sha
        while kept.exists() or kept.is_symlink():
            kept = kept.with_name(kept.name + "-x")
        move_release(release, kept)
        print(f"superseded release moved to {kept}")
    release.mkdir(parents=True, exist_ok=True)
    return release


def release_packages_tree(release: Path, store: Path) -> str:
    """Give the release the packages of the shared store of its lock file.

    The packages do not live in the release: they live in one directory of
    the shared store, named by the hash of the lock file of the release. Two
    releases with the same lock file share one directory, and the bytes of
    the packages are hard links of the store of the host, so the shared
    store costs no new disk. The release carries no copy of the packages:
    its node_modules is a set of links into that store. The workspace
    package is a link into the release, so the import from the release -
    the invariant of the acceptance - is never lost.
    """
    identity = release_rules.dependency_identity(release)
    store_dir = release_rules.shared_store_dir(release_rules.fleet_root_of(release), identity)
    release_rules.materialize_shared_store(store, store_dir, identity)
    linked = release_rules.link_release_packages(release, store_dir)
    caches = release_rules.own_tool_caches(store, release / "node_modules")
    return (f"{linked}; {len(caches)} tool caches of the store copied into the release; "
            f"shared store {store_dir}")

def assemble(sha: str, worktree: Path, catalog: Path) -> Path:
    release = fresh_release_dir(catalog, sha)
    # The destination of every file of the release is freed before it is
    # written: a file that is already there may be a hard link of another
    # release, and a copy over it would change the bytes of that release.
    free_destination(release / "dist")
    shutil.copytree(worktree / "dist", release / "dist", dirs_exist_ok=True)
    source_checker = worktree / "deploy" / "noticeplace"
    if source_checker.is_dir():
        shutil.copytree(source_checker, release / "deploy" / "noticeplace", dirs_exist_ok=True)
    # The node release carries the workspace packages and the lock files too:
    # the runtime resolves the agent-resume workspace from the release.
    for name in ("package.json", "package-lock.json"):
        source = worktree / name
        if source.is_file():
            free_destination(release / name)
            shutil.copy2(source, release / name)
    packages = worktree / "packages"
    if packages.is_dir():
        for package in packages.iterdir():
            if not package.is_dir():
                continue
            target = release / "packages" / package.name
            free_destination(target)
            target.mkdir(parents=True, exist_ok=True)
            for item in ("package.json", "scripts", "dist"):
                source = package / item
                if source.is_dir():
                    free_destination(target / item)
                    shutil.copytree(source, target / item, dirs_exist_ok=True, symlinks=True)
                elif source.is_file():
                    free_destination(target / item)
                    shutil.copy2(source, target / item)
    manifest = json.loads((release / "dist" / "fleet-deployment-manifest.json").read_text())
    node_config = {
        "note": "candidate template: the rollout writes the node's native values, sourceSha stays this sha",
        "candidate": True,
        "hostId": "<node-host-id>",
        "harnesses": ["codex"],
        "sourceSha": manifest["source_sha"],
        "nodeBin": "/usr/bin/node",
        "webPort": 18789,
        "codexSocket": "<managed-codex-socket>",
        "codexBin": "<codex-binary>",
    }
    # The candidate template is a staging artifact: the working catalog of the
    # node keeps its own config, the rollout writes the native values of the
    # node into it. A build never overwrites the identity of a node.
    node_config_path = catalog / "node-config.json"
    before = node_config_path.read_bytes() if node_config_path.is_file() else None
    (catalog / "node-config.candidate.json").write_text(json.dumps(node_config, indent=2) + "\n")
    after = node_config_path.read_bytes() if node_config_path.is_file() else None
    if before != after:
        raise SystemExit("the build changed the config of the node")
    # Only the leased rollout may change current. A build publishes bytes,
    # including into an empty catalog, without installing them.
    return release


# The line the fleet calls canonical: the manifest names it, so the artifact
# carries the name the owner uses and not the first name in the alphabet.
# It is a preference, not a filter: the list of every published branch that
# holds the head travels with the manifest.
CANONICAL_BRANCHES = ("feat/herder-web-management-20261022",)


def remote_ref_for(sha: str) -> tuple[str, list]:
    """The canonical name of this head and every published branch that holds it."""
    try:
        lines = run(["git", "-C", str(REPO), "branch", "-r", "--contains", sha]).splitlines()
    except subprocess.CalledProcessError:
        return "", []
    names = []
    for line in lines:
        name = line.strip().lstrip("* ").strip()
        if " -> " in name:
            # a symbolic ref (origin/HEAD -> origin/main) is not a branch
            continue
        if name.startswith("origin/") and name not in names:
            names.append(name)
    if not names:
        return "", []
    exact = []
    for name in names:
        try:
            tip = run(["git", "-C", str(REPO), "rev-parse", name]).strip()
        except subprocess.CalledProcessError:
            continue
        if tip == sha:
            exact.append(name)
    pool = exact or names
    for canonical in CANONICAL_BRANCHES:
        for name in pool:
            if name == f"origin/{canonical}":
                return canonical, names
    return pool[0][len("origin/"):], names


def write_bundle_manifest(sha: str, release: Path, catalog: Path, worktree: Path) -> dict:
    """Write the manifest of the bundle from scratch, with its fingerprint.

    The manifest of this build replaces the manifest of the previous build of
    the same head: the entries of a file that changed are never carried over,
    they are computed again from the release that is on the disk.
    """
    dist_manifest = json.loads((release / "dist" / "fleet-deployment-manifest.json").read_text())
    payload = dist_manifest["payload"]
    entries = release_rules.bundle_entries(release, exclude=(BUNDLE_MANIFEST,))
    fingerprint = release_rules.bundle_fingerprint(entries)
    portable_entries = release_rules.payload_entries(release, exclude=(BUNDLE_MANIFEST,))
    portable_fingerprint = release_rules.payload_fingerprint(portable_entries)
    size = release_rules.size_report(release)
    total_bytes = size["apparent_bytes"]
    package = release / "packages" / "agent-resume"
    package_entries = release_rules.bundle_entries(package) if package.is_dir() else {}
    previous = {}
    manifest_path = release / BUNDLE_MANIFEST
    if manifest_path.is_file():
        try:
            previous = json.loads(manifest_path.read_text())
        except json.JSONDecodeError:
            previous = {}
    document = {
        "kind": "release-build-manifest",
        "delivery": 3,
        "sourceSha": sha,
        "builtAt": time.strftime("%Y-%m-%dT%H:%M:%S%z", time.localtime()),
        "builder": {
            "script": "deploy/fleet/build-release-candidate.py",
            "commit": run(["git", "-C", str(worktree), "rev-parse", "HEAD"]),
            "sourceTreeDirty": bool(run(["git", "-C", str(worktree), "status", "--porcelain"])),
        },
        "bundleFingerprint": fingerprint,
        "bundleFiles": len(entries),
        "payloadFingerprint": portable_fingerprint,
        "payloadFiles": len(portable_entries),
        "bundleBytes": total_bytes,
        "bundleSize": size,
        "supersedes": {
            "bundleFingerprint": previous.get("bundleFingerprint"),
        } if isinstance(previous.get("bundleFingerprint"), str) and re.fullmatch(r"[a-f0-9]{64}", previous["bundleFingerprint"]) else None,
        "artifacts": {
            "dist": {
                "files": len(payload),
                "indexSha256": sha256(release / "dist" / "index.js"),
                "payloadDigest": release_rules.bundle_fingerprint({name: value for name, value in payload.items()}),
                "manifest": "dist/fleet-deployment-manifest.json",
                "contains": {
                    "web/settings-api.js": (release / "dist" / "web" / "settings-api.js").is_file(),
                    "automation-disarm/scope.js": (release / "dist" / "automation-disarm" / "scope.js").is_file(),
                },
            },
            "packages/agent-resume": {
                "name": "agent-resume-mcp",
                "files": len(package_entries),
                "treeSha256": release_rules.bundle_fingerprint(package_entries),
            },
            "package.json": sha256(release / "package.json"),
            "package-lock.json": sha256(release / "package-lock.json"),
            "totalBytes": total_bytes,
        },
        "layoutContract": {
            "nodeModules": "shared store: a real directory of links into shared-node-modules/<sha256(package-lock.json)>; the bytes are hard links of the store of the host",
            "workspacePackage": "node_modules/agent-resume-mcp -> ../packages/agent-resume (inside the release)",
            "storePolicy": "the root package store of the node is never modified; it keeps the package of the rollback release",
            "dependencyRule": "deploy/fleet/release-rules.py: the runtime set of package-lock.json of this platform, without dev packages",
            "ownerNode": {
                "execStart": "<release>/dist/index.js through the systemd drop-in 10-release-exec.conf",
                "workingDirectory": "operator-configured existing working directory; live data paths stay unchanged",
            },
        },
        "deployment": {"configuration": "external-private", "targetsEmbedded": False},
    }
    # The manifest is written aside and put in place. A write over an
    # existing file would keep its inode, and that inode may belong to
    # another release: the manifest of that release would describe this
    # build. A reader never sees a half written manifest either.
    temporary = manifest_path.with_name(f"{manifest_path.name}.tmp-{os.getpid()}")
    temporary.write_text(json.dumps(document, indent=2, ensure_ascii=False) + "\n")
    os.replace(temporary, manifest_path)
    # Installed native acceptance pins these files and refuses group/other
    # writable artifacts.  The candidate builder must make the immutable
    # runtime bytes readable by the owner and everyone else, but never
    # writable outside the owner, regardless of the checkout umask.
    for immutable in (
        release / "build-manifest.json",
        release / "dist" / "fleet-deployment-manifest.json",
        release / "dist" / "index.js",
    ):
        immutable.chmod(0o644)
    return document
