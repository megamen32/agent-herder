# Disposable Cargo builds on Linux

Server-100's Cargo `build.build-dir` is keyed by workspace path. Linked
worktrees therefore retain separate intermediates even when the artifact
target is redirected. For an agent job whose build output may be discarded,
use the existing `build-keeper/install.sh` PATH wrapper and give the **job**
`BUILD_LEASE_CARGO_SCRATCH` pointing at a short, canonical directory owned
by the runner and mode `0700`. Use the same dedicated directory for all jobs
of that runner, on the volume with measured capacity. Do not select an
existing release, standby, worktree or general cache directory.

To opt in all linked worktrees of a checkout without restarting the worker,
set `git config --local buildlease.cargoscratch /absolute/private/root`
once in that checkout. This setting stays on the server, not in Git history.
It is read from the checkout where the command starts. An explicit
`BUILD_LEASE_CARGO_SCRATCH` wins, including an empty value to opt out for
one command. To undo enrollment, run
`git config --local --unset buildlease.cargoscratch` in the same checkout.

The ordinary `cargo check`, `cargo test` and `cargo clippy` commands in
that job get fresh `target`, `build` and `tmp` paths under the build lease,
with incremental compilation disabled. These paths are removed before a
normal command returns, after the helper has reaped even detached children.
The helper will not follow links or remove a registered mount inside its
scratch directory. A killed helper can leave its directory behind: the next
job never adopts it. The scratch directory is not a hard per-job quota.
This contract is for cooperative jobs, not an isolation sandbox.

Put `sccache` 0.23 or later on the worker's PATH. One private Unix socket
and local cache below the configured root serve all its worktrees. It has a
20 GiB sccache eviction limit, uses git-relative cache keys and compiles in
the client tree rather than in the shared daemon. Setup failure is reported;
Cargo still uses disposable output without the shared compiler cache.

Release/custom profiles, `cargo build`, `cargo run`, `cargo install`,
`cargo test --no-run`, explicit output dirs/config and explicit wrappers
are not redirected. Leave these out of the disposable job profile if
their outputs are used by another process. Direct toolchain Cargo and
nested invocations that already hold a lease do not acquire a new lease.
In particular, don't prepend `~/.rustup/toolchains/.../bin` as in the
AutoTelegramViews local build script: use `cargo +TOOLCHAIN` through
`~/.local/bin/cargo`. The helper ships with that wrapper in Linux releases
and fleet rollouts; use the installer, not a standalone copy of
`build_lease.py`. An existing fallback HDD config is not changed by this
patch; removing it or placing an explicit artifact target elsewhere
must be planned separately for jobs that bypass or opt out of this route.

To verify the lease without a Rust build, with `sccache` and `cc` on PATH:

```sh
python3 -B -m unittest discover -s deploy/build-keeper -p 'test_build_lease_cargo.py' -v
```

The fixture enrolls a local checkout, then runs the ordinary PATH launcher
from two of its Git worktrees without a per-job setting. A
stand-in for Cargo writes both output directories and uses the real shared
sccache to compile one tiny C file. It also keeps a detached child alive
after the command leader exits and checks that the scratch directory is
still there. After the child exits, both directories must be gone and the
second worktree must yield a cache hit. This proves placement, compiler
cache reuse and normal cleanup, not real Rust cache hit rates or live
routing on server-100.
