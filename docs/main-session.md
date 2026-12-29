# The main session of a project

**Status: design, not built yet.** The items `agent-herder/main-session-core`, `main-session-successor` and `main-session-page` build it. The last one merged removes this line.

Requested by the owner, 29.12.2026: a session that is the only active one in a project, with no other coordinator there, becomes the coordinator by itself. Every project always has a main session, so that the owner can say in any chat "write to it" or "ask it".

There is no new role and no second store. The main session is the holder of `coordinator@<project>` ([coordination](system/coordination.md)). What is new: herder gives the role by itself, keeps it while the session works, and finds a successor.

## Who gets it

`main_session.rs` (pure) decides from the state of the topic, the session rows and the clock. A session is a candidate when all of this holds:

- the owner started it (`startedBy: owner`). `agent` and `unknown` are never candidates, so workers of the hand-out, children, test chats and scheduled runs drop out;
- its home is this project: the main checkout of its working folder (a worktree counts for its repository), or the workspace it declared. No home, no candidate: a temporary folder, the home folder, a folder of many projects. Writing letters in the topic of a project does not make it a home;
- it moved less than 24 hours ago, is not archived and was not stopped by the owner.

A thread of a claude.ai project stands for the chat of that project (`claude-web:chan_…`), never for itself. The home of such a chat is its project's only repository; with several repositories, the topic whose name or `projectNames` match the title. The Dots are never candidates: they work for every project.

| Role now | Candidates | What happens |
|---|---|---|
| held, term running | any | nothing. A live holder is replaced only by the owner's word |
| empty or term over | one | it gets the role |
| empty or term over | several | the one the owner wrote to last gets it |
| term over | none | the last holder stays the address, as today |
| released by its holder | that holder | nothing for a day: it said no |

The line in the topic says that herder gave it (`via: herder`) and why. Work of the session renews the term, not only its letters.

The new holder is told once, in Russian or English as its chat is, what the role means: letters to `coordinator@<project>` come to it, the plan of the project is its to lead, `release` gives it back. **The notice never starts a turn.** It goes into a turn that is running; otherwise it comes with the first letter that wakes the session.

## When the holder has gone cold

A letter to the role always arrives. For a letter that wakes, herder chooses before delivery:

1. the holder is not cold, or waking it is not clearly dearer, or the price is unknown: the holder is woken, as today;
2. it is cold and a new chat costs less than 60 % ([the existing estimate](system/coordination.md)): a successor;
3. it cannot take letters any more (archived, deleted, refused for good): a successor, whatever the price.

The successor is a new session of the same harness and folder. It gets the letter, the shortened history of the old chat and a short handover: open items, the plan if the project has one, the last decisions in project memory. The member keeps its id and only its session changes, so the address, the items and the letters that wait stay in place. The old chat is not closed. A creation with an unknown outcome is never repeated.

The lasting chat of a claude.ai project is never replaced: claude.ai shortens it by itself.

A letter to a project whose role is empty goes to the owner's latest session there within 30 days. If there is none, a `question` or `important` starts a main session in the project's folder on the models of size L; any other letter waits for the next session of the owner there, which gets the role and the letter. This is on purpose: a report nobody asked for is no reason to pay for a new session.

## What the owner sees

- In any chat: "напиши координатору проекта X", "узнай у главной сессии X". The agent sends a letter to `coordinator@X`, always tagged `question`, because the owner waits for it, so it wakes or starts a main session; the answer comes back into the same chat.
- On herder's page «Проекты»: the main session of each project, a link to it, since when, and «Сделать главной» for another one. In the list of chats the main session has a mark.
- `/main` as the first word in a chat gives this chat the role by the owner's word. It is read from the owner's own message, as `/take` is.

## Settings

`mail.main_session` in `harness-runtime-settings.json`, read without a restart: `{"on": true, "off": ["project"], "successor": true}`. Without the section it is on.
