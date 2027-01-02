# Choosing, checking and merging work

## What to do first

Choose work by its gain to the owner. First what they will notice: broken, slow, awkward, or asked for by them (`gain: owner` in the shared list). Then what herder would stop working without. Splitting files, moving tests out and editing texts come last, when there is no other work, unless the file is in the way of the current change or over the hard size limit. Give a shared item its `gain` (`goal_set`): herder hands out items by it.

## Merging in a batch

1. Collect the ready green PRs and merge their branches with a fresh `main` into one temporary branch.
2. Run `cargo check --lib --tests` of the affected crates once: two green PRs may not build together.
3. It builds: merge all the PRs in a row, without waiting for the full CI of `main` after each. Wait for one run on the last commit and roll that one out.
4. It doesn't: take the guilty PR out of the batch and merge the rest.

Make small changes of one kind in one PR. An urgent fix doesn't wait for the batch.

## Multi-step delivery

Run an OpenChamber Workflow that picks up existing work and confirmed operations without repeating them. Phases: implementation and fixes, deterministic tests, independent review, integration, and a mandatory release. The release compares with the current `main`, merges the approved change, publishes `main`, does a protected deploy with rollback and confirms the result on the user's real path. An error goes back to fixing inside the same workflow. Keep STOP and other people's unfinished work, and check an UNKNOWN outcome before repeating. PR, CI, artifact and deploy without live acceptance don't mean "done". Merge or deploy is skipped only by the owner's explicit exception.

## Checking Rust

Never compile or test Rust on server-100, 88 or 44. Use GitHub Checks for Rust on those hosts. For permitted non-Rust work on server-100, use the ordinary command: `cargo`, `go`, `npm`, `pnpm`, `yarn`, `npx` and `pytest` in PATH are [build_lease.py](../../deploy/build-keeper/build_lease.py). A heavy command starts as soon as the memory and cores it needs are free (learned from earlier runs), beside others. "no room yet": leave it running, it starts by itself. Exit code 75, "no room in time": push, leave the PR a draft and say that nothing was compiled: a draft takes one machine at GitHub, which compiles it and runs the unit tests. Mark it ready when that is green. Compile nothing on server-88 and 44.

### Text-mode runs on server-100

An `@run` block is a shell script, not an exemption from the host or task rules.
Check its commands before running: no Rust build, test, or helper that invokes
Cargo (including a Rust-backed docs or architecture check). Use the checks for
the exact GitHub PR head instead. If the permitted evidence does not cover a
specific test, say that the test was not run locally and is not individually
confirmed by CI; do not turn missing evidence into a request to build locally.

The build lease controls capacity, not permission. The text-run wrapper does
not inspect arbitrary Bash for nested builds. To investigate a suspected
violation, match the assistant answer ID to
`~/.cache/herder-run/<id>.{out,err,exit}` on the target host, and inspect the
actual submitted block. Distinguish local Cargo output and local artifact paths
from downloaded GitHub logs (for example, `/home/runner/work/…`); a bare
`Compiling` or `Running unittests` line by itself does not prove a local build.
These receipts are not a complete audit: a block can redirect its output.

- Without the TypeScript module three engine tests don't compile their scripts; without a private `TMPDIR` the tests with a private folder fail on the folder's mode.
- Three tests are flaky under load in a full run and green alone: `adapters::codex::create::tests::timeout_is_unknown_and_thread_start_is_not_repeated`, `application::lease_queue::tests::concurrent_writers_observe_a_single_holder`, `application::process_resources::tests::declarations_are_advisory_and_removal_checks_exact_principal`. Compare the set of failing tests with the base instead of expecting everything green.
- Unit tests don't cover changes in how a binary is put together (`crates/herder/src/bin/…`): accept them with `cargo check --bins` and one live check on an isolated dev instance.
- The Codex worker itself (sol or terra through herder) does the live check on the dev instance: its sandbox may listen on a local port (checked 2026-12-06 on 127.0.0.1:14883). Take a port from your own range; leave 18787 and other workers' ports alone.
