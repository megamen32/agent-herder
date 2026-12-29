# Codex Windows transport seam

Observed compiler baseline bc934c33, Windows run 52429145094 / job
162184006466: Unix socket and fd imports, UnixStream (std/tokio), geteuid and
the cfg-absent write_before_deadline in the common connection. The old Unix
stdio/proxy implementation is unchanged and selected only on Unix.
Windows receives a genuine native overlapped bounded pipe writer and retains
the transport-independent response decoder, but does not instantiate a Codex
owner connection yet. The explicit local open error occurs before CLI,
filesystem access, socket lookup, profile fallback or process launch.

The native writer accepts only an already-owned authenticated byte pipe write
handle opened for overlapped I/O, not an anonymous synchronous ChildStdin.
It verifies completion through the exact event/OVERLAPPED, uses one absolute
deadline, and on timeout/error closes or quarantines that stream instead of
replaying. CancelIoEx requests cancellation, not proof of non-delivery: a
pending kernel buffer, event and handle remain owned until completion.
An exceptional reaper creation/wait failure retains the allocation rather
than risk freeing memory that the kernel can still access.

Native standalone witness (no app-server, no service, no public listener):
    rustc --edition 2024 --test crates/herder/src/adapters/codex/connection/windows_pipe.rs -o windows-pipe-tests.exe
    .\windows-pipe-tests.exe

The disposable same-process pipe verifies first instance, rejects remote
clients and checks actual client PID before synthetic I/O. Tests cover exact
bytes, backpressure deadline, no replay after poison, expired and closed
peer. This fixture does not establish a production owner-private DACL.

Next real requirement: the proven native JobObject creation-time scope must
supply private inherited stdio handles (only the intended child handles),
validated owner DACL, explicit selected CODEX_HOME/cwd/environment, and exact
child/job lifetime. An unsafe fallback to a blocking anonymous pipe or
Child::kill alone is not equivalent to Unix owner transport. No read/write
owner capability is advertised on Windows until that launch boundary exists.
References:
https://learn.microsoft.com/en-us/windows/win32/fileio/cancelioex-func
https://learn.microsoft.com/en-us/windows/win32/fileio/writefile
https://learn.microsoft.com/en-us/windows/win32/api/ioapiset/nf-ioapiset-getoverlappedresult
