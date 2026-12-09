# Notice Place native compatibility repair

Goal: restore visible one-turn read-only incident diagnosis through the current Rust Herder authority without claiming unsupported automatic continuation.

Base: origin/main e90f9ec076a297e7432adc81c679317651121758. Branch: fix/noticeplace-native-contract-20261209.

Status: regression tests written; RED pending. Existing primary conflicts and runtime unchanged.

Constraints: exact protected native endpoint/Host/Bearer; original request keys and receipts; strict owner STOP; no retry of uncertain admission; native cwd/model pin; no old compat_task; no OpenCode automatic continuation without atomic idle/turn admission.

Production source observed: herder-http7559238b on127.0.0.1:18787. Planned existing isolated facade port18797; no live activation authorized until review/rollback evidence.

## 2026-12-09 resumed work

The two uncertain ordering-test edits were already present and were reconciled without replay.

Current common transport/readback implementation:
- Ordinary current-owner create receipts, partial effects, HumanStop and returned task identity are retained.
- The canonical Host and Bearer use a scoped Node HTTP transport that refuses redirects and honors aborts.
- Exact native timestamps and bounded pagination locate the admitted initial input; a later user turn is rejected.
- Both GET views carry nativeSessionId, humanStopHeld and diagnosis.operationId/inputId/nativeReceiptId/terminal from the accepted durable ledger.
- A missing ledger is unavailable. GET never falls back to admission. Unmarked callers cannot enter diagnosis_once.
- The separate immutable diagnosis launcher does not initialize or restore the legacy autopilot.

TDD:
- New remote RED: 7 failures and 27 passes, covering Host, ordering/pagination and observer binding.
- Integrated GREEN: 52 tests in eight files passed in 37.48 seconds.
- Leaf TypeScript check for the two new helpers passed.
- Transitive runtime type checking reached the 90-second budget with no diagnostics; its process group was terminated and reaped. This is not a type-check pass.
- A further standard task-result test was RED because completed tasks/get did not contain its payload. The current patch reads tasks/result using the original taskId and never resubmits the native operation. Its final targeted log is stored beside this note.

### Corrected live capability evidence
The live owner moved to 6f287f361115c21a2e845dc659c8d1417dd59e58 while access was down. Its native OpenCode API now advertises a synthetic queue. However, the Rust BoundOwner still wires autopilot=None and process=None. Full repair needs the existing native controller to be wired and real readiness to be checked; the optional diagnosis_once path must not be presented as full business completion.

Root authorized a private exact-SHA diagnosis canary while a separate owner prepares the Rust controller. This is a private compile/output area and separate loopback port. Production main guards, installed pointers, owner STOP, current native revision and real-user notification restrictions remain intact.

Next: commit/push the coherent common transport/readback change, produce a private compiler artifact with a hash manifest, then add a strict native autopilot port against the actual controller API. No production start, native session or automation mutation has been performed by this worker.
