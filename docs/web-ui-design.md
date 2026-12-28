# Web UI: one design

Every page of the web UI (`src/web-ui`) uses the same parts. Read this before you change a page.

## Where things live

- `tokens.css`: the only file with theme colours, text sizes, corners and widths, for both themes. Never write a colour of your own.
- `design.css`: the shared parts listed below. If a page needs something new, first look whether a shared part does it.
- `sections.ts`: the names, menu order and one-line leads of all pages.
- `page-head.tsx`: `PageHead` is the only page title. `PageFrame` in `main.tsx` already puts it on every section page, so a page component must not draw a second title.

## Shared parts

| Need | Use |
| --- | --- |
| Block on a page | `.card`, title `.section-title` |
| List of things | `.rows`, each with `.row-top` (name left, state or action right) and `.row-sub` (muted details) |
| Key figures | `.tiles` with `.tile` |
| State | `.state.ok`, `.state.wait`, `.state.bad`: a coloured dot plus a word, never colour alone |
| Message | `.notice`, `.notice.bad`, `.notice.wait` |
| Nothing to show | `.empty`: what would be here and what to do |
| Button | `.btn`; one `.btn.main` per page at most; `.btn.danger` for deletion |
| Tabs, choice of one | `.tabs`, `.pick` |
| Input with label | `.field`, explanation in `.hint` |

## Look

- Green works, amber waits, crimson is an error, coral is only for the main action and the current place.
- Rows inside one card instead of a stack of cards. No card inside a card.
- Text is at least 13 px. No capitals-only labels, no letter spacing.
- The first screen answers the question of the page. Rare settings and technical details go into a closed `<details>` called «Подробности».
- 390 px wide phone: nothing sticks out sideways, buttons are at least 44 px high.
- Both themes must be readable (contrast 4.5 for text).

## Words

- Plain Russian, short sentences, as you would say it to a person who has never seen the code.
- No internal names on the screen: ids, error codes, field names, file paths, names of libraries. Say what happened and what to do. The raw code may stand under «Подробности».
- Say «чат» for a session, «агент» for a worker, «машина» for a host, «среда» for a harness, «процесс» for a workflow, «пастух» for this product.
- Do not say the same thing twice on one page and do not explain how the page is built.
- Times are relative («5 минут назад») or local, never ISO strings.

## Before the pull request

- Pure functions decide what to show and what words to use, with a unit test each; components only draw.
- `npx vitest run tests/web-ui-design.test.ts` and the tests of the page pass.
- Look at the page yourself at 1440x900 and 390x844 in both themes and attach the pictures to the pull request.
- Remove the page's old CSS rules that nothing uses any more.
