---
name: browse
description: Drive Safzan's real, signed-in browser profiles (Chrome, Helium) from omp with the `browse` CLI (OpenCode Browse, Rust build of the omp fork). Use for signed-in pages, sites behind a login, lent tabs, network captures of a logged-in app, and handing a login or 2FA step to the user. Not for screenshots of UI under development (macshot) or anonymous scraping.
---

# browse

**One task is one script.** Put every step you can already name into one `browse execute`, return what the task asks for,
and close the tab in the same script.

```bash
browse execute --profile work --file - <<'JS'
await page.goto("https://example.com/form")
await page.getByLabel("Name").fill("Ada")
await page.getByRole("button", { name: "Send" }).click()
await page.waitForFunction(() => /sent|error/i.test(document.body.innerText))
const text = await page.locator("main").innerText()
await page.close()
return text.slice(0, 3000)
JS
```

**A page you don't know:** look first. End the script after `goto` with `return await snapshot()`: an outline with a ref per
control. The next script gets the same tab with `--tab <id>` (every result starts with `tab: <id>`) and acts with
`ref("e12").click()` or `getByRole`. Don't guess ids or classes. When a script fails on a target, its error shows the page and
the tab stays open: go on in it with `--tab`.

- `page` is Playwright-style: `getByRole/Label/Text/Placeholder`, `locator` (one match, else `.first()`), `selectOption`,
  `check`, `hover`, `keyboard.press`, `evaluate(() => …)`. Actions wait for their element themselves, up to 10 s; pass
  `{ timeout: 2000 }` where it may be missing.
- Wait for what you expect: `locator.waitFor()`, `page.waitForFunction(() => …)`, `page.waitForURL(…)`. Never `waitForTimeout`.
- To see what an action changed: `return await snapshot({ delta: true })`.
- Long page: return only the part you need, with `page.evaluate` and a selector or a regular expression.
- Several pages, or a table over pages: loop in the same script and collect into an array.
- Dialogs: before the click, `await browse.dialog({ auto: "dismiss" })` or `{ auto: "accept", promptText: "…" }`.
- Frames: `page.frameLocator("iframe").locator(…)`, nested ones chained (`frame` elements too).
- Upload: `page.locator("#file-field").setInputFiles("/absolute/path")`.
- Download: `const b64 = await page.evaluate(async (u) => btoa(String.fromCharCode(...new Uint8Array(await (await fetch(u)).arrayBuffer()))), url)`,
  then `await files.write("/tmp/dir/name", Uint8Array.from(atob(b64), (c) => c.charCodeAt(0)))`.
- No Node, `fs`, `require` or `fetch` outside `page.evaluate`. A script may take 60 s (`--timeoutMs`).

## Which browser

`--profile <id>` picks the browser for tabs a command opens; a tab stays in its browser. The browsers when this skill was
installed (`browse status` shows the live ones):

{{BROWSERS}}

Look at the account the site shows before you act: one profile can hold several. You can use only tabs browse opened and tabs
the user lent with the toolbar button; `browse find <site>` shows both. Only the user can pass a login without credentials, a
captcha, a passkey or a payment: `await handoff("what to do")`. Never use or override another person's account.

## More

- Single commands: `browse navigate <url>` opens a tab and prints its id and outline; `browse click e5 --tab 12` and the other
  actions print what changed. `browse --help`, `browse <tool> --help`; `--json '<object>'` passes arguments as JSON.
- Tab options at opening: `--group <task>`, `--readOnly`, `--allowedOrigins '["example.com"]'`, `--keepVisible`, `--keepOpen`
  (never closed as idle, for watchers).
- `state` persists per tab between scripts. `page.route()` intercepts requests until the script ends. In a signed-in tab
  `page.evaluate(() => fetch(...))` beats opening a page; keep tokens in the page. `files.read/write` work in temp folders.
- Captures: `browse network start|stop --tab 12` (credentials redacted), `browse console start|read|stop`,
  `browse recording start|stop`, `browse screenshot --tab 12 --output /tmp/shot.png`, `browse demonstrate`.
- "isn't a browse tab": ask the user to lend it. "Tab … is gone": open another. No browser connected: use a connected one or
  name the profile to open; one command waits up to 35 s, so don't loop `status`.
- Change `browse settings` only when the user asks. `browse restart` restarts the relay; agent tabs stay open.
