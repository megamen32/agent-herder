# CI marks: the plan that lives in the code

Architecture specification, 31.12.2026. Text only; executors build it from the items listed in section 12.
Owner's words it answers: herder item `code-marks-instead-of-plans` (topic agent-herder) and the messages quoted there.

"CI mark" (CI-метка) never means a GitHub label, a git tag or a TODO comment.

## 1. What it is for

Three failures the owner named, and what answers each:

| Failure | Answer |
|---|---|
| An agent keeps building on the old system while the new one exists (Node after Rust began, raft after authority, native paths after AHAP) | A mark on the old code stops new lines and new uses in the very PR that adds them, and names the replacement |
| Work "for the future" is said once and never started | Every mark has a herder item from the day it lands on main. A mark without work cannot exist |
| The plan lives in chats and is forgotten; nobody sees how much of a move is left | Marks are counted per direction of the plan tree; the count is the progress |

Before any mark: **delete now if you can.** A mark is only for what this PR cannot delete. Old code is never kept in the tree "for rollback": Git and the previous build are the rollback (owner, 31.12).

## 2. One mark, written in one line

```
CI-MARK <kind> <id> key=value ... -- free text: what to do, in plain words
```

In a comment of any language. `<id>` is kebab-case, unique in the repository, never reused.

```rust
// CI-MARK remove memory-importer by=2027-02-01 size=S to=shared-files -- delete the importer, its CLI arm and runbook
```

### Kinds: what is forbidden today

A ladder; each kind includes the ones above it.

| Kind | Owner's phrase | A PR is red when it |
|---|---|---|
| `change` | «должно работать иначе» | nothing is forbidden; the mark only carries the plan |
| `no-new-use` | «больше не использовать» | adds a new use of the marked thing (old uses may stay) |
| `frozen` | «больше не развивать» | adds a use, or adds lines inside the marked code (deletions always pass) |
| `remove` | «удалить» | same as frozen; and the code must be gone by the deadline |

### Keys

| Key | Meaning | Needed |
|---|---|---|
| `size=S\|M\|L` | size of the work the mark asks for, as in herder items | always |
| `to=<path or name>` | what replaces it; printed in every red message | all kinds but `change` |
| `by=<date>` or `by=version:<x.y.z>` | the red line: a deadline that exists outside the plan (section 4) | optional, rare |
| `when=<condition>` | what must become true before the work can start (section 4) | optional |
| `done=test:<name>` | the test that proves the work is done | optional |
| `parent=<herder item id>` | the direction of the plan tree this mark serves; marks with one parent are counted together | optional, expected for moves |
| `item=<herder item id>` | adopt an existing item instead of filing a new one | optional |
| `sym=<name,name>` | identifiers whose new uses are forbidden | `no-new-use` inline |
| `moved=<n>` | how many times `by` was moved later | set by whoever moves it |

### Scope: which code a mark covers

- Inline mark alone: the whole file it stands in.
- Inline mark closed by `CI-MARK-END <id>`: the lines between.
- Manifest entry in `ci-marks.toml` at the repository root: paths, globs, or a pattern counted over paths. For folders, files that cannot hold comments, and "uses of X anywhere".

```toml
[[mark]]
kind = "frozen"
id = "node-server"
paths = ["server/**"]
to = "rust-server/"
size = "L"
when = "gone:server/routes"
parent = "rust-server-replaces-node"
text = "The Node server is being replaced; new work goes to rust-server/"

[[mark]]
kind = "no-new-use"
id = "harness-name-in-http"
count = 'HarnessKind::|"codex"|"opencode"'   # regex, counted per line
in = ["crates/herder-http/**"]
to = "capabilities declared by the adapter"
size = "M"
item = "no-harness-names-outside-adapters"
parent = "one-harness-interface"
```

A third carrier stays as it is: the data field `remove_after: "YYYY-MM-DD"` (retired MCP tools in `flat_rows_retired.rs`). The scanner reads it as a `remove` mark of size S whose id is derived from the path and name. The date is told to callers at run time, so it is not duplicated in a comment.

Same model for all three; one scanner; no second system.

## 3. Counted marks: moves that go piece by piece

A move over many PRs has no single file to freeze: 47 lines in herder-http decide by harness name, and they go a few at a time. For this a `no-new-use` mark with `count` works as a ratchet without stored numbers:

- In a PR: every added line that matches is a new use and is red, unless the same PR removes a matching line with the same text (a moved or re-indented line is not a new use). So removing one old use and writing a different new one is still red. Nobody has to edit a number or an allowlist.
- On main: the current count is the progress. When it reaches 0 the mark has **fired**: the item becomes "delete the mark and the old mechanism behind it".

This replaces hand-kept shrinking allowlists. `scripts/arch-guard/allowlist.txt` is the first candidate to become counted marks (section 12, later stage; arch-guard's other limits stay).

## 3a. Marks for what is to grow or change

Three of the four kinds guard old code. Wishes about the future use the fourth kind and two forms of it:

- **Change what exists**: `change` at the place that must work differently, with `done=test:` stating the new behaviour. Nothing is forbidden; the item is open the day the mark lands on main.
- **Build what does not exist yet**: there is no code to put a mark on, so the mark stands on the test from the future itself: a switched-off test of the wished behaviour with `CI-MARK change <id> size=… done=test:<itself> -- what is wanted`. The wish cannot be lost, because it is a test in the repository, and it is done when the test is switched on and passes.
- **Grow, piece by piece**: a counted mark that looks up instead of down: `grow = '<regex>'` with `target = N` (e.g. adapters that declare capabilities: 2 of 7). A PR that lowers the count is red; the count against the target is the progress; at the target the mark fires and is removed. It is the mirror of `count` and uses the same code.

A new thing that replaces an old one is named by the old one's `to=`; the edit warning (section 8) sends the agent there. So "develop here" needs no mark of its own.

## 3b. Checked against business tasks (31.12)

Fourteen tasks invented by a model that knew nothing of marks, plus a few of ours, were tried against the design. What they added:

| Task shape | Example | Answer |
|---|---|---|
| A promise that must hold | "session logs are kept 90 days, promised to a customer" | new kind **`keep`**: the marked lines may not be changed or deleted without the exemption line; the text carries the promise. The mirror of `frozen` |
| Never again, after an incident | "a cookie must never be written into a log, in any product" | new kind **`never`**: a pattern whose count must stay 0; the text carries the incident. It has no item and no end, unless `when=` names the cause whose end removes it |
| A rule for all repositories | the same | **shared marks**: `ci-marks.toml` may `include` the shared file kept in agent-herder; the action applies it in every connected repository |
| Not before a date | "decide after two weeks of the experiment", "do not start before April" | **`when=date:<day>`**: a start, not a deadline; the item waits until then |
| The work is a decision, not code | "then we decide whether it stays" | key **`who=owner`**: when the mark fires the item is filed as a question to the owner with the facts collected, not handed to a worker |
| A number that is measured, not counted | "page opens under 2 s", "cost per task" | later: `count`/`grow` read a named `probe` that prints a number, on main only; it files an item and is never red in a PR |

Fit without change: a feature that does not exist yet with a real deadline (mark on the future test, `by`), a temporary measure until an outside party delivers (`remove when=probe:`), "if X ever happens, do Y first" (`change when=probe:`), stop shipping an old format (`frozen` + `by=version:`), a quality bar that rises (`grow`), a document to rewrite by a named person (a `change` mark inside the document; no automatic proof, the person closes the item).

Not for marks, by design: a recurring duty (monthly cost check) is a workflow; several repositories that must change together is a batch of PRs, marks only show which part is behind; one value copied to many places needs one source, marks can only `keep` each copy; a wish that neither a test nor a count can state stays an item in the tree.

So the kinds are six: `change`, `no-new-use`, `frozen`, `remove` (the ladder of section 2), and the two that protect, `keep` and `never`. "No mark without work" holds for the first four; `keep` and `never` are standing rules that carry their reason.

## 4. How a mark looks at the future

Two different things were mixed under "срок". They are separate keys.

**`by` is a deadline**: the work is possible already, this is only the latest moment. Dates and versions.

**`when` is a condition**: the work is not possible yet; something else must happen first. This is the part that looks forward. It is never red by itself; it wakes the work.

**Link first, date last** (owner, 31.12: order comes from links between items and from the limits, not from dates agents invent). Write `when`, or nothing: a mark with neither is open work, and the hand-out decides its turn. Write `by` only for a deadline that exists outside the plan: a version promised to ship without the old thing, a date already told to callers. When `by` comes near while `when` is still not true, the workflow reports the conflict on the item (do the condition first, or the deadline is wrong) instead of keeping both silently.

**A guard that carries its reason.** Code or a rule that exists only because of some cause (a workaround, a fallback, a safety check) gets `remove when=<the cause is gone>` with the cause named in the text. When the cause goes, the mark fires and the guard goes with it. No extra key is needed for this.

### Rule reasons

Beside a rule file use `FILE.reasons.toml` (for example `AGENTS.md.reasons.toml`
or `SKILL.md.reasons.toml`). This is input to the checker, not to the agent
prompt. List every nonblank `AGENTS.md` line, including headings and
generated boundary comments; for a skill, check or settings file, list
the lines that actually impose rules. Match the exact line, not its line
number, so an insertion does not move a reason onto a different rule.

```toml
[[rule]]
line = "- Check the legacy queue before retrying."
why = "The legacy queue cannot confirm an interrupted write."
source = "issue #12"
retire = "remove legacy-queue-rule size=S to=native-receipts when=gone:legacy/queue"
# owner = true  # if this wording is the owner's instruction
```

`retire` is optional and is an ordinary `CI-MARK remove` header. The
sidecar supplies the scope (the one rule line) and the mark's text
(`why`). Use an observable `when=`; don't make up a date and don't tie
the removal to someone else's item. If the condition needs a manual
judgment, omit `retire`. Removing the mark alone does not count as
removing the rule. For a live rule whose provenance is unknown, record
the inferred reason as such; try without it only where rollback and
observation are available. Never infer permission to remove an owner's
instruction.

The existing `ci_marks.py pr` check validates changed rule/sidecar pairs.
`ci_marks.py scan --json` sends retirement marks to the same Herder
workflow; the rest of the reasons stay out of the report. When the signal
first holds, the workflow makes one item with the observed condition and
asks for evidence that the harm doesn't return. For `owner = true` it
asks the owner once instead of handing out a removal. A vanished mark
by itself isn't proof the harm stayed gone.

The global source is server-100's real `~/AGENTS.md`, not a public Git
copy. Keep its sidecar next to it on server-100 and check it there with
`python3 scripts/rule_reasons.py ~/AGENTS.md`. The fleet sync still
copies only the rule file; the private sidecar is not a GitHub report
source. It records provenance, not unattended changes to fleet policy.

| `when=` | True when | Who evaluates |
|---|---|---|
| `gone:<path>` | the path no longer exists on main | scanner |
| `unused:<name>` | no line outside the mark's scope mentions the name | scanner (text match) |
| `count0` | the mark's own `count` is 0 | scanner |
| `mark:<id>` | that other mark is gone from main | scanner |
| `item:<id>` | that herder item is closed | herder workflow |
| `test:<name>` | the test from the future passes | full CI on main |
| `probe:<name>` | a command named in `ci-marks.toml` exits 0 (e.g. "no call of the old endpoint in 7 days") | herder workflow on the server |

`mark:` chains marks into an order, so a whole move is a small tree written in the code.

### The test from the future

A normal test in the repository's own test framework that states how it must become. It is switched off with the mark's id as the reason, so it costs nothing in ordinary runs:

```rust
#[test]
#[ignore = "CI-MARK meshd-envelope"]
fn herder_speaks_plain_mcp_over_meshd() { ... }
```

(pytest: `skip(reason="CI-MARK <id>")`; Go: `if os.Getenv("CI_MARKS_FUTURE") == "" { t.Skip("CI-MARK <id>") }`, because a plain `t.Skip` also skips a test chosen by name; vitest: `test.skip` with the id in the name.)

`ci-marks.toml` says how to run one by name:

```toml
[future]
run = "cargo test -p herder --lib -- --ignored --exact {name}"   # {name} is the full path, e.g. adapters::meshd::tests::speaks_plain_mcp
```

The full check on main (once per batch, where the build is already warm) runs every future test in a job that cannot fail the batch, and writes pass or fail into the report. Two roles:

- `when=test:X`: somebody else's work makes X pass. That day the mark fires: "the way is free, finish and remove the old". The author of the PR that made it pass is not stopped and owes nothing.
- `done=test:X`: X is the acceptance of the mark's own work. It becomes the `check` of the item. The PR that does the work switches the test on for good and removes the mark.

Lint: a named test must exist and must be switched off with that id. The runner reports `pass` only when exactly the named test ran and passed; a run that executed no test is `not_run`, never `pass`, so a wrong name cannot open dependent work. A future test whose mark is gone must be switched on in the same PR; deleting it instead needs the exemption line.

## 5. Where it is red, and for whom

The owner's objection to today's REMOVE_AFTER: an overdue date turns every PR red, so an agent busy with something else is forced into work of another size. That rule is removed.

**In a PR (`ci-marks pr`), only the PR's own changes count:**

| Rule | Red when the PR |
|---|---|
| R1 | adds lines inside the scope of a `frozen` or `remove` mark |
| R2 | adds a use of a `sym` of a `no-new-use`/`frozen`/`remove` mark outside its scope, or adds a line that a `count` or a `never` pattern matches (section 3), or lowers a `grow` count |
| R3 | deletes a mark while its work is not done: for a scope mark the code stays (block lines, the file, or manifest paths still exist); for a counted mark the count is not 0 (the paths themselves stay); for any kind with a `done` test, the test is not switched on in the same PR |
| R4 | moves `by` later without raising `moved` and giving the reason |
| R5 | adds or edits a mark that is malformed: unknown kind or key, no size, id already used, `to` missing on a kind other than `change`, named test missing |
| R6 | adds or changes lines in the scope of a mark that is past its red line (section 6); deleting the code and the mark always passes |
| R7 | changes or deletes lines in the scope of a `keep` mark, or deletes the mark, without the exemption line |

Every red message is one sentence with the replacement: `server/api.js is frozen (CI-MARK node-server): new work goes to rust-server/`.

A real emergency repair of old code passes with one line in the PR text, and is counted:

```
CI-Mark-Exempt: <id> <reason>
```

This one line replaces the label `expired-ok` and bezbrowser's `Legacy-Change:`.

A PR that touches no marked code is never red because of marks. A due mark elsewhere is the business of its item, not of this author.

**On main (`ci-marks scan`)**: never red. It only writes the report (section 7).

**At a release (`ci-marks release <version>`)**: red when a mark with `by=version:` at or below that version still exists. That is the meaning of such a mark: "this version ships without it". Overdue dates do not stop a release; they are listed in the release notes.

If the scanner itself breaks (git error, unreadable manifest), it warns and passes. A mark that is malformed on main is reported and gets an S item "repair the mark"; it does not block.

## 6. From mark to work: the herder workflow

A saved workflow `ci-marks`, no model, daily and after each merge to main. For every connected repository it takes the report and reconciles marks with items. The deciding is one pure function:

```
plan(report, items, state, now) -> [action]
```

| Situation | Action |
|---|---|
| New mark on main, no `item=` | file item `mark-<repo>-<id>`: size from the mark, `parent` from the mark, title in Russian from a template, text = the mark's text, place, replacement, and fresh facts (lines in scope, uses left, last change); `check` = "the mark is gone from main" plus the `done` test |
| New mark with `item=` | attach the mark's place and facts to that item's note |
| `when` not true yet | the item waits: `after` for `item:`/`mark:`, otherwise `until` with the condition in words. It is in the plan tree but not handed out |
| `when` becomes true (fired) | clear the wait, note what fired; the item is handed out now. Red line = fire day + grace, if no `by` |
| No `when` | the item is open at once. `by` is the latest moment, not the start |
| `by` nearer than the lead for its size | mark the item urgent |
| Past the red line | R6 applies; item urgent; one line in the daily check to the owner |
| Mark gone from main | an item the workflow filed itself (`mark-…`): close it, proof = the commit that removed it. An adopted item (`item=`): never closed by the workflow, several marks may share it; note which mark went and how many are left, its own check decides |
| `moved` reaches 2 | ask the owner once: do it now, put off again, or drop |
| Mark's `parent` set | write the direction's measure: marks left, lines left, uses left |

Lead and grace by size, changeable in herder config: S 2 days, M 5, L 14.

The item's id comes from the mark's id, so nothing is filed twice. State the workflow keeps per mark (first seen, fired at, moves) lives in workflow state; the marks themselves stay the only source of the plan.

Why a workflow and not the PR author: the item goes through the normal hand-out, so its size picks the model, an L is planned before it is split, and the owner sees it in the tree. The agent that happened to open a PR that day is not involved.

Without herder (a repository that is not connected) marks still work: PR rules and the release gate need nothing but git.

## 7. The report

`ci-marks scan --json` on a commit:

```json
{"repo": "...", "commit": "...", "marks": [
  {"id": "...", "kind": "...", "size": "M", "to": "...", "by": "...", "when": "...", "done": "...",
   "parent": "...", "item": "...", "moved": 0, "where": "path:line", "text": "...",
   "scope_lines": 812, "uses_left": 14, "count": 47,
   "when_true": false, "state": "waiting|open|soon|overdue|malformed", "problems": []}],
 "future_tests": {"name": "pass|fail|not_run"}}
```

`scope_lines`, `uses_left` and `count` are the progress numbers. `future_tests` is filled only by the full check on main; the workflow reads the latest report of main.

`ci-marks list [path]` prints the same for a person or an agent: what is marked here and where the new work goes.

## 8. Telling an agent before it writes

A red PR is late: the code is already written. Three earlier places, cheapest first:

1. The mark's own line stands at the top of the file the agent opens, in words it understands.
2. The edit hook (herder's single hook in Claude Code, Codex, OpenCode) calls `ci-marks touch <path>` before an edit and shows the one-sentence message when the path is frozen. It warns and never blocks.
3. The hand-out letter of an item names the marks under the paths the item mentions.

## 9. The parts

- **Scanner**: one Python file, standard library only, `scripts/ci_marks.py` in agent-herder (the repository is public), with `tests/native/test_ci_marks.py`. Pure functions: `parse_line`, `parse_manifest`, `scope_of`, `count_matches`, `when_true`, `state_of`, `pr_findings(base_marks, head_marks, diff)`, `release_findings`. Effects only in `main`: git calls and printing. Commands: `scan`, `pr`, `release`, `list`, `touch`, `future`.
- **Action**: `.github/actions/ci-marks/action.yml` in agent-herder. Another repository connects with one step, `uses: megamen32/agent-herder/.github/actions/ci-marks@main`, and an optional `ci-marks.toml`.
- **Workflow** `ci-marks` in herder with the pure `plan` function and its unit tests.
- **Skill** `ci-marks`: the kinds with one example each, the rule "delete now if you can", how to connect a repository, what it is not. Found by: CI-метки, метки в коде, поставь метку, план в коде, удалить после, больше не развивать, больше не использовать, REMOVE_AFTER.

Rollback of the whole thing: remove the workflow step and disable the herder workflow. Marks are comments and one TOML file; they change no behaviour of the product.

## 10. What it replaces (one mode, not two)

| Old | Becomes | Old is deleted |
|---|---|---|
| `REMOVE_AFTER(date): text` comment | `CI-MARK remove <id> by=<date> size=… to=… -- text` | `scripts/check_remove_after.py`, its test, the copy in `/mnt/project-files/release-channels/`, the AGENTS.md and docs/overview.md lines; the scanner does not read the old spelling |
| Label `expired-ok` | `CI-Mark-Exempt:` line | the label |
| bezbrowser `IMPLEMENTATION.json`, `check_implementation.py`, `Legacy-Change:` | `ci-marks.toml`, the shared action, `CI-Mark-Exempt:` | all three |
| Item `ci-stops-work-on-replaced-code` (agent-herder PR 2127) | its check 1 is rule R1, its check 3 is the release gate; its check 2 (a new function shipped switched off) stays a separate rule in the same scanner | its script, once the scanner covers it |
| "Overdue turns every PR red" | R6 plus the item | the rule |

## 11. Main example: the move to single interfaces

Target (owner, 31.12): every harness goes through one interface; AHAP is the interface and maps fully onto MCP; meshd is only one more transport for MCP; a harness is a name plus declared capabilities. Direction item: `one-harness-interface`.

The marks that would be set. Paths marked "(find)" are for the executor to locate; the rest are known.

**agent-herder**, all with `parent=one-harness-interface`:

| Mark | Kind and keys | Fires / red line |
|---|---|---|
| `harness-name-in-http` | `no-new-use`, `count` of harness names in `crates/herder-http/**` (about 47 lines), `item=no-harness-names-outside-adapters`, size M | fires at count 0 |
| `harness-name-in-web-ui` | same, `src/web-ui/**` (about 39 lines), size M | fires at count 0 |
| `codex-compiled-in` | `frozen`, the compiled-in Codex path (find), `to=AHAP adapter`, `item=ahap-codex-opencode`, size L | `when=test:codex_runs_as_ahap_adapter` |
| `opencode-compiled-in` | same for OpenCode, size L | `when=test:opencode_runs_as_ahap_adapter` |
| `extra-harness-read-path` | `frozen`, the separate read path of Hermes/Qoder/MiniMax/ACP (find), `item=ahap-extra-harnesses`, size M | `when=mark:codex-compiled-in` (the pattern is proven first) |
| `start-local-needs-codex` | `change`, at the `--start-local` check, `item=every-harness-optional`, size S | `done=test:start_local_without_codex` |
| `ahap-own-wire` | `remove`, the old AHAP wire mode kept for push events (find), `to=MCP on the wire`, `item=ahap-mcp-bridge-live`, size M | `when=test:push_events_arrive_over_mcp` |
| `meshd-envelope` | `remove`, herder's own `{tool, arguments}` envelope over meshd (find), `to=plain MCP messages over meshd`, `item=ahap-over-network`, size M | `when=unused:<envelope type name>` and `done=test:herder_speaks_plain_mcp_over_meshd` |
| `arch-guard-allowlist` | later: its harness part becomes the two counted marks above | |

**bezhands** (topic bezhands):

| Mark | Kind and keys | Fires / red line |
|---|---|---|
| `commands-past-meshd` | `remove`, the command paths that do not go over meshd (find), `to=meshd`, `item=bh-meshd-the-only-way`, size M | `by=version:1.2.81`: the release gate refuses 1.2.81 while it exists |
| `majority-vote` | `remove`, `ordered_majority.go`, `to=authority sequence`, `item=bh-executor-owns-authority`, size M | `by=` the next version; overdue already by the owner's count |
| `ops-without-sequence` | `no-new-use` with `count` of operations created without a sequence (find), `item=bh-sequence-the-only-way`, size M | fires at count 0, then `remove` of the fallback |

**bezbrowser**: `node-server`, as in the manifest example of section 2, `item=rust-server-replaces-node`.

What the owner then sees on the direction `one-harness-interface`, written by the workflow without anyone reporting: marks left 8 of 8, uses of harness names left 86, frozen lines left N. Each merged PR moves the numbers. A new line that decides by harness name is red in its own PR with "use the capability the adapter declares". The day OpenCode runs as an AHAP adapter, `opencode-compiled-in` fires by its test and an L item "remove the compiled-in OpenCode path" goes to the hand-out; nobody has to remember it.

## 12. Order of building (child items of `code-marks-instead-of-plans`)

1. `ci-marks-scanner` (M): scanner with `scan`, `pr`, `list`; kinds including `keep` and `never`, scopes, `by` dates, `count`, rules R1 to R7 (R6 for dates is here, so that no moment exists when neither the old date check nor the new rule watches a passed date), exemption line, shared marks; migrate herder's REMOVE_AFTER and delete the old check. After `ci-stops-work-on-replaced-code`, whose script it absorbs.
2. `ci-marks-workflow` (M): the herder workflow and `plan`; items filed, closed, measures written. After 1.
3. `ci-marks-future` (M): `when` conditions, future tests in the full check, `release` gate, the red line after a condition fires, section 3a. After 1.
4. `ci-marks-first-marks` (M): connect bezhands and bezbrowser by the shared action; set the marks of section 11; replace `IMPLEMENTATION.json`. After 1; the `when=test:` marks after 3.
5. `ci-marks-skill` (S): skill text; test that a cheap model told only «используй CI-метки в коде» sets a correct mark. After 1 and 4.
6. `ci-marks-edit-warning` (S): `touch` in the edit hook and marks in the hand-out letter. After 1.

Later, when it has worked for two weeks: a TRAZ situation "plan and code drift apart" with the measured numbers, marked as the owner's idea; marks and their history (set, fired, gone, moved, exempted) are material for TRAZ.

## 13. How we will know it helps

Counted by the workflow from the first day, because the owner is not sure it helps:

- reds per rule, and how many were followed by a fix against an exemption;
- exemptions and moved dates per mark;
- days from "fired" or "open" to "gone", by size;
- added lines that reached main inside a frozen scope (target 0);
- marks alive per direction, week by week.

Acceptance of the whole item is its own `check`: a real mark came due, the workflow filed one item with its size, a worker did it and the mark is gone; a future test that began to pass filed an item; an unrelated PR stayed green meanwhile.

## 14. Limits, stated plainly

- `unused:`, `sym` and `count` match text, not meaning. A false red is answered by the exemption line and counted; if one mark collects many, narrow its pattern.
- A block scope can be dodged by writing new code just outside it. Prefer file scope or a counted pattern for anything agents are likely to extend.
- `by=version:` needs the repository to say where its version is (`[version] file` and pattern in `ci-marks.toml`).
- Future tests cost full-check time on main; keep each one small. A future test that cannot be made cheap becomes a `probe`.
- Not decided here, for the executor of item 1 to settle in its PR: the exact Russian title template of filed items.
