# The goal tree

**Status: live since 30.12.2026.** Herder's own plan is the tree of the topic `agent-herder`; the owner reads it on the progress board, section «План».

Requested by the owner, 29.12.2026: a top-level plan with tasks under it, subtasks under those, to any depth, each with somebody responsible, and nobody has to remind the agents to work on it. Shared items (`goal_set`) were tactical; this adds strategy and the goal above them. There is no second system: a node of the tree is a shared item.

## Nodes

| Field | Meaning |
|---|---|
| `parent` | Id of the item it serves, in the same topic (for a project's goal also `topic/id`, see below). Any depth. An empty string takes it out. An unknown id or a circle holds nothing; `hint` names the mistake. |
| `level` | `goal` (what the owner wants) or `direction` (a way there). Absent: ordinary work. |
| `lead` | Who answers for the node for good: a member or a role such as `coordinator@agent-herder`, so a new coordinator inherits the plan. `assignee` stays whoever works on it right now. |
| `measure` | `{what, start, now, target}`, short texts. `now` is a real reading, not the number of closed items. |

An item is a **branch** when it has a `level` or an item under it. A branch is never handed out as work.

## What runs by itself

`tree.rs` (pure) says for every open branch what it needs, from the items and the clock; nothing about it is stored.

1. **Moving**: something under it is being done or can start, or the branch was itself decided after its last change below and only put-off items wait under it. Leave it alone.
2. **Needs a decision**: it has no item under it that moves, or nothing below has changed for a day, and nobody has decided on the branch since. Put-off work moves nothing: items waiting for their time (`due`, `until`) do not move a direction, so a direction with only put-off items under it needs a decision, unless its own line was decided after its last change below. A branch put off itself with `due` waits for that time.
3. **Waits for the owner**: it has a `question`.

A branch that needs a decision is offered to its `lead` by one letter. After an hour without an answer (no lead: at once) the hand-out starts a planner, the way it starts a worker for a free item, on the models of size L. So the plan goes on although every chat sleeps.

The planner gets the path up to the goal, the measure, what closed since the last decision with its proof, what is stuck, and for a `goal` also open items without a parent. It does this:

1. reads the measure anew;
2. closes the branch if its own check holds. All items under it being done proves nothing;
3. otherwise files the next one to five items under it, with `size`, `check` and `gain`; drops what no longer serves the goal; if the measure has not moved although items closed, changes the way instead of adding more of the same;
4. asks the owner (`question`) only what the owner alone can decide;
5. or puts the branch off with `due` and says why.

Its answer becomes the note of the branch, which stays open unless the planner closed it, put it off or asked the owner. That note is the decision, so the same state never starts a second planner.

If a decision depends on who last changed a file, use the relevant checkout and set `file` to the exact path relative to the current directory:

```sh
git --literal-pathspecs log -1 --follow --format='%H %an %aI' -- "$file"
git --no-optional-locks --literal-pathspecs status --porcelain -- "$file"
```

The first command gives the last matching commit in the current branch's available history, its recorded author and author date. No result means there is no commit evidence in that checkout. If status shows local changes, report the commit separately from those changes. Name a session as the local editor only if its log records a successful edit of that file in that checkout; a GrepMesh hit can help find the event, but a mention or timestamp is not an edit. Without the event, say the local editor is unknown. Use the evidence to decide whether the condition holds, without changing the file.

The existing session inspector also offers “Проверить редактора” for an exact local checkout file. It reads only that path: the Git commit author for a clean tracked file, or a successful, linked whole-file write/add receipt whose recorded checkout and current bytes match. It reports the previous commit separately if the working file is dirty. A mention, a relative path with no recorded checkout, incomplete history, an unsupported edit receipt, a remote checkout, or changed bytes cannot prove the last local editor. Such cases say “неизвестен” rather than attributing the file to the current session. This is recorded evidence, not a system-wide file-audit log; no background scans, new index or additional storage are required.

## On the board

The progress board shows a section «План» above «Сейчас в работе» when the project has a branch: the goal, its directions folded, inside them items and subitems. It is drawn as a tree: the goal, a card for each direction with a bar for how far its measure has come from start to target, and one mark per item (ждёт вас, застряло, в работе, в очереди, отложено, готово); the words come on a press. Two views, remembered: directions in a row under the goal (wide screens) or in a column (phones). `/unfinished?plan=<topic>` opens the plan of one project; `goal_set` and the brief `goal_list` answer this link as `plan`, and the agent gives it to the owner. Each branch says its title, its measure as «было → сейчас → цель», one status (движется, решается следующий шаг, ждёт вас, отложено до …, цель достигнута), «в работе, в очереди, готово» and the last decision. Never a percentage of closed items. «Сказать своё» passes the owner's word to a branch: `goal_set` with `say`, accepted only with `me: "owner"` and only on a branch. The branch then needs a decision at once, and its lead gets the words marked as the owner's.

The same board has a second face, «Кто кого ждёт» (`/unfinished?view=waits`, in a chat `progress_show` with `view: "waits"`): a map over all projects of what waits for what. What holds stands left with the number of items that hang on it, what waits stands to the right. An item waits through `after`; through `until` in words when its holder follows an open item; and through GitHub, when its note names a PR that merge-green last saw in checks. Items that wait for the same and hold the same are one pile, a wait already said through another item is not drawn twice, a circle is cut and marked, and finished items disappear with the next reading. Free items are not on it. A call that changes only an item's `title` keeps the time of its last movement, so «без новостей … ч» stays true.

### Reading the links of one item or session

- `goal_set {topic: "app", id: "ship", after: ["tests", "other-project/api"]}` keeps the local ID shorthand. A qualified dependency uses the named project's item, not an item of that name in this project. A known open dependency holds the hand-out; closing the last one releases it. The next mailbox scan sees a cross-topic release even if the waiting item's topic did not change; the assignee or the member for its area gets one release letter. Unknown items and open dependency cycles do not block.
- `goal_list {topic, id}` returns the item and its plan path as before, plus `work: {sessions, waitsFor, waitedBy, issues}`. Session rows name the confirmed `harness/session_id`, the herder `session_ref`, whether the session works now, and the recorded role (`worker`, `repairer`, `planner`; null when the historical role cannot be proved). `goal_list {session: "<session_ref>"}` reads the other way: each linked item's path and its waits. A session must be readable by the caller.
- The item-to-item edges are the effective `after` edges; the full task list also gives them as `unmetAfter`. The item read includes a PR if the work journal names it and merge-green is checking it, a resource wait attributable to that one item, and a recorded unanswered blocked-decision letter. It does not interpret notes as evidence of a dependency. `issues` tells when only part of the journal was read or when recorded sessions could not be confirmed.

## Put-off work

Put off means open, with a reason in `note` and what brings it back: a date (`due`), another item (`after`), or a condition in words (`until`, one short sentence, for example "when there are more limits"; an empty string clears it).

Put-off work always has a date, so that nothing is put off for ever: `until` or `remind` without a `due` that is still ahead gets one a week later, at 10:00 in Moscow (`remind.rs`). The answer of `goal_set` and the board show it («отложено до …»), and `due` changes it.

If `goal_set` sets the date for you, its `hint` tells you the date and how to override it with `due`. The date is visible in the shared list.

**What the owner put off** (`remind: true`) comes back to the owner. On its day herder writes the question «Вы откладывали: … Что делаем?» on the item, once; from then on it is an ordinary question of the board, and nobody starts the item meanwhile. «Делаем сейчас» frees it for the hand-out, «Напомнить через неделю» moves the date, «Больше не нужно» cancels it. Words of the owner's own go to whoever filed it, and until those are acted on the owner is asked again the next day. Whoever starts the item ends the reminder.

**A blocked item** has a \`blockedHandler\` in the full and single-item \`goal_list\` views. A follower with a bound mailbox session gets the decision request; a recorded refusal moves it to the direction's reachable lead, or to the project's coordinator role if there is no reachable lead. The role can keep the letter for its next holder. A letter is written at most once to each selected recipient per blocked episode, even across restarts or note edits. A blocked item does not start another worker or a parallel planner for the same blockage.

Only an explicit \`needsOwner\` question with options goes on the board as a decision for the owner. Its mail goes to \`claude-goal-tree\`, not to the owner. A bare mark or question without options stays with a reviewer to sort out. Herder does not infer a blocking reason from a note.

**What an agent put off** with `until` is **Later** and nobody is offered it until its `due`. Then it needs a decision, like a branch: its lead gets one letter, or a planner starts. The planner's prompt names the condition and the reason; it starts the work (`until: ""`, state open, no assignee), puts it off again with a fresh reason (a week later, or on the new `due`), or asks the owner if only the owner can know. An older item without a date is looked at 7 days after its last change. The planner's answer on such an item is a decision, never its proof of work. Put-off items under a branch are listed in each decision prompt of that branch with their conditions (`Put off … until: …`).

An agent that joins a topic with a goal (`mailbox_join`), or calls `goal_list {topic, me}` there first, gets `tree`: two lines, the goal and the direction its own items serve, or the ids of the open directions when it has none. Once per agent and topic (marked in `tree-told.jsonl` beside the topics).

At the end of a turn the Stop hook keeps its question about unfinished items and adds one line only when the session holds an open item without a parent in a topic that has a goal. Still one question per session end, never two turns. Whether the owner told the session to put something off and it filed nothing cannot be seen without a model, so herder does not ask about it.

The server instructions say in one line that what the owner wants or puts off goes into the tree in the same turn, without being told. None of this wakes a chat.

## Wishes

The shared goal tree is the only list of wishes (owner, 30.12.2026). File a wish in the same turn with `goal_set` in the project topic under the direction it serves. Start `text` with the owner's own words and include the date and a link to the message when available. Set `gain: owner` only for what the owner asked for. Begin an agent proposal with «Предложение агента <name>». When putting work off, set a `due` date; if the owner put it off, set `remind: true` as well. A standing requirement goes into the project's `AGENTS.md`, not the work queue.

## Above the projects

The end goal of herder, in the owner's words: one main coordinator that looks after everything and answers agents' questions. One chat has too little context for that today, so the tree is built to be read in levels:

- Each project has its own tree in its own topic, kept by its coordinator (`lead: coordinator@<project>`).
- `goal_list {brief: true}` returns branches only, for one topic or all: id, title, need, measure, counts, the last decision in one line, open questions. Never the texts of items. Without a topic it stays under 8 KB: what waits for a decision or the owner comes first, the rest is counted.
- The goal of a project may name a goal of another topic as `parent` (`topic/id`). This link only places it in the brief view; it wakes nobody and holds nothing, so projects stay independent.
- Details are opened on demand: `goal_list` with the topic and `id` of one branch.

## Rules that follow

- Closing a branch with open items under it works and names them in `hint`.
- Open items below a cancelled branch are not handed out. Opening the branch again brings them back.
- An item without `gain` takes that of the nearest branch above it.
- A worker's prompt says in one line per level what its item is for.

## What the owner says

- «Веди план через пастуха»: open the project's tree, or create it from the owner's words, and lead it.
- «Работай через пастуха»: file items for one small goal, under the direction they serve if there is a tree. Said to the lead of a tree without a small goal, it means the plan.
