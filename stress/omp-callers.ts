// What the omp fork's callers use, through the CLI, against a built binary and a throwaway Chrome (stress/perf/stack.ts:
// its own relay port, data folder and profile, so the user's relay and browser are never touched).
//
//   bun stress/omp-callers.ts --bin rust/target/release/browse --ext dist [--scripts <dir>] [--only <text>]
//
// --scripts: a folder of `.js` files callers pass to `browse execute`; each must compile in this build's engine.
import fs from "node:fs"
import path from "node:path"
import { parseArgs } from "node:util"
import { findChrome, Stack } from "./perf/stack.ts"

const { values } = parseArgs({ options: { bin: { type: "string" }, ext: { type: "string" }, scripts: { type: "string" }, only: { type: "string" } } })
const bin = path.resolve(values.bin ?? "rust/target/release/browse")
const ext = path.resolve(values.ext ?? "dist")
const SECRET = "sk-live-7f3a9c2e41d8b6"

const page = `<!doctype html><title>Callers</title><main><h1>Sign up</h1>
<form onsubmit="event.preventDefault(); document.getElementById('out').textContent = document.getElementById('name').value + '/' + document.getElementById('ok').checked + '/' + document.getElementById('plan').value">
<label>Name <input id="name"></label><label><input type="checkbox" id="ok"> Agree</label>
<label>Plan <select id="plan"><option>free</option><option>pro</option></select></label><button>Send</button></form>
<p id="out">nothing yet</p><div role="button" id="menu" onclick="this.textContent='opened'">Menu</div></main>`
const server = Bun.serve({
  port: 0,
  hostname: "127.0.0.1",
  async fetch(request) {
    const url = new URL(request.url)
    if (url.pathname === "/api/config") return Response.json({ flag: false, plan: "free" })
    if (url.pathname === "/api/login") return Response.json({ token: SECRET, count: 1, echo: (await request.text()).length })
    return new Response(page, { headers: { "content-type": "text/html", "set-cookie": "sid=abc123def456; HttpOnly; Path=/" } })
  },
})
const site = `http://localhost:${server.port}`

const stack = await Stack.start(bin, ext, findChrome())
const env = { ...process.env, OPENCODE_BROWSER_PORT: String(stack.port), OPENCODE_BROWSER_HOME: stack.home, OPENCODE_BROWSER_AUTO_UPDATE: "off", OPENCODE_BROWSER_UPDATE_CHECK: "0" }
delete (env as NodeJS.ProcessEnv).OPENCODE_BROWSER_PROFILE
const spawn = (args: string[], stdin?: string) => Bun.spawn([bin, ...args], { env, stdin: stdin === undefined ? "ignore" : new TextEncoder().encode(stdin), stdout: "pipe", stderr: "pipe" })
async function run(args: string[], stdin?: string) {
  const child = spawn(args, stdin)
  const [out, err, code] = await Promise.all([new Response(child.stdout).text(), new Response(child.stderr).text(), child.exited])
  return { out, err, code }
}
async function ok(args: string[], stdin?: string) {
  const r = await run(args, stdin)
  if (r.code !== 0) throw new Error(`browse ${args.join(" ").slice(0, 120)} exited ${r.code}: ${(r.err || r.out).slice(0, 600)}`)
  return r.out
}
const json = async (args: string[]) => JSON.parse(await ok(args))
function check(condition: unknown, what: string, seen?: unknown): asserts condition {
  if (!condition) throw new Error(`${what}${seen === undefined ? "" : `: ${(typeof seen === "string" ? seen : JSON.stringify(seen)).slice(0, 70000)}`}`)
}
/** How every caller reads execute: `tab: <id>`, a blank line, the returned value, then notes after another blank line. */
function returned(out: string) {
  const match = /^tab: (\S+)\n\n([\s\S]*)$/.exec(out)
  check(match, "execute prints `tab: <id>`, a blank line, then the value", out)
  return match[2]!.split("\n\n")[0]!.trim()
}
const execute = async (code: string, tab = "callers") => returned(await ok(["execute", "--tab", tab, "--code", code]))

const results: { name: string; ok: boolean; error?: string }[] = []
async function step(name: string, body: () => Promise<void>) {
  if (values.only && !name.includes(values.only)) return
  try {
    await body()
    results.push({ name, ok: true })
    console.log(`✓ ${name}`)
  } catch (error) {
    results.push({ name, ok: false, error: (error as Error).message })
    console.log(`✗ ${name}\n  ${(error as Error).message}`)
  }
}

try {
  const profile = ((await json(["status", "--json"])).extension.browsers as { id: string }[])[0]!.id
  await step("profile by name opens a chosen, grouped tab", async () => {
    const opened = await json(["--profile", profile, "tabs", "new", "--id", "callers", "--group", "callers", "--url", `${site}/`])
    check(opened.id === "callers" && opened.group === "callers", "tabs new", opened)
    const wrong = await run(["--profile", "nobody", "tabs", "new", "--id", "other", "--url", `${site}/`])
    check(wrong.code !== 0 && /No connected browser is called/.test(wrong.out + wrong.err), "an unknown profile is refused", wrong)
  })
  await step("find --json names the browser and the tab", async () => {
    const found = await json(["find", "localhost", "--json"])
    const match = found.matches.find((m: { tab: { id?: string } }) => m.tab.id === "callers")
    check(match && match.browser === profile && match.tab.lent === false && match.tab.url.startsWith(site), "find", found)
  })
  await step("snapshot, fill, check, select and click by ref", async () => {
    const outline = await ok(["snapshot", "--tab", "callers"])
    const ref = (label: RegExp) => outline.split("\n").find((l) => label.test(l))?.match(/\[?ref=?(e\d+)|\b(e\d+)\b/)?.slice(1).find(Boolean) ?? ""
    const [name, agree, plan, send] = [ref(/Name/), ref(/Agree/), ref(/Plan/), ref(/Send/)]
    check(name && agree && plan && send, "refs in the outline", outline)
    await ok(["fill", name, "Ada", "--tab", "callers"])
    await ok(["click", agree, "--tab", "callers"])
    await ok(["select", plan, "pro", "--tab", "callers"])
    await ok(["click", send, "--tab", "callers"])
    const text = await execute(`return await page.locator("#out").textContent()`)
    check(text === "Ada/true/pro", "the form got every value", text)
  })
  await step("scroll at a point, from the CLI and in execute", async () => {
    await execute(`await page.evaluate(() => { document.body.style.height = "9000px" }); return 1`)
    const down = await json(["scroll", "--x", "5", "--y", "300", "--deltaY", "1420", "--tab", "callers"])
    check(Math.abs(down.scrollY - 1420) <= 3, "the wheel goes the asked distance once", down)
    const up = JSON.parse(await execute(`return await browse.scroll({ x: 5, y: 300, deltaX: 0, deltaY: -1000 })`))
    check(Math.abs(up.scrollY - 420) <= 3, "the same in execute", up)
    await ok(["scroll", "--to", "top", "--tab", "callers"])
  })
  await step("execute: code, file, stdin and the browse globals", async () => {
    check((await execute(`return { title: await page.title(), url: page.url() }`)) === JSON.stringify({ title: "Callers", url: `${site}/` }), "an object comes back as JSON")
    const file = path.join(stack.runDir, "script.js")
    fs.writeFileSync(file, `await page.getByRole("button", { name: "Menu" }).click(); await page.waitForFunction(() => document.getElementById("menu").textContent === "opened"); return "clicked"`)
    check(returned(await ok(["execute", "--tab", "callers", "--timeoutMs", "20000", "--file", file])) === "clicked", "--file")
    check(returned(await ok(["execute", "--tab", "callers", "--file", "-"], `return (await browse.tabs({})).tabs.length`)) === "1", "--file -")
    check((await execute(`return await page.evaluate(() => typeof window.chrome, null, false)`)).length > 0, "the main world")
    check((await execute(`await page.evaluate(() => { document.title = "Renamed" }); await page.reload(); await page.waitForLoadState("domcontentloaded"); return await page.title()`)) === "Callers", "reload")
    const failed = await run(["execute", "--tab", "callers", "--code", `throw new Error("caller bug")`])
    check(failed.code !== 0 && (failed.out + failed.err).includes("caller bug"), "a script error fails the command", failed)
  })
  await step("execute: large values and files stay whole", async () => {
    const value = await execute(`const text = await page.evaluate(() => "x".repeat(150000)); const file = await files.write("callers/big.txt", text); return [text.length, (await files.read(file, "utf8")).length]`)
    check(value === "[150000,150000]", "150,000 characters", value)
  })
  await step("context.cookies reads the tab's own HttpOnly cookies", async () => {
    const cookies = JSON.parse(await execute(`return await context.cookies()`))
    check(cookies.some((c: { name: string; value: string; httpOnly: boolean }) => c.name === "sid" && c.value === "abc123def456" && c.httpOnly), "the session cookie", cookies)
    const other = await run(["execute", "--tab", "callers", "--code", `return await context.cookies("https://bank.example/")`])
    check(other.code !== 0 || !/bank/.test(returned(other.out)), "another site's cookies are not readable", other)
  })
  await step("page.route rewrites a response and ends with the script", async () => {
    const value = await execute(`
if (!page.routeSupports("cookie-safe-fulfill")) throw new Error("no cookie-safe-fulfill")
await page.route("**/api/config", async (route) => { const r = await route.fetch(); const data = JSON.parse(await r.text()); await route.fulfill({ json: { ...data, flag: true } }) })
const routed = await page.evaluate(() => fetch("/api/config").then((r) => r.json()))
await page.unroute("**/api/config")
const after = await page.evaluate(() => fetch("/api/config").then((r) => r.json()))
return [routed.flag, routed.plan, after.flag]`)
    check(value === `[true,"free",false]`, "routed, then not", value)
    await execute(`await page.route("**/api/config", (route) => route.fulfill({ json: { flag: "left on" } })); return "left"`)
    check((await execute(`return (await page.evaluate(() => fetch("/api/config").then((r) => r.json()))).flag`)) === "false", "a route left on is gone in the next execute")
  })
  await step("network capture redacts credentials and keeps data", async () => {
    await ok(["network", "start", "--tab", "callers"])
    await execute(`return await page.evaluate((secret) => fetch("/api/login", { method: "POST", headers: { authorization: "Bearer " + secret, "content-type": "application/json" }, body: JSON.stringify({ password: "hunter2-long", page: 1 }) }).then((r) => r.text()).then((t) => t.length), ${JSON.stringify(SECRET)})`)
    const stopped = await ok(["network", "stop", "--tab", "callers"])
    const files = [...stopped.matchAll(/"((?:\/|[A-Z]:)[^"]+\.(?:json|har))"/g)].map((m) => m[1]!)
    const capture = stopped + files.map((f) => fs.readFileSync(f, "utf8")).join("\n")
    check(capture.includes("/api/login") && capture.includes("[redacted]"), "the request is captured", capture)
    check(!capture.includes(SECRET) && !capture.includes("hunter2-long"), "no credential in the capture", capture)
    check(/\\?"count\\?":\s*1/.test(capture), "small numbers stay data", capture)
  })
  await step("screenshot and console", async () => {
    const file = path.join(stack.runDir, "shot.png")
    await ok(["screenshot", "--tab", "callers", "--output", file])
    check(fs.readFileSync(file).subarray(1, 4).toString() === "PNG" && fs.statSync(file).size > 2000, "a PNG is written")
    await ok(["console", "start", "--tab", "callers"])
    await execute(`await page.evaluate(() => console.log("from the page"), null, false); return 1`)
    check((await ok(["console", "read", "--tab", "callers"])).includes("from the page"), "console read")
    await ok(["console", "stop", "--tab", "callers"])
  })
  await step("handoff is shown, blocks input, and ends when its caller goes or its time is up", async () => {
    const child = spawn(["handoff", "--tab", "callers", "--message", "Sign in, then click Continue"])
    const waiting = async () => JSON.stringify(await json(["tabs", "list"])).includes("Sign in, then click Continue")
    const until = async (want: boolean, what: string) => {
      for (let i = 0; i < 60; i++) { if ((await waiting()) === want) return; await Bun.sleep(100) }
      throw new Error(what)
    }
    await until(true, "the handoff never showed")
    const refused = await run(["click", "--selector", "#menu", "--tab", "callers"])
    check(refused.code !== 0 && /handoff|waiting|busy/i.test(refused.out + refused.err), "input waits for the user", refused)
    child.kill("SIGKILL")
    await until(false, "the card stayed after its caller was killed")
    const timed = await run(["handoff", "--tab", "callers", "--message", "Quick", "--timeoutSeconds", "1"])
    check(/timeout/i.test(timed.out + timed.err), "a handoff times out", timed)
    await ok(["click", "--selector", "#menu", "--tab", "callers"])
  })
  await step("settings are read per browser", async () => {
    const read = await json(["--profile", profile, "settings"])
    check(read.settings && "idleMinutes" in read.settings, "settings", read)
  })
  await step("mcp serves tools for a profile", async () => {
    const lines = [
      { jsonrpc: "2.0", id: 1, method: "initialize", params: { protocolVersion: "2025-06-18", capabilities: {}, clientInfo: { name: "omp", version: "1" } } },
      { jsonrpc: "2.0", method: "notifications/initialized" },
      { jsonrpc: "2.0", id: 2, method: "tools/list" },
      { jsonrpc: "2.0", id: 3, method: "tools/call", params: { name: "tabs", arguments: {} } },
    ].map((m) => JSON.stringify(m)).join("\n")
    const answers = (await ok(["--profile", profile, "mcp"], `${lines}\n`)).trim().split("\n").map((l) => JSON.parse(l))
    check(answers.find((a) => a.id === 2)?.result.tools.length > 0, "tools/list", answers)
    check(JSON.stringify(answers.find((a) => a.id === 3)).includes("callers"), "tools/call", answers)
  })
  if (values.scripts)
    await step("every caller's script compiles", async () => {
      const bad: string[] = []
      for (const name of fs.readdirSync(values.scripts!).filter((f) => f.endsWith(".js")).sort()) {
        const source = fs.readFileSync(path.join(values.scripts!, name), "utf8")
        const file = path.join(stack.runDir, name)
        fs.writeFileSync(file, `const unused = async () => {\n${source}\n}\nreturn typeof unused`)
        const r = await run(["execute", "--tab", "callers", "--file", file])
        if (r.code !== 0 || returned(r.out) !== "function") bad.push(`${name}: ${(r.out + r.err).slice(0, 300)}`)
      }
      check(bad.length === 0, "scripts that don't compile", bad.join("\n"))
    })
  await step("tabs close by id leaves nothing open", async () => {
    await ok(["tabs", "close", "--tab", "callers"])
    check((await json(["tabs", "list"])).tabs.length === 0, "no agent tab is left")
    const gone = await run(["snapshot", "--tab", "callers"])
    check(gone.code !== 0, "a closed tab is refused", gone)
  })
} finally {
  await stack.stop()
  server.stop(true)
}
const failed = results.filter((r) => !r.ok)
console.log(`${results.length - failed.length} passed, ${failed.length} failed (${stack.chromeVersion})`)
process.exit(failed.length ? 1 : 0)
