---
name: wowsir
description: Test and drive websites with the `wowsir` headless browser CLI. Use when asked to check a web page or flow, verify a UI change in the browser, reproduce a frontend bug, or write or run a browser test.
---

# wowsir: browser testing for agents

`wowsir` is a CLI. Each command is one shell call. The browser stays alive between calls.

Run each `wowsir` command on its own, or chain them with `&&` / `;`. Don't pipe its output into other commands (`wowsir text | head`), redirect it (`> /dev/null`), or wrap it in `$(...)`. Those calls get sandboxed, and wowsir can't reach its daemon there. Use wowsir's own filters (`--grep`, `--max`, `--in`) instead. If even plain `wowsir` calls fail with socket or permission errors, the sandbox is blocking it: tell the user to add `"sandbox": { "excludedCommands": ["wowsir *"] }` to their Claude Code settings, or to use wowsir's MCP server.

## Read-only: look without changing anything

On a real or shared system (production, a customer's tenant, anything you weren't asked to change), turn read-only on before you click around:

```bash
wowsir readonly on
```

Then saves, deletes, form posts, WebSocket messages and GETs whose path says `logout`/`delete`/`remove` are blocked. That covers this tab, its frames, and popups or tabs it opens (from their first request). Each block prints `! read-only: blocked POST /api/lights/3 …` (several fold into `blocked 5 writes: POST /collect ×3, … (+2 page errors they caused)`; add `--verbose` to list each), the page shows its normal failure, and `wowsir net --request /api/lights` shows the payload it would have sent. Clicking Save to see what a form sends is therefore safe.

- Some sites open read-only by themselves: the user lists them in `~/.wowsir/readonly`, and `open` says so. A line with `lock` means you can't turn it off; ask the user instead of working around it.
- When the user asks you to change something, turn it off for that one change, then on again:
  `wowsir readonly off` → do the update → `wowsir readonly on`. Say in your reply that you made a real change.
- A request that only reads but is sent as POST (search, GraphQL queries, a SignalR connect): `wowsir readonly allow /api/search`.
- `mock` rules answer before read-only, so `mock POST /api/save 200` fakes a successful save while everything else stays blocked.
- Tests: put `readonly strict` at the top of a `.wowsir` file. A step that tries to write then fails the test (`tried to write while read-only (strict): POST /api/…`), so an accidental write is caught instead of happening.
- `wowsir readonly` shows the state and how many requests were blocked.

## Login

Saved logins (`~/.wowsir/auth/*.json`) load into every new session automatically. If an action prints `! redirected to a login page`, don't try to log in yourself. Ask the user to run `! wowsir login <site-url>`: a window opens, they sign in, and the cookies are saved and pushed into running sessions. If they have a debug Chrome open, `wowsir login --from http://127.0.0.1:9222 <domain>` copies the cookies from it. Use `--no-auth` for a logged-out session. To test the logged-out experience, or to force a fresh sign-in, run `wowsir logout <site>`: it deletes the saved login and wipes that site's cookies and storage from running sessions.

When a sign-in is needed, run `wowsir login <protected-page-url>` with run_in_background yourself. A window opens on the user's screen, they sign in (BankID, Entra, ...), and it closes by itself once the page opens signed in (wowsir checks with the saved cookies first, so a two-step sign-in left halfway keeps the window open). Tell the user it's waiting for them. On a shared PC, add `--keep 8h` so the saved login deletes itself. Exit 0 means the login works; `login incomplete` (exit 1) means nothing was saved: ask the user to run it again and finish every step.

## Core loop

1. `wowsir open <url>` prints a page outline with refs like `@e5`.
2. Act on refs: `wowsir click @e9`, `wowsir fill @e5 "a@b.c"`, `wowsir select @e8 Norway`, `wowsir check @e7`, `wowsir press Enter`.
3. Read the result printed by the action. You usually don't need another snapshot.
   - `ok …` means the action succeeded. `FAIL …` means it didn't, and the output includes the reason and the current interactive elements.
   - `→ url` means the action navigated.
   - `! …` lines are console errors, uncaught exceptions, failed or 4xx/5xx requests, and dialogs. Treat them as bugs to report.
   - `· console.warn: …` summarizes warnings the page logged (deprecations, React key warnings…): worth a look, not necessarily bugs.
   - `~ N changed:` is followed by `+`/`-` lines: what appeared or disappeared on the page.
4. Assert with `wowsir expect text "Welcome"`, `wowsir expect url /dashboard`, or `wowsir expect no-errors`. Exit code 1 means failure.

## Waiting

Actions already wait for the page to settle. For anything slower: `wowsir wait text "Saved"`, `wowsir wait gone "text=Loading"`, `wowsir wait url /done`, or a plain pause with `wowsir wait 500` (milliseconds). After `press Tab`, the output line `focus → …` says where focus went.

## Reading less

- `wowsir snap -i` shows interactive elements only.
- `wowsir snap --grep checkout` shows matching lines plus their parents.
- `wowsir snap --in "form"` or `--in @e12` scopes the outline to one element.
- `wowsir snap --viewport` shows only what's on screen.
- `wowsir text @e20` returns the plain text of one element.
- Use `-q` on an action to skip the diff when you're chaining steps.
- Long runs of similar elements (map markers, big lists, table rows) fold to the first five plus `… 430 more button (…)`. To see or reach the rest, use `wowsir snap --in @e12` (the container), `wowsir snap --grep Helsinki`, or `wowsir snap --all`.

## Stale deploys and caching

wowsir's browser keeps its HTTP cache for as long as the daemon runs. Sites that send `cache-control: max-age=…` (GitHub Pages: 10 minutes) can therefore show you an older deploy than `curl` sees. When `open` or `reload` reused a cached page, the output says `! page came from the browser cache, not the server (sent 4m ago; cache-control: max-age=600)`. Then:
- `wowsir reload --hard` fetches the page and its files fresh (like Shift+Reload, past service workers too);
- `wowsir cache` shows where the document came from and its caching headers (`age`, `x-cache: HIT` = the CDN's copy);
- `wowsir net` marks responses served from a cache;
- `wowsir cache off` makes every request go to the server while you test a deploy; `wowsir cache clear` empties the cache.

## Targets

Quote CSS selectors that start with `#` on the command line (`wowsir text '#total'`): the shell treats an unquoted `#total` as a comment and wowsir never sees it. In `.wowsir` files and over MCP, `#id` works unquoted, and `# note` (hash, then space) is a comment.
Commands that take only a target (`click`, `hover`, `tap`, `check`, `focus`) read the rest of the line as the target, so `click .list button.active` works unquoted. Commands that also take a value (`fill`, `select`, `upload`) need a selector with spaces quoted: `fill '.form input[name=q]' hello`.

`@e12` · `button:Sign in` · `textbox:Email` · `link:Pricing` · `h1:Welcome` · `text=Forgot password` · CSS (`#id`, `[data-testid=x]`).
Chain with ` >> ` to pick an element near another one: `"h2:Shipping >> checkbox:Gift wrap"` takes the first match after that heading in its section, and `"text=You have unsaved changes >> button:Discard"` finds the Discard next to that message. `snap --in <heading>` and `text <heading>` cover the heading's whole section.
A ref stays valid while its element exists. If you get "stale ref", run `wowsir snap`.
If a target matches several elements (a Delete button on every row), wowsir acts on the first and says so: `! 2 elements match button:Delete: used @e4 (in "Buy milk"); also @e7 (in "Walk dog") → 'text=Walk dog >> button:Delete'`. When you see that line, check it was the one you meant; if not, use the suggested target or the ref. Inside `wowsir run FILE` an ambiguous target fails the step, so a test always says which element it means.

## Layout stability

To check that controls don't move (steppers, toolbars, mobile vs desktop):
```
wowsir watch button:Previous button:Next "#bar"
wowsir click button:Next          # → `! moved: button "Next" @e5 y 538→528 (-10)` if it shifted
wowsir expect still               # fails if any watched element moved or jumped since `watch`
wowsir screenshot --mark          # outlines + coordinates of the watched elements, to judge the result
```
wowsir samples watched elements every frame, so `! jumped: … y 538→528→538` reports a control that moved and came back during one action (e.g. while a status message flashed). Positions are page coordinates, or viewport coordinates inside fixed/sticky bars, so scrolling isn't reported as movement. `viewport` changes are reported too.

## Making a regression test from your exploration

```
wowsir record clear
... do the flow with refs ...
wowsir expect text "Order confirmed"
wowsir record save tests/checkout.wowsir     # refs become stable selectors
wowsir run tests/checkout.wowsir            # deterministic replay, no LLM
```

Run a whole suite with `wowsir run tests/*.wowsir --parallel 4`: each file gets its own fresh session.

Need a stable target to write into a test yourself? `wowsir locator @e12` prints one (`'text=Walk dog >> button:Delete'` for a button repeated on every row) plus the matching Playwright locator.

If the team runs Playwright, save the recording as a Playwright test instead: `wowsir record save tests/checkout.spec.ts`, or convert a `.wowsir` file with `wowsir export tests/checkout.wowsir` (writes `checkout.spec.ts`). Steps Playwright can't do the same way (iframes, closed shadow DOM, new tabs, layout watching) are marked with comments to adjust by hand.

Multi-step scripts can be written directly: `wowsir run - <<'EOF'` followed by one command per line, then `EOF`.

## Safari / iPhone (WebKit)

wowsir drives Chrome only. When the site is mainly used on iPhone or in Safari, or a bug only shows up there, explore and fix in wowsir as usual, then check the flow in WebKit through Playwright:

1. Write the flow as a `.wowsir` file with stable targets (`role:name`, `text=`, CSS), or `wowsir record save flow.wowsir` after exploring. Refs like `@e12` only exist in a running session and export as a `TODO`.
2. Export it: `wowsir export flow.wowsir` writes `flow.spec.ts`.
3. Write a `playwright.config.ts` next to it that emulates an iPhone. The export sets only the viewport size; a device also brings Safari's user agent, touch and pixel ratio:
   ```ts
   import { defineConfig, devices } from '@playwright/test';
   export default defineConfig({ projects: [{ name: 'iphone', use: { ...devices['iPhone 15'] } }] });
   ```
4. Run it: `npx playwright test flow.spec.ts`. The first time needs `npm i -D @playwright/test` and `npx playwright install webkit` (about 100 MB). Ask the user before installing anything into their project; a scratch folder works too.

This is the WebKit engine, not real iPhone Safari: the mobile toolbar, `100vh`, fonts and some touch behaviour still differ, so say that a check on a real phone remains worthwhile. Steps the export can't translate (cross-origin iframes, closed shadow DOM, new tabs) are marked with comments in the spec.

## Other

- Debugging: `wowsir console --errors`, `wowsir net --failed`, `wowsir net --api`, `wowsir net --body /api/items` (response body of the latest matching request), `wowsir net --request /api/save` (the body a request sent, including blocked and mocked ones), `wowsir errors`, `wowsir eval "window.store.state"` (runs in the page's main world). For longer scripts, or to avoid quoting trouble, write the JavaScript to a file and run `wowsir eval --file check.js`. In `.wowsir` files and over MCP, `eval` takes the rest of the line verbatim, so quotes inside the JavaScript are kept. On Windows PowerShell 5.1, which mangles double quotes passed to programs, always use `eval --file`. `eval` prints only its result on stdout (wowsir's own notes go to stderr), so JSON from `eval 'JSON.stringify(...)'` parses as is.
- Saving pages or data: `wowsir text -o page.txt`, `wowsir html -o page.html`, `wowsir eval -o data.json --file extract.js` write the whole result to a file (no 8000-character cut). `wowsir fetch URL -o FILE` saves the server's response (HTML source, JSON, PDF, images) using the session's cookies, so it works on signed-in sites; a relative URL is resolved against the current page. For pages built by JavaScript, `open` each one and use `text -o`; to save many, run them in one `wowsir run -`.
- Showing the user a page: `wowsir --headed <any command>` puts this session in a visible window. A hidden session moves there with its cookies and page; other sessions (other agents') keep running, so there's no need to `wowsir stop`. Closing the session closes the window.
- Screenshots: `wowsir screenshot` prints a path. Use it only for visual checks; text is cheaper.
- Parallel or isolated runs: add `-s <name>` to every command. Each session has its own cookies and storage.
- Iframes, including cross-origin ones (payment, sign-in widgets), show up in the snapshot under their `iframe … cross-origin` line; use their refs or role:name targets like any other. Errors from frames and workers end with `(in iframe host)` / `(in worker file.js)`.
- Dark mode: `wowsir theme dark` (also `light`, `reduced-motion`, `off`).
- Mobile: `wowsir viewport mobile` (touch, coarse pointer and a mobile user agent).
- Scrollable lists and panels: `wowsir scroll 'list:Results' 600` (or `down`/`up`) scrolls inside the element; `wowsir scroll T` alone scrolls the page to it.
- Tri-state checkboxes show `mixed`; `expect mixed T` asserts it, and `check`/`uncheck` click through mixed until they reach the state you asked for.
- `prompt()` dialogs: `wowsir dialog accept 'some text'` before the click that opens them.
- Things with no element to target (map markers, canvas, charts): `wowsir click --at 458,341` clicks a viewport point and says what it hit; `wowsir tap 458,341` (or `tap T`) sends a touch tap.
- Multi-select: `wowsir click @e5 --mod` (Cmd on macOS, Ctrl elsewhere), `--shift`, `--ctrl`, `--alt`.
- Long dropdowns: `wowsir snap --full` lists every option untruncated.
- Error/empty/loading states without touching the backend: `wowsir mock /api/items 500`, `wowsir mock /api/items --json '{"items":[]}'`, `wowsir mock /api/items abort` (network failure), `wowsir mock /api/items --delay 3000` (the action returns while the request is held, so you see the loading state). The pattern is a URL substring or glob. `wowsir mock` lists mocks with hit counts, `wowsir mock off` clears them. Mocks apply from the next request, so click refresh or `wowsir reload`. Put a method first to mock only that: `wowsir mock POST /api/lights 200 --json '{}'` fakes the save while the GET that loads the page stays real.
- Tabs: when a click opens a popup or a `target=_blank` page, wowsir switches to it and prints `! new tab N opened`. When a popup closes itself (e.g. after a sign-in), wowsir goes back to the opener. `wowsir tabs` lists tabs, `wowsir tab N` switches, `wowsir tab close` closes the current one.
- Speed up heavy pages: `wowsir block lite` (blocks images, fonts, and media).
- Waiting: actions already wait for the page to settle. Use `wowsir wait text "Done"`, `wowsir wait gone ".spinner"`, or `--timeout 15000` for slow things.
- If a command ends with `! no daemon`, the sandbox blocks wowsir's background process, so every call starts a fresh browser on a blank page. Explore and act in one call instead: `run -` prints each step's output like a single command would (the snapshot, text, what changed), and refs from a `snap -i` work until the run ends. Look first, then act on what you saw in a second run:
  ```sh
  wowsir run - <<'EOF'
  open localhost:3000/login
  snap -i
  EOF
  wowsir run - <<'EOF'
  open localhost:3000/login
  fill textbox:Email a@b.c
  click button:Sign in
  text main
  EOF
  ```
  Refs (`@e5`) don't survive into the next run, which starts a new browser: in later runs use role:name targets (`button:Sign in`) or `text=…`.
- Clean up with `wowsir close` (ends the session) or `wowsir stop` (stops the daemon and browser).

## When wowsir itself gets it wrong

If wowsir misbehaves (an element missing from the outline, a wrong diff, a crash, a confusing message), tell the user and offer to write a bug report for https://github.com/ErikWahlstrom/wowsir/issues. Include `wowsir --version`, the commands you ran, what you expected and what you got, and a small HTML snippet that reproduces it if you can. The repository is public: describe the site generically and leave out internal URLs, names, credentials and customer data.
