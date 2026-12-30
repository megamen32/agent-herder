# The goal tree

**Status: design, not built yet.** `goal_set` refuses the fields below until the items `agent-herder/goal-tree-core`, `goal-tree-planner`, `goal-tree-board` and `goal-tree-remind` are merged. The last of them removes this line.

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

1. **Moving**: something under it is being done, can start, or waits for its time. Leave it alone during normal planning; a spare hand-out place can trigger an early review (see rule 2).
2. **Needs a decision**: it has no item under it that moves, or nothing below has changed for a day, and nobody has decided on the branch since. A branch put off with `due` waits for that time. If hand-out and planning are enabled, all free sized work in the topic has been placed, and a place is still free, the hand-out can review one moving direction early. It picks the direction with the most eligible put-off items: open, unassigned, not an owner reminder (`remind: true`), no open question for the owner, and no open prerequisite. Directions with a `lead` or a decision in the last six hours are skipped. There is still only one planner per topic.
3. **Waits for the owner**: it has a `question`.

A branch that needs a decision is offered to its `lead` by one letter. After an hour without an answer (no lead: at once) the hand-out starts a planner, the way it starts a worker for a free item, on the models of size L. So the plan goes on although every chat sleeps.

The planner gets the path up to the goal, the measure, what closed since the last decision with its proof, what is stuck, and for a `goal` also open items without a parent. It does this:

1. reads the measure anew;
2. closes the branch if its own check holds. All items under it being done proves nothing;
3. otherwise files the next one to five items under it, with `size`, `check` and `gain`; drops what no longer serves the goal; if the measure has not moved although items closed, changes the way instead of adding more of the same;
4. asks the owner (`question`) only what the owner alone can decide;
5. or puts the branch off with `due` and says why.

For an early review, the planner gets the direction’s eligible put-off items and the topic’s free items without a size or assignee. It can reopen up to ten items delayed only for order, time or priority (`state: open`, `size`, `until: ""`, `due: ""`, and an absolute `cwd` if the topic has no folder), close finished work with proof, and consolidate duplicates. It leaves work waiting for the owner, a named outside event or a real date alone, and sizes the free unsized items without assigning them.

Its answer becomes the note of the branch, which stays open unless the planner closed it, put it off or asked the owner. That note is the decision, so the same state never starts a second planner.

## On the board

The progress board shows a section «План» above «Сейчас в работе» when the project has a branch: the goal, its directions folded, inside them items and subitems. Each branch says its title, its measure as «было → сейчас → цель», one status (движется, решается следующий шаг, ждёт вас, отложено до …, цель достигнута), «в работе, в очереди, готово» and the last decision. Never a percentage of closed items. «Сказать своё» passes the owner's word to a branch: `goal_set` with `say`, accepted only with `me: "owner"` and only on a branch. The branch then needs a decision at once, and its lead gets the words marked as the owner's.

## Put-off work

Put off means open, with a reason in `note` and what brings it back: a date (`due`), another item (`after`), or a condition in words (`until`, one short sentence, for example "when there are more limits"; an empty string clears it).

An item or branch with `until` is **Later** and nobody is offered it. It comes up for a look on its `due` when that was set after its last change, else 7 days after its last change. Then it needs a decision, like a branch: its lead gets one letter, or a planner starts. The planner's prompt names the condition and the reason; it starts the work (`until: ""`, state open, no assignee), puts it off again with a fresh reason (the next look is again a week later, or on the new `due`), or asks the owner if only the owner can know. Every change resets the look, so one state brings one letter. The planner's answer on such an item is a decision, never its proof of work. Put-off items under a branch are listed in each decision prompt of that branch with their conditions (`Put off … until: …`).

An agent that joins a topic with a goal (`mailbox_join`), or calls `goal_list {topic, me}` there first, gets `tree`: two lines, the goal and the direction its own items serve, or the ids of the open directions when it has none. Once per agent and topic (marked in `tree-told.jsonl` beside the topics).

At the end of a turn the Stop hook keeps its question about unfinished items and adds one line only when the session holds an open item without a parent in a topic that has a goal. Still one question per session end, never two turns. Whether the owner told the session to put something off and it filed nothing cannot be seen without a model, so herder does not ask about it.

The server instructions say in one line that what the owner wants or puts off goes into the tree and `WISHES.md` in the same turn, without being told. None of this wakes a chat.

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
