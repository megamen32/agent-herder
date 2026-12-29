# Windows RAG local-source authority boundary

The existing RAG v2 scope manifest is a POSIX source identity contract, not a
portable filename list. It verifies the exact canonical path, non-symlink
ancestor chain, trusted owner/mode, private manifest and owner profile, pinned
file device/inode/link count, and change stamps before reading authorized
source bodies. The existing receipt also requires a private directory, exclusive
no-follow leaf creation, file sync, and directory + parent sync before a remote
write. Linux and macOS retain these exact operations.

Windows and other non-Unix targets now expose an explicit unsupported RAG
scope/receipt error at the local authority boundary, before reading the scope,
profile, activation, source, or creating an attempt. Pure owner/session/receipt
validation remains available to compile/test. This is compile portability, not
a claim that Windows local indexing is implemented. It does not grant a new
scope, modify stored attempts, or permit an effect without a durable receipt.

A real Windows replacement requires the shared private-handle leaf
(`windows_private_fs::PrivateDir`, presently planned separately) with a
verified pinned ancestor chain, no reparse following, exact owner SID and
owner/SYSTEM-only protected DACL, volume serial + 128-bit FileId + link count
from the same pinned handle. A versioned, owner-produced scope manifest must
bind those native identities (not reinterpret the Unix integers) and prove
canonical path/exclusion comparison across aliases and case-insensitive or
case-sensitive volumes. The scope must re-check source identity and mutation
stamp before/after local reads.

The receipt additionally needs proven durable exclusive creation and
directory-entry persistence on supported Windows filesystems, not an ordinary
file sync or assumed Unix directory fsync equivalence. Process/local-owner
authority must first prove the exact registered principal, instance, generation
and session on Windows. Hosted Windows tests must exercise reparse/ancestor
replacement, foreign DACL, hardlinks, same-name replacement, cross-volume
identity, source mutation, and receipt crash/reopen/replay, with synthetic
paths only. Until all of those gates pass, this capability stays explicitly
unavailable; no production scope crawl or content read is a validation step.
