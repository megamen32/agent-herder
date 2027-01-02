# Web UI: one design

Every page of the web UI (`src/web-ui`) uses the same parts. Read this before you change a page.

## Where things live

- `tokens.css`: the only file with theme colours, text sizes, corners and widths, for both themes. Never write a colour of your own.
- `design.css`: the shared parts listed below. If a page needs something new, first look whether a shared part does it.
- `codex-navigation.tsx`: the menu, and in `SECTIONS` the names, order and one-line leads of all pages. `PageHead` is the only page title. `PageFrame` already puts it on every section page, so a page component must not draw a second title.

## Shared parts

| Need | Use |
| --- | --- |
| Block on a page | `.card`, title `.section-title` |
| List of things | `.rows`, each with `.row-top` (name left, state or action right) and `.row-sub` (muted details) |
| Key figures | `.tiles` with `.tile` |
| State | `.state.ok`, `.state.wait`, `.state.bad`: a coloured dot plus a word, never colour alone |
| Message | `.notice`, `.notice.bad`, `.notice.wait` |
| Nothing to show | `.empty`: what would be here and what to do |
| Button | native `<button>` with the shared quiet surface; `.btn` for the standard size, `.btn.main` for the one primary action, `.btn.danger` for destructive actions |
| Tabs, choice of one | `.tabs`, `.pick` |
| Input with label | `.field`, explanation in `.hint` |

## Look

- Green works, amber waits, crimson is an error, coral is only for the main action and the current place.
- Rows inside one card instead of a stack of cards. No card inside a card.
- Text is at least 13 px. No capitals-only labels, no letter spacing.
- The first screen answers the question of the page. Rare settings and technical details go into a closed `<details>` called «Подробности».
- 390 px wide phone: nothing sticks out sideways, buttons are at least 44 px high.
- Both themes must be readable (contrast 4.5 for text).

## Show, don't tell

- Reading is slow, seeing is fast. A figure that is compared (strength, share, what is left, with and without) is a bar on one scale for all rows, longer is better, with one short figure beside it: `.model-meters` in `settings/worker-models.tsx`, `LimitBar` for limits.
- A missing value is a dashed line with a word («нет оценки»), never an empty place.
- Ask of every element what it gives the user. No answer: remove it. Details go under «Подробности».
- Name a model with its version on the site (via `humanModelName`) and in agent replies. Never guess a missing version or group different versions together in statistics.

## Actions at rest

- A button must already look pressable before hover, focus or touch, even when it only has an icon. Use the shared soft accent surface and accent ink in `design.css`; the pairs in `tokens.css` meet WCAG AA in both themes. Do not clear the background and border in a feature stylesheet.
- Keep one strong primary action on the screen. Destructive actions use the danger colour. Keep a visible keyboard focus ring; a hover effect is not a substitute.
- In dense lists, make the small action itself recognisable, not the whole row. Session and page destinations are links, not buttons. A native disclosure with a visible marker can stay a disclosure.
- The rendered-button fixture checks all routes at 1440 and 390 px in both themes, including the embedded work board. Run `node tests/native/web_ui_button_surfaces.mjs` against the Vite bundle with the same Playwright environment as the other browser fixtures.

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
