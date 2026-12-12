// The whole app in a real browser: a server of its own (a data folder of its own, on a port of its own), the web client
// as built, and a headless Chrome driven over its DevTools protocol, as a person would use it: the first account made
// with its passkey (a virtual one), a channel made, a message written and sent, then edited, a thread replied in, one
// deleted, a second person invited who sees a mention of them come live and talks in private, then calls (camera on, a fake one), a voice message recorded
// (a fake microphone), its transcript corrected in the box, sent and played, a picture attached, then moved in the box with a mouse and a finger, a note and
// a canvas made and kept, the mode and the language chosen in the settings, and Polybius's own keyboard typing and
// sending on a phone's screen. Each step fails on any crash of the app ("Polybius stopped" in the console, or the crash
// notice).
//
//   node crates/web/tests/e2e/app.test.mjs
//
// It needs the server built (`cargo build -p polybius-server`) and the web client (`trunk build` in `crates/web`), and
// a headless Chrome: `POLYBIUS_BROWSER` names one, else Chrome for Testing's headless shell is downloaded once into
// `target/e2e-browser`. `POLYBIUS_SERVER` and `POLYBIUS_WEB` name another server program or client, `POLYBIUS_E2E_OUT`
// where a failure's picture goes (`target`). An update runs it on the version it installs (`deploy::try_in_browser`).
// No dependency: Node 22 or later (its own WebSocket and fetch).

import assert from "node:assert/strict"
import {spawn, execFileSync} from "node:child_process"
import {existsSync, mkdtempSync, readdirSync, readFileSync, rmSync, mkdirSync, writeFileSync, chmodSync} from "node:fs"
import {cpus, tmpdir, networkInterfaces} from "node:os"
import {dirname, join, resolve} from "node:path"
import {fileURLToPath} from "node:url"
import net from "node:net"

import {EnginePage, SEND_AT_MOST_MS, Unsupported, engineOf, within} from "./engines.mjs"

const repo = resolve(fileURLToPath(new URL("../../../../", import.meta.url)))
// The engine the person's page runs in: Chromium (the default), or Gecko (`firefox`) or WebKit (`webkit`), through
// Playwright (engines.mjs).
// The other people, and the sign-up's passkey, stay in Chromium.
const ENGINE = process.env.POLYBIUS_E2E_ENGINE || "chromium"
const ONLY = process.env.POLYBIUS_E2E_ONLY ? new RegExp(process.env.POLYBIUS_E2E_ONLY) : null
// The comparison with the live version (`tools/speed-vs-live.sh`): each speed step measures once, on both builds
// alike, and holds no budget (a try measured again only when it is over budget would favour the slower build); a try
// that breaks (something never showed) is made again, as it says nothing of speed.
const COMPARING = !!process.env.POLYBIUS_E2E_COMPARE
// The run with an agent (`POLYBIUS_E2E_AGENT`, tools/ci.sh's own run of the steps it names): the server's agent runs
// uncontained (a debug build's `POLYBIUS_AGENTS_UNCONTAINED`), its harness a stand-in for Claude Code
// (`claude-stand-in.sh`, which answers each message with `STAND_IN_ANSWER`). Without it, the server has no agent.
const AGENT = !!process.env.POLYBIUS_E2E_AGENT
const STAND_IN_ANSWER = "The stand-in read your message and answers it."
// The speed step's measures to take, if not all (a comparison bisecting one: names, by commas).
// (Only in the comparing mode: a value left in an environment never skips the budgets of the browser test itself.)
const MEASURES = process.env.POLYBIUS_E2E_COMPARE ? process.env.POLYBIUS_E2E_MEASURES?.split(",").filter(Boolean) : undefined
const serverProgram = process.env.POLYBIUS_SERVER || join(repo, "target/debug/polybius")
const web = process.env.POLYBIUS_WEB || join(repo, "crates/web/dist")
const VERSIONS = "https://googlechromelabs.github.io/chrome-for-testing/last-known-good-versions-with-downloads.json"
const STEP_MS = 20_000
// The app's first load in a fresh browser: a debug build is a large program to compile, slow on a busy machine.
const LOAD_MS = 150_000

let checks = 0
let failures = 0
let picture = ""
let report = ""
// What the server's transcription hears in a voice message.
const HEARD = "Hello from the fake microphone"
// The browser's DevTools address and the site's, for a second person's page.
let browserAt = ""
let site = ""
// Whether the run could not even begin (nothing built, no browser): it ends with 2 then, a failed step (or a server that
// does not start) with 1.
let unready = false
const cleanups = []
const sleep = (ms) => new Promise((done) => setTimeout(done, ms))
// The median of `times`.
const median = (times) => [...times].sort((a, b) => a - b)[Math.floor(times.length / 2)]

// ---- What it runs on ------------------------------------------------------------------------------------------------

async function browserProgram() {
	if (process.env.POLYBIUS_BROWSER) return process.env.POLYBIUS_BROWSER
	const folder = join(repo, "target/e2e-browser")
	const program = join(folder, "chrome-headless-shell-linux64/chrome-headless-shell")
	if (existsSync(program)) return program
	if (process.platform !== "linux" || process.arch !== "x64") {
		throw new Error("no headless Chrome to download for this system: name one with POLYBIUS_BROWSER")
	}
	console.log("Downloading Chrome for Testing's headless shell (once)…")
	const versions = await (await fetch(VERSIONS)).json()
	const url = versions.channels.Stable.downloads["chrome-headless-shell"].find((d) => d.platform === "linux64").url
	mkdirSync(folder, {recursive: true})
	const archive = join(folder, "shell.zip")
	writeFileSync(archive, Buffer.from(await (await fetch(url)).arrayBuffer()))
	execFileSync("python3", ["-I", "-c", "import sys,zipfile; zipfile.ZipFile(sys.argv[1]).extractall(sys.argv[2])", archive, folder])
	rmSync(archive)
	chmodSync(program, 0o755)
	return program
}

function freePort() {
	return new Promise((done, fail) => {
		const probe = net.createServer()
		probe.once("error", fail)
		probe.listen(0, "127.0.0.1", () => {
			const {port} = probe.address()
			probe.close(() => done(port))
		})
	})
}

// Runs `program`, its output kept; resolves once `ready` matches a line of it (with the match).
function run(program, args, env, ready, name) {
	const child = spawn(program, args, {env: {...process.env, ...env}, stdio: ["ignore", "pipe", "pipe"]})
	cleanups.push(() => child.kill("SIGKILL"))
	let output = ""
	return new Promise((done, fail) => {
		const timer = setTimeout(() => fail(new Error(`${name} did not start:\n${output.slice(-3000)}`)), 60_000)
		const hear = (chunk) => {
			output += chunk
			const found = ready.exec(output)
			if (found) {
				clearTimeout(timer)
				done({child, found, output: () => output})
			}
		}
		child.stdout.on("data", hear)
		child.stderr.on("data", hear)
		child.once("exit", (code) => {
			clearTimeout(timer)
			fail(new Error(`${name} stopped (${code}):\n${output.slice(-3000)}`))
		})
	})
}

// ---- The browser's protocol -----------------------------------------------------------------------------------------

class Page {
	// A new tab; with `alone`, in a browser context of its own (its own cookies: another person's).
	static async open(endpoint, alone = false) {
		const socket = new WebSocket(endpoint)
		await new Promise((done, fail) => {
			socket.onopen = done
			socket.onerror = fail
		})
		const page = new Page(socket)
		const {browserContextId} = alone ? await page.send("Target.createBrowserContext") : {}
		const {targetId} = await page.send("Target.createTarget", {url: "about:blank", browserContextId})
		page.target = targetId
		const {sessionId} = await page.send("Target.attachToTarget", {targetId, flatten: true})
		page.session = sessionId
		return page
	}

	constructor(socket) {
		this.socket = socket
		this.next = 1
		this.waiting = new Map()
		this.crashes = []
		this.console = []
		// The requests held back (`Fetch.enable`), to let go.
		this.held = []
		socket.onmessage = (event) => {
			const message = JSON.parse(event.data)
			if (message.id && this.waiting.has(message.id)) {
				const {done, fail} = this.waiting.get(message.id)
				this.waiting.delete(message.id)
				if (message.error) fail(new Error(`${message.error.message} ${message.error.data || ""}`))
				else done(message.result)
				return
			}
			if (message.method === "Fetch.requestPaused") {
				this.held.push(message.params.requestId)
			} else if (message.method === "Tracing.dataCollected") {
				;(this.traced ??= []).push(...message.params.value)
			} else if (message.method === "Tracing.tracingComplete") {
				this.traceDone?.()
			} else if (message.method === "Runtime.consoleAPICalled") {
				const text = message.params.args.map((a) => a.value ?? a.description ?? "").join(" ")
				this.console.push(`${message.params.type}: ${text}`)
				if (text.includes("Polybius stopped")) this.crashes.push(text)
			} else if (message.method === "Runtime.exceptionThrown") {
				const details = message.params.exceptionDetails
				this.crashes.push(details.exception?.description || details.text)
			}
		}
	}

	// (Each command given `SEND_AT_MOST_MS`, as in the other engines.)
	send(method, params = {}, session = method.startsWith("Target.") ? undefined : this.session) {
		const id = this.next++
		this.socket.send(JSON.stringify({id, method, params, sessionId: session}))
		const answer = new Promise((done, fail) => this.waiting.set(id, {done, fail}))
		return within(answer, SEND_AT_MOST_MS, `chromium's ${method}`).catch((problem) => {
			this.waiting.delete(id)
			throw problem
		})
	}

	async eval(expression) {
		const {result, exceptionDetails} = await this.send("Runtime.evaluate", {expression, awaitPromise: true, returnByValue: true})
		if (exceptionDetails) throw new Error(exceptionDetails.exception?.description || exceptionDetails.text)
		return result.value
	}

	// Waits until `expression` is true-ish in the page; gives its value.
	async until(expression, what, ms = STEP_MS) {
		const end = Date.now() + ms
		const late = () => new Error(`waited ${ms / 1000} s for ${what}`)
		for (;;) {
			this.healthy()
			// (A look that never answers, the page or its engine stuck, counts against the wait too.)
			let timer
			const lapsed = new Promise((_, fail) => (timer = setTimeout(() => fail(late()), Math.max(0, end - Date.now()) + 1000)))
			const value = await Promise.race([this.eval(expression).catch(() => null), lapsed]).finally(() => clearTimeout(timer))
			if (value) return value
			if (Date.now() > end) throw late()
			await sleep(50)
		}
	}

	// Fails at once on a crash of the app.
	healthy() {
		if (this.crashes.length) throw new Error(`the app crashed: ${this.crashes.join("\n")}`)
	}

	// The middle of the element `selector` on the page, once it stays still: none of its own animations or its parents'
	// running (the message box shrinks after a send), and no view transition (while one runs, its picture of the page
	// takes the clicks), twice in a row a moment apart (a view transition starts a frame or two after what brings it).
	async still(selector) {
		const where = `(() => { const e = document.querySelector(${JSON.stringify(selector)}); if (!e) return null;
			if (document.getAnimations().some((a) => a.playState === "running" && a.effect?.pseudoElement?.startsWith("::view-transition"))) return null
			for (let at = e; at; at = at.parentElement) {
				if (at.getAnimations().some((a) => a.playState === "running" && a.effect?.getComputedTiming().endTime !== Infinity)) return null
			}
			e.scrollIntoView({block: "center", behavior: "instant"}); const r = e.getBoundingClientRect(); return r.width && r.height ? {x: r.x + r.width / 2, y: r.y + r.height / 2} : null })()`
		for (const end = Date.now() + STEP_MS; ; ) {
			const before = await this.until(where, `${selector} to show, still`)
			await sleep(150)
			const box = await this.eval(where).catch(() => null)
			if (box && box.x === before.x && box.y === before.y) return box
			if (Date.now() > end) throw new Error(`waited ${STEP_MS / 1000} s for ${selector} to stay still`)
		}
	}

	// A real click of the mouse at the middle of the element `selector` (as a person's: its events in order). One the
	// page moved away from under the mouse between the look and the press (a line coming in above it, a list keeping to
	// its end) lands beside it, on what the press then found there: that press is made again, as a person would press
	// again, on where it is now (a press that landed on it, on the control it is in (a button's padding around the label
	// marked), or on nothing the page could say, never is).
	async click(selector) {
		for (let attempt = 1; ; attempt++) {
			const box = await this.still(selector)
			const mark = `e2e-${attempt}-${Date.now()}`
			await this.eval(`(() => { window.e2eLanded = {mark: ${JSON.stringify(mark)}, on: null}
				document.addEventListener("click", (e) => { if (window.e2eLanded?.mark === ${JSON.stringify(mark)} && window.e2eLanded.on === null)
					window.e2eLanded.on = (() => { const at = e.target?.closest ? e.target : e.target?.parentElement
						if (!at) return null
						if (at.closest(${JSON.stringify(selector)})) return true
						const control = at.closest("button, a, [role=button], input, label, select, textarea")
						return !!control && [...document.querySelectorAll(${JSON.stringify(selector)})].some((m) => m.closest("button, a, [role=button], input, label, select, textarea") === control) })() },
					{capture: true, once: true}) })()`).catch(() => {})
			for (const type of ["mouseMoved", "mousePressed", "mouseReleased"]) {
				await this.send("Input.dispatchMouseEvent", {type, x: box.x, y: box.y, button: "left", clickCount: 1})
			}
			const landed = await this.eval(`window.e2eLanded?.mark === ${JSON.stringify(mark)} ? window.e2eLanded.on : null`).catch(() => null)
			if (landed !== false || attempt === 3) return
		}
	}

	// A finger's tap at the middle of the element `selector` (on a touch screen).
	async tap(selector) {
		const box = await this.still(selector)
		await this.send("Input.dispatchTouchEvent", {type: "touchStart", touchPoints: [{x: box.x, y: box.y}]})
		await sleep(60)
		await this.send("Input.dispatchTouchEvent", {type: "touchEnd", touchPoints: []})
	}

	// A mouse pressed at `from`, moved to `to` in small steps, and let go there (each a point {x, y} of the page).
	async drag(from, to, steps = 10) {
		await this.send("Input.dispatchMouseEvent", {type: "mouseMoved", x: from.x, y: from.y})
		await this.send("Input.dispatchMouseEvent", {type: "mousePressed", x: from.x, y: from.y, button: "left", buttons: 1, clickCount: 1})
		for (let i = 1; i <= steps; i++) {
			const [x, y] = [from.x + ((to.x - from.x) * i) / steps, from.y + ((to.y - from.y) * i) / steps]
			await this.send("Input.dispatchMouseEvent", {type: "mouseMoved", x, y, button: "left", buttons: 1})
			await sleep(20)
		}
		await this.send("Input.dispatchMouseEvent", {type: "mouseReleased", x: to.x, y: to.y, button: "left", buttons: 0, clickCount: 1})
	}

	// A finger put down at `from`, held for `hold` ms, moved to `to` in small steps, and lifted there.
	async touchDrag(from, to, hold = 600, steps = 10) {
		await this.send("Input.dispatchTouchEvent", {type: "touchStart", touchPoints: [{x: from.x, y: from.y}]})
		await sleep(hold)
		for (let i = 1; i <= steps; i++) {
			const [x, y] = [from.x + ((to.x - from.x) * i) / steps, from.y + ((to.y - from.y) * i) / steps]
			await this.send("Input.dispatchTouchEvent", {type: "touchMove", touchPoints: [{x, y}]})
			await sleep(20)
		}
		await this.send("Input.dispatchTouchEvent", {type: "touchEnd", touchPoints: []})
	}

	// The mouse moved over the middle of the element `selector`, pressing nothing (a message shows its tools so).
	async hover(selector) {
		const box = await this.still(selector)
		await this.send("Input.dispatchMouseEvent", {type: "mouseMoved", x: box.x, y: box.y})
	}

	// The middle of the element `selector`, on the page.
	async middle(selector) {
		return this.until(
			`(() => { const e = document.querySelector(${JSON.stringify(selector)}); if (!e) return null; const r = e.getBoundingClientRect();
				return r.width && r.height ? {x: r.x + r.width / 2, y: r.y + r.height / 2} : null })()`,
			`${selector} to show`
		)
	}

	// (`modifiers`: Alt 1, Control 2, Meta 4, Shift 8, added.)
	async key(key, code, keyCode, modifiers = 0) {
		for (const type of ["keyDown", "keyUp"]) {
			await this.send("Input.dispatchKeyEvent", {type, key, code, modifiers, windowsVirtualKeyCode: keyCode, text: type === "keyDown" && key === "Enter" ? "\r" : undefined})
		}
	}
}

// The page's own methods (waiting, clicking, typing) serve a page in another engine too: they speak through `send`.
for (const name of Object.getOwnPropertyNames(Page.prototype)) {
	if (!["constructor", "send"].includes(name) && !(name in EnginePage.prototype)) EnginePage.prototype[name] = Page.prototype[name]
}

// Once a step fails, the steps after it (which build on it) are not tried.
let stopped = false

// What the server has said so far (set once it runs). A panic of the server's, in a step, fails it: the browser may say
// nothing of a request cut short by one (Chromium and Gecko keep quiet; WebKit says it "cannot load … due to access
// control checks").
let serverSaid = () => ""
// (How much of it was looked at for panics: what the server said between two steps counts for the next.)
let serverHeard = 0

// The lines of what the server said that tell of a panic (each with its message, the line after it).
function panicsIn(said) {
	const lines = said.split("\n")
	return lines.flatMap((line, i) => (/ panicked at /.test(line) ? [`${line.trim()} ${(lines[i + 1] || "").trim()}`] : []))
}

// A headless browser has no mouse, so it says it cannot hover (`(hover: none)`): the page's own rules for devices that
// hover are made to apply, and those for devices that cannot are set aside, as on a computer with a mouse (until the page
// is loaded again). The page's real rules, not a stand-in: what hovering costs is measured on them.
const HOVERING = `(() => {
	const all = (rules) => [...rules].flatMap((r) => (r.cssRules ? [r, ...all(r.cssRules)] : [r]))
	for (const sheet of document.styleSheets) {
		let rules
		try { rules = sheet.cssRules } catch { continue }
		for (const r of all(rules)) {
			if (!(r instanceof CSSMediaRule)) continue
			const text = r.media.mediaText
			if (/\\(hover: *hover\\)/.test(text)) r.media.mediaText = text.replace(/\\(hover: *hover\\)/g, "all")
			else if (/\\(hover: *none\\)/.test(text)) r.media.mediaText = "not all"
		}
	}
	return true })()`

// How busy the machine's processors are with other work than this test's, all of them together, over `ms` (0 to 1;
// null where it cannot be read). This test and what it started (the server, the browser and its processes) do not
// count: a page that keeps drawing would otherwise never let the machine look quiet.
async function busy(ms) {
	const machine = () => {
		// (user, nice, system, idle, iowait, irq, softirq, steal: the guests are counted in user already.)
		const n = readFileSync("/proc/stat", "utf8").split("\n")[0].trim().split(/\s+/).slice(1, 9).map(Number)
		return {total: n.reduce((a, b) => a + b, 0), idle: n[3] + n[4]}
	}
	// The processor time of this test's processes and all they started, in the same ticks.
	const ours = () => {
		const parent = new Map()
		const used = new Map()
		for (const name of readdirSync("/proc")) {
			if (!/^\d+$/.test(name)) continue
			try {
				const stat = readFileSync(`/proc/${name}/stat`, "utf8")
				const fields = stat.slice(stat.lastIndexOf(")") + 2).split(" ")
				parent.set(Number(name), Number(fields[1]))
				used.set(Number(name), Number(fields[11]) + Number(fields[12]))
			} catch {
				// (Gone meanwhile.)
			}
		}
		const mine = (pid) => {
			for (let p = pid, hops = 0; p > 1 && hops < 64; p = parent.get(p) ?? 0, hops++) if (p === process.pid) return true
			return false
		}
		return [...used].reduce((sum, [pid, ticks]) => (mine(pid) ? sum + ticks : sum), 0)
	}
	try {
		const before = {...machine(), ours: ours()}
		await sleep(ms)
		const after = {...machine(), ours: ours()}
		const total = after.total - before.total
		if (total <= 0) return null
		const others = total - (after.idle - before.idle) - Math.max(0, after.ours - before.ours)
		return Math.max(0, others) / total
	} catch {
		return null
	}
}

// The longest the run waits for a quiet machine, all its waits together (see `quiet`; POLYBIUS_E2E_QUIET_S, in seconds).
const QUIET_AT_MOST_MS = Number(process.env.POLYBIUS_E2E_QUIET_S || 600) * 1000
// The longest a step runs, its waits for a quiet machine left out: past it, it fails with what the page showed (a page
// or an engine stuck answers nothing; POLYBIUS_E2E_STEP_S, in seconds).
const STEP_AT_MOST_MS = Number(process.env.POLYBIUS_E2E_STEP_S || 1200) * 1000
// The longest the whole run goes on, its waits for a quiet machine left out (POLYBIUS_E2E_RUN_S, in seconds, as
// tools/e2e-run.sh sets it; no limit if not given): past it, it ends, saying so, with all it started.
const RUN_AT_MOST_MS = Number(process.env.POLYBIUS_E2E_RUN_S || 0) * 1000
// The time waited for a quiet machine so far: the waits ended, and since when one is under way.
let quietWaited = 0
let quietSince = 0
const quietSoFar = () => quietWaited + (quietSince ? Date.now() - quietSince : 0)
// The step under way, for what a run stopped says.
let stepNow = ""

// Calls `late` once `ms` have passed from now, the time waited for a quiet machine meanwhile left out (a busy machine
// is no stuck page); answers what calls it off.
function deadline(ms, late) {
	const from = Date.now()
	const quietFrom = quietSoFar()
	let timer
	const look = () => {
		const spent = Date.now() - from - (quietSoFar() - quietFrom)
		if (spent >= ms) late()
		else timer = setTimeout(look, ms - spent)
	}
	timer = setTimeout(look, ms)
	return () => clearTimeout(timer)
}

// A page's picture, kept beside the browser as `name` (given a few seconds: a page stuck answers none); answers where,
// or none (none too for a page not opened yet: what failed before it is what is said).
async function keepPicture(page, name) {
	if (!page) return null
	const shot = await within(page.send("Page.captureScreenshot", {format: "png"}), 10_000, "the page's picture").catch(() => null)
	if (!shot) return null
	const file = join(process.env.POLYBIUS_E2E_OUT || join(repo, "target"), name)
	mkdirSync(dirname(file), {recursive: true})
	writeFileSync(file, Buffer.from(shot.data, "base64"))
	return file
}

// Waits until the machine is quiet: other work (a build, a training's checks) busy with less than one processor and a
// half, twice running over three seconds, so a training that holds one processor for hours (as a card's does) never
// keeps it waiting; it says when it waits and how long it did. Its time counts against no step's limit nor the run's,
// but the run's waits together have a budget of their own (`QUIET_AT_MOST_MS`).
async function quiet() {
	const started = Date.now()
	let calm = 0
	let told = false
	quietSince = started
	try {
		while (calm < 2) {
			// (Never for ever: a machine busy for so long fails the step, saying so.)
			if (quietSoFar() > QUIET_AT_MOST_MS) throw new Error(`the machine was never quiet enough: the run waited ${QUIET_AT_MOST_MS / 60000} min for it in all, other work keeping more than one processor and a half busy`)
			const now = await busy(3000)
			if (now === null) return
			if (now * cpus().length < 1.5) calm++
			else {
				calm = 0
				if (!told) console.log(`  waiting for a quiet machine (${Math.round(now * 100)}% of its processors busy with other work)`)
				told = true
			}
		}
	} finally {
		quietWaited += Date.now() - started
		quietSince = 0
	}
	if (told) console.log(`  quiet after ${Math.round((Date.now() - started) / 1000)} s`)
}

async function test(page, name, body) {
	// (`POLYBIUS_E2E_ONLY`, a regular expression: only the steps whose name it matches, as the speed comparison with
	// the live version runs them; the others are left out without a word.)
	if (ONLY && !ONLY.test(name)) return
	if (stopped) {
		console.log(`skipped ${name}`)
		return
	}
	const heard = serverHeard
	stepNow = name
	try {
		let callOff
		const lapsed = new Promise((_, fail) => {
			callOff = deadline(STEP_AT_MOST_MS, () => fail(new Error(`the step ran past ${STEP_AT_MOST_MS / 60000} min in ${ENGINE} (its waits for a quiet machine left out): the page or its engine stopped answering`)))
		})
		await Promise.race([body(), lapsed]).finally(() => callOff())
		await sleep(100)
		const said = serverSaid()
		serverHeard = said.length
		const panics = panicsIn(said.slice(heard))
		if (panics.length) throw new Error(`the server panicked:\n${panics.join("\n")}`)
		page.healthy()
		assert.equal(await page.eval(`!!document.querySelector(".crash")`), false, "the crash notice shows")
		checks++
		console.log(`ok ${name}`)
	} catch (error) {
		if (error instanceof Unsupported) {
			console.log(`left out in ${ENGINE}: ${name} (${error.message})`)
			return
		}
		failures++
		console.error(`FAIL ${name}\n  ${(error.stack || error.message).split("\n").slice(0, 8).join("\n  ")}`)
		if (page.console.length) console.error(`  console:\n    ${page.console.slice(-10).join("\n    ")}`)
		const warned = serverSaid()
			.slice(heard)
			.split("\n")
			.map((l) => l.replace(/\x1b\[[0-9;]*m/g, ""))
			.filter((l) => / (WARN|ERROR) | panicked at /.test(l))
		if (warned.length) console.error(`  the server said:\n    ${warned.slice(-10).join("\n    ")}`)
		stopped = true
		// What the page showed: its words here, its picture beside the browser.
		// (Each look given a few seconds: a page stuck answers none.)
		const words = await within(page.eval(`document.body.innerText`), 10_000, "the page").catch(() => "")
		console.error(`  the page said:\n    ${String(words).trim().split("\n").filter(Boolean).slice(0, 30).join("\n    ")}`)
		const file = await keepPicture(page, "e2e-failure.png")
		if (file) {
			console.error(`  its picture: ${file}`)
		}
	} finally {
		stepNow = ""
	}
}

// ---- The blur gradients -----------------------------------------------------------------------------------------------

// What is wrong with the blur gradients shown in the page, measured against blur.js's one method (the same everywhere,
// never a tint alone, never a blur that starts too low to be seen): each field shown is drawn in one pass, one layer
// that is the glass's full blur (`--blur`, the same in every field) under the tint (`--tint`), or that blur alone where a
// field has no tint, over the field's whole length from its near edge to its far edge, masked to fade in from clear at
// its near edge to opaque at its ramp's end (`--blur-ramp` stretched to `--blur-fade` ramps, else the whole field), and
// opaque from there to its far edge; a ramp is at least 16 px (or the whole field). And no rule of the app's styles makes
// a blur gradient of its own (a backdrop filter under a mask) outside blur.js's classes. Each problem in words; none: an
// empty list.
const BLUR_PROBLEMS = `((within) => {
	const problems = []
	const px = (value) => parseFloat(value)
	const root = getComputedStyle(document.documentElement)
	const cap = px(root.getPropertyValue("--blur-radius"))
	if (!(cap > 0)) problems.push("no --blur-radius")
	// (The glass's blur and the tint as the browser gives them back, and the blur alone.)
	const probe = document.createElement("div")
	probe.style.cssText = "position:fixed;left:-99px;top:0;width:1px;height:1px;background-color:var(--tint);backdrop-filter:var(--blur);-webkit-backdrop-filter:var(--blur)"
	document.body.append(probe)
	const tint = getComputedStyle(probe).backgroundColor
	const full = getComputedStyle(probe).backdropFilter || getComputedStyle(probe).webkitBackdropFilter
	probe.style.backdropFilter = probe.style.webkitBackdropFilter = "blur(var(--blur-radius))"
	const plain = getComputedStyle(probe).backdropFilter || getComputedStyle(probe).webkitBackdropFilter
	probe.remove()
	if (!full || full === "none" || !full.includes("saturate")) problems.push("no --blur with its saturation: " + full)
	const clear = (c) => !c || c === "transparent" || /^rgba\\([^)]*,\\s*0\\)$/.test(c) || /\\/\\s*0\\)$/.test(c)
	const name = (e) => e.className && typeof e.className === "string" ? "." + e.className.trim().split(/\\s+/).join(".") : e.tagName
	const fields = [...(within || document).querySelectorAll("[data-blur]")].filter((f) => f.getClientRects().length && getComputedStyle(f).display !== "none" && getComputedStyle(f).visibility !== "hidden")
	for (const field of fields) {
		const style = getComputedStyle(field)
		const direction = field.dataset.blur.trim()
		const vertical = /top|bottom/.test(direction)
		const size = vertical ? field.clientHeight : field.clientWidth
		if (!size) continue
		// (Its ramp as blur.js lays it: --blur-ramp, stretched to --blur-fade ramps, within the field.)
		const fade = px(style.getPropertyValue("--blur-fade")) || 1
		const ramp = Math.min(px(style.getPropertyValue("--blur-ramp")) > 0 ? px(style.getPropertyValue("--blur-ramp")) * fade : size, size)
		const what = name(field) + " (" + size + " px, ramp " + ramp + " px)"
		if (!field.classList.contains("fog-field")) { problems.push(what + ": not set up by blur.js"); continue }
		if (px(style.getPropertyValue("--blur-radius")) !== cap) problems.push(what + ": a full blur of its own")
		if (ramp < Math.min(16, size) - 0.5) problems.push(what + ": a ramp under 16 px")
		for (const own of ["filter", "backdropFilter", "maskImage", "webkitMaskImage"]) {
			if (style[own] && style[own] !== "none") problems.push(what + ": the field itself has a " + own)
		}
		if (px(style.opacity) < 1) problems.push(what + ": the field itself is see-through")
		// One pass: one layer, shown.
		const layers = [...field.children].filter((l) => l.classList.contains("fog-layer"))
		if (layers.length !== 1) { problems.push(what + ": drawn in " + layers.length + " layers, not in one pass"); continue }
		const layer = layers[0]
		const ls = getComputedStyle(layer)
		if (ls.display === "none" || ls.visibility === "hidden") { problems.push(what + ": its layer is not shown"); continue }
		if (px(ls.opacity) < 1) problems.push(what + ": its layer is see-through")
		if (ls.filter && ls.filter !== "none") problems.push(what + ": its layer has a filter")
		// The glass's full blur under the tint, or that blur alone; at rest, the tint (or nothing) and no blur.
		const bf = ls.backdropFilter || ls.webkitBackdropFilter || "none"
		const resting = field.hasAttribute("data-resting")
		const tinted = (resting ? bf === "none" : bf === full) && ls.backgroundColor === tint
		const untinted = (resting ? bf === "none" : bf === plain) && clear(ls.backgroundColor)
		if (!tinted && !untinted) problems.push(what + (resting ? " (at rest)" : "") + ": its layer is " + bf + " over " + ls.backgroundColor + ", not " + (resting ? "the tint (" + tint + ") with no blur, nor nothing" : "the glass's blur (" + full + ") under the tint (" + tint + "), nor that blur alone (" + plain + ")"))
		// At rest only while nothing of the scroller it floats over (its sibling .under-bars) passes under it: none of
		// the scroller's children reaches under it. And at rest whenever the room the scroller leaves at that end (its
		// padding) still covers the whole field: a bar blurs only over content, as blur.js keeps it as it scrolls.
		const scroller = [...field.parentElement.children].find((c) => c !== field && c.classList.contains("under-bars"))
		if (scroller && vertical) {
			const f = field.getBoundingClientRect()
			const s = scroller.getBoundingClientRect()
			const ss = getComputedStyle(scroller)
			const upper = direction === "to top"
			const under = [...scroller.children].some((c) => {
				const r = c.getBoundingClientRect()
				return r.height > 0 && (upper ? r.top < f.bottom - 1 : r.bottom > f.top + 1)
			})
			const top = s.top + scroller.clientTop
			const covered = upper
				? top + px(ss.paddingTop) - scroller.scrollTop >= f.bottom - 1
				: top + scroller.scrollHeight - px(ss.paddingBottom) - scroller.scrollTop <= f.top + 1
			if (resting && under) problems.push(what + ": at rest while content passes under it")
			if (!resting && covered) problems.push(what + ": blurs over the scroller's room alone, not at rest")
		} else if (resting) problems.push(what + ": at rest over no scroller")
		// From the field's near edge to its far edge.
		const f = field.getBoundingClientRect(), l = layer.getBoundingClientRect()
		const ends = vertical ? [[l.top, f.top], [l.bottom, f.bottom]] : [[l.left, f.left], [l.right, f.right]]
		if (ends.some(([a, b]) => Math.abs(a - b) > 0.5)) problems.push(what + ": its layer does not reach from the field's near edge to its far edge")
		// Faded in along the ramp, in the field's direction: clear at the near edge, opaque from the ramp's end.
		const mask = layer.style.maskImage || layer.style.webkitMaskImage || ""
		// (A browser may leave out the default direction, to bottom, and write the colours its own way.)
		const stops = /^linear-gradient\\((?:(to (?:top|bottom|left|right)), )?(?:transparent|rgba\\(0, 0, 0, 0\\)) 0px, (?:#000|black|rgb\\(0, 0, 0\\)) ([\\d.]+)px\\)$/.exec(mask)
		const shown = ls.maskImage || ls.webkitMaskImage || "none"
		if (!stops || shown === "none") problems.push(what + ": its layer does not fade in along a ramp (" + mask + ")")
		else if ((stops[1] || "to bottom") !== direction) problems.push(what + ": its layer fades in " + (stops[1] || "to bottom") + ", not " + direction)
		else if (Math.abs(px(stops[2]) - ramp) > 1) problems.push(what + ": its layer is opaque at " + stops[2] + " px, not at its ramp's end")
	}
	// No blur gradient made by hand: a backdrop filter under a mask, outside blur.js's classes. (The whiteboard's own
	// styles, Excalidraw's, loaded once a canvas opened, are its library's, not Polybius's.)
	const allowed = /fog-|^\\.excalidraw\\b/
	const walk = (rules) => {
		for (const rule of rules) {
			if (rule.cssRules) walk(rule.cssRules)
			if (!rule.style || !rule.selectorText) continue
			const backdrop = rule.style.getPropertyValue("backdrop-filter") || rule.style.getPropertyValue("-webkit-backdrop-filter")
			const mask = rule.style.getPropertyValue("mask-image") || rule.style.getPropertyValue("-webkit-mask-image")
			if (backdrop && backdrop !== "none" && mask && mask !== "none" && !allowed.test(rule.selectorText)) {
				problems.push("a blur gradient made by hand, outside blur.js: " + rule.selectorText)
			}
		}
	}
	for (const sheet of document.styleSheets) {
		try { walk(sheet.cssRules) } catch {}
	}
	return problems
})`

// Fails with every problem of the blur gradients shown (in `within`, a selector, else the whole page).
async function blursFollowTheMethod(page, within) {
	// (Two frames first: a bar's rest follows its scroller's sizes, which the browser reports before it next paints.)
	await page.eval(`new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(() => done())))`)
	const problems = await page.eval(`${BLUR_PROBLEMS}(${within ? `document.querySelector(${JSON.stringify(within)})` : "null"})`)
	assert.deepEqual(problems, [], `the blur gradients stray from blur.js's method:\n  ${problems.join("\n  ")}`)
}

// What strays from the one see-through material: whatever floats over content (fixed, sticky or absolute, up to
// what scrolls it) and lets it show through is the theme's glass (`--glass`) over the one blur (`--blur`, its radius
// `--blur-radius`), whatever it is (a button, a pill, a header, a tooltip, a menu), and every backdrop blur outside
// blur.js's fields is that blur over that glass. Nothing passes behind a card on a page that scrolls whole
// (`.glass-page`), nor behind what sits on a pane of glass with its own blur: those need none. Each problem in words;
// none: an empty list.
const GLASS_PROBLEMS = `((within) => {
	const problems = []
	const probe = document.createElement("div")
	probe.style.cssText = "position:fixed;left:-99px;top:0;width:1px;height:1px;background-color:var(--glass);backdrop-filter:var(--blur);-webkit-backdrop-filter:var(--blur)"
	document.body.append(probe)
	const material = getComputedStyle(probe)
	const glass = material.backgroundColor, blur = material.backdropFilter || material.webkitBackdropFilter
	probe.remove()
	if (!blur || blur === "none") problems.push("no --blur")
	const alpha = (c) => {
		if (!c || c === "transparent") return 0
		const m = /\\/\\s*([\\d.]+)\\)$/.exec(c) || /^rgba\\([^,]+,[^,]+,[^,]+,\\s*([\\d.]+)\\)$/.exec(c)
		return m ? parseFloat(m[1]) : 1
	}
	const name = (e) => (e.className && typeof e.className === "string" ? "." + e.className.trim().split(/\\s+/).slice(0, 4).join(".") : e.tagName.toLowerCase())
	const backdrop = (s) => s.backdropFilter || s.webkitBackdropFilter || "none"
	// Where nothing passes behind: blur.js's own fields, a dialog's scrim, the sidebar's veil, a page of cards that
	// scrolls whole, and a pane of glass with its own blur (what is on it sees only it).
	const apart = (e) => e.closest(".fog-field, .backdrop, .sidebar-veil")
	const scrolls = (s) => /auto|scroll|overlay/.test(s.overflowY) || /auto|scroll|overlay/.test(s.overflowX)
	const pane = (e, s) => e.classList.contains("glass") && (e.classList.contains("layered") || backdrop(s) !== "none")
	// Whether content can pass behind \`e\`: it, or what holds it up to what scrolls it, floats (fixed, sticky, absolute).
	const floats = (e) => {
		for (let at = e; at && at !== document.body; at = at.parentElement) {
			const s = getComputedStyle(at)
			// What scrolls holds \`e\` as content, whether it floats itself or not (a list is often absolute).
			if (at !== e && (pane(at, s) || at.classList.contains("glass-page") || scrolls(s))) return false
			if (/fixed|sticky|absolute/.test(s.position)) return at
		}
		return false
	}
	const seen = new Set()
	for (const e of (within || document).querySelectorAll("*")) {
		if (!e.getClientRects().length || apart(e)) continue
		const s = getComputedStyle(e)
		if (s.visibility === "hidden" || parseFloat(s.opacity) === 0) continue
		const parts = [[e, s, ""]]
		if (e.classList.contains("layered")) parts.push([e, getComputedStyle(e, "::before"), "::before"])
		for (const [el, st, pseudo] of parts) {
			const what = name(el) + pseudo
			const bf = backdrop(st)
			const a = alpha(st.backgroundColor)
			let problem = null
			if (bf !== "none") {
				if (bf !== blur) problem = "a blur of its own (" + bf + ", not " + blur + ")"
				else if (st.backgroundColor !== glass) problem = "a tint of its own (" + st.backgroundColor + ", not " + glass + ")"
			} else if (a > 0.02 && a < 0.98 && !pseudo && floats(el)) {
				const over = floats(el)
				const where = over === el ? "" : " (on " + name(over) + ")"
				problem = (st.backgroundColor === glass ? "over content, with no blur" : "see-through over content (" + st.backgroundColor + "), not the glass") + where
			}
			if (problem && !seen.has(what + problem)) {
				seen.add(what + problem)
				problems.push(what + ": " + problem)
			}
		}
	}
	return problems
})`

// Fails with every see-through element shown (in `within`, a selector, else the whole page) that is not the one material.
async function glassIsOneMaterial(page, within) {
	const problems = await page.eval(`${GLASS_PROBLEMS}(${within ? `document.querySelector(${JSON.stringify(within)})` : "null"})`)
	assert.deepEqual(problems, [], `see-through elements stray from the one glass:\n  ${problems.join("\n  ")}`)
}

// A docked pane with nothing behind it but the window's wash (the sidebar, a thread beside the conversation) has no
// blur behind it (nothing passes there, and that blur made every key in the message box slow to show in Firefox): its
// glass paints the wash as the blur shows it. It looks the same: the pane (`pane`, a selector) as drawn, against the
// same pane with its blur forced back, in a light theme, a dark one and two of colour, differs only by the levels a blur
// of a soft wash moves (8 at most, more than 4 almost nowhere). (Gecko leaves backdrop filters out of its pictures:
// there, this compares the painted wash with the wash as it is.)
async function paintsItsBlur(page, pane) {
	await page.still(pane)
	const glass = `getComputedStyle(document.querySelector(${JSON.stringify(pane)}), "::before")`
	assert.equal(await page.eval(`${glass}.backdropFilter || ${glass}.webkitBackdropFilter || "none"`), "none", `a blur behind ${pane}`)
	// (Its wash is a background fixed to the window, which holds only while nothing holding it, the pane included, is
	// transformed: under a transform it would scroll with the pane, and no longer meet the window's.)
	const transformed = await page.eval(`(() => {
		const moved = []
		for (let e = document.querySelector(${JSON.stringify(pane)}); e; e = e.parentElement) {
			const s = getComputedStyle(e)
			const set = (v) => !!v && v !== "none"
			if (set(s.transform) || set(s.translate) || set(s.scale) || set(s.rotate) || set(s.perspective) || /transform|translate|scale|rotate|perspective/.test(s.willChange))
				moved.push(e.tagName.toLowerCase() + (typeof e.className === "string" && e.className.trim() ? "." + e.className.trim().split(/\\s+/).join(".") : ""))
		}
		return moved
	})()`)
	assert.deepEqual(transformed, [], `the painted glass of ${pane} is held by a transformed element`)
	const live = `${pane}.layered::before { background-color: var(--glass) !important; background-image: var(--glass-sheen) !important; background-attachment: scroll !important; backdrop-filter: var(--blur) !important; -webkit-backdrop-filter: var(--blur) !important }`
	const shot = async () => "data:image/png;base64," + (await page.send("Page.captureScreenshot", {format: "png"})).data
	// (Each picture's pixels inside the pane, its rounded corners and edge left out, compared in the page: the largest
	// difference of a channel, and the share of pixels more than 4 levels apart.)
	const compare = `(async ([a, b]) => {
		const load = (src) => new Promise((done, fail) => { const i = new Image(); i.onload = () => done(i); i.onerror = fail; i.src = src })
		const [ia, ib] = await Promise.all([load(a), load(b)])
		const scale = ia.width / innerWidth
		const r = document.querySelector(${JSON.stringify(pane)}).getBoundingClientRect()
		const inset = 30
		const [x, y, w, h] = [r.left + inset, r.top + inset, r.width - 2 * inset, r.height - 2 * inset].map((v) => Math.round(v * scale))
		const canvas = document.createElement("canvas")
		canvas.width = w
		canvas.height = h
		const c = canvas.getContext("2d", {willReadFrequently: true})
		c.drawImage(ia, -x, -y)
		const pa = c.getImageData(0, 0, w, h).data
		c.clearRect(0, 0, w, h)
		c.drawImage(ib, -x, -y)
		const pb = c.getImageData(0, 0, w, h).data
		let max = 0, apart = 0
		for (let i = 0; i < pa.length; i += 4) {
			const d = Math.max(Math.abs(pa[i] - pb[i]), Math.abs(pa[i + 1] - pb[i + 1]), Math.abs(pa[i + 2] - pb[i + 2]))
			if (d > max) max = d
			if (d > 4) apart++
		}
		return {max, apart: apart / (w * h)}
	})`
	const root = `document.documentElement`
	const was = await page.eval(`[${root}.getAttribute("data-theme"), ${root}.getAttribute("data-mode")]`)
	const wrong = []
	try {
		await page.eval(`document.activeElement?.blur()`)
		for (const [theme, mode] of [["mono", "light"], ["mono", "dark"], ["clay", "light"], ["tide", "dark"]]) {
			await page.eval(`(() => { ${root}.dataset.theme = ${JSON.stringify(theme)}; ${root}.dataset.mode = ${JSON.stringify(mode)}; document.getElementById("e2e-live-glass")?.remove() })()`)
			await sleep(800)
			const painted = await shot()
			await page.eval(`(() => { const s = document.createElement("style"); s.id = "e2e-live-glass"; s.textContent = ${JSON.stringify(live)}; document.head.append(s) })()`)
			await sleep(800)
			const blurred = await shot()
			const {max, apart} = await page.eval(`${compare}(${JSON.stringify([painted, blurred])})`)
			if (max > 8 || apart > 0.005) wrong.push(`${theme} ${mode}: ${max} levels apart at most, ${(apart * 100).toFixed(2)} % of its pixels more than 4`)
		}
	} finally {
		await page.eval(`(() => { document.getElementById("e2e-live-glass")?.remove(); const [t, m] = ${JSON.stringify(was)};
			t === null ? ${root}.removeAttribute("data-theme") : ${root}.setAttribute("data-theme", t); m === null ? ${root}.removeAttribute("data-mode") : ${root}.setAttribute("data-mode", m) })()`)
	}
	assert.deepEqual(wrong, [], `${pane}'s painted glass strays from its blur`)
}

// ---- The run ----------------------------------------------------------------------------------------------------------

async function main() {
	for (const [what, path] of [["the server (cargo build -p polybius-server)", serverProgram], ["the web client (trunk build)", join(web, "index.html")]]) {
		if (!existsSync(path)) throw new Error(`build ${what} first: ${path} is missing`)
	}
	const data = mkdtempSync(join(tmpdir(), "polybius-e2e-"))
	// A picture to attach: one red pixel.
	picture = join(data, "red.png")
	writeFileSync(
		picture,
		Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8DwHwAFBQIAX8jx0gAAAABJRU5ErkJggg==", "base64")
	)
	// A Markdown document to attach: a title, a paragraph, a table, a block of code.
	report = join(data, "report.md")
	writeFileSync(report, "# Report title\n\nA paragraph of the report.\n\n| A | B |\n|---|---|\n| 1 | 2 |\n\n```sh\necho hi\n```\n")
	cleanups.push(() => rmSync(data, {recursive: true, force: true}))
	// The server's transcription: a command that hears the same words in every recording (no model to download).
	const transcriber = join(data, "transcribe.sh")
	writeFileSync(transcriber, `#!/bin/sh\necho ${JSON.stringify(HEARD)}\n`)
	chmodSync(transcriber, 0o755)
	const port = await freePort()
	// (`localhost`, not an address: a passkey's domain is a name, never an address.)
	const origin = `http://localhost:${port}`
	const server = await run(
		serverProgram,
		[],
		{
			POLYBIUS_DATA: join(data, "server"),
			POLYBIUS_ADDR: `127.0.0.1:${port}`,
			POLYBIUS_URL: origin,
			POLYBIUS_WEB: web,
			POLYBIUS_TRANSCRIBE: transcriber,
			POLYBIUS_ICE_SERVERS: "",
			RUST_LOG: "info",
			...(AGENT
				? {POLYBIUS_AGENT: "claude-code", POLYBIUS_CLAUDE_BIN: fileURLToPath(new URL("claude-stand-in.sh", import.meta.url)), POLYBIUS_AGENTS_UNCONTAINED: "1"}
				: {}),
		},
		/\?invite=([A-Za-z0-9_-]+)/,
		"the server"
	)
	const invite = server.found[1]
	serverSaid = server.output
	await run(
		await browserProgram(),
		[
			"--headless",
			"--remote-debugging-port=0",
			`--user-data-dir=${join(data, "browser")}`,
			"--no-sandbox",
			"--no-first-run",
			"--disable-gpu",
			"--disable-dev-shm-usage",
			"--use-fake-ui-for-media-stream",
			"--use-fake-device-for-media-stream",
			"--autoplay-policy=no-user-gesture-required",
			"--window-size=1280,800",
			"about:blank",
		],
		{},
		/DevTools listening on (ws:\/\/\S+)/,
		"the browser"
	).then(async ({found}) => {
		;[browserAt, site] = [found[1], origin]
		await steps(await person(invite, false, true))
	})
}

// A person's page opened on `invite`: a tab with a passkey of its own (`alone`: in a browser context of its own), and
// a microphone if it `speaks`.
async function person(invite, alone = false, speaks = false) {
	const page = await Page.open(browserAt, alone)
	cleanups.unshift(() => page.socket.close())
	await page.send("Runtime.enable")
	await page.send("WebAuthn.enable")
	await page.send("WebAuthn.addVirtualAuthenticator", {
		options: {protocol: "ctap2", transport: "internal", hasResidentKey: true, hasUserVerification: true, isUserVerified: true, automaticPresenceSimulation: true},
	})
	if (speaks) await page.send("Browser.grantPermissions", {origin: site, permissions: ["audioCapture"]}, undefined).catch(() => {})
	await page.send("Page.navigate", {url: `${site}/?invite=${invite}`})
	return page
}

// An account made on `page` (opened on an invite) with its passkey.
async function signUp(page, name, username) {
	await page.until(`!!document.querySelector('input[autocomplete="username"]')`, "the sign-up form", LOAD_MS)
	// (The name on commits follows the name shown; the address on them is asked for.)
	for (const [field, value] of [['[autocomplete="name"]', name], ['[autocomplete="username"]', username], ['[name="commit-email"]', `${username}@example.com`]]) {
		await page.eval(`(() => { const input = document.querySelector('input${field}');
			Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value").set.call(input, ${JSON.stringify(value)});
			input.dispatchEvent(new Event("input", {bubbles: true})) })()`)
	}
	// The way to sign in instead is the first thing under the card's words, above every field.
	const order = await page.eval(`(() => {
		const other = document.querySelector("[data-other-way]")
		const first = document.querySelector('input[autocomplete="name"]')
		return other && first ? other.getBoundingClientRect().bottom <= first.getBoundingClientRect().top : null
	})()`)
	assert.equal(order, true, "\"I already have an account\" above the form's fields")
	// The card's parts, one at a time: on twice, then the passkey.
	for (const part of ["Commits", "Settings"]) {
		await page.click('button[type="submit"]')
		await page.until(
			`[...document.querySelectorAll(".segment")].some((s) => s.getAttribute("aria-pressed") === "true" && s.textContent.trim() === ${JSON.stringify(part)})`,
			`the sign-up's part "${part}"`
		)
	}
	await page.click('button[type="submit"]')
	await page.until(`!document.querySelector('input[autocomplete="username"]') && !!document.querySelector("aside, nav")`, "the app, signed in", 30_000)
}

// What the server answers `page` for a call of its API (`method` on `path`, with `body`): its status and what it said.
function api(page, method, path, body) {
	const sent = body ? `, body: ${JSON.stringify(JSON.stringify(body))}` : ""
	return page.eval(`fetch(${JSON.stringify(path)}, {method: ${JSON.stringify(method)}, headers: {"content-type": "application/json", "x-polybius": "1"}${sent}})
		.then(async (r) => ({status: r.status, said: await r.json().catch(() => null)}))`)
}

// The drawn caret beside a voice message in the box (`page`'s box holding one, alone), on a phone (`tap`: its keyboard's
// keys typed) or a computer: words typed before it until it goes to the line below them, the caret after the last
// character typed, on its line, at each step; then a word after it too long to stand beside it, the caret put right
// after the message standing before that word, on the word's line. (2026-12-04, on a phone: the caret stood on the
// voice message below the words being typed.)
// (The words in the box, its chips' own text and its invisible marks left out.)
const BOX_WORDS = `(() => {
	const walk = document.createTreeWalker(document.querySelector(".pbx-editor"), NodeFilter.SHOW_TEXT)
	let all = ""
	while (walk.nextNode()) if (!walk.currentNode.parentElement.closest(".pbx-chip")) all += walk.currentNode.data
	return all.replace(/[\u200b\ufffc]/g, "").trim()
})()`

// A voice message picked in the box (`picked`: already so, else its play clicked or tapped, which picks it as it plays,
// as a person playing it back before sending would) is never typed over: what is typed
// (`how`: a computer's key, what a phone's own keyboard types, a key of Polybius's keyboard) goes after it, and it
// stays; the letter is then erased, the voice message still there. (A recording cannot be made again.)
async function typedBesidePicked(page, how, picked = false) {
	const chip = ".pbx-editor .pbx-chip[data-voice]"
	if (!picked) {
		if (how === "tap") await page.tap(`${chip} [data-part="play"]`)
		else await page.click(`${chip} [data-part="play"]`)
	}
	await page.until(`!!document.querySelector(".pbx-editor .pbx-chip[data-voice][data-sel]")`, "the voice message picked")
	const before = await page.eval(BOX_WORDS)
	if (how === "key") {
		await page.send("Input.dispatchKeyEvent", {type: "keyDown", key: "k", code: "KeyK", windowsVirtualKeyCode: 75, text: "k"})
		await page.send("Input.dispatchKeyEvent", {type: "keyUp", key: "k", code: "KeyK", windowsVirtualKeyCode: 75})
	} else if (how === "typed") await page.send("Input.insertText", {text: "k"})
	else await page.tap('.pkb-key[aria-label="k"], .pkb-key[aria-label="K"]')
	const after = `(() => { const chips = document.querySelectorAll(${JSON.stringify(chip)}); const selection = getSelection()
		return chips.length === 1 && !chips[0].hasAttribute("data-sel") && ${BOX_WORDS}.split(/k/i).length === ${JSON.stringify(before)}.split(/k/i).length + 1
			&& selection.rangeCount > 0 && !!(chips[0].compareDocumentPosition(selection.focusNode) & Node.DOCUMENT_POSITION_FOLLOWING) })()`
	await page.until(after, `the voice message kept, the letter typed after it (${how})`)
	if (how === "tap") await page.tap('.pkb-key[aria-label="Delete"]')
	else await page.key("Backspace", "Backspace", 8)
	await page.until(`document.querySelectorAll(${JSON.stringify(chip)}).length === 1 && ${BOX_WORDS} === ${JSON.stringify(before)}`, `the letter erased, the voice message still there (${how})`)
	// A further Backspace right beside the unpicked voice message leaves it untouched.
	if (how === "tap") {
		await page.tap('.pkb-key[aria-label="Delete"]')
		await page.tap('.pkb-key[aria-label="Delete"]')
		await page.until(`document.querySelectorAll(${JSON.stringify(chip)}).length === 1`, "Polybius's keyboard Backspace beside unpicked voice message keeps it")
	}
}

async function caretBesideVoice(page, tap) {
	const chip = ".pbx-editor .pbx-chip[data-voice]"
	const words = BOX_WORDS
	// (The character before the selection's caret, or after it, as the page lays it out; the drawn caret beside it, on
	// its line.)
	const beside = (side) => `(() => {
		const selection = getSelection()
		if (!selection.rangeCount) return false
		const {startContainer: node, startOffset: offset} = selection.getRangeAt(0)
		if (node.nodeType !== 3) return false
		const [from, to] = ${JSON.stringify(side)} === "before" ? [offset - 1, offset] : [offset, offset + 1]
		if (from < 0 || to > node.data.length) return false
		const range = document.createRange()
		range.setStart(node, from)
		range.setEnd(node, to)
		const char = [...range.getClientRects()].at(-1)
		const caret = document.querySelector(".pbx-caret")?.getBoundingClientRect()
		if (!char || !caret || caret.height === 0) return false
		const middle = caret.top + caret.height / 2
		const x = ${JSON.stringify(side)} === "before" ? char.right : char.left
		return middle > char.top && middle < char.bottom && Math.abs(caret.left + caret.width / 2 - x) < 4 ? {char: {top: char.top, bottom: char.bottom}} : false
	})()`
	await page.until(`document.querySelectorAll(${JSON.stringify(chip)}).length === 1 && !${words}`, "the box holding a voice message alone")
	await page.eval(`(() => { const editor = document.querySelector(".pbx-editor"); editor.focus(); getSelection().collapse(editor, 0) })()`)
	let below = false
	for (let i = 0; i < 80 && !below; i++) {
		if (tap && i === 0) await page.tap('.pkb-key[aria-label="F"], .pkb-key[aria-label="f"]')
		else await page.send("Input.insertText", {text: i === 0 ? "F" : " now"})
		const {char} = await page.until(beside("before"), `the caret after the words typed (${i + 1})`)
		below = await page.eval(`document.querySelector(${JSON.stringify(chip)}).getBoundingClientRect().top >= ${char.bottom} - 1`)
	}
	assert.ok(below, "the voice message never went to the line below the words")
	if (tap) {
		await page.tap('.pkb-key[aria-label="x"], .pkb-key[aria-label="X"]')
		await page.until(beside("before"), "the caret after the key typed, the voice message below")
	}
	// After it: a word too long to stand beside it, on the line below.
	const word = await page.eval(`(() => {
		const editor = document.querySelector(".pbx-editor")
		const probe = document.createElement("span")
		probe.style.font = getComputedStyle(editor).font
		probe.style.position = "absolute"
		probe.textContent = "W"
		document.body.append(probe)
		const each = probe.getBoundingClientRect().width
		probe.remove()
		const room = editor.getBoundingClientRect().right - document.querySelector(${JSON.stringify(chip)}).getBoundingClientRect().right
		return "W".repeat(Math.min(Math.ceil(room / each) + 2, Math.floor(editor.clientWidth / each) - 2))
	})()`)
	await page.eval(`(() => { const editor = document.querySelector(".pbx-editor"); getSelection().collapse(editor, editor.childNodes.length) })()`)
	await page.send("Input.insertText", {text: word})
	await page.until(`document.querySelector(".pbx-editor").textContent.includes(${JSON.stringify(word)})`, "the long word after the voice message")
	await page.eval(`(() => {
		const chip = document.querySelector(${JSON.stringify(chip)})
		let node = chip.nextSibling
		while (node && (node.nodeType !== 3 || !node.data.includes("W"))) node = node.nextSibling
		getSelection().collapse(node, node.data.indexOf("W"))
	})()`)
	const {char} = await page.until(beside("after"), "the caret right after the voice message, before the word on the line below")
	assert.ok(await page.eval(`document.querySelector(${JSON.stringify(chip)}).getBoundingClientRect().bottom <= ${char.top} + 1`), "the long word stands beside the voice message, not below it")
	// (The box emptied of the words, the voice message kept, for the steps after.)
	for (const side of ["before", "after"]) {
		await page.eval(`(() => {
			const editor = document.querySelector(".pbx-editor")
			const chip = document.querySelector(${JSON.stringify(chip)})
			const range = document.createRange()
			if (${JSON.stringify(side)} === "before") {
				range.setStart(editor, 0)
				range.setEndBefore(chip)
			} else {
				range.setStartAfter(chip)
				range.setEnd(editor, editor.childNodes.length)
			}
			getSelection().removeAllRanges()
			getSelection().addRange(range)
		})()`)
		// (On a phone, its keyboard's own key: a key of a keyboard plugged in would put Polybius's away, as one does.)
		if (tap) await page.tap('.pkb-key[aria-label="Delete"]')
		else await page.key("Backspace", "Backspace", 8)
	}
	await page.until(`!${words} && !!document.querySelector(${JSON.stringify(chip)})`, "the words gone, the voice message kept")
}

async function steps(page) {
	// Marks the element `selector` shown whose words (or label) are `words` (the first shown, with `words` null) as
	// `data-e2e="name"`, to click it: the one marked so before loses its mark.
	const mark = (selector, words, name) =>
		page.until(
			`(() => { const shown = [...document.querySelectorAll(${JSON.stringify(selector)})].filter((e) => e.getClientRects().length > 0 && !e.closest("[inert]"));
				const words = ${JSON.stringify(words)}
				const e = words === null ? shown[0] : shown.find((e) => e.textContent.trim() === words) || shown.find((e) => e.getAttribute("aria-label") === words);
				if (!e) return null
				for (const old of document.querySelectorAll('[data-e2e="${name}"]')) old.removeAttribute("data-e2e")
				e.setAttribute("data-e2e", ${JSON.stringify(name)}); return true })()`,
			words === null ? `${selector} to show` : `"${words}" to show`
		)

	// Whether a heading of the page reads `words`.
	const heading = (words) => `[...document.querySelectorAll("h1")].some((h) => h.textContent.trim() === ${JSON.stringify(words)})`

	await test(page, "the first account is made with its passkey", () => signUp(page, "Ada Lovelace", "ada"))
	// In another engine, the person goes on there, signed in with the session the passkey opened.
	if (ENGINE !== "chromium" && !stopped) {
		const {cookies} = await page.send("Network.getCookies", {urls: [site]})
		// (A camera and a microphone made up by the browser, granted without asking, as Chromium's flags do there: Gecko's
		// by its preferences; WebKit has its own made-up ones ("Mock audio device", "Mock video device") under Playwright,
		// but refuses them to a page not granted them.)
		const media = {"media.navigator.streams.fake": true, "media.navigator.permission.disabled": true}
		// (Never on the graphics card, as Chromium is not (`--disable-gpu`): the card is the trainings', and a browser
		// drawing on it slows them. Mesa's own renderer on the processor, chosen over NVIDIA's for EGL; Gecko's software
		// WebRender.)
		const software = {...process.env, LIBGL_ALWAYS_SOFTWARE: "1", __EGL_VENDOR_LIBRARY_FILENAMES: "/usr/share/glvnd/egl_vendor.d/50_mesa.json"}
		const prefs = {...media, "gfx.webrender.software": true, "layers.acceleration.disabled": true}
		const browser = await engineOf(ENGINE).launch(ENGINE === "firefox" ? {firefoxUserPrefs: prefs, env: software} : {env: software})
		cleanups.unshift(() => browser.close().catch(() => {}))
		page = await EnginePage.open(browser, cookies, site, ENGINE === "webkit" ? {permissions: ["camera", "microphone"]} : {})
		await page.until(`!!document.querySelector("aside, nav")`, `the app in ${ENGINE}`, LOAD_MS)
		console.log(`(the steps go on in ${ENGINE})`)
	}

	// An agent answers a message in its direct conversation (the run with an agent alone): shown at work, its draft live
	// as it writes it, then its answer sent there, through the workspace tools as every agent answers.
	if (AGENT) {
		await test(page, "an agent answers a message in its conversation, its draft shown live", async () => {
			await page.until(
				`(() => { const row = [...document.querySelectorAll(".side-row")].find((r) => r.getClientRects().length > 0 && r.textContent.includes("Claude")); if (!row) return null
					for (const old of document.querySelectorAll('[data-e2e="agent"]')) old.removeAttribute("data-e2e")
					row.setAttribute("data-e2e", "agent"); return true })()`,
				"the agent's conversation in the sidebar"
			)
			await page.click('[data-e2e="agent"]')
			await page.until(`[...document.querySelectorAll(".main-head h1")].some((h) => h.textContent.includes("Claude"))`, "the agent's conversation")
			await page.click(".pbx-editor")
			await page.send("Input.insertText", {text: "Hello, agent"})
			await page.until(`document.querySelector(".pbx-editor").textContent.includes("Hello, agent")`, "the words in the box")
			await page.key("Enter", "Enter", 13)
			const shows = (selector) => `[...document.querySelectorAll(${JSON.stringify(selector)})].some((e) => e.textContent.includes(${JSON.stringify(STAND_IN_ANSWER)}))`
			// (Its session started for the message first: the repositories made ready, its harness started.)
			await page.until(shows(".draft-live"), "the agent's draft, live as it writes it", 60_000)
			await page.until(`${shows(".msg")} && !${shows(".draft-live")}`, "the agent's answer, sent")
		})
	}

	const channel = "Testing room"
	let channelId = null
	await test(page, "a channel is made from the sidebar, and opens with its message box", async () => {
		// The sidebar's + is never made again while the page settles (one's profile and powers refreshed): made again
		// under the mouse, between its press and its release, it loses the click (the live version compared included:
		// it has the fix).
		await page.eval(`(() => { window.remadeButtons = 0; window.e2eRemade = new MutationObserver((changes) => { for (const c of changes) for (const n of c.removedNodes)
		if (n.nodeType === 1 && c.target.closest?.(".side-heading, nav") && (n.matches('button[aria-label="New channel"]') || n.querySelector('.side-heading button[aria-label="New channel"]'))) window.remadeButtons++ })
		window.e2eRemade.observe(document.body, {childList: true, subtree: true}); return true })()`)
		await page.click('button[aria-label="New channel"]')
		await page.click('input[placeholder="Website redesign"]')
		await page.send("Input.insertText", {text: channel})
		// (The dialog's own button: the views kept hidden, the server's settings among them, have forms of their own.)
		await page.until(`!document.querySelector('[role=dialog] form button[type="submit"]').disabled`, "the channel's name taken")
		await page.click('[role=dialog] form button[type="submit"]')
		await page.until(`!!document.querySelector(".pbx-editor") && getComputedStyle(document.querySelector(".pbx")).opacity !== "0"`, "the message box")
		await page.until(
			`[...document.querySelectorAll("a, button, [role=button], li")].some((e) => e.textContent.trim() === ${JSON.stringify(channel)})`,
			"the channel in the sidebar"
		)
		const {said} = await api(page, "GET", "/api/workspace")
		channelId = said?.channels?.find((c) => c.display_name === channel)?.id
		assert.ok(channelId, "the server has no such channel")
		assert.equal(await page.eval("(window.e2eRemade.disconnect(), window.remadeButtons)"), 0, "the sidebar's New channel button was made again while the page settled")
	})

	await test(page, "a message is written and sent", async () => {
		await page.click(".pbx-editor")
		await page.send("Input.insertText", {text: "Hello from the browser test"})
		await page.until(`document.querySelector(".pbx-editor").textContent.includes("Hello from the browser test")`, "the words in the box")
		await page.key("Enter", "Enter", 13)
		await page.until(
			`!document.querySelector(".pbx-editor").textContent.includes("Hello") &&
				[...document.querySelectorAll("p, div")].some((e) => !e.closest(".pbx") && e.textContent.trim() === "Hello from the browser test")`,
			"the message in the conversation"
		)
	})

	// Search is a pill of its own, below the Server pill (the first account is an admin), and Ctrl K opens it from
	// anywhere; its filters are icons alone; a search that served is kept, and listed while the field is empty.
	await test(page, "search opens from its pill and Ctrl K, finds a message, and keeps the search", async () => {
		const order = await page.eval(`[...document.querySelectorAll(".side-entry")].map((e) => e.classList.contains("server-entry") ? "server" : e.classList.contains("search-entry") ? "search" : e.classList.contains("tickets-entry") ? "tickets" : null).filter(Boolean)`)
		assert.deepEqual(order.slice(0, 2), ["server", "search"], `the pills' order: ${order}`)
		assert.ok(await page.eval(`!document.querySelector(".pane-head .search-button") && [...document.querySelectorAll(".pane-head [aria-label='Search']")].every((e) => e.closest(".search-entry"))`), "a search button is left in the workspace's pill")
		const searching = `${heading("Search")} && document.activeElement === document.querySelector(".search-field")`
		await page.eval(`document.activeElement?.blur()`)
		// (⌘ K where the page takes itself for a Mac's, as WebKit's does wherever it runs; Ctrl K elsewhere.)
		const mac = await page.eval(`/Macintosh|Mac OS X/.test(navigator.userAgent)`)
		await page.key("k", "KeyK", 75, mac ? 4 : 2)
		await page.until(searching, "Search, opened by its shortcut, its field ready")
		assert.ok(
			await page.eval(`(() => { const s = [...document.querySelectorAll(".search-filters .segment")]; return s.length === 5 && s.every((b) => b.textContent.trim() === "" && b.getAttribute("aria-label") && b.querySelector(".icon, svg")) })()`),
			"the filters are icons alone, each named"
		)
		await page.send("Input.insertText", {text: "browser test"})
		await page.until(`[...document.querySelectorAll(".search-row")].some((r) => r.textContent.includes("Hello from the browser test"))`, "the message found")
		await page.key("Enter", "Enter", 13)
		await page.until(`(async () => { const r = await fetch("/api/search/history"); return r.ok && (await r.json()).searches.some((p) => p.query === "browser test") })()`, "the search kept")
		// Emptied, the field lists the search kept; a press makes it again, its cross forgets it.
		await page.send("Input.dispatchKeyEvent", {type: "keyDown", key: "a", code: "KeyA", modifiers: 2, windowsVirtualKeyCode: 65, commands: ["selectAll"]})
		await page.send("Input.dispatchKeyEvent", {type: "keyUp", key: "a", code: "KeyA", modifiers: 2, windowsVirtualKeyCode: 65})
		await page.key("Backspace", "Backspace", 8)
		const past = `[...document.querySelectorAll(".search-past .search-row")].find((r) => r.textContent.trim() === "browser test")`
		await page.until(`!!${past}`, "the search kept, listed while the field is empty", 10_000)
		await page.eval(`${past}.setAttribute("data-e2e", "past-search")`)
		await page.click('[data-e2e="past-search"]')
		await page.until(`document.querySelector(".search-field").value === "browser test" && [...document.querySelectorAll(".search-row")].some((r) => r.textContent.includes("Hello from the browser test"))`, "the search made again")
		const {said: kept} = await api(page, "GET", "/api/search/history")
		assert.deepEqual(kept?.searches?.map((p) => p.query), ["browser test"], "the server keeps it once")
		await page.send("Input.dispatchKeyEvent", {type: "keyDown", key: "a", code: "KeyA", modifiers: 2, windowsVirtualKeyCode: 65, commands: ["selectAll"]})
		await page.send("Input.dispatchKeyEvent", {type: "keyUp", key: "a", code: "KeyA", modifiers: 2, windowsVirtualKeyCode: 65})
		await page.key("Backspace", "Backspace", 8)
		await page.until(`!!${past}`, "the search listed again")
		await page.click(".search-past .search-forget")
		await page.until(`!document.querySelector(".search-past")`, "the search forgotten")
		// Kept elsewhere (another device of the person's), searches show here at once; Clear forgets them all.
		for (const query of ["plans", "release day"]) assert.ok((await api(page, "POST", "/api/search/history", {query})).status < 300, `"${query}" not kept`)
		await page.until(`document.querySelectorAll(".search-past").length === 2`, "the searches kept elsewhere, shown")
		await page.eval(`[...document.querySelectorAll(".search-section button")].find((b) => b.textContent.trim() === "Clear").setAttribute("data-e2e", "search-clear")`)
		// (Clear asks first, with the browser's own confirm: answered no, then yes.)
		await page.eval(`window.confirm = () => false`)
		await page.click('[data-e2e="search-clear"]')
		await sleep(300)
		assert.equal(await page.eval(`document.querySelectorAll(".search-past").length`), 2, "Clear forgot the searches though not confirmed")
		await page.eval(`window.confirm = () => true`)
		await page.click('[data-e2e="search-clear"]')
		await page.until(`!document.querySelector(".search-past")`, "the searches cleared")
		// Every search is kept, the latest listed: Show more lists the older ones.
		for (let n = 0; n <= 30; n++) assert.ok((await api(page, "POST", "/api/search/history", {query: `older ${n}`})).status < 300, `"older ${n}" not kept`)
		const more = `[...document.querySelectorAll(".search-section button")].find((b) => b.textContent.trim() === "Show more")`
		await page.until(`document.querySelectorAll(".search-past").length === 30 && !!${more}`, "the latest 30 searches, and Show more")
		await page.eval(`${more}.setAttribute("data-e2e", "search-more")`)
		await page.click('[data-e2e="search-more"]')
		await page.until(`document.querySelectorAll(".search-past").length === 31 && !${more} && document.querySelector(".search-past:last-child")?.textContent.includes("older 0")`, "the oldest search, shown by Show more")
		// A search kept meanwhile (here or elsewhere) lists first, and none of the older ones drops out of the list.
		assert.ok((await api(page, "POST", "/api/search/history", {query: "older 31"})).status < 300, `"older 31" not kept`)
		const listed = `[...document.querySelectorAll(".search-past .search-text")].map((e) => e.textContent.trim())`
		await page.until(`(() => { const l = ${listed}; return l.length === 32 && l[0] === "older 31" && l[30] === "older 1" && l[31] === "older 0" })()`, "every search still listed after a new one")
		// One forgotten on another device, beyond the latest, leaves the list here too.
		const {said: page2} = await api(page, "GET", "/api/search/history")
		const {said: beyond} = await api(page, "GET", `/api/search/history?before=${page2.searches.at(-1).searched_at}`)
		const oldest = beyond.searches.find((p) => p.query === "older 0")
		assert.ok(oldest, "the oldest search is not beyond the latest")
		assert.ok((await api(page, "DELETE", `/api/search/history/${oldest.id}`)).status < 300, "the oldest search not forgotten")
		await page.until(`(() => { const l = ${listed}; return l.length === 31 && !l.includes("older 0") })()`, "the search forgotten elsewhere, gone here")
		await page.eval(`[...document.querySelectorAll(".search-section button")].find((b) => b.textContent.trim() === "Clear").setAttribute("data-e2e", "search-clear")`)
		await page.click('[data-e2e="search-clear"]')
		await page.until(`!document.querySelector(".search-past")`, "the searches cleared again")
		const {said: left} = await api(page, "GET", "/api/search/history")
		assert.deepEqual(left, {searches: [], more: false}, "the server still keeps searches once cleared")
		// Back to the conversation; the pill opens Search too.
		await page.key("Escape", "Escape", 27)
		await page.until(`!!document.querySelector(".pbx-editor") && document.querySelector(".pbx-editor").getClientRects().length > 0`, "the conversation again")
		await page.click(".search-pill")
		await page.until(searching, "Search, opened from its pill")
		await page.key("Escape", "Escape", 27)
		await page.until(`!!document.querySelector(".pbx-editor") && document.querySelector(".pbx-editor").getClientRects().length > 0`, "the conversation once more")
	})

	// The sidebar docked on a computer has no blur behind it: its glass paints the window's wash as the blur shows it,
	// and looks as the blur would (`paintsItsBlur`).
	await test(page, "the docked sidebar's glass looks as its blur would, with no blur behind it", async () => {
		await paintsItsBlur(page, ".sidebar-pane")
	})

	// The person's other page (another tab, as another device would be) shows what this one writes, live, and empties
	// as it is emptied here; it takes no old copy of its own over it once it comes back.
	await test(page, "the message box follows on the person's other page", async () => {
		const other = await Page.open(browserAt, false)
		cleanups.unshift(() => other.socket.close())
		try {
			await other.send("Runtime.enable")
			await other.send("Page.navigate", {url: site})
			await other.until(`!!document.querySelector("aside, nav")`, "the other page, signed in", LOAD_MS)
			const entry = `[...document.querySelectorAll("a, button, [role=button], li")].find((e) => e.textContent.trim() === ${JSON.stringify(channel)})`
			await other.until(`!!${entry}`, "the channel on the other page")
			await other.eval(`${entry}.click()`)
			await other.until(`!!document.querySelector(".pbx-editor")`, "the other page's message box")
			await page.click(".pbx-editor")
			await page.send("Input.insertText", {text: "Written on the first page"})
			await other.until(`document.querySelector(".pbx-editor").textContent.includes("Written on the first page")`, "the words on the other page")
			// Emptied here, it empties there.
			await page.click(".pbx-editor")
			await page.send("Input.dispatchKeyEvent", {type: "keyDown", key: "a", code: "KeyA", modifiers: 2, windowsVirtualKeyCode: 65, commands: ["selectAll"]})
			await page.send("Input.dispatchKeyEvent", {type: "keyUp", key: "a", code: "KeyA", modifiers: 2, windowsVirtualKeyCode: 65})
			await page.key("Backspace", "Backspace", 8)
			await page.until(`document.querySelector(".pbx-editor").textContent.trim() === ""`, "the box emptied here")
			await other.until(`document.querySelector(".pbx-editor").textContent.trim() === ""`, "the box emptied on the other page")
			// The other page reconnects (as a phone waking up does) and says again what it holds: the box here stays empty.
			await other.eval(`window.e2eOld = true`)
			await other.send("Page.reload")
			await other.until(`!window.e2eOld && !!document.querySelector(".pbx-editor")`, "the other page again", LOAD_MS)
			await new Promise((done) => setTimeout(done, 1500))
			assert.equal(await page.eval(`document.querySelector(".pbx-editor").textContent.trim()`), "", "the box here took an old copy back")
		} finally {
			await other.send("Target.closeTarget", {targetId: other.target}, undefined).catch(() => {})
		}
	})

	// What is open in a conversation's Files follows on the person's other page: a change one page tells reaches the
	// other's own copy, in the order the server gives (each change its next revision), closing everything included.
	await test(page, "the folders open in the Files follow on the person's other page", async () => {
		const other = await Page.open(browserAt, false)
		cleanups.unshift(() => other.socket.close())
		try {
			await other.send("Runtime.enable")
			await other.send("Page.navigate", {url: site})
			await other.until(`!!document.querySelector("aside, nav")`, "the other page, signed in", LOAD_MS)
			const copy = `Object.keys(localStorage).filter((k) => k.startsWith("polybius-open-folders-")).map((k) => JSON.parse(localStorage.getItem(k))[${JSON.stringify(channelId)}]).find(Boolean)`
			const opened = await api(page, "PUT", `/api/me/open-folders/${channelId}`, {tree: [".polybius/Plans", ".polybius/Plans"], data_open: true})
			assert.equal(opened.status, 200, JSON.stringify(opened.said))
			assert.deepEqual(opened.said.tree, [".polybius/Plans"], "kept tidy")
			const first = opened.said.revision
			await other.until(`(${copy})?.revision === ${first} && (${copy}).tree.includes(".polybius/Plans")`, "the other page's copy")
			// Closed everywhere: the copy says so, with the next revision, and so does the server's book.
			const closed = await api(page, "PUT", `/api/me/open-folders/${channelId}`, {revision: 1_000_000})
			assert.equal(closed.said.revision, first + 1, "the server's order, never the device's word")
			await other.until(`(${copy})?.revision === ${first + 1} && !(${copy}).tree && !(${copy}).data_open`, "closed on the other page")
			const book = await api(other, "GET", "/api/me/open-folders")
			assert.deepEqual(book.said[channelId], {revision: first + 1})
			// A direct conversation has no files.
			const {said: workspace} = await api(page, "GET", "/api/workspace")
			const direct = (workspace?.channels || []).find((c) => c.kind === "direct")
			if (direct) assert.equal((await api(page, "PUT", `/api/me/open-folders/${direct.id}`, {})).status, 404)
		} finally {
			await other.send("Target.closeTarget", {targetId: other.target}, undefined).catch(() => {})
		}
	})

	// Past the box's top and bottom edges, scrolling text fades cleanly inside `.pbx-layer` under two sibling `blur.js`
	// bands (`.pbx-blur.fog-band`) — the exact same single-pass method as the stage, with zero DOM echo copies and no
	// nested masks (eliminating iOS WebKit's magenta edge artifact).
	await test(page, "a long text in the box uses blur.js bands at overflowing edges with no echo copies", async () => {
		await page.click(".pbx-editor")
		const long = Array.from({length: 24}, (_, i) => `Line ${i + 1} of a long message that scrolls in the box.`).join(" ")
		await page.send("Input.insertText", {text: long})
		await page.until(`!!document.querySelector(".pbx[data-overflows][data-more-above]")`, "the text scrolling in the box")
		const check = `(() => {
			const box = document.querySelector(".pbx[data-overflows]")
			const layer = box.querySelector(".pbx-layer")
			const bands = [...box.querySelectorAll(".pbx-blur")]
			const problems = []
			if (getComputedStyle(layer).overflowY !== "clip") problems.push("the sharp text is not cut at the box's edges")
			if (bands.length !== 2 || bands.some((b) => layer.contains(b))) problems.push("the two blur bands are not siblings beside .pbx-layer")
			if (bands.some((b) => !b.classList.contains("fog-field") || !b.classList.contains("fog-band"))) problems.push("the box blur bands are not wired by blur.js")
			if (box.querySelector(".pbx-echo, .pbx-band")) problems.push("legacy .pbx-echo/.pbx-band nodes still exist")
			return problems.join("; ") || "ok"
		})()`
		await page.until(`${check} === "ok"`, "the blur.js bands, at the end of the text")
		await blursFollowTheMethod(page, ".pbx")
		await page.eval(`(() => { const e = document.querySelector(".pbx-editor"); e.scrollTop = Math.floor((e.scrollHeight - e.clientHeight) / 2); e.dispatchEvent(new Event("scroll")) })()`)
		// (Halfway through what scrolls, whatever the box's height: a third of the whole text can already be its end.)
		await page.until(`!!document.querySelector(".pbx[data-more-above][data-more-below]")`, "both overflow edges active mid-scroll")
		assert.equal(await page.eval(check), "ok", "scrolled halfway")
		await blursFollowTheMethod(page, ".pbx")
		// (The box emptied again for the steps after this one.)
		await page.eval(`(() => { const e = document.querySelector(".pbx-editor"); e.focus(); getSelection().selectAllChildren(e); document.dispatchEvent(new Event("selectionchange")) })()`)
		await page.key("Backspace", "Backspace", 8)
		await page.until(`!document.querySelector(".pbx-editor").textContent.trim()`, "the box empty")
	})

	// (The message whose words are `words` in the conversation, not in a thread, tagged `name`.)
	const message = (words, name) =>
		page.until(
			`(() => { const m = [...document.querySelectorAll(".msg")].filter((m) => !m.closest(".thread-pane"))
				.find((m) => m.querySelector(".message-body")?.textContent.trim() === ${JSON.stringify(words)});
				if (!m) return null; m.setAttribute("data-e2e", ${JSON.stringify(name)}); return true })()`,
			`the message "${words}"`
		)

	await test(page, "a message is edited, and says it was", async () => {
		// (A message shows its tools on hover only where one can: here, as on a computer with a mouse.)
		await page.eval(HOVERING)
		await message("Hello from the browser test", "hello")
		await page.hover('[data-e2e="hello"] .message-body')
		await page.click('[data-e2e="hello"] button[aria-label="Edit"]')
		await page.until(`!!document.querySelector(".msg .pbx-editor")`, "the message's own box")
		await page.click('[data-e2e="hello"] .pbx-editor')
		// (Its words chosen whole, and written over.)
		await page.eval(`(() => { const e = document.querySelector('[data-e2e="hello"] .pbx-editor'); e.focus();
			const range = document.createRange(); range.selectNodeContents(e); const s = getSelection(); s.removeAllRanges(); s.addRange(range) })()`)
		await page.send("Input.insertText", {text: "Hello, edited in the browser test"})
		await page.until(`document.querySelector('[data-e2e="hello"] .pbx-editor').textContent.includes("edited in the browser")`, "the new words in its box")
		await page.key("Enter", "Enter", 13)
		await page.until(
			`(() => { const m = document.querySelector('[data-e2e="hello"]'); return m && !m.querySelector(".pbx") &&
				m.querySelector(".message-body")?.textContent.trim() === "Hello, edited in the browser test" && !!m.querySelector(".msg-edited") })()`,
			"the message with its new words, marked edited"
		)
		// Kept on the server.
		await page.until(
			`fetch("/api/channels/${channelId}/messages").then((r) => r.ok ? r.text() : "").then((t) => t.includes("Hello, edited in the browser test"))`,
			"the edit kept on the server"
		)
	})

	await test(page, "a thread is opened on a message, and a reply sent in it", async () => {
		await message("Hello, edited in the browser test", "root")
		await page.hover('[data-e2e="root"] .message-body')
		await page.click('[data-e2e="root"] button[aria-label="Reply in a thread"]')
		await page.until(`!!document.querySelector(".thread-pane .pbx-editor")`, "the thread, with its box")
		await page.click(".thread-pane .pbx-editor")
		await page.send("Input.insertText", {text: "A reply in the thread"})
		await page.until(`document.querySelector(".thread-pane .pbx-editor").textContent.includes("A reply")`, "the words in the thread's box")
		await page.key("Enter", "Enter", 13)
		await page.until(
			`[...document.querySelectorAll(".thread-pane .message-body")].some((e) => !e.closest(".pbx") && e.textContent.trim() === "A reply in the thread")`,
			"the reply in the thread"
		)
		// The conversation counts it under its message, and the thread closes.
		await page.until(`/1 reply/.test(document.querySelector('[data-e2e="root"] .thread-count')?.textContent || "")`, "\"1 reply\" under the message")
		// Docked beside the conversation (the window is wider than 1100 px) and settled, the thread has nothing behind
		// it but the window's wash, as the sidebar: its glass paints it as its blur would show it.
		await paintsItsBlur(page, ".thread-pane")
		await page.click('.thread-pane button[aria-label="Close the thread"]')
		await page.until(`!document.querySelector(".thread-pane")`, "the thread closed")
	})

	await test(page, "a message is deleted", async () => {
		await page.click(".pbx-editor")
		await page.send("Input.insertText", {text: "A message to delete"})
		await page.key("Enter", "Enter", 13)
		await message("A message to delete", "doomed")
		// (Asked with the browser's own confirm: answered yes here.)
		await page.eval(`window.confirm = () => { window.e2eConfirmed = true; return true }`)
		await page.hover('[data-e2e="doomed"] .message-body')
		await page.click('[data-e2e="doomed"] button[aria-label="Delete"]')
		await page.until("window.e2eConfirmed", "the delete to be confirmed")
		await page.until(
			`![...document.querySelectorAll(".message-body")].some((b) => !b.closest(".pbx") && b.textContent.trim() === "A message to delete")`,
			"the message gone from the conversation"
		)
		await page.until(
			`fetch("/api/channels/${channelId}/messages").then((r) => r.ok ? r.text() : "").then((t) => t.length > 0 && !t.includes("A message to delete"))`,
			"the message gone from the server"
		)
	})

	// (The second person's page, open until their direct conversation is tried.)
	let bo = null
	await test(page, "a second person is invited, and sees a mention of them come live", async () => {
		const invite = await api(page, "POST", "/api/invites")
		assert.ok(invite.status < 300 && invite.said?.token, `no invite was made (${invite.status})`)
		bo = await person(invite.said.token, true)
		{
			await signUp(bo, "Bo Builder", "bo")
			const {said} = await api(page, "GET", "/api/workspace")
			const id = said?.users?.find((u) => u.username === "bo")?.id
			assert.ok(id, "Bo is not in the workspace")
			const added = await api(page, "POST", `/api/channels/${channelId}/members`, {user_id: id})
			assert.ok(added.status < 300, `Bo was not added to the conversation (${added.status})`)
			// Bo opens the conversation.
			await bo.until(
				`(() => { const e = [...document.querySelectorAll("a, button, [role=button], li")].find((e) => e.textContent.trim() === ${JSON.stringify(channel)});
					if (!e) return null; e.setAttribute("data-e2e", "channel"); return true })()`,
				"the conversation in Bo's sidebar"
			)
			await bo.click('[data-e2e="channel"]')
			await bo.until(`!!document.querySelector(".pbx-editor")`, "the conversation, on Bo's page")
			// Ada mentions Bo, chosen in the list an @ opens.
			await page.click(".pbx-editor")
			await page.send("Input.insertText", {text: "Look at this, @b"})
			await page.until(
				`[...document.querySelectorAll(".pbx-mentions:not([hidden]) .pbx-party")].some((p) => p.textContent.includes("@bo"))`,
				"Bo offered to mention"
			)
			await page.key("Enter", "Enter", 13)
			await page.until(
				`document.querySelector(".pbx-editor").textContent.includes("@bo") && !document.querySelector(".pbx-mentions:not([hidden])")`,
				"the mention written"
			)
			await page.key("Enter", "Enter", 13)
			const mention = `[...document.querySelectorAll(".message-body")].some((b) => !b.closest(".pbx") && b.textContent.includes("Look at this")
				&& b.querySelector(".mention")?.textContent === "@bo")`
			await page.until(mention, "the message with its mention, on Ada's page")
			// It reaches Bo at once, the mention marked.
			await bo.until(mention, "the message with its mention, on Bo's page")
		}
	})

	// The Server pill is the server's alone: a head who is no admin (Bo, made one for a moment) gets the workspace's gear,
	// never the Server pill, and a member neither, the server refusing its settings; a member let update gets the pill
	// (its Updates), never the server's watch.
	await test(page, "a head who is no admin sees the workspace's settings, never the Server pill", async () => {
		const {said} = await api(page, "GET", "/api/workspace")
		const adaId = said?.users?.find((u) => u.username === "ada")?.id
		const id = said?.users?.find((u) => u.username === "bo")?.id
		assert.ok(adaId && id, "Ada or Bo is not in the workspace")
		const server = `!document.querySelector(".server-pill")`
		assert.ok(await bo.eval(`${server} && !document.querySelector(".workspace-gear")`), "a member sees the Server pill or the workspace's gear")
		const made = await api(page, "PUT", `/api/parties/${id}/head`, {head: true})
		assert.ok(made.status < 300, `Bo was not made a head (${made.status})`)
		try {
			await bo.until(`!!document.querySelector(".workspace-gear")`, "the workspace's gear, on Bo's page once a head")
			assert.equal(
				await bo.eval(`getComputedStyle(document.querySelector(".workspace-gear")).opacity`),
				"1",
				"the workspace's gear is always visible, never hover-only"
			)
			assert.ok(await bo.eval(`!document.querySelector("button.workspace-switch")`), "a non-admin head sees no New workspace menu")
			assert.ok(await page.eval(`!!document.querySelector("button.workspace-switch")`), "an admin has the workspaces menu")
			await page.click("button.workspace-switch")
			await page.until(
				`[...document.querySelectorAll('[role="menuitem"], .menu-item, .menu-row')].some((e) => e.textContent.includes("New workspace"))`,
				"New workspace in the admin's workspaces menu"
			)
			await page.key("Escape", "Escape", 27)
			await page.until(`!document.querySelector('[role="menu"]')`, "the workspaces menu closed")
			// Workspace settings → Parties → New agent: all four harnesses show and switching updates the account hint.
			await page.click(".workspace-gear")
			await page.until(heading("Workspace settings"), "workspace settings opened")
			await mark("button", "New agent", "new-agent-btn")
			await page.click('[data-e2e="new-agent-btn"]')
			await page.until(
				`(() => { const t = document.body.innerText; return t.includes("Polybius (an API)") && t.includes("Claude Code (a subscription)") && t.includes("Codex (a ChatGPT account)") && t.includes("Antigravity (a Google account)") })()`,
				"all four harnesses in New agent"
			)
			await mark("button, [role=radio]", "Codex (a ChatGPT account)", "harness-codex")
			await page.click('[data-e2e="harness-codex"]')
			await page.until(`document.body.innerText.includes("ChatGPT")`, "Codex account hint")
			await mark("button, [role=radio]", "Antigravity (a Google account)", "harness-agy")
			await page.click('[data-e2e="harness-agy"]')
			await page.until(`document.body.innerText.includes("Google")`, "Antigravity account hint")
			await mark("button", "Close", "close-workspace-settings")
			await page.click('[data-e2e="close-workspace-settings"]')
			await page.until(`!!document.querySelector(".pbx-editor")`, "back in conversation after workspace settings")
			assert.ok(await bo.eval(server), "a head who is no admin sees the Server pill")
			const refused = await api(bo, "GET", "/api/agents/at-once")
			assert.equal(refused.status, 403, "a head who is no admin reads the server's settings")
			// A non-admin head may never make a recovery link for an installation admin (API + UI button hidden on their
			// profile's Settings section), while an installation admin still sees the Recovery link button on another member.
			const recoverAdmin = await api(bo, "POST", `/api/users/${adaId}/recovery`, {})
			assert.equal(recoverAdmin.status, 403, "a non-admin head made a recovery link for an installation admin")
			await bo.click(".workspace-gear")
			await bo.until(heading("Workspace settings"), "workspace settings opened on Bo's page")
			await bo.until(
				`(() => { const b = [...document.querySelectorAll(".party-list button")].find((b) => b.textContent.includes("Ada Lovelace")); if (!b) return null; b.setAttribute("data-e2e", "bo-open-ada"); return true })()`,
				"Ada's row in Bo's workspace settings"
			)
			await bo.click('[data-e2e="bo-open-ada"]')
			await bo.until(
				`(() => { const s = document.getElementById("settings-of-${adaId}"); return s && s.textContent.includes("Remove head") && !s.textContent.includes("Looking…") })()`,
				"Ada's settings loaded on Bo's page"
			)
			assert.equal(
				await bo.eval(`[...document.getElementById("settings-of-${adaId}").querySelectorAll("button")].some((b) => b.textContent.trim() === "Recovery link")`),
				false,
				"a non-admin head sees a Recovery link button on an installation admin"
			)
			await bo.until(
				`(() => { const b = [...document.querySelectorAll("button.side-row")].find((b) => b.textContent.includes("Testing room")); if (!b) return null; b.setAttribute("data-e2e", "bo-channel"); return true })()`,
				"Testing room in Bo's sidebar"
			)
			await bo.click('[data-e2e="bo-channel"]')
			await bo.until(`!!document.querySelector(".pbx-editor")`, "Bo back in channel after profile")
			// Meanwhile Ada (an installation admin) opens Bo's settings and DOES see Recovery link.
			await page.click(".workspace-gear")
			await page.until(heading("Workspace settings"), "workspace settings opened on Ada's page")
			await page.until(
				`(() => { const b = [...document.querySelectorAll(".party-list button")].find((b) => b.textContent.includes("Bo Builder")); if (!b) return null; b.setAttribute("data-e2e", "ada-open-bo"); return true })()`,
				"Bo's row in Ada's workspace settings"
			)
			await page.click('[data-e2e="ada-open-bo"]')
			await page.until(
				`(() => { const s = document.getElementById("settings-of-${id}"); return s && s.textContent.includes("Remove head") && !s.textContent.includes("Looking…") })()`,
				"Bo's settings loaded on Ada's page"
			)
			assert.equal(
				await page.eval(`[...document.getElementById("settings-of-${id}").querySelectorAll("button")].some((b) => b.textContent.trim() === "Recovery link")`),
				true,
				"an installation admin sees no Recovery link button on a member"
			)
			await page.until(
				`(() => { const b = [...document.querySelectorAll("button.side-row")].find((b) => b.textContent.includes("Testing room")); if (!b) return null; b.setAttribute("data-e2e", "ada-channel"); return true })()`,
				"Testing room in Ada's sidebar"
			)
			await page.click('[data-e2e="ada-channel"]')
			await page.until(`!!document.querySelector(".pbx-editor")`, "Ada back in channel after profile")
		} finally {
			const back = await api(page, "PUT", `/api/parties/${id}/head`, {head: false})
			assert.ok(back.status < 300, `Bo was not made a member again (${back.status})`)
		}
		await bo.until(`!document.querySelector(".workspace-gear")`, "the gear gone once Bo is a member again")
		// A member an admin lets update: the Server pill shows on their page at once, opens only Updates (with the
		// non-terminal server copy, and no monitor/terminals/admin-only cards), the server's watch still refused them;
		// taken back, the pill and Server view go at once.
		const allowed = await api(page, "PUT", `/api/updates/grants/${id}`, {may_update: true})
		assert.ok(allowed.status < 300, `Bo was not let update (${allowed.status})`)
		try {
			await bo.until(`!!document.querySelector(".server-pill")`, "the Server pill, on Bo's page once let update")
			assert.equal((await api(bo, "GET", "/api/monitor")).status, 403, "one let update watches the server")
			assert.equal((await api(bo, "GET", "/api/agents/at-once")).status, 403, "one let update reads the agents at work")
			await bo.click(".server-pill")
			await bo.until(heading("Server"), "Server view opened for Bo (may_update only)")
			// (Where Polybius cannot replace its own files, as in an update's own try of the new version, whose binary and
			// web client are read only, the card says how updates are had instead of the commands.)
			const updates = await api(bo, "GET", "/api/updates")
			assert.equal(updates.status, 200, "one let update reads the updates")
			const managed = updates.said?.managed
			if (managed) {
				await bo.until(`document.body.innerText.includes(${JSON.stringify(managed)})`, "Updates card shown to a non-admin updater, managed outside Polybius")
				assert.ok(!(await bo.eval(`document.body.innerText.includes("polybius update apply")`)), "the update commands shown where Polybius cannot update itself")
			} else {
				await bo.until(`document.body.innerText.includes("polybius update apply")`, "Updates card shown to a non-admin updater")
			}
			const boServerText = await bo.eval(`document.querySelector(".server-view")?.innerText || ""`)
			assert.ok(
				managed || boServerText.includes("To update now or go back, from a terminal on the server:"),
				`non-admin updater missing non-terminal copy: ${boServerText.slice(0, 400)}`
			)
			assert.ok(
				!boServerText.includes("in the Server view:"),
				"non-admin updater without terminal told to use a terminal in the Server view"
			)
			assert.ok(
				!(await bo.eval(`!!document.querySelector(".server-stats, .terminal-wrap, [data-tool]")`)),
				"non-admin updater sees monitor, terminals, or tools"
			)
			assert.ok(
				!boServerText.includes("Where updates come from") && !boServerText.includes("Backups"),
				"non-admin updater sees admin-only Server cards"
			)
		} finally {
			const back = await api(page, "PUT", `/api/updates/grants/${id}`, {may_update: false})
			assert.ok(back.status < 300, `Bo was not let update no more (${back.status})`)
		}
		await bo.until(
			`!document.querySelector(".server-pill") && !document.querySelector(".server-view")`,
			"the Server pill and Server view gone once Bo may no longer update"
		)
	})

	// (The sidebar's row of the party named `name` on `on`, tagged `tag`.)
	const partyRow = (on, name, tag) =>
		on.until(
			`(() => { const b = [...document.querySelectorAll("button.side-row")].find((b) => b.textContent.includes(${JSON.stringify(name)}));
				if (!b) return null; b.setAttribute("data-e2e", ${JSON.stringify(tag)}); return true })()`,
			`${name} in the sidebar`
		)
	// (Whether `words` show as a message, outside the message box.)
	const said = (words) => `[...document.querySelectorAll(".message-body")].some((b) => !b.closest(".pbx") && b.textContent.trim() === ${JSON.stringify(words)})`

	await test(page, "a direct conversation: unread until read, answered live", async () => {
		try {
			await partyRow(page, "Bo Builder", "bo")
			await page.click('[data-e2e="bo"]')
			await page.until(`!!document.querySelector('[data-e2e="bo"][aria-current="page"]') && !!document.querySelector(".pbx-editor")`, "the conversation with Bo")
			await page.click(".pbx-editor")
			await page.send("Input.insertText", {text: "A word in private"})
			await page.key("Enter", "Enter", 13)
			await page.until(said("A word in private"), "the private message, on Ada's page")
			// Bo, still in the channel, sees it unread in the sidebar; opened, it is read.
			await partyRow(bo, "Ada Lovelace", "ada")
			await bo.until(`document.querySelector('[data-e2e="ada"]').classList.contains("unread")`, "Ada's conversation marked unread on Bo's page")
			await bo.click('[data-e2e="ada"]')
			await bo.until(said("A word in private"), "the private message, on Bo's page")
			await bo.until(`!document.querySelector('[data-e2e="ada"]').classList.contains("unread")`, "the conversation read")
			// Bo answers, and Ada sees it come.
			await bo.click(".pbx-editor")
			await bo.send("Input.insertText", {text: "Got it"})
			await bo.key("Enter", "Enter", 13)
			await page.until(said("Got it"), "Bo's answer, on Ada's page")
			// Ada goes back to the channel; Bo replies in a thread on her message. The conversation is unread for her,
			// and once she has opened it, it stays read when she leaves it again (its thread's new reply shows as the
			// dot on its reply count, not as the conversation's ring).
			await page.until(
				`(() => { const e = [...document.querySelectorAll("a, button, [role=button], li")].find((e) => e.textContent.trim() === ${JSON.stringify(channel)});
					if (!e) return null; e.setAttribute("data-e2e", "channel-back"); return true })()`,
				"the channel in the sidebar"
			)
			await page.click('[data-e2e="channel-back"]')
			await page.until(`!!document.querySelector(".pbx-editor") && ${said("Look at this, @bo")}`, "the channel again")
			await bo.until(
				`(() => { const m = [...document.querySelectorAll(".msg")].filter((m) => !m.closest(".thread-pane"))
					.find((m) => m.querySelector(".message-body")?.textContent.trim() === "A word in private");
					if (!m) return null; m.setAttribute("data-e2e", "private"); return true })()`,
				"Ada's message, on Bo's page"
			)
			// (Bo's page too shows a message's tools on hover, as the steps before made Ada's.)
			await bo.eval(HOVERING)
			await bo.hover('[data-e2e="private"] .message-body')
			await bo.click('[data-e2e="private"] button[aria-label="Reply in a thread"]')
			await bo.until(`!!document.querySelector(".thread-pane .pbx-editor")`, "the thread, on Bo's page")
			await bo.click(".thread-pane .pbx-editor")
			await bo.send("Input.insertText", {text: "And in a thread"})
			await bo.key("Enter", "Enter", 13)
			await partyRow(page, "Bo Builder", "bo")
			await page.until(`document.querySelector('[data-e2e="bo"]').classList.contains("unread")`, "the thread's reply making Bo's conversation unread")
			await page.click('[data-e2e="bo"]')
			await page.until(said("A word in private"), "the conversation with Bo again")
			// (Told to the server a second after it shows.)
			await sleep(2000)
			await page.click('[data-e2e="channel-back"]')
			await page.until(`!!document.querySelector(".pbx-editor") && ${said("Look at this, @bo")}`, "the channel again")
			await sleep(1500)
			assert.equal(await page.eval(`document.querySelector('[data-e2e="bo"]').classList.contains("unread")`), false, "Bo's conversation unread again once left")
			// After a reload too (as the server tells it).
			await page.eval(`window.e2eOld = true`)
			await page.send("Page.reload")
			await page.until(`!window.e2eOld && !!document.querySelector(".pbx-editor")`, "the page again", LOAD_MS)
			await sleep(1000)
			// (Its row found once the page has settled: the sidebar is drawn again as the workspace comes.)
			await partyRow(page, "Bo Builder", "bo")
			assert.equal(await page.eval(`document.querySelector('[data-e2e="bo"]').classList.contains("unread")`), false, "Bo's conversation unread after a reload")
		} catch (e) {
			// (Bo's page too, to see what Bo saw.)
			await keepPicture(bo, "e2e-failure-bo.png")
			throw e
		}
	})

	// A call in the direct conversation: Ada calls Bo (one button: a call, never a "video call") and turns her camera on;
	// his page rings, and on its card he chooses his camera on and his microphone off before answering; each page
	// receives the other's sound and picture (straight between the pages, the server carrying only what they say to
	// find each other), Ada sees Bo's microphone off; Bo turns the call's sound off and on; Bo turns his camera off and
	// Ada sees it; Ada hangs up, and the call ends on both pages.
	await test(page, "a call: rung, answered, heard and seen both ways, hung up", async () => {
		// (The other page's tile: its video, playing its picture; and its sound, playing apart, so that it is heard
		// whether a picture comes or not.)
		const receives = `(() => { const v = document.querySelector(".call-panel .call-tile:nth-child(2) video");
			const s = v && v.srcObject; const a = document.querySelector("#call-sound audio"); const sound = a && a.srcObject;
			return !!s && s.getVideoTracks().length > 0 && v.readyState >= 2 && v.videoWidth > 0
				&& !!sound && sound.getAudioTracks().length > 0 && !a.paused })()`
		try {
			await partyRow(page, "Bo Builder", "bo")
			await page.click('[data-e2e="bo"]')
			await page.until(`!!document.querySelector('[data-e2e="bo"][aria-current="page"]')`, "the conversation with Bo")
			await page.click('.main-head button[aria-label="Call"]')
			await page.until(`!!document.querySelector(".call-panel") && !document.querySelector('[role="menu"]')`, "the call's panel at once, on Ada's page")
			await page.until(`!!document.querySelector('.call-panel button[aria-label="Turn the camera on"]')`, "her camera off at first")
			await page.click('.call-panel button[aria-label="Turn the camera on"]')
			await page.until(`!!document.querySelector('.call-panel button[aria-label="Turn the camera off"]')`, "her camera on")
			await bo.until(`!!document.querySelector(".call-ring")`, "the call ringing, on Bo's page")
			// (On the card: the microphone, the call's sound and the camera, chosen before answering.)
			for (const label of ["Turn the microphone off", "Turn the call's sound off", "Turn the camera on"]) {
				await bo.until(`!!document.querySelector(${JSON.stringify(`.call-ring button[aria-label="${label}"]`)})`, `"${label}" on the ringing card`)
			}
			await bo.click('.call-ring button[aria-label="Turn the camera on"]')
			await bo.until(`!!document.querySelector('.call-ring button[aria-label="Turn the camera off"]')`, "his camera chosen on, on the card")
			await bo.click('.call-ring button[aria-label="Turn the microphone off"]')
			await bo.until(`!!document.querySelector('.call-ring button[aria-label="Turn the microphone on"]')`, "his microphone chosen off, on the card")
			await bo.click('.call-ring button[aria-label="Answer"]')
			await bo.until(`!document.querySelector(".call-ring") && document.querySelectorAll(".call-panel .call-tile").length === 2`, "the call, on Bo's page")
			await bo.until(
				`!!document.querySelector('.call-panel button[aria-label="Turn the microphone on"]') && !!document.querySelector('.call-panel button[aria-label="Turn the camera off"]')`,
				"his choices kept in the call, on Bo's page"
			)
			await page.until(`document.querySelectorAll(".call-panel .call-tile").length === 2`, "Bo in the call, on Ada's page")
			await page.until(`!!document.querySelector(".call-panel .call-tile:nth-child(2) .call-name .icon")`, "Bo's microphone off, on Ada's page")
			// (WebRTC never goes through the loopback alone: in a container with no other network, as an update's test
			// once ran, the pages find no way to each other, and the rest of the call is tried without their sound.)
			if (Object.values(networkInterfaces()).flat().some((i) => !i.internal)) {
				await page.until(receives, "Bo's sound and picture, on Ada's page")
				await bo.until(receives, "Ada's sound and picture, on Bo's page")
			} else {
				console.log("  (no network but the loopback: the call's sound and pictures are not tried)")
			}
			// Bo turns the call's sound off, on his page alone, and on again: Ada's sound, where it comes, is muted and
			// heard again.
			const muted = `document.querySelector("#call-sound audio")?.muted === true`
			assert.equal(await bo.eval(muted), false, "Ada heard on Bo's page")
			const sounding = await bo.eval(`!!document.querySelector("#call-sound audio")`)
			await bo.click(`.call-panel button[aria-label="Turn the call's sound off"]`)
			if (sounding) await bo.until(muted, "Ada's sound off, on Bo's page")
			await bo.click(`.call-panel button[aria-label="Turn the call's sound on"]`)
			await bo.until(`!${muted}`, "Ada's sound on again, on Bo's page")
			// Bo turns his camera off: Ada sees his picture go.
			await bo.click('.call-panel button[aria-label="Turn the camera off"]')
			await page.until(`document.querySelector(".call-panel .call-tile:nth-child(2) video").classList.contains("off")`, "Bo's camera off, on Ada's page")
			// Ada hangs up: the call ends on both pages, and the camera and the microphone are let go.
			await page.click('.call-panel button[aria-label="Hang up"]')
			await page.until(`!document.querySelector(".call-panel")`, "the call gone, on Ada's page")
			await bo.until(`!document.querySelector(".call-panel")`, "the call ended, on Bo's page")
			const gone = await page.eval(`fetch("/api/calls/ice").then((r) => r.status)`)
			assert.equal(gone, 200, "the call's servers are asked for")
		} catch (e) {
			await keepPicture(bo, "e2e-failure-bo.png")
			throw e
		} finally {
			// (Bo's page is Chromium's in every pass, closed as the other pages are: by itself.)
			if (bo) await bo.send("Target.closeTarget", {targetId: bo.target}, undefined).catch(() => {})
		}
		// Back to the channel, for the steps after.
		await page.until(
			`(() => { const e = [...document.querySelectorAll("a, button, [role=button], li")].find((e) => e.textContent.trim() === ${JSON.stringify(channel)});
				if (!e) return null; e.setAttribute("data-e2e", "channel-back"); return true })()`,
			"the channel in the sidebar"
		)
		await page.click('[data-e2e="channel-back"]')
		await page.until(`!!document.querySelector(".pbx-editor") && ${said("Look at this, @bo")}`, "the channel again")
	})

	await test(page, "the record button records a voice message, and stops it", async () => {
		await page.click(".pbx-record")
		await page.until(`!!document.querySelector(".pbx-chip, .pbx-rec:not([hidden])")`, "the recording to start")
		// (Long enough to stay playing while a slower engine clicks into Settings and presses its playing mark.)
		await sleep(3500)
		page.healthy()
		// Its transcript's menu, opened while it records (nothing heard yet), stays open as it stops and is uploaded,
		// and shows its transcript once it is made, without being opened again.
		await page.click(".pbx-rec-chip .pbx-voice-text")
		await page.until(`!!document.querySelector(".pbx-preview .voice-said-text")`, "the recording's transcript menu")
		await page.click(".pbx-rec:not([hidden]), .pbx-record")
		await page.until(`!!document.querySelector(".pbx-editor .pbx-chip")`, "the voice message in the box")
		await page.until(
			`document.querySelector(".pbx-preview:not([hidden]) .voice-said-text")?.textContent === ${JSON.stringify(HEARD)}`,
			"the transcript in the menu left open",
			30_000
		)
		await page.click(".pbx-editor .pbx-chip[data-voice] .pbx-voice-text")
		await page.until(`!document.querySelector(".pbx-preview .voice-said-text")`, "its menu closed")
	})

	await test(page, "the voice message's transcript is corrected in the box, before it is sent", async () => {
		const chip = ".pbx-editor .pbx-chip[data-voice]"
		await page.until(`!!document.querySelector(${JSON.stringify(chip)})`, "the voice message uploaded")
		const id = await page.eval(`document.querySelector(${JSON.stringify(chip)}).dataset.voice`)
		// Its transcript's button shows its menu; once the transcript is made, it says so, and may be typed into.
		const said = ".pbx-preview .voice-said-text[data-editable]"
		await page.click(`${chip} .pbx-voice-text`)
		await page.until(`!!document.querySelector(${JSON.stringify(said)})`, "the transcript made, to correct", 30_000)
		assert.equal(await page.eval(`document.querySelector(".voice-said-text").textContent`), HEARD)
		// Pressed into, its words chosen and typed over in two paragraphs (Shift+Enter starts a new line, as in the box),
		// then Enter: it is kept, and its menu closes.
		await page.click(said)
		await page.until(`document.activeElement === document.querySelector(${JSON.stringify(said)})`, "the transcript focused")
		await page.eval(`(() => { const said = document.querySelector(${JSON.stringify(said)}); const range = document.createRange();
			range.selectNodeContents(said); const selection = getSelection(); selection.removeAllRanges(); selection.addRange(range) })()`)
		const corrected = "Hello from a corrected\ntranscript"
		await page.send("Input.insertText", {text: "Hello from a corrected"})
		await page.key("Enter", "Enter", 13, 8)
		await page.until(`document.activeElement === document.querySelector(${JSON.stringify(said)})`, "a new line, still correcting")
		await page.send("Input.insertText", {text: "transcript"})
		await page.key("Enter", "Enter", 13)
		await page.until(`!document.querySelector(".pbx-preview .voice-said-text")`, "the correction done, its menu closed")
		// (Back in the box: Enter there would send it.)
		await page.until(`!!document.activeElement?.closest?.(".pbx-editor")`, "the box focused again")
		// The server keeps it, and the box shows it.
		await page.until(
			`fetch("/api/attachments/${id}", {headers: {"x-polybius": "1"}}).then((r) => r.json()).then((a) => a.transcript === ${JSON.stringify(corrected)})`,
			"the corrected transcript kept"
		)
		await page.click(`${chip} .pbx-voice-text`)
		await page.until(`document.querySelector(".voice-said-text")?.innerText.trim() === ${JSON.stringify(corrected)}`, "the corrected transcript in its menu")
		await page.click(`${chip} .pbx-voice-text`)
		await page.until(`!document.querySelector(".pbx-preview .voice-said-text")`, "its menu closed")
	})

	await test(page, "the caret stays after the words typed, a voice message following below them", async () => {
		await caretBesideVoice(page, false)
	})

	// Where a word stands in the box (its first character's left edge, or the right edge of its last, with `after`),
	// halfway down its line.
	const at = (word, after = false) => `(() => {
		const walker = document.createTreeWalker(document.querySelector(".pbx-editor"), NodeFilter.SHOW_TEXT)
		for (let node; (node = walker.nextNode()); ) {
			const found = node.data.indexOf(${JSON.stringify(word)})
			if (found < 0) continue
			const range = document.createRange()
			const char = ${after} ? found + ${word.length} - 1 : found
			range.setStart(node, char)
			range.setEnd(node, char + 1)
			const box = range.getBoundingClientRect()
			return {x: ${after} ? box.right - 1 : box.left + 1, y: box.top + box.height / 2}
		}
		return null
	})()`
	// The box's words before its file, and after it (the invisible characters that hold the caret left out).
	const around = `(() => {
		const editor = document.querySelector(".pbx-editor")
		const chip = editor.querySelector(".pbx-chip")
		if (!chip) return null
		const [before, after] = [document.createRange(), document.createRange()]
		before.setStart(editor, 0)
		before.setEndBefore(chip)
		after.setStartAfter(chip)
		after.setEnd(editor, editor.childNodes.length)
		const bare = (range) => range.toString().replace(/[\u200b-\u200d\u2060\ufeff]/g, "").trim()
		return {before: bare(before), after: bare(after)}
	})()`

	await test(page, "a voice message in the box is dragged without playing, and clicked without moving to play", async () => {
		const chip = ".pbx-editor .pbx-chip[data-voice]"
		await page.until(`document.querySelectorAll(${JSON.stringify(chip)}).length === 1`, "the voice message in the box")
		await page.eval(`(() => { const e = document.querySelector(".pbx-editor"); e.focus(); getSelection().collapse(e, 0) })()`)
		await page.send("Input.insertText", {text: "Words first"})
		await page.until(`(() => { const a = ${around}; return a && a.before === "Words first" && a.after === "" })()`, "words before the voice message")
		// Dragged from its bars: moves before the words and does NOT play.
		const start = await page.until(at("Words"), "the words in the box")
		await page.drag(await page.middle(`${chip} [data-part="bars"]`), start)
		await page.until(`(() => { const a = ${around}; return a && a.before === "" && a.after === "Words first" })()`, "voice chip dragged before the words from bars", 5_000)
		await sleep(250)
		assert.equal(await page.eval(`document.querySelector(${JSON.stringify(chip)}).hasAttribute("data-playing")`), false, "dragging voice bars must not play it")
		// Dragged from its play button: moves back after the words and does NOT play.
		const end = await page.until(at("first", true), "the words' end in the box")
		await page.drag(await page.middle(`${chip} [data-part="play"]`), {x: end.x + 2, y: end.y})
		await page.until(`(() => { const a = ${around}; return a && a.before === "Words first" && a.after === "" })()`, "voice chip dragged after the words from play", 5_000)
		await sleep(250)
		assert.equal(await page.eval(`document.querySelector(${JSON.stringify(chip)}).hasAttribute("data-playing")`), false, "dragging voice play button must not play it")
		// Clicked without moving: plays, then pauses.
		await page.click(`${chip} [data-part="play"]`)
		await page.until(`document.querySelector(${JSON.stringify(chip)}).hasAttribute("data-playing")`, "clicking play without moving starts playback")
		await page.click(`${chip} [data-part="play"]`)
		await page.until(`!document.querySelector(${JSON.stringify(chip)}).hasAttribute("data-playing")`, "clicking play again pauses playback")
		// Clear the words so the next step sends the voice message cleanly.
		await page.eval(`(() => {
			const e = document.querySelector(".pbx-editor"), c = document.querySelector(${JSON.stringify(chip)})
			const r = document.createRange(); r.setStart(e, 0); r.setEndBefore(c)
			const s = getSelection(); s.removeAllRanges(); s.addRange(r)
		})()`)
		await page.key("Backspace", "Backspace", 8)
		await page.until(`!${BOX_WORDS}`, "words cleared before sending voice message")
	})

	// (What the conversation shows: outside the message box, and the messages themselves, never a live one (a message
	// still on its way, someone's draft), whose voice message does not play.)
	const shown = (selector) => `[...document.querySelectorAll(${JSON.stringify(selector)})].filter((e) => !e.closest(".pbx, .draft-live"))`

	await test(page, "the voice message is sent, and plays", async () => {
		await page.click(".pbx-editor")
		await page.key("Enter", "Enter", 13)
		await page.until(`${shown(".voice-chip[data-voice]")}.length === 1`, "the voice message in the conversation", 30_000)
		await page.until(`!document.querySelector(".pbx-editor .pbx-chip")`, "the message box emptied")
		await page.eval(`${shown(".voice-chip[data-voice]")}[0].setAttribute("data-e2e", "voice")`)
		await page.click('[data-e2e="voice"] .voice-chip-play')
		await page.until(`!!document.querySelector('[data-e2e="voice"][data-playing]')`, "it to play")
		await page.click('[data-e2e="voice"] .voice-chip-play')
		await page.until(`!document.querySelector('[data-e2e="voice"][data-playing]')`, "it to pause")
		// While it plays, the channel's entry in the sidebar shows a playing mark beside its name, after its picture, which
		// nothing covers: what stands at the picture's middle is the picture itself, wholly opaque.
		const mark = `[...document.querySelectorAll(".side-row .play-mark.on")].find((m) => m.getClientRects().length > 0)`
		const playing = `!!document.querySelector('[data-e2e="voice"][data-playing]')`
		const play = async () => {
			await page.click('[data-e2e="voice"] .voice-chip-play')
			await page.until(`${playing} && !!${mark}`, "the playing mark beside the channel's name")
		}
		await play()
		assert.ok(await page.eval(`!!${mark}.querySelector(".rec-bars") && [...document.querySelectorAll(".play-mark > .rec-bars")].every((b) => b.parentElement.matches(".on"))`), "only a playing mark draws its bars")
		assert.ok(
			await page.eval(`document.querySelectorAll(".play-mark.on").length === 1 && ${mark}.closest("[data-reorder-id]")?.dataset.reorderId === ${JSON.stringify(String(channelId))}`),
			"one playing mark, in the entry of the channel the message plays from"
		)
		assert.ok(
			await page.eval(`(() => { const m = ${mark}, row = m.closest(".side-row"), face = row.querySelector(".ring-frame")
				if (!face || !(m.compareDocumentPosition(face) & Node.DOCUMENT_POSITION_PRECEDING)) return false
				const r = face.getBoundingClientRect(), at = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2)
				if (!at || !face.contains(at)) return false
				for (let e = at; e && e !== row; e = e.parentElement) if (getComputedStyle(e).opacity !== "1") return false
				return true })()`),
			"the mark stands after the picture, which nothing covers"
		)
		// The keyboard's way: the unseen button before the entry, focused, Enter stops it; the conversation stays. (Focused
		// as the keyboard reaches it, its focus showing: a button focused otherwise lets Enter send the message box's
		// words, and Gecko shows the focus of a button focused by a script only when asked to.)
		await page.eval(`document.querySelector(".voice-stop.on").focus({focusVisible: true})`)
		await page.key("Enter", "Enter", 13)
		await page.until(`!${playing} && !${mark}`, "the voice message stopped from the keyboard")
		assert.ok(await page.eval(`!!document.activeElement?.matches(".side-row")`), "the focus kept on the entry, as the stop goes")
		// (A hidden mark holds nothing, every entry having one: its bars and its square go once it has faded out.)
		await page.until(`[...document.querySelectorAll(".play-mark:not(.on)")].every((m) => !m.children.length)`, "the hidden marks empty once faded")
		assert.ok(await page.eval(`!!document.querySelector('[data-e2e="voice"]')?.getClientRects().length`), "Enter on the stop changed the conversation")
		// A press on the mark, from another view than the conversation (the settings): it stops the message, and opens
		// nothing (the conversation stays away). (Back to its start first: the plays above kept its place, so a slower
		// engine could let a short message finish while the mark is being clicked.)
		await page.eval(`document.querySelector('[data-e2e="voice"] [data-part="bars"]').focus()`)
		await page.key("Home", "Home", 36)
		await page.until(`document.querySelector('[data-e2e="voice"] [data-part="bars"]')?.getAttribute("aria-valuenow") === "0"`, "the voice message back at its start")
		await play()
		const own = ".side-foot .settings-button"
		const inSettings = `document.querySelector(${JSON.stringify(own)})?.getAttribute("aria-pressed") === "true"`
		await page.click(own)
		await page.until(inSettings, "the settings")
		assert.ok(await page.eval(`${playing} && !!${mark}`), "the voice message ended before its mark was pressed: it is too short for this step")
		await page.eval(`${mark}.setAttribute("data-e2e", "play-mark")`)
		await page.click('[data-e2e="play-mark"]')
		await page.until(`!${playing} && !${mark}`, "the voice message stopped from its mark")
		await sleep(300)
		assert.ok(await page.eval(inSettings), "the press on the mark opened the conversation")
		await page.click(own)
		await page.until(`!(${inSettings}) && !!document.querySelector('[data-e2e="voice"]')?.getClientRects().length`, "the conversation again")
		// (The pointer away from one's own pill, over a word of the sidebar that shows nothing under it: left there, the
		// pill and its gear stay lit by it, which the steps after measure.)
		await page.hover(".side-heading .section-label")
	})

	// (Its words hold an apostrophe, quotes and a non-breaking space, which the browser gives back otherwise than they
	// were written: the window once took that for a change and redrew itself forever, the page frozen.)
	await test(page, "an open voice transcript window stays open and updates in place when final timestamps arrive", async () => {
		await page.click('[data-e2e="voice"] [data-part="text"]')
		await page.until(`(() => { const p = document.querySelector(".file-preview"); return p && !p.hidden && !!p.querySelector(".voice-said-text") })()`, "the voice transcript window open")
		// Simulate live transcript updating to final timestamped transcript AND chip DOM replacement (as Sycamore redraws on arrival).
		await page.eval(`(() => {
			const chip = document.querySelector('[data-e2e="voice"]')
			const clone = chip.cloneNode(true)
			clone.setAttribute("data-transcript", "[0:00–0:04] Final timestamped line one, it's \\"said\\"\\u00a0!\\n[0:04–0:08] Final timestamped line two.")
			chip.replaceWith(clone)
			const scroller = clone.closest(".messages")
			if (scroller) scroller.dispatchEvent(new Event("scroll"))
		})()`)
		await page.until(
			`(() => {
				const p = document.querySelector(".file-preview")
				if (!p || p.hidden) return false
				const text = p.querySelector(".voice-said-text")?.textContent || ""
				return text.includes("Final timestamped line one, it's \\"said\\"\\u00a0!") && p.querySelectorAll(".voice-said-time").length === 2
			})()`,
			"the transcript updated in place with final timestamps without closing"
		)
		// Once drawn, the window holds still: nothing redraws it while its transcript stays the same, though the page
		// around it changes and the conversation scrolls (each of which has it look again).
		const redraws = await page.eval(`new Promise((done) => {
			let count = 0
			const watch = new MutationObserver((records) => { count += records.length })
			watch.observe(document.querySelector(".file-preview"), {childList: true, subtree: true, characterData: true})
			const aside = document.body.appendChild(document.createElement("div"))
			aside.remove()
			document.querySelector('[data-e2e="voice"]')?.closest(".messages")?.dispatchEvent(new Event("scroll"))
			setTimeout(() => { watch.disconnect(); done(count) }, 500)
		})`)
		assert.equal(redraws, 0, "the open transcript window redraws itself while nothing changes")
		await page.key("Escape", "Escape", 27)
		await page.until(`document.querySelector(".file-preview")?.hidden !== false`, "Escape closes the transcript window")
	})

	// A pane's bar blurs only while content passes under it (blur.js, `restOver`): at rest, its tint alone, and its
	// blur back as soon as the list scrolls under it. (The sidebar's list made long by room at its foot: its rows then
	// pass under the header, never over the foot.)
	await test(page, "a pane's bar blurs only while content passes under it", async () => {
		const nav = `document.querySelector(".sidebar-pane nav.under-bars")`
		const bar = (which) => `document.querySelector(".sidebar-pane .pane-blur.${which}")`
		await page.until(`${nav}?.scrollTop === 0 && ${bar("upper")}?.hasAttribute("data-resting")`, "the sidebar's header at rest over the list's top")
		await blursFollowTheMethod(page, ".sidebar-pane")
		await page.eval(`(${nav}.style.paddingBottom = "3000px", ${nav}.scrollTop = 40, true)`)
		await page.until(`!${bar("upper")}.hasAttribute("data-resting") && ${bar("lower")}.hasAttribute("data-resting")`, "the header's blur back as the rows pass under it, the foot still at rest")
		await blursFollowTheMethod(page, ".sidebar-pane")
		await page.eval(`(${nav}.scrollTop = 0, ${nav}.style.paddingBottom = "", true)`)
		await page.until(`${bar("upper")}.hasAttribute("data-resting")`, "the header at rest again at the list's top")
		await blursFollowTheMethod(page, ".sidebar-pane")
	})

	// (The transcript menu's header lost its blur, and the Files pane's tools stood over a tint alone,
	// unseen by any test.)
	// (Later: no gradient inside the transcript menu; its header is a pill of glass, the menu's whole
	// width, its length on the right.)
	await test(page, "every blur gradient follows one method, and every see-through thing is one glass: the conversation's, and a voice message's transcript menu", async () => {
		await page.until(`document.querySelectorAll(".menu-blur.fog-field").length >= 2`, "the conversation's blurs set up")
		await blursFollowTheMethod(page)
		await glassIsOneMaterial(page)
		const shared = await page.eval(`(() => {
			const probe = document.createElement("div")
			probe.style.cssText = "position:fixed;left:-99px;top:0;height:var(--blur-distance)"
			document.body.append(probe)
			const distance = probe.getBoundingClientRect().height
			probe.remove()
			const selectors = [
				".main-area > .stage-blur.upper",
				".main-area > .stage-blur.lower",
				".sidebar-pane .pane-blur.upper",
				".sidebar-pane .pane-blur.lower",
			]
			const ramps = selectors.map((s) => {
				const el = document.querySelector(s)
				return el ? parseFloat(getComputedStyle(el).getPropertyValue("--blur-ramp")) : null
			})
			return {distance, ramps}
		})()`)
		assert.ok(shared.distance >= 64, `expected shared --blur-distance >= 64px, got ${shared.distance}`)
		assert.ok(
			shared.ramps.every((r) => r !== null && Math.abs(r - shared.distance) <= 0.5),
			`expected stage & sidebar upper/lower blurs to share --blur-distance (${shared.distance}px), got ${JSON.stringify(shared.ramps)}`
		)
		await page.click('[data-e2e="voice"] .voice-chip-text')
		await page.until(`!!document.querySelector(".file-preview:not([hidden]) .voice-said-head")`, "the transcript menu")
		await page.still(".file-preview:not([hidden]) .voice-said")
		const pill = await page.eval(`(() => {
			const head = document.querySelector(".file-preview:not([hidden]) .voice-said-head")
			const box = head.closest(".voice-said").getBoundingClientRect(), at = head.getBoundingClientRect()
			const length = head.querySelector(".voice-said-length").getBoundingClientRect()
			const style = getComputedStyle(head)
			return { blur: (style.backdropFilter || style.webkitBackdropFilter || "").includes("blur"), fields: head.closest(".voice-said").querySelectorAll("[data-blur]").length,
				wide: at.width / box.width, right: at.right - length.right }
		})()`)
		assert.ok(pill.blur, "the transcript's header blurs what passes under it")
		assert.equal(pill.fields, 0, "no blur gradient inside the transcript menu")
		assert.ok(pill.wide > 0.85, `the header pill spans the menu (${pill.wide})`)
		assert.ok(pill.right < 24, `the length sits at the pill's right end (${pill.right} px from it)`)
		await blursFollowTheMethod(page, ".file-preview:not([hidden])")
		await glassIsOneMaterial(page, ".file-preview:not([hidden])")
		await page.click('[data-e2e="voice"] .voice-chip-text')
		await page.until(`!document.querySelector(".file-preview:not([hidden]) .voice-said")`, "the transcript menu closed")
	})

	// The microphone the page opens next, kept as `window.e2eMicrophone`, to take it back as a device would. (On the
	// prototype: WebKit may let the page's MediaDevices object go and make another, losing what was set on it.)
	const tapMicrophone = `(() => {
		const devices = MediaDevices.prototype
		if (devices.e2eOpen) return
		devices.e2eOpen = devices.getUserMedia
		devices.getUserMedia = async function (asked) { return (window.e2eMicrophone = await devices.e2eOpen.call(this, asked)) }
	})()`

	// (A phone can take the microphone back in the middle of a recording: what was recorded went out by itself, and its
	// pill stood frozen in the box for a few seconds.)
	await test(page, "a recording the device cuts off stays in the box, unsent", async () => {
		await page.eval(tapMicrophone)
		await page.click(".pbx-record")
		await page.until(`!!window.e2eMicrophone && !!document.querySelector(".pbx-rec-chip, .pbx-rec:not([hidden])")`, "the recording to start")
		await sleep(1500)
		await page.eval(`window.e2eMicrophone.getTracks().forEach((track) => track.stop())`)
		await page.until(`!!document.querySelector(".pbx-editor .pbx-chip[data-voice]")`, "what it recorded in the box", 30_000)
		await page.until(`document.querySelector(".toast")?.textContent.includes("interrupted")`, "the person told")
		await sleep(1000)
		assert.equal(await page.eval(`${shown(".voice-chip[data-voice]")}.length`), 1, "nothing was sent by itself")
		assert.equal(await page.eval(`!!document.querySelector("[data-sending]")`), false, "nothing on its way by itself")
		page.healthy()
		// (The notice stands over the box: closed, for what comes next.)
		await page.click(".toast-close")
		await page.until(`!document.querySelector(".toast")`, "the notice closed")
		await page.click(".pbx-editor")
		await page.key("Enter", "Enter", 13)
		await page.until(`${shown(".voice-chip[data-voice]")}.length === 2`, "it sent when asked", 30_000)
		await page.until(`!document.querySelector(".pbx-editor .pbx-chip")`, "the message box emptied")
	})

	// (A browser with no recorder of its own but WebCodecs, as WebKit on Linux: record.js stands in, recording Ogg
	// Opus. Chromium and Gecko are made to lack theirs for it, from the page's start, so every engine with WebCodecs
	// runs it; WebKit has none anyway.)
	await test(page, "a voice message records in Ogg Opus where the browser has no recorder of its own", async () => {
		const ours = `typeof MediaRecorder === "function" && !/\\[native code\\]/.test(String(MediaRecorder))`
		const fallback = `typeof AudioEncoder === "function" && typeof AudioData === "function"`
		if (!(await page.eval(fallback))) throw new Unsupported("no WebCodecs audio encoder")
		// (Gecko headless, here, has no sound out: its audio context never runs, so nothing could be taken.)
		const runs = await page.eval(`(async () => { const c = new AudioContext(); await Promise.race([c.resume(), new Promise((d) => setTimeout(d, 1000))]);
			const state = c.state; await c.close(); return state === "running" })()`)
		if (!runs) throw new Unsupported("Web Audio does not run in this browser here")
		// (Chromium runs a script on each new page only with its Page domain on.)
		await page.send("Page.enable")
		await page.send("Page.addScriptToEvaluateOnNewDocument", {source: `if (sessionStorage.getItem("e2e-no-recorder")) delete window.MediaRecorder`})
		await page.eval(`sessionStorage.setItem("e2e-no-recorder", "1")`)
		// (The voice message recorded and sent, to play.)
		let id = null
		// (A reload is waited for until the page is a new one: Chromium's answers as soon as it starts.)
		const reload = async () => {
			await page.eval(`window.e2eOld = true`)
			await page.send("Page.reload")
			await page.until(`!window.e2eOld && !!document.querySelector(".pbx-editor")`, "the page again", 30_000)
		}
		try {
			await reload()
			assert.equal(await page.eval(ours), true, "record.js stands in as MediaRecorder")
			assert.equal(await page.eval(`MediaRecorder.isTypeSupported("audio/ogg; codecs=opus")`), true)
			const chip = ".pbx-editor .pbx-chip[data-voice]"
			const sent = (voice) => shown(`.voice-chip[data-voice="${voice}"]`)
			// The device taking the microphone back: what was recorded stays in the box, as with the browser's own.
			await page.eval(tapMicrophone)
			await page.click(".pbx-record")
			await page.until(`!!window.e2eMicrophone && !!document.querySelector(".pbx-rec-chip, .pbx-rec:not([hidden])")`, "the recording to start")
			await sleep(1500)
			await page.eval(`window.e2eMicrophone.getTracks().forEach((track) => track.stop())`)
			await page.until(`!!document.querySelector(${JSON.stringify(chip)})`, "what it recorded in the box", 30_000)
			await page.until(`document.querySelector(".toast")?.textContent.includes("interrupted")`, "the person told")
			const cut = await page.eval(`document.querySelector(${JSON.stringify(chip)}).dataset.voice`)
			const cutKept = await page.eval(`fetch("/api/attachments/${cut}", {headers: {"x-polybius": "1"}}).then((r) => r.json())`)
			assert.equal(cutKept.name, "voice.ogg", "what was cut off is an Ogg file too")
			await page.click(".toast-close")
			await page.until(`!document.querySelector(".toast")`, "the notice closed")
			await page.click(".pbx-editor")
			await page.key("Enter", "Enter", 13)
			await page.until(`${sent(cut)}.length === 1`, "it sent when asked", 30_000)
			await page.until(`!document.querySelector(".pbx-editor .pbx-chip")`, "the message box emptied")
			// Failing once it has started (its encoder, say), it says why, never that the recording was interrupted; what
			// it recorded stays in the box.
			await page.eval(`(() => { const start = MediaRecorder.prototype.start
				MediaRecorder.prototype.start = function (...given) { window.e2eRecorder = this; return start.apply(this, given) } })()`)
			await page.click(".pbx-record")
			await page.until(`!!window.e2eRecorder && !!document.querySelector(".pbx-rec-chip, .pbx-rec:not([hidden])")`, "the recording to start")
			await sleep(1500)
			await page.eval(`window.e2eRecorder.fail(new DOMException("The encoder failed", "EncodingError"))`)
			await page.until(`document.querySelector(".toast")?.textContent.includes("cannot record sound here")`, "the person told why")
			assert.ok(!(await page.eval(`document.querySelector(".toast").textContent.includes("interrupted")`)), "not said as interrupted")
			await page.until(`!!document.querySelector(${JSON.stringify(chip)})`, "what it recorded in the box", 30_000)
			const failed = await page.eval(`document.querySelector(${JSON.stringify(chip)}).dataset.voice`)
			await page.click(".toast-close")
			await page.until(`!document.querySelector(".toast")`, "the notice closed")
			await page.click(".pbx-editor")
			await page.key("Enter", "Enter", 13)
			await page.until(`${sent(failed)}.length === 1`, "it sent when asked", 30_000)
			await page.until(`!document.querySelector(".pbx-editor .pbx-chip")`, "the message box emptied")
			// Recorded, stopped: the voice message in the box is an Ogg file, which the server reads (its length, measured
			// from its sound, even where the browser says another) and transcribes.
			await page.click(".pbx-record")
			await page.until(`!!document.querySelector(".pbx-chip, .pbx-rec:not([hidden])")`, "the recording to start")
			await sleep(2500)
			await page.click(".pbx-rec:not([hidden]), .pbx-record")
			await page.until(`!!document.querySelector(${JSON.stringify(chip)})`, "the voice message in the box", 30_000)
			id = await page.eval(`document.querySelector(${JSON.stringify(chip)}).dataset.voice`)
			const kept = await page.eval(`fetch("/api/attachments/${id}", {headers: {"x-polybius": "1"}}).then((r) => r.json())`)
			assert.equal(kept.name, "voice.ogg")
			assert.match(kept.mime, /^audio\/ogg/)
			const measured = await page.eval(`(async () => {
				const file = await fetch("/api/files/${id}", {headers: {"x-polybius": "1"}}).then((r) => r.arrayBuffer())
				const head = String.fromCharCode(...new Uint8Array(file, 0, 4))
				const again = await fetch("/api/uploads?name=again.ogg&kind=voice&duration_ms=60000", {method: "POST", body: file,
					headers: {"content-type": "audio/ogg", "x-polybius": "1"}}).then((r) => r.json())
				return {head, ms: again.duration_ms}
			})()`)
			assert.equal(measured.head, "OggS", "the file is Ogg")
			assert.ok(measured.ms > 1000 && measured.ms < 4000, `its length measured from its sound (${measured.ms} ms)`)
			await page.click(".pbx-editor")
			await page.key("Enter", "Enter", 13)
			await page.until(`${sent(id)}.length === 1`, "the voice message in the conversation", 30_000)
			await page.until(`!document.querySelector(".pbx-editor .pbx-chip")`, "the message box emptied")
			await page.until(
				`fetch("/api/attachments/${id}", {headers: {"x-polybius": "1"}}).then((r) => r.json()).then((a) => a.transcript === ${JSON.stringify(HEARD)})`,
				"its transcript",
				30_000
			)
			// It plays, and the page is loaded again while it does: the place it had reached is kept all the same (sent
			// as the page hides and goes, in requests that outlive it; one cut off is no error of the app's).
			await page.eval(`${sent(id)}[0].setAttribute("data-e2e", "ogg")`)
			// (The press's events, as the page saw them, before anything else and after everything else: said with a
			// failure, they tell a press lost from one the app did not act on.)
			await page.eval(`(() => {
				window.e2ePress = []
				const note = (phase) => (e) => window.e2ePress.push([phase, e.type, e.target?.className || e.target?.tagName, e.defaultPrevented ? "prevented" : ""].filter(Boolean).join(" "))
				for (const type of ["pointerdown", "pointerup", "click"]) {
					document.addEventListener(type, note("in"), true)
					document.addEventListener(type, note("out"))
				}
			})()`)
			await page.click('[data-e2e="ogg"] .voice-chip-play')
			await page.until(`!!document.querySelector('[data-e2e="ogg"][data-playing]')`, "it to play").catch(async (error) => {
				// (What the engine makes of the file, said with the failure: what to fix is then known.)
				// (Raced against a timer, as every look is: a stuck page still fails with the wait's own words.)
				const quiet = new Promise((done) => setTimeout(() => done("no answer from the page"), 10_000).unref())
				const seen = await Promise.race([quiet, page.eval(`(async () => {
					const seen = {chip: !!document.querySelector('[data-e2e="ogg"]'), element: document.createElement("audio").canPlayType("audio/ogg; codecs=opus")}
					// (What the press landed on, and what the app's player holds and hears.)
					const play = document.querySelector('[data-e2e="ogg"] .voice-chip-play')
					if (play) {
						const box = play.getBoundingClientRect()
						const hit = document.elementFromPoint(box.x + box.width / 2, box.y + box.height / 2)
						seen.hit = hit ? (play.contains(hit) ? "the play button" : hit.tagName + "." + String(hit.className)) : "nothing"
					}
					const chip = document.querySelector('[data-e2e="ogg"]')
					if (chip) {
						Object.assign(seen, {from: [chip.dataset.channel ?? "none", chip.dataset.author ?? "none"].join("/"), live: !!chip.closest(".pbx, .draft-live"),
							gliding: !!document.querySelector("[data-gliding]"), press: window.e2ePress})
					}
					const voice = window.polybiusVoice?.create()
					if (voice) {
						seen.player = {src: voice._src.slice(-12), paused: voice._paused, starting: voice._starting, loaded: voice._loaded,
							element: voice._element ? {paused: voice._element.paused, error: voice._element.error?.code ?? null} : null,
							node: !!voice._node, state: voice._node?.context.state ?? null, at: voice.currentTime}
						if (voice._node) {
							const heard = []
							const listen = (event) => heard.push(event.data)
							voice._node.port.addEventListener("message", listen)
							const from = voice._node.context.currentTime
							await new Promise((done) => setTimeout(done, 500))
							voice._node.port.removeEventListener("message", listen)
							Object.assign(seen.player, {advances: voice._node.context.currentTime > from, reports: heard.length, last: heard.at(-1) ?? null})
						}
						// (Pressed again, by the page itself: whether the app acts on a press that surely reaches it.)
						if (play && !voice._src) {
							play.click()
							await new Promise((done) => setTimeout(done, 300))
							seen.again = {src: voice._src.slice(-12), playing: !!chip?.hasAttribute("data-playing")}
						}
					}
					const context = new AudioContext()
					try {
						const bytes = await fetch("/api/files/${id}", {headers: {"x-polybius": "1"}}).then((r) => r.arrayBuffer())
						seen.decoded = (await context.decodeAudioData(bytes)).duration.toFixed(2)
					} catch (problem) {
						seen.decoded = String(problem)
					}
					const from = context.currentTime
					await new Promise((done) => setTimeout(done, 300))
					Object.assign(seen, {context: context.state, advances: context.currentTime > from})
					await context.close()
					return JSON.stringify(seen)
				})()`).catch((problem) => String(problem))])
				throw new Error(`${error.message} (${seen})`)
			})
			await page.until(`parseFloat(document.querySelector('[data-e2e="ogg"]').style.getPropertyValue("--played")) > 0.1`, "it to have played a little")
		} finally {
			// (The browser's own recorder again, for the steps after.)
			await page.eval(`sessionStorage.removeItem("e2e-no-recorder")`)
			await reload()
		}
		const sent = shown(`.voice-chip[data-voice="${id}"]`)
		await page.until(`${sent}.length === 1`, "the voice message, the page loaded again", 30_000)
		const kept = await page.eval(`fetch("/api/channels/${channelId}/voice-positions", {headers: {"x-polybius": "1"}}).then((r) => r.json())`)
		assert.ok(kept.some((p) => String(p.attachment_id) === String(id) && p.position_ms > 0), `its place kept through the reload: ${JSON.stringify(kept)}`)
		// And it plays on.
		await page.eval(`${sent}[0].setAttribute("data-e2e", "ogg")`)
		await page.click('[data-e2e="ogg"] .voice-chip-play')
		await page.until(`!!document.querySelector('[data-e2e="ogg"][data-playing]')`, "it to play")
		await page.click('[data-e2e="ogg"] .voice-chip-play')
		await page.until(`!document.querySelector('[data-e2e="ogg"][data-playing]')`, "it to pause")
	})

	// (On a computer, a voice message started with the record key, from anywhere on the page, is picked in the box
	// while it records and stays picked once it is in: Delete throws it away at once.)
	// The record key (AltGr) tapped once: pressed, then let go.
	const tap = async () => {
		await page.send("Input.dispatchKeyEvent", {type: "rawKeyDown", key: "AltGraph", code: "AltRight", windowsVirtualKeyCode: 18})
		await sleep(40)
		await page.send("Input.dispatchKeyEvent", {type: "keyUp", key: "AltGraph", code: "AltRight", windowsVirtualKeyCode: 18})
	}
	await test(page, "the record key records a voice message, picked from start to end", async () => {
		// (The focus elsewhere: on the conversation.)
		await page.eval(`document.activeElement?.blur()`)
		await tap()
		await sleep(120)
		await tap()
		await page.until(`!!document.querySelector(".pbx-editor .pbx-rec-chip[data-sel]")`, "the recording picked as it starts")
		await page.until(`document.activeElement === document.querySelector(".pbx-editor")`, "the box focused")
		await sleep(1500)
		await tap()
		await page.until(`!!document.querySelector(".pbx-editor .pbx-chip[data-voice][data-sel]")`, "the voice message in, still picked", 30_000)
		// A key pressed while it is picked types after it, never over it; so does what a phone's own keyboard types.
		await typedBesidePicked(page, "key", true)
		await typedBesidePicked(page, "typed")
		// Delete, while it is picked, throws it away at once.
		await page.click(`.pbx-editor .pbx-chip[data-voice] [data-part="play"]`)
		await page.until(`!!document.querySelector(".pbx-editor .pbx-chip[data-voice][data-sel]")`, "the voice message picked again")
		await page.key("Backspace", "Backspace", 8)
		await page.until(`!document.querySelector(".pbx-editor .pbx-chip")`, "the voice message thrown away")
		await page.key("Backspace", "Backspace", 8)
		await page.until(`document.querySelector(".pbx-editor").textContent.trim() === ""`, "the box emptied")
	})


	// (What the person wrote comes back as they write it again, as pills above the box: how the word under way ends, then
	// the next word, followed as typed, taken with Tab or a click, a comma taking a taken word's space; none once
	// they turn them off in their settings, and back once on again.)
	await test(page, "suggested words show as pills above the box, followed as typed and taken", async () => {
		for (let i = 0; i < 2; i++) await api(page, "POST", `/api/channels/${channelId}/messages`, {body: "Shall we meet at noon tomorrow?", thread_root: null})
		const row = `document.querySelector(".composer-zone .pbx-suggest:not([hidden])")`
		const likeliest = `${row}?.querySelector(".pbx-suggest-pill[data-likeliest]")?.textContent`
		const editor = `document.querySelector(".pbx-editor")`
		const text = `${editor}.textContent.replace(/\\u00a0/g, " ")`
		const empty = async () => {
			// (All of it chosen, then erased, as a person would; a few times, should a key not take it all.)
			for (let i = 0; i < 5 && (await page.eval(`${editor}.textContent.length`)) > 0; i++) {
				await page.eval(`(() => { const range = document.createRange(); range.selectNodeContents(${editor}); getSelection().removeAllRanges(); getSelection().addRange(range) })()`)
				await page.key("Backspace", "Backspace", 8)
			}
			await page.until(`${editor}.textContent === ""`, "the box emptied")
		}
		// Turns them on or off with the switch in one's settings, and comes back to the conversation.
		const switchTo = async (on) => {
			// (One's own settings, the gear of one's pill: the workspace's pill has a gear too.)
			await mark("button", "Settings", "settings")
			await page.click('[data-e2e="settings"]')
			await page.until(heading("Settings"), "the settings")
			await mark(".settings-page [role=switch]", "Suggestions", "suggestions")
			if ((await page.eval(`document.querySelector('[data-e2e="suggestions"]').getAttribute("aria-checked")`)) !== String(on)) {
				await page.click('[data-e2e="suggestions"]')
			}
			await page.until(`document.querySelector('[data-e2e="suggestions"]')?.getAttribute("aria-checked") === "${on}"`, `the switch ${on ? "on" : "off"}`)
			await page.click(".settings-page header button")
			await page.until(`!!${editor} && !${editor}.closest(".view-layer.away, [inert]") && !document.querySelector(".settings-page")?.closest(".view-layer:not(.away)")`, "the conversation again")
		}
		// (The box may still hold the space a voice message left: the words follow it, and are typed after it.)
		await page.click(".pbx-editor")
		await page.key("End", "End", 35)
		// Holding no words — empty or only spaces — focused, it asks for none and shows none, past the pause.
		const suggestAsked = `performance.getEntriesByType("resource").filter((e) => e.name.includes("/suggest")).length`
		const askedBefore = await page.eval(suggestAsked)
		await sleep(900)
		assert.equal(await page.eval(suggestAsked), askedBefore, "suggested words asked for an empty box")
		assert.ok(await page.eval(`!${row}`), "suggested words shown in an empty box")
		await page.send("Input.insertText", {text: "   "})
		await sleep(600)
		assert.equal(await page.eval(suggestAsked), askedBefore, "suggested words asked for spaces-only box")
		assert.ok(await page.eval(`!${row}`), "suggested words shown for spaces-only box")
		await empty()
		// Pasting an image file inserts it directly at the caret inside the message box (like the + attach button).
		await page.click(".pbx-editor")
		await page.send("Input.insertText", {text: "before after"})
		await page.eval(`(() => {
			const ed = ${editor}
			const text = ed.firstChild
			const r = document.createRange()
			r.setStart(text, 7)
			r.setEnd(text, 7)
			getSelection().removeAllRanges()
			getSelection().addRange(r)
			const png = new Uint8Array([137,80,78,71,13,10,26,10,0,0,0,13,73,72,68,82,0,0,0,1,0,0,0,1,8,2,0,0,0,144,119,83,222,0,0,0,12,73,68,65,84,8,215,99,248,207,192,0,0,3,1,1,0,24,221,141,176,0,0,0,0,73,69,78,68,174,66,96,130])
			const dt = new DataTransfer()
			dt.items.add(new File([png], "pasted.png", {type: "image/png"}))
			let ev = typeof ClipboardEvent === "function" ? new ClipboardEvent("paste", {clipboardData: dt, bubbles: true, cancelable: true}) : null
			if (!ev || !ev.clipboardData || (!ev.clipboardData.files?.length && !ev.clipboardData.items?.length)) {
				ev = new Event("paste", {bubbles: true, cancelable: true})
				Object.defineProperty(ev, "clipboardData", {value: dt})
			}
			ed.dispatchEvent(ev)
		})()`)
		await page.until(`!!${editor}.querySelector(".pbx-chip")`, "pasted image chip appeared in the message box")
		const pastedOrder = await page.eval(`(() => {
			const ed = ${editor}
			const chip = ed.querySelector(".pbx-chip")
			const before = document.createRange()
			before.selectNodeContents(ed)
			before.setEndBefore(chip)
			const after = document.createRange()
			after.selectNodeContents(ed)
			after.setStartAfter(chip)
			return {before: before.toString().replace(/\\u200b/g, ""), after: after.toString().replace(/\\u200b/g, "")}
		})()`)
		assert.deepEqual(pastedOrder, {before: "before ", after: "after"}, "pasted image landed right at the caret")
		await empty()
		await page.click(".pbx-editor")
		await page.send("Input.insertText", {text: "Shall we me"})
		await page.until(`${likeliest} === "meet"`, "the word under way, finished, as the likeliest pill")
		// Above the box, outside its text (the text never laid out again for them), once they have come in; the one glass.
		await page.until(`${row}.getAnimations({subtree: true}).every((a) => a.playState === "finished")`, "the pills come in")
		await glassIsOneMaterial(page, ".composer-zone .pbx-suggest")
		const placed = await page.eval(`(() => {
			const pills = ${row}.getBoundingClientRect()
			const box = ${row}.closest(".pbx").getBoundingClientRect()
			return {above: pills.bottom <= box.top + 1, apart: !${row}.closest(".pbx-layer")}
		})()`)
		assert.deepEqual(placed, {above: true, apart: true}, "the pills' place")
		await page.key("Tab", "Tab", 9)
		await page.until(`${text} === "Shall we meet "`, "the word taken, a space after it")
		await page.until(`${likeliest} === "at"`, "the next word")
		await page.send("Input.insertText", {text: "a"})
		await page.until(`${likeliest} === "at" && ${row}.querySelectorAll(".pbx-suggest-pill").length === 1`, "the words that still fit, as typed")
		await page.eval(`${row}.querySelector(".pbx-suggest-pill[data-likeliest]").setAttribute("data-e2e", "pill")`)
		await page.click('[data-e2e="pill"]')
		await page.until(`${text} === "Shall we meet at "`, "the pill's word taken")
		assert.ok(await page.eval(`document.activeElement === ${editor}`), "the box keeps the focus")
		await page.send("Input.insertText", {text: ","})
		await page.until(`${text} === "Shall we meet at, "`, "the comma in the space's place")
		await empty()
		// A long message, the words showing: the box, the composer and the room the page keeps for it are as tall as
		// without them, and the box holds no space under its text that cannot be typed in (the inline word that was
		// once in the box grew it past its own limit, leaving a band of nothing under the last line). Over several
		// lines, then long enough for the box to scroll.
		const sizes = `(() => {
			const editor = ${editor}
			const range = document.createRange()
			range.selectNodeContents(editor)
			const lines = [...range.getClientRects()].filter((r) => r.height > 0)
			const top = editor.getBoundingClientRect().top
			const below = editor.scrollHeight - (Math.max(...lines.map((r) => r.bottom)) - top + editor.scrollTop) - parseFloat(getComputedStyle(editor).paddingBottom)
			return {
				box: Math.round(editor.closest(".pbx").getBoundingClientRect().height),
				composer: editor.closest(".composer-zone").offsetHeight,
				kept: getComputedStyle(editor.closest(".main-area")).getPropertyValue("--composer-height").trim(),
				text: editor.scrollHeight,
				lines: Math.round(editor.scrollHeight / parseFloat(getComputedStyle(editor).lineHeight)),
				scrolls: editor.closest(".pbx").hasAttribute("data-overflows"),
				emptyBelow: below > parseFloat(getComputedStyle(editor).lineHeight) / 2,
			}
		})()`
		for (const scrolling of [false, true]) {
			const sentence = "So many words written one after another that the box holds several lines of them. "
			for (let i = 0; i < 30; i++) {
				const now = await page.eval(sizes)
				if (scrolling ? now.scrolls : now.lines >= 3) break
				await page.send("Input.insertText", {text: sentence})
			}
			await page.send("Input.insertText", {text: "Shall we me"})
			await page.until(`${likeliest} === "meet"`, "the words after a long message")
			await page.until(`${row}.getAnimations({subtree: true}).every((a) => a.playState === "finished")`, "the pills come in")
			const shown = await page.eval(sizes)
			assert.ok(scrolling ? shown.scrolls : shown.lines >= 3 && !shown.scrolls, `the box not ${scrolling ? "scrolling" : "over several lines"} (${JSON.stringify(shown)})`)
			await page.key("Escape", "Escape", 27)
			await page.until(`!document.querySelector(".composer-zone .pbx-suggest:not([hidden])")`, "the words put away")
			const without = await page.eval(sizes)
			assert.deepEqual(shown, without, `the box ${scrolling ? "scrolling" : "over several lines"}, with the words and without them`)
			assert.equal(shown.emptyBelow, false, "space under the text that cannot be typed in")
			await empty()
		}
		// Turned off in the settings: no words show, and none are asked of the server.
		await switchTo(false)
		try {
			await page.eval(`performance.clearResourceTimings()`)
			await page.click(".pbx-editor")
			await page.send("Input.insertText", {text: "Shall we me"})
			const typed = await page.eval(`performance.now()`)
			const asked = `performance.getEntriesByType("resource").filter((e) => e.name.includes("/suggest")).length`
			// (The box asks once typing pauses: with twice that pause gone by, it would have.)
			await page.until(`${asked} > 0 || !!${row} || performance.now() - ${typed} > 1000`, "the box's pause gone by")
			assert.equal(await page.eval(asked), 0, "a suggestion asked of the server once off")
			assert.ok(await page.eval(`!${row}`), "a suggestion shown once off")
			await empty()
		} finally {
			// On again: the words come back.
			await switchTo(true)
		}
		await page.click(".pbx-editor")
		await page.send("Input.insertText", {text: "Shall we me"})
		await page.until(`${likeliest} === "meet"`, "the words back once on again")
		await empty()
	})

	await test(page, "a picture is attached, and sent with words", async () => {
		const {root} = await page.send("DOM.getDocument", {depth: 0})
		const {nodeId} = await page.send("DOM.querySelector", {nodeId: root.nodeId, selector: 'input[type="file"][multiple]'})
		assert.ok(nodeId, "the file picker is there")
		await page.send("DOM.setFileInputFiles", {nodeId, files: [picture]})
		await page.until(`!!document.querySelector(".pbx-editor .pbx-chip")`, "the picture in the box")
		await page.click(".pbx-editor")
		await page.send("Input.insertText", {text: "A picture"})
		// (Here, once it is uploaded; sent before that, the next step.)
		await page.until(`(() => { const chip = document.querySelector(".pbx-editor .pbx-chip"); return chip && !chip.hasAttribute("data-pending") })()`, "the upload")
		await page.key("Enter", "Enter", 13)
		await page.until(`${shown(".file-chip[data-image]")}.length === 1`, "the picture in the conversation", 30_000)
	})

	// (It used to be refused, everything left in the box, with "A file is still uploading".)
	await test(page, "a message sent while its file uploads leaves the box at once", async () => {
		const words = "Sent while uploading"
		const inMessage = `[...document.querySelectorAll(".message-body")].some((e) => !e.closest(".pbx, [data-sending]") && e.textContent.includes(${JSON.stringify(words)}))`
		const onItsWay = `[...document.querySelectorAll("[data-sending]")].some((e) => e.textContent.includes(${JSON.stringify(words)}))`
		await page.send("Fetch.enable", {patterns: [{urlPattern: "*/uploads*"}]})
		try {
			const {root} = await page.send("DOM.getDocument", {depth: 0})
			const {nodeId} = await page.send("DOM.querySelector", {nodeId: root.nodeId, selector: 'input[type="file"][multiple]'})
			await page.send("DOM.setFileInputFiles", {nodeId, files: [picture]})
			await page.until(`!!document.querySelector(".pbx-editor .pbx-chip[data-pending]")`, "the picture in the box, uploading")
			await page.click(".pbx-editor")
			await page.send("Input.insertText", {text: words})
			await page.key("Enter", "Enter", 13)
			await page.until(`!document.querySelector(".pbx-editor .pbx-chip") && document.querySelector(".pbx-editor").textContent.replace(/[\\u200b\\ufeff]/g, "").trim() === ""`, "the box to empty")
			await page.until(onItsWay, "the message on its way in the conversation")
			assert.equal(await page.eval(inMessage), false, "it is not sent before its file is in")
			for (let waited = 0; !page.held.length && waited < 50; waited++) await sleep(100)
			assert.ok(page.held.length, "the upload was held back")
			for (const requestId of page.held.splice(0)) await page.send("Fetch.continueRequest", {requestId})
			await page.until(inMessage, "the message, once its file is in", 30_000)
			await page.until(`!document.querySelector("[data-sending]")`, "the message on its way to go")
			await page.until(`${shown(".file-chip[data-image]")}.length === 2`, "its picture in the conversation", 30_000)
		} finally {
			for (const requestId of page.held.splice(0)) await page.send("Fetch.continueRequest", {requestId}).catch(() => {})
			await page.send("Fetch.disable")
		}
	})

	await test(page, "a file is moved in the box with a mouse, then with a finger", async () => {
		await page.click(".pbx-editor")
		await page.send("Input.insertText", {text: "Words first"})
		await page.until(`document.querySelector(".pbx-editor").textContent.includes("Words first")`, "the words in the box")
		const {root} = await page.send("DOM.getDocument", {depth: 0})
		const {nodeId} = await page.send("DOM.querySelector", {nodeId: root.nodeId, selector: 'input[type="file"][multiple]'})
		await page.send("DOM.setFileInputFiles", {nodeId, files: [picture]})
		await page.until(`(() => { const chip = document.querySelector(".pbx-editor .pbx-chip"); return chip && !chip.hasAttribute("data-pending") })()`, "the picture in the box, uploaded")
		assert.deepEqual(await page.eval(around), {before: "Words first", after: ""}, "the picture comes after the words")
		// Pressed with the mouse and dragged before the words.
		const start = await page.until(at("Words"), "the words in the box")
		await page.drag(await page.middle(".pbx-editor .pbx-chip"), start)
		await page.until(`(() => { const a = ${around}; return a && a.before === "" && a.after === "Words first" })()`, "the picture before the words", 5_000)
		// Held with a finger, then moved after them (as on a phone).
		const end = await page.until(at("first", true), "the words in the box")
		await page.touchDrag(await page.middle(".pbx-editor .pbx-chip"), {x: end.x + 2, y: end.y})
		await page.until(`(() => { const a = ${around}; return a && a.before === "Words first" && a.after === "" })()`, "the picture after the words again", 5_000)
		// (Focused, not clicked: a click might land on the picture and open it.)
		await page.eval(`document.querySelector(".pbx-editor").focus()`)
		await page.key("Enter", "Enter", 13)
		await page.until(`${shown(".file-chip[data-image]")}.length === 3`, "the third picture in the conversation", 30_000)
	})

	// The element shown (not in a view kept hidden) whose words are `words` (else whose name is), the first among those
	// `selector` finds, marked `data-e2e="<name>"` to be clicked.
	await test(page, "a note is made, written and kept", async () => {
		await mark("button, [role=tab], [role=radio]", "Repo", "files")
		await page.click('[data-e2e="files"]')
		// (The note's name is asked with the browser's own prompt: answered here. A click while the panes still cross-fade
		// meets the fade's picture of the page, not the button: tried again once if it asked nothing.)
		await page.eval(`window.prompt = () => { window.e2eAsked = true; return "Plan" }`)
		for (let tries = 0; tries < 2; tries++) {
			await page.click('button[aria-label="New note"]')
			if (await page.until("window.e2eAsked", "the note's name to be asked", 2_000).catch(() => false)) break
		}
		await page.until(`[...document.querySelectorAll(".note-body h1")].some((h) => h.textContent.trim() === "Plan")`, "the new note, open")
		await mark("button", "Edit", "edit")
		await page.click('[data-e2e="edit"]')
		await page.until(`!!document.querySelector("textarea.font-mono")`, "the note's text to edit")
		await page.eval(`(() => { const t = document.querySelector("textarea.font-mono"); t.focus(); t.setSelectionRange(t.value.length, t.value.length) })()`)
		await page.send("Input.insertText", {text: "Written in the browser test."})
		await mark("button", "Done", "done")
		await page.click('[data-e2e="done"]')
		await page.until(`[...document.querySelectorAll(".note-body p")].some((p) => p.textContent.includes("Written in the browser test."))`, "the note shown with its words")
		// Kept on the server.
		const kept = await page.until(
			`(async () => { const note = await fetch("/api/channels/${channelId}/note?path=.polybius/Plan.md");
				if (!note.ok) return null;
				const said = await note.json();
				return said.content && said.content.includes("Written in the browser test.") ? said.content : null })()`,
			"the note kept on the server"
		)
		assert.match(kept, /^# Plan/)
		// The files pass under the pane's tools through a blur gradient like every other.
		await blursFollowTheMethod(page)
		await mark("button, [role=tab], [role=radio]", "Chat", "chat")
		await page.click('[data-e2e="chat"]')
		await page.until(`!!document.querySelector(".pbx-editor")`, "the conversation again")
	})

	await test(page, "a canvas is made, and a rectangle drawn on it is kept", async () => {
		await mark("button, [role=tab], [role=radio]", "Repo", "files-again")
		await page.click('[data-e2e="files-again"]')
		await page.eval(`window.prompt = () => { window.e2eAskedCanvas = true; return "Sketch" }`)
		for (let tries = 0; tries < 2; tries++) {
			await page.click('button[aria-label="New canvas"]')
			if (await page.until("window.e2eAskedCanvas", "the canvas's name to be asked", 2_000).catch(() => false)) break
		}
		// (The whiteboard loads the first time one opens.)
		await page.until(`!!document.querySelector(".excalidraw canvas.interactive")`, "the whiteboard", 30_000)
		const board = await page.still(".excalidraw canvas.interactive")
		// The rectangle tool (its key, R), then a rectangle dragged on the board.
		await page.click(".excalidraw canvas.interactive")
		await page.send("Input.dispatchKeyEvent", {type: "keyDown", key: "r", code: "KeyR", windowsVirtualKeyCode: 82, text: "r"})
		await page.send("Input.dispatchKeyEvent", {type: "keyUp", key: "r", code: "KeyR", windowsVirtualKeyCode: 82})
		await page.drag({x: board.x - 80, y: board.y - 60}, {x: board.x + 80, y: board.y + 60})
		await page.until(
			`(async () => { const r = await fetch("/api/channels/${channelId}/note?path=.polybius/Sketch.excalidraw"); if (!r.ok) return false;
				const {content} = await r.json(); try { return JSON.parse(content).elements.some((e) => e.type === "rectangle" && !e.isDeleted) } catch { return false } })()`,
			"the rectangle kept on the server",
			30_000
		)
		await mark("button, [role=tab], [role=radio]", "Chat", "chat-again")
		await page.click('[data-e2e="chat-again"]')
		await page.until(`!!document.querySelector(".pbx-editor")`, "the conversation again")
	})

	// (A document's page used to be written into its miniature's HTML: in a message's paragraph, its title or its
	// paragraphs made the browser close that paragraph and the miniature with it, the page spilling out into the
	// conversation, each time the conversation was shown again.)
	// A channel's tickets: added in its Tickets (stacked last), one moved first by a head, one done; the sidebar's Tickets shows
	// what is left, under the channel's name.
	await test(page, "tickets are added in a channel, ordered, done, and shown in the workspace's Tickets", async () => {
		const stage = ".conversation-stage"
		await mark(`${stage} button, ${stage} [role=tab], ${stage} [role=radio]`, "Tickets", "tickets")
		await page.click('[data-e2e="tickets"]')
		const titles = `[...document.querySelectorAll(".tickets-stage .tickets-list-wrap > .tickets-list .tickets-title-text")].map((t) => t.textContent.trim()).join(" | ")`
		for (const title of ["Write the release notes", "Check the links"]) {
			await page.until(`!!document.querySelector('.tickets-stage input[placeholder="Add a ticket…"]')`, "the box to add a ticket")
			await page.click('.tickets-stage input[placeholder="Add a ticket…"]')
			await page.send("Input.insertText", {text: title})
			await page.key("Enter", "Enter", 13)
			await page.until(`${titles}.includes(${JSON.stringify(title)})`, `the ticket "${title}" in the list`)
		}
		assert.equal(await page.eval(titles), "Write the release notes | Check the links", "the tickets are not stacked in the order given")
		// Ada heads the workspace: she moves the second first.
		await page.eval(`[...document.querySelectorAll(".tickets-stage .tickets-title")].find((b) => b.textContent.includes("Check the links")).setAttribute("data-e2e", "second")`)
		await page.click('[data-e2e="second"]')
		await mark(".tickets-stage .tickets-actions button", "Move first", "first")
		await page.click('[data-e2e="first"]')
		await page.until(`${titles} === "Check the links | Write the release notes"`, "the ticket moved first")
		const {said} = await api(page, "GET", `/api/tickets?channel=${channelId}`)
		assert.deepEqual(said.map((t) => [t.rank, t.title]), [[1, "Check the links"], [2, "Write the release notes"]])
		// Done: it leaves the list, and shows among what was done lately.
		await mark(".tickets-stage .tickets-actions button", "Done", "done-ticket")
		await page.click('[data-e2e="done-ticket"]')
		await page.until(`${titles} === "Write the release notes"`, "the ticket done, out of the list")
		await mark(".tickets-stage .tickets-closed-toggle", "What was done lately", "closed")
		await page.click('[data-e2e="closed"]')
		await page.until(`[...document.querySelectorAll(".tickets-stage .tickets-row.closed .tickets-title-text")].some((t) => t.textContent.trim() === "Check the links")`, "the ticket among what was done")
		// The sidebar's Tickets: one open, under the channel's name.
		await page.until(`document.querySelector(".tickets-pill .unread-count")?.textContent.trim() === "1"`, "one ticket open in the sidebar's Tickets")
		await page.click(".tickets-pill")
		await page.until(
			`[...document.querySelectorAll(".tickets-page .tickets-pane")].some((p) => p.querySelector(".tickets-heading")?.textContent.trim() === ${JSON.stringify(channel)} && p.textContent.includes("Write the release notes"))`,
			"the channel's ticket in the workspace's Tickets"
		)
		const cardLayout = await page.eval(`(() => {
			const panes = [...document.querySelectorAll(".tickets-page .tickets-pane")]
			if (panes.length < 2) return null
			const a = panes[0].getBoundingClientRect(), b = panes[1].getBoundingClientRect()
			const bf = panes.map((p) => { const s = getComputedStyle(p); return s.backdropFilter || s.webkitBackdropFilter || "none" })
			return {gap: b.top - a.bottom, bf, glassPage: !!panes[0].closest(".glass-page")}
		})()`)
		assert.ok(cardLayout, "expected at least two cards in workspace Tickets view")
		assert.ok(cardLayout.glassPage, "Tickets view scroller should use .glass-page")
		assert.ok(cardLayout.bf.every((v) => !v || v === "none"), `Tickets cards should not apply per-card backdrop-filter (got ${JSON.stringify(cardLayout.bf)})`)
		assert.ok(cardLayout.gap >= 18, `expected clean gap (>= 18px) between Tickets cards, got ${cardLayout.gap}px`)
		await blursFollowTheMethod(page)
		await mark("aside button, nav button, aside li, nav li", channel, "back")
		await page.click('[data-e2e="back"]')
		await mark(`${stage} button, ${stage} [role=tab], ${stage} [role=radio]`, "Chat", "chat")
		await page.click('[data-e2e="chat"]')
		await page.until(`!!document.querySelector(".pbx-editor")`, "the conversation again")
	})

	// (The conversation shows: its message box, in the view in front, not Tickets.)
	const conversationShown = `(() => { const editor = document.querySelector(".pbx-editor"); return !!editor && !editor.closest(".view-layer.away, [inert]") && !document.querySelector(".tickets-page")?.closest(".view-layer:not(.away)") })()`
	// (A notice saying `words`, among those shown, and its close button.)
	const toastSaying = (words) => `[...document.querySelectorAll(".toast")].find((t) => t.textContent.includes(${JSON.stringify(words)}))`

	// A ticket's link (`/?t=<id>`), in a message: the workspace's Tickets open on the ticket, lit up a moment; one done since
	// shows among what was done, unfolded. Each row shows its ticket's ID, discreetly.
	await test(page, "a link to a ticket opens Tickets on it, lit up, even once it is done", async () => {
		const {said: open} = await api(page, "GET", `/api/tickets?channel=${channelId}`)
		const {said: closed} = await api(page, "GET", `/api/tickets?channel=${channelId}&closed=true`)
		const notes = open.find((t) => t.title === "Write the release notes")
		const links = closed.find((t) => t.title === "Check the links")
		assert.ok(notes && links, "the tickets of the step before are not there")
		assert.match(notes.id, /^[a-z0-9]{12}$/, "a ticket's ID is not twelve letters and digits")
		const body = `See [the notes](/?t=${notes.id}) and [the links](/?t=${links.id}).`
		const posted = await api(page, "POST", `/api/channels/${channelId}/messages`, {body, thread_root: null})
		assert.ok(posted.status < 300, `the message with the links was not posted (${posted.status})`)
		const linked = [
			["the notes", notes, ".tickets-list-wrap > .tickets-list"],
			["the links", links, ".tickets-closed .tickets-list"],
		]
		for (const [words, ticket, where] of linked) {
			const link = `[...document.querySelectorAll(".message-body a")].find((a) => a.textContent === ${JSON.stringify(words)})`
			await page.until(`!!${link}`, `the link to ${words}, shown as a link`)
			await page.eval(`${link}.scrollIntoView({block: "center"})`)
			await page.eval(`${link}.click()`)
			const row = `document.querySelector('.tickets-page ${where} [data-ticket="${ticket.id}"]')`
			await page.until(`!!${row} && ${row}.classList.contains("lit")`, `the ticket behind ${words}, lit up in Tickets`)
			const shownId = await page.eval(`${row}.querySelector(".tickets-id").textContent.trim()`)
			assert.equal(shownId, ticket.id, "the row does not show its ticket's ID")
			await mark("aside button, nav button, aside li, nav li", channel, "back")
			await page.click('[data-e2e="back"]')
			await page.until(conversationShown, "the conversation again")
		}
	})

	// The page opened at a ticket's link (`/?t=<id>`, from another app, say): the workspace's Tickets come up on it, lit up,
	// once its lists are read, and the link leaves the address. A link to a ticket there is not (gone, or in a list the
	// person does not see: the server says neither apart) is said so, over the conversation.
	await test(page, "the page opened at a ticket's link shows Tickets on it, and one to no ticket says so", async () => {
		const {said: open} = await api(page, "GET", `/api/tickets?channel=${channelId}`)
		const notes = open.find((t) => t.title === "Write the release notes")
		assert.ok(notes, "the ticket of the steps before is not there")
		const opened = async (id) => {
			const address = new URL(await page.eval(`location.href`))
			address.searchParams.set("t", id)
			await page.eval(`window.e2eOld = true`)
			await page.send("Page.navigate", {url: address.href})
			await page.until(`!window.e2eOld && document.readyState === "complete"`, "the page opened at the ticket's link", LOAD_MS)
		}
		await opened(notes.id)
		const row = `document.querySelector('.tickets-page .tickets-list-wrap > .tickets-list [data-ticket="${notes.id}"]')`
		await page.until(`!!${row} && ${row}.classList.contains("lit")`, "the ticket, lit up in Tickets the page opened on", LOAD_MS)
		assert.equal(await page.eval(`new URLSearchParams(location.search).has("t")`), false, "the ticket's link stays in the address")
		// (Twelve letters, as an ID may be, of no ticket.)
		await opened("zzzzzzzzzzzz")
		const told = toastSaying("That ticket is gone")
		await page.until(`!!${told}`, "the person told the ticket is gone", LOAD_MS)
		await page.until(conversationShown, "the conversation, the page opened at a link to no ticket")
		await page.eval(`${told}.querySelector(".toast-close").click()`)
		await page.until(`!${told}`, "the notice closed")
	})

	// The page opened from a notification tapped (`/?open=<conversation>&thread=<thread>`, the address the service
	// worker opens): the conversation comes up with its thread open, and the address keeps only the workspace.
	await test(page, "the page opened from a notification shows its conversation with its thread open", async () => {
		const root = await api(page, "POST", `/api/channels/${channelId}/messages`, {body: "A thread a notification opens", thread_root: null})
		assert.ok(root.status < 300 && root.said?.id, `the thread's first message was not posted (${root.status})`)
		const reply = await api(page, "POST", `/api/channels/${channelId}/messages`, {body: "The reply notified", thread_root: root.said.id})
		assert.ok(reply.status < 300, `the reply was not posted (${reply.status})`)
		const address = new URL(await page.eval(`location.href`))
		address.searchParams.set("open", channelId)
		address.searchParams.set("thread", root.said.id)
		await page.eval(`window.e2eOld = true`)
		await page.send("Page.navigate", {url: address.href})
		await page.until(`!window.e2eOld && document.readyState === "complete"`, "the page opened from the notification", LOAD_MS)
		await page.until(
			`[...document.querySelectorAll(".thread-pane .msg")].some((m) => m.textContent.includes("The reply notified"))`,
			"the thread the notification named, open",
			LOAD_MS
		)
		const kept = await page.eval(`[...new URLSearchParams(location.search).keys()].join(",")`)
		assert.ok(!/open|thread/.test(kept), `the notification's address stayed (${kept})`)
		await page.click('.thread-pane button[aria-label="Close the thread"]')
		await page.until(`!document.querySelector(".thread-pane")`, "the thread closed")
	})

	// A link to a ticket done long ago, before the latest a list shows as done (50): Tickets unfold what was done with
	// it among them, in its place by when it was done, lit up.
	await test(page, "a link to a ticket done before the latest shown opens Tickets on it, among them", async () => {
		const {said: closed} = await api(page, "GET", `/api/tickets?channel=${channelId}&closed=true`)
		const links = closed.find((t) => t.title === "Check the links")
		assert.ok(links, "the ticket done in the steps before is not there")
		// (Fifty-one done after it, made and closed here: it is no longer among the latest fifty.)
		const made = await page.eval(`(async () => {
			const send = (method, path, body) => fetch(path, {method, headers: {"content-type": "application/json", "x-polybius": "1"}, body: JSON.stringify(body)}).then((r) => r.ok ? r.json() : Promise.reject(new Error(method + " " + path + ": " + r.status)))
			for (let i = 1; i <= 51; i++) {
				const ticket = await send("POST", "/api/tickets", {channel_id: ${JSON.stringify(channelId)}, title: "Done later " + i})
				await send("PATCH", "/api/tickets/" + ticket.id, {close: "done"})
			}
			return true
		})()`)
		assert.equal(made, true, "the tickets done after it were not made")
		const {said: latest} = await api(page, "GET", `/api/tickets?channel=${channelId}&closed=true`)
		assert.ok(latest.length === 50 && !latest.some((t) => t.id === links.id), "the ticket is still among the latest done")
		const body = `Done long ago: [the old links](/?t=${links.id}).`
		const posted = await api(page, "POST", `/api/channels/${channelId}/messages`, {body, thread_root: null})
		assert.ok(posted.status < 300, `the message with the link was not posted (${posted.status})`)
		const link = `[...document.querySelectorAll(".message-body a")].find((a) => a.textContent === "the old links")`
		await page.until(`!!${link}`, "the link to the ticket done long ago, shown as a link")
		await page.eval(`${link}.scrollIntoView({block: "center"})`)
		await page.eval(`${link}.click()`)
		const card = `[...document.querySelectorAll(".tickets-page .tickets-pane")].find((p) => p.querySelector(".tickets-heading")?.textContent.trim() === ${JSON.stringify(channel)})`
		const row = `${card}?.querySelector('.tickets-closed .tickets-list [data-ticket="${links.id}"]')`
		await page.until(`!!${row} && ${row}.classList.contains("lit")`, "the ticket done long ago, lit up among what was done")
		const rows = await page.eval(`[...${card}.querySelectorAll(".tickets-closed .tickets-list [data-ticket]")].map((r) => r.dataset.ticket)`)
		assert.equal(rows.length, 51, "what was done does not show the latest fifty and the ticket linked to")
		assert.equal(rows.at(-1), links.id, "the ticket done long ago is not last, in its place by when it was done")
		await mark("aside button, nav button, aside li, nav li", channel, "back")
		await page.click('[data-e2e="back"]')
		await page.until(conversationShown, "the conversation again")
	})

	await test(page, "a document's page stays inside its miniature", async () => {
		const {root} = await page.send("DOM.getDocument", {depth: 0})
		const {nodeId} = await page.send("DOM.querySelector", {nodeId: root.nodeId, selector: 'input[type="file"][multiple]'})
		await page.send("DOM.setFileInputFiles", {nodeId, files: [report]})
		await page.until(`(() => { const chip = document.querySelector(".pbx-editor .pbx-chip"); return chip && !chip.hasAttribute("data-pending") })()`, "the document in the box, uploaded")
		await page.eval(`document.querySelector(".pbx-editor").focus()`)
		await page.send("Input.insertText", {text: "A report"})
		await page.key("Enter", "Enter", 13)
		// (A stray is a block of the page outside every miniature, not the message's paragraph that holds one.)
		const inside = `(() => { const page = [...document.querySelectorAll(".file-chip[data-page] .file-page-text h1")].some((h) => h.textContent.trim() === "Report title");
			const strays = [...document.querySelectorAll("h1, p, table, pre")].filter((e) => (e.textContent.includes("Report title") || e.textContent.includes("A paragraph of the report")) && !e.closest(".file-chip, .pbx-editor, .file-preview") && !e.querySelector(".file-chip"));
			return page && strays.length === 0 })()`
		await page.until(inside, "the document's page inside its miniature", 30_000)
		// Shown again, its page already fetched.
		await mark("button, [role=tab], [role=radio]", "Repo", "files-report")
		await page.click('[data-e2e="files-report"]')
		await mark("button, [role=tab], [role=radio]", "Chat", "chat-report")
		await page.click('[data-e2e="chat-report"]')
		await page.until(`!!document.querySelector(".pbx-editor")`, "the conversation again")
		await page.until(inside, "the document's page inside its miniature, shown again")
	})

	// A click on a document shows its preview, never downloads it (only its button does); the mouse goes into the
	// preview, which stays, and its page scrolls (the whole document, once read).
	await test(page, "a click on a document shows its preview, which holds under the mouse and scrolls", async () => {
		await page.eval(`window.__chipClicks = []; window.addEventListener("click", (e) => { if (e.target.closest?.(".file-chip")) window.__chipClicks.push(e.defaultPrevented) })`)
		const chip = '.msg .file-chip[data-file]:not([data-image]):not([data-video])'
		await page.until(`!!document.querySelector('${chip}')`, "the document's chip in the conversation")
		await page.click(chip)
		const shown = `(() => { const p = document.querySelector(".file-preview"); return !!p && !p.hidden && !!p.querySelector(".file-preview-page") })()`
		await page.until(shown, "the document's preview, from a click")
		assert.deepEqual(await page.eval(`window.__chipClicks`), [true], "the click on the chip was the preview's, not the link's (no download)")
		await page.hover(".file-preview .file-preview-page")
		await sleep(700)
		assert.ok(await page.eval(shown), "the preview stays with the mouse in it")
		assert.equal(await page.eval(`getComputedStyle(document.querySelector(".file-preview-page")).overflowY`), "auto", "its page scrolls")
		await page.key("Escape", "Escape", 27)
		await page.until(`document.querySelector(".file-preview").hidden`, "the preview gone on Escape")
	})

	// The app stays quick in a conversation with many messages: a key typed in the box, the caret moved, a letter
	// erased, the conversation scrolled, each shows on screen within a budget (from the key or the scroll to the frame
	// that shows it, the median of many), and scrolling makes the page lay nothing out again. The budgets hold on this
	// machine's software drawing, which is slower than a computer's graphics card: a blur laid where nothing passes
	// under it, or a pane's blurs made to work out another's afresh, took each frame from about 25 ms to about 100. A
	// slow moment of a busy machine is measured again (three times at most) before it fails. WebKit's drawing on the
	// processor (a GL emulator, as the browsers under test keep off the trainings' card) is slower than Chromium's
	// and Gecko's: its budgets are its own, about one and a half times its best on a quiet machine.
	// What guards each engine against slowing down is the comparison with the live version, made in all
	// three (`tools/speed-vs-live.sh`).
	await test(page, "the app stays quick: typing, moving the caret and scrolling a long conversation", async () => {
		const bodies = ["A short line.", "A longer message with **bold** words and `code`, going on for a while so that it wraps over two lines at least on a wide screen.", "- a list\n- of things\n- three", "```rust\nfn main() {\n    println!(\"hi\");\n}\n```", "> a quote\n\nand an answer"]
		for (let i = 0; i < 60; i++) await api(page, "POST", `/api/channels/${channelId}/messages`, {body: `${i}: ${bodies[i % bodies.length]}`, thread_root: null})
		await page.until(`[...document.querySelectorAll(".msg")].some((m) => m.textContent.includes("59: "))`, "the messages shown")
		await page.click(".pbx-editor")
		// Nothing moves out of sight for ever: an animation that never ends, running where nothing shows it (in a hidden
		// element, or one faded to nothing), costs every frame, typing and scrolling included, as a hidden mark's bars
		// did in each sidebar entry. (Something coming in, faded from nothing for a moment, ends: the suggested words'
		// pills as the box is focused. Not while comparing with the live version, which is measured as it is.)
		if (!COMPARING) {
			const unseen = await page.eval(`document.getAnimations().filter((a) => a.playState === "running" && a.effect?.target instanceof Element && a.effect.getComputedTiming().endTime === Infinity).map((a) => a.effect.target).filter((t) => { for (let e = t; e; e = e.parentElement) { const s = getComputedStyle(e); if (s.visibility === "hidden" || s.opacity === "0") return true } return false }).map((t) => t.closest("[class]")?.getAttribute("class") || t.tagName)`)
			assert.deepEqual([...new Set(unseen)], [], "animations run out of sight")
		}
		const frame = `new Promise((r) => requestAnimationFrame(() => setTimeout(r, 0)))`
		// (Timed in the page, as the reactions are: from the key's own event to the frame after the one that drew what
		// it did, so neither the protocol's round trips nor where in a frame the key falls weigh on it. What a key does
		// in the box is done in its own event (its text, a millisecond or two after the key), drawn in the next frame:
		// the measure ends on the frame after that one. Waiting instead for the change to be seen, with an observer,
		// was tried (5 Dec 2026): it found the same change in the key's own event, yet measured a frame more in
		// Chromium and never ended in WebKit, so the measure stays on frames.)
		const keys = async (key, code, keyCode, text) => {
			const times = []
			for (let k = 0; k < 15; k++) {
				await page.eval(`(() => { window.e2eKey = null; addEventListener("keydown", (e) => { const t = e.timeStamp; requestAnimationFrame(() => requestAnimationFrame(() => (window.e2eKey = performance.now() - t))) }, {once: true, capture: true}); return true })()`)
				await page.send("Input.dispatchKeyEvent", {type: "keyDown", key, code, windowsVirtualKeyCode: keyCode, ...(text ? {text} : {})})
				await page.send("Input.dispatchKeyEvent", {type: "keyUp", key, code, windowsVirtualKeyCode: keyCode})
				const {took} = await page.until(`window.e2eKey === null ? null : {took: window.e2eKey}`, `the frame after ${key}`)
				times.push(Math.round(took))
				await page.eval(frame)
			}
			return median(times)
		}
		const scroller = `(() => { let e = [...document.querySelectorAll(".msg")].at(-1); while (e && !(e.scrollHeight > e.clientHeight + 1 && /auto|scroll/.test(getComputedStyle(e).overflowY))) e = e.parentElement; return e })()`
		// (Chromium counts the page's layouts; another engine does not tell: none counted there.)
		const layouts = async () => (page instanceof EnginePage ? 0 : (await page.send("Performance.getMetrics")).metrics.find((m) => m.name === "LayoutCount").value)
		await page.send("Performance.enable", {})
		const scrolled = async () => {
			await page.eval(`(${scroller}).scrollTop = (${scroller}).scrollHeight`)
			await page.eval(frame)
			const before = await layouts()
			const times = []
			// (Timed in the page: from the scroll to the frame after the one that drew it.)
			for (let k = 0; k < 20; k++) {
				times.push(Math.round(await page.eval(`new Promise((done) => { const t = performance.now(); (${scroller}).scrollTop -= 50; requestAnimationFrame(() => requestAnimationFrame(() => done(performance.now() - t))) })`)))
				await page.eval(frame)
			}
			return {ms: median(times), layouts: (await layouts()) - before}
		}
		// (Each about one and a half times to twice the engine's best on a quiet machine, timed in the page, frame to
		// frame: Chromium and Gecko 17 ms for a key and 19 to 22 for the scroll, WebKit 67 and 150, on 5 Dec 2026.)
		const BUDGET =
			ENGINE === "webkit"
				? process.env.CI
					? {typing: 220, caret: 220, erasing: 220, scroll: 250}
					: {typing: 100, caret: 100, erasing: 100, scroll: 200}
				: {typing: 34, caret: 34, erasing: 34, scroll: 50}
		// The profile mode, to find what makes a key slow: with `POLYBIUS_E2E_PROFILE` naming a folder, the first
		// attempt's keys (typed, the caret moved, erased) are recorded there, in Chromium only (another engine has no
		// profiler: it refuses the step), as three files:
		//   keys.cpuprofile    the JavaScript's CPU profile (open it in Chromium's DevTools, Performance);
		//   keys.trace.json    the browser's trace of the same keys: styles, layouts, paints (DevTools reads it too);
		//   keys.reads.txt     the 40 places that read a size or a style most often (each read may force a layout).
		// For instance, with this step alone:
		//   POLYBIUS_E2E_PROFILE=/tmp/keys POLYBIUS_E2E_ONLY='^(the first account|a channel is made|the app stays quick)' \
		//     node crates/web/tests/e2e/app.test.mjs
		// (The profiler slows the keys it records: their times are not the step's measure then.)
		const profile = process.env.POLYBIUS_E2E_PROFILE
		let said = ""
		for (let attempt = 1; attempt <= 3; attempt++) {
			// (WebKit's measure, drawn on the processor here, swings with what else uses it: it waits for a quiet machine.)
			if (ENGINE === "webkit") await quiet()
			await page.click(".pbx-editor")
			if (profile && attempt === 1) {
				await page.send("Profiler.enable", {})
				await page.send("Profiler.setSamplingInterval", {interval: 200})
				await page.send("Profiler.start", {})
				page.traced = []
				await page.send("Tracing.start", {categories: "devtools.timeline,disabled-by-default-devtools.timeline,blink,cc,viz,gpu", transferMode: "ReportEvents"})
			}
			// (With a profile: each read of a size, by who reads it, to find the layouts a key forces.)
			if (profile && attempt === 1)
				await page.eval(`(() => { window.__reads = new Map(); const count = (proto, name, getter) => { const d = Object.getOwnPropertyDescriptor(proto, name); if (!d) return; const wrap = (f) => function (...a) { const at = (new Error().stack.split("\\n")[2] || "").trim(); window.__reads.set(name + " " + at, (window.__reads.get(name + " " + at) || 0) + 1); return f.apply(this, a) }; if (getter) Object.defineProperty(proto, name, {...d, get: wrap(d.get)}); else proto[name] = wrap(d.value) }; for (const n of ["scrollHeight", "clientHeight", "offsetHeight", "offsetWidth", "offsetTop", "offsetLeft", "scrollTop", "clientWidth", "scrollWidth"]) count(Element.prototype, n, true) || count(HTMLElement.prototype, n, true); for (const n of ["getBoundingClientRect", "getClientRects"]) { count(Element.prototype, n, false); count(Range.prototype, n, false) }; count(window, "getComputedStyle", false) })()`)
			const typing = await keys("a", "KeyA", 65, "a")
			const caret = await keys("ArrowLeft", "ArrowLeft", 37, null)
			// (Back at the end, the letters typed are erased one by one, as Backspace held does.)
			await page.key("End", "End", 35)
			const erasing = await keys("Backspace", "Backspace", 8, null)
			if (profile && attempt === 1) {
				const {profile: taken} = await page.send("Profiler.stop", {})
				const traced = new Promise((done) => (page.traceDone = done))
				await page.send("Tracing.end", {})
				await traced
				mkdirSync(profile, {recursive: true})
				writeFileSync(join(profile, "keys.cpuprofile"), JSON.stringify(taken))
				writeFileSync(join(profile, "keys.trace.json"), JSON.stringify(page.traced))
				const reads = await page.eval(`[...window.__reads].sort((a, b) => b[1] - a[1]).slice(0, 40)`)
				writeFileSync(join(profile, "keys.reads.txt"), reads.map(([at, n]) => `${String(n).padStart(6)}  ${at}`).join("\n") + "\n")
			}
			const scroll = await scrolled()
			said = `a key typed ${typing} ms (budget ${BUDGET.typing}), the caret moved ${caret} ms (${BUDGET.caret}), a letter erased ${erasing} ms (${BUDGET.erasing}), a scroll ${scroll.ms} ms (${BUDGET.scroll}), ${scroll.layouts} layouts while scrolling (none)`
			console.log(`  measured${ENGINE === "chromium" ? "" : ` in ${ENGINE} (layouts not counted there)`}: ${said}`)
			// (For the comparison with the live version, `tools/speed-vs-live.sh`.)
			console.log(`  speed: typing=${typing} caret=${caret} scroll=${scroll.ms} erasing=${erasing}`)
			if (COMPARING || (typing <= BUDGET.typing && caret <= BUDGET.caret && erasing <= BUDGET.erasing && scroll.ms <= BUDGET.scroll && scroll.layouts === 0)) break
			if (attempt === 3) assert.fail(`the app is slow: ${said}`)
		}
		// The letters typed to measure go, so the next steps find the box empty (it keeps a draft through a reload).
		await page.click(".pbx-editor")
		await page.send("Input.dispatchKeyEvent", {type: "keyDown", key: "a", code: "KeyA", modifiers: 2, windowsVirtualKeyCode: 65, commands: ["selectAll"]})
		await page.send("Input.dispatchKeyEvent", {type: "keyUp", key: "a", code: "KeyA", modifiers: 2, windowsVirtualKeyCode: 65})
		await page.key("Backspace", "Backspace", 8)
		await page.until(`document.querySelector(".pbx-editor").textContent.trim() === ""`, "the box emptied after measuring")
	})

	// The app reacts quickly: what a person does shows on screen within a budget, from the input to the frame that
	// shows it (timed in the page: from the moment of the event the page answers, as the page took it in, to the frame
	// after the one that drew the change, so that its drawing is counted whole), the median of several tries: a message, a pill and a button hovered; the header's toggle pressed (the press itself, apart from
	// its pill's slide); a view brought into the stage (a channel to one's notes to self, the conversation to the profile,
	// the Repo, About); and the controls: the record button and the record key's double tap to the recording shown, the
	// sidebar's + to its dialog, a switch of the settings, a button of theirs (the mode, which draws the whole app
	// again), a menu opened. As in the step before, a slow moment of a busy machine is measured again (three times at
	// most) before it fails, as is a try that broke (something never showed), the budgets hold on this machine's software drawing (WebKit's its own), and what guards
	// each engine against slowing down is the comparison with the live version, in all three
	// (`tools/speed-vs-live.sh`).
	await test(page, "the app reacts quickly: hovering, toggles, views and controls", async () => {
		// Whether one of what `selector` finds shows: laid out, and not in a view kept hidden.
		const seen = (selector) => `[...document.querySelectorAll(${JSON.stringify(selector)})].some((e) => e.getClientRects().length > 0 && !e.closest("[inert]"))`
		const at = (name) => `[data-e2e="${name}"]`
		// From now, each frame looks whether each of `shown` (name: a page expression) is true yet; for each, once it is,
		// the time from the input to the frame after the one that drew it (a frame's callbacks run before it is drawn:
		// the next one's, once it is drawn and composed). The input's moment is the event's own (`start`, its type: the
		// event the page answers, a hover's move, a click, a key let go), taken as the page takes it in, the last one
		// before the change showed: the test's own round trips to send the input are not counted. A change that shows
		// before any such event, or a look that breaks, says so.
		const timing = (shown, start) =>
			page.eval(`(() => { let t0 = null; const took = (window.e2eTook = {}), began = performance.now()
				const input = (e) => { t0 = e.timeStamp }
				addEventListener(${JSON.stringify(start)}, input, {capture: true})
				const left = new Map([${Object.entries(shown).map(([name, is]) => `[${JSON.stringify(name)}, () => (${is})]`).join(", ")}])
				const look = () => {
					for (const [name, is] of left) {
						let yes
						try { yes = is() } catch (e) { left.delete(name); took[name] = "could not be looked at: " + e.message; continue }
						if (!yes) continue
						left.delete(name)
						if (t0 === null) { took[name] = "showed before the input"; continue }
						const from = t0
						requestAnimationFrame(() => (took[name] = performance.now() - from))
					}
					if (left.size && performance.now() - began < 10000) return requestAnimationFrame(look)
					removeEventListener(${JSON.stringify(start)}, input, {capture: true})
					for (const name of left.keys()) took[name] = -1
				}
				requestAnimationFrame(look); return true })()`)
		// The mouse at the middle of the element `selector`, moved there or clicked (`click`), as raw input: what is
		// timed is the page's answer to the move or the click, not the wait for the element to stand still (`still`,
		// done before).
		const pointer = async (selector, click) => {
			const box = await page.still(selector)
			const go = async () => {
				for (const type of click ? ["mouseMoved", "mousePressed", "mouseReleased"] : ["mouseMoved"])
					await page.send("Input.dispatchMouseEvent", {type, x: box.x, y: box.y, button: click ? "left" : "none", clickCount: click ? 1 : 0})
			}
			go.start = click ? "click" : "mousemove"
			return go
		}
		// The median times, over `tries`, from `act` to the frame that shows each of `shown`; after each try, `back`
		// undoes it, and the next waits until `gone` says it is undone (and its transitions are over: `rest`). `ready`,
		// if given, comes before each try, untimed.
		// (Comparing, a reaction the build cannot show, one new in this commit on the live version, leaves only its own
		// measures out: the comparison says which, and fails unless they are named in SPEED_NEW.)
		const reaction = async (what, how) => {
			if (!COMPARING) return measured(what, how)
			try {
				return await measured(what, how)
			} catch (error) {
				console.log(`  not measured: ${what} (${error.message.split("\n")[0]})`)
				await within(page.key("Escape", "Escape", 27), 10_000, "the page").catch(() => {})
				await within(backToChannel(), 60_000, "the way back to the channel").catch(() => {})
				return {}
			}
		}
		const measured = async (what, {ready, act, shown, back, gone, tries = 7}) => {
			const count = COMPARING ? tries : Math.min(tries, 3)
			const names = Object.keys(shown)
			// (Only the reactions named, when a comparison asks for some: `POLYBIUS_E2E_MEASURES=record-button,menu`; the
			// keys' measures, typing, caret, scroll and erasing, are always taken.)
			if (MEASURES && !names.some((name) => MEASURES.includes(name))) return {}
			const times = Object.fromEntries(names.map((name) => [name, []]))
			for (let k = 0; k < count; k++) {
				if (ready) await ready()
				const go = await act()
				for (const [name, is] of Object.entries(shown)) assert.ok(!(await page.eval(is)), `${what}: ${name} showed before the input`)
				await timing(shown, go.start)
				await go()
				const took = await page.until(`(() => { const t = window.e2eTook; return ${JSON.stringify(names)}.every((n) => n in t) ? t : null })()`, what)
				for (const name of names) {
					if (typeof took[name] === "string") assert.fail(`${what}: ${name} ${took[name]}`)
					// (What was under the pointer then, to see where it went.)
					if (!(took[name] >= 0)) {
						const under = await page.eval(`[...document.querySelectorAll(":hover")].map((e) => e.tagName.toLowerCase() + (e.className && typeof e.className === "string" ? "." + e.className.trim().split(/\\s+/).join(".") : "")).join(" > ")`)
						assert.fail(`${what}: ${name} never showed (under the pointer: ${under || "nothing"}; hovering devices: ${await page.eval(`matchMedia("(hover: hover)").matches`)})`)
					}
					times[name].push(Math.round(took[name]))
				}
				await back()
				await page.until(gone, `${what}, undone`)
				await rest()
			}
			return Object.fromEntries(names.map((name) => [name, median(times[name])]))
		}
		// Until no transition or animation of the page runs (a hover's fade going, a view's crossing), a frame more.
		const rest = () =>
			page.until(`document.getAnimations().every((a) => a.playState !== "running" || a.effect?.getComputedTiming().endTime === Infinity) && new Promise((r) => requestAnimationFrame(() => setTimeout(() => r(true), 0)))`, "the page at rest")
		// (As on a computer with a mouse.)
		await page.eval(HOVERING)
		// The pointer away, over a word of the sidebar that shows nothing under it.
		const away = await pointer(".side-heading .section-label", false)
		const pressed = (selector) => `document.querySelector(${JSON.stringify(selector)})?.getAttribute("aria-pressed") === "true"`
		// The record key tapped twice, as one input: timed from the second tap let go, which the box answers.
		const tappedTwice = async () => {
			await tap()
			await sleep(120)
			await tap()
		}
		tappedTwice.start = "keyup"
		// The box emptied of what a try left in it (a voice message recorded).
		const emptied = async () => {
			await page.until(`!document.querySelector(".pbx-rec-chip")`, "the recording over")
			await page.eval(`document.querySelector(".pbx-editor").focus()`)
			await page.send("Input.dispatchKeyEvent", {type: "keyDown", key: "a", code: "KeyA", modifiers: 2, windowsVirtualKeyCode: 65, commands: ["selectAll"]})
			await page.send("Input.dispatchKeyEvent", {type: "keyUp", key: "a", code: "KeyA", modifiers: 2, windowsVirtualKeyCode: 65})
			await page.key("Backspace", "Backspace", 8)
		}
		const boxEmpty = `!document.querySelector(".pbx-editor .pbx-chip") && document.querySelector(".pbx-editor").textContent.trim() === ""`
		const inTheChannel = `${seen(".pbx-editor")} && ${seen('.segment[aria-label="Repo"]')}`
		const backToChannel = async () => {
			if (await page.eval(inTheChannel)) return
			await mark("a, button, [role=button], li", channel, "reacts-channel")
			await page.click(at("reacts-channel"))
			await page.until(inTheChannel, "the channel again")
		}

		// (Each time runs to the frame after the change, so its drawing counts whole: a frame more than the change alone.
		// A toggle's press shows with its view, both following the place open: its budget is a view's. (Kept a measure
		// of its own all the same: a press that came to show before its view, or after it, would be seen.) WebKit's, about one
		// and a half times the live version's best on this machine, measured in comparing mode on 4 Dec 2026.)
		const BUDGET =
			ENGINE === "webkit"
				? process.env.CI
					? {hover: 700, toggle: 1200, view: 1200, record: 650, plus: 600, switch: 400, mode: 2200, menu: 500}
					: {hover: 350, toggle: 600, view: 600, record: 320, plus: 300, switch: 200, mode: 1100, menu: 250}
				: {hover: 120, toggle: 150, view: 150, record: 200, plus: 150, switch: 200, mode: 400, menu: 100}
		const budgetOf = (name) => BUDGET[name.split("-")[0] === "view" ? "view" : name.split("-")[0]]
		let said = ""
		for (let attempt = 1; attempt <= 3; attempt++) {
			const ms = {}
			try {
				if (ENGINE === "webkit") await quiet()
				// (Again at each try: a stylesheet loaded since takes it too.)
				await page.eval(HOVERING)
				await backToChannel()
				// Hovered: a message (its tools come), one's own pill, the sidebar's + (their light).
				await page.until(`(() => { const all = [...document.querySelectorAll(".msg")].filter((m) => m.getClientRects().length && !m.closest("[inert]")); if (!all.length) return null
					for (const old of document.querySelectorAll('[data-e2e="reacts-msg"]')) old.removeAttribute("data-e2e")
					all[Math.floor(all.length / 2)].setAttribute("data-e2e", "reacts-msg"); return true })()`, "the channel's messages")
				await mark(".side-foot .row-pill", null, "reacts-pill")
				await mark('button[aria-label="New conversation"]', null, "reacts-button")
				await away()
				await rest()
				// (Its light: its colours, of its ground and of its words.)
				const light = (name) => `(() => { const s = getComputedStyle(document.querySelector('${at(`reacts-${name}`)}')); return s.backgroundColor + " " + s.color })()`
				await page.eval(`window.e2eRest = {pill: ${light("pill")}, button: ${light("button")}}`)
				const tools = `getComputedStyle(document.querySelector('${at("reacts-msg")} > .msg-actions')).opacity`
				Object.assign(ms, await reaction("a message hovered", {act: () => pointer(at("reacts-msg"), false), shown: {"hover-message": `${tools} !== "0"`}, back: away, gone: `${tools} === "0"`}))
				for (const [name, what] of [["pill", "one's own pill hovered"], ["button", "a button hovered"]]) {
					Object.assign(ms, await reaction(what, {act: () => pointer(at(`reacts-${name}`), false), shown: {[`hover-${name}`]: `${light(name)} !== window.e2eRest.${name}`}, back: away, gone: `${light(name)} === window.e2eRest.${name}`}))
				}
				// The channel's Repo and About, from its conversation.
				for (const [pane, view] of [["Repo", seen('button[aria-label="New note"]')], ["About", seen(".details-stage")]]) {
					const segment = `.segment[aria-label="${pane}"]`
					Object.assign(ms, await reaction(`the ${pane} brought in`, {
						act: () => pointer(segment, true),
						shown: {[`toggle-${pane.toLowerCase()}`]: pressed(segment), [`view-${pane.toLowerCase()}`]: `${pressed(segment)} && ${view}`},
						back: () => page.click('.segment[aria-label="Chat"]'),
						gone: `${pressed('.segment[aria-label="Chat"]')} && !(${view}) && ${seen(".pbx-editor")}`,
					}))
				}
				// From the channel to one's notes to self (a party's conversation: one's own), and back: drawn once its pill and
				// its header say so, and its notes have taken the channel's conversation's place.
				const notes = `${seen('.side-foot .row-pill[aria-current="page"]')} && ${seen('.segment[aria-label="Your profile"]')}`
				const notesDrawn = `${notes} && !${seen(at("reacts-msg"))}`
				Object.assign(ms, await reaction("one's notes to self brought in", {act: () => pointer(".side-foot .row-pill", true), shown: {"view-party": notesDrawn}, back: backToChannel, gone: inTheChannel}))
				// In them, the header's toggle to the profile: the press, and the profile drawn.
				await page.click(".side-foot .row-pill")
				await page.until(notes, "one's notes to self")
				await rest()
				const profile = '.segment[aria-label="Your profile"]'
				Object.assign(ms, await reaction("the profile brought in", {
					act: () => pointer(profile, true),
					shown: {"toggle-profile": pressed(profile), "view-profile": seen(".profile-stage:not(.details-stage)")},
					back: () => page.click('.segment[aria-label="Chat"]'),
					gone: `${pressed('.segment[aria-label="Chat"]')} && !(${seen(".profile-stage")})`,
				}))
				await backToChannel()
				// The record button and the record key (tapped twice): the recording shown.
				const recording = `!!document.querySelector(".pbx-rec-chip, .pbx-rec:not([hidden])")`
				const stopped = async () => {
					await page.click(".pbx-rec:not([hidden]), .pbx-record")
					await emptied()
				}
				Object.assign(ms, await reaction("the record button", {act: () => pointer(".pbx-record", true), shown: {"record-button": recording}, back: stopped, gone: boxEmpty, tries: 5}))
				Object.assign(ms, await reaction("the record key", {
					// (Taps further apart than a double tap's, 400 ms, never count with those before them.)
					ready: async () => {
						await page.eval(`document.activeElement?.blur()`)
						await sleep(500)
					},
					act: async () => tappedTwice,
					shown: {"record-key": `!!document.querySelector(".pbx-editor .pbx-rec-chip")`},
					back: async () => {
						await sleep(500)
						await tap()
						await emptied()
					},
					gone: boxEmpty,
					tries: 5,
				}))
				// The sidebar's + : its dialog.
				Object.assign(ms, await reaction("the sidebar's +", {
					act: () => pointer('button[aria-label="New conversation"]', true),
					shown: {plus: seen("[role=dialog]")},
					back: () => page.key("Escape", "Escape", 27),
					gone: `!document.querySelector("[role=dialog]")`,
				}))
				// The settings: a switch (it shows what the server keeps, never a choice not saved: its time is what a person waits
				// for, the server's answer included), the mode (the whole app drawn again), a menu.
				await mark("button", "Settings", "reacts-settings")
				await page.click(at("reacts-settings"))
				await page.until(heading("Settings"), "the settings")
				await rest()
				const suggestions = '[role=switch][aria-label="Suggestions"]'
				const checked = `document.querySelector('${suggestions}')?.getAttribute("aria-checked")`
				Object.assign(ms, await reaction("a switch of the settings", {
					act: () => pointer(suggestions, true),
					shown: {switch: `${checked} === "false"`},
					back: () => page.click(suggestions),
					gone: `${checked} === "true"`,
				}))
				const was = await page.eval(`document.documentElement.getAttribute("data-mode")`)
				const [mode, other] = was === "dark" ? ["Light", "Dark"] : ["Dark", "Light"]
				await mark("button, [role=radio], [role=tab]", mode, "reacts-mode")
				await mark("button, [role=radio], [role=tab]", other, "reacts-mode-back")
				const before = await page.eval(`[...document.querySelectorAll(".segment[aria-pressed=true]")].find((s) => s.closest("[role=group]")?.contains(document.querySelector('${at("reacts-mode")}')))?.textContent.trim() || null`)
				Object.assign(ms, await reaction("a button of the settings", {
					act: () => pointer(at("reacts-mode"), true),
					shown: {mode: `document.documentElement.getAttribute("data-mode") === "${mode.toLowerCase()}"`},
					back: () => page.click(at("reacts-mode-back")),
					gone: `document.documentElement.getAttribute("data-mode") === "${other.toLowerCase()}"`,
				}))
				// (The mode it had: one the device follows, if it was.)
				if (before && before !== other) {
					await mark("button, [role=radio], [role=tab]", before, "reacts-mode-was")
					await page.click(at("reacts-mode-was"))
				}
				await page.until(
					`(() => { const pill = [...document.querySelectorAll("button.menu-pill")].find((b) => b.getClientRects().length && (b.getAttribute("aria-label") || "").startsWith("Language"));
						if (!pill) return null; pill.setAttribute("data-e2e", "reacts-menu"); return true })()`,
					"the Language menu"
				)
				Object.assign(ms, await reaction("a menu opened", {
					act: () => pointer(at("reacts-menu"), true),
					shown: {menu: seen(".menu-list")},
					back: () => page.key("Escape", "Escape", 27),
					gone: `!document.querySelector(".menu-list")`,
				}))
				await backToChannel()
			} catch (e) {
				// (A try that broke says nothing of speed: made again, from the channel, with nothing left open.)
				if (attempt === 3) throw e
				console.log(`  a try broke, made again: ${e.message.split("\n")[0]}`)
				await page.key("Escape", "Escape", 27)
				continue
			}

			// (A measure named that none of them has, mistyped say, would leave nothing to compare.)
			const unknown = MEASURES?.filter((name) => !(name in ms) && !["typing", "caret", "scroll", "erasing"].includes(name)) ?? []
			if (unknown.length) assert.fail(`POLYBIUS_E2E_MEASURES names what the speed step never measures: ${unknown.join(", ")}`)
			// (A measure with no budget could never fail.)
			const unbudgeted = Object.keys(ms).filter((name) => !(budgetOf(name) > 0))
			if (unbudgeted.length) assert.fail(`measures with no budget: ${unbudgeted.join(", ")}`)
			const over = Object.entries(ms).filter(([name, took]) => took > budgetOf(name))
			said = Object.entries(ms).map(([name, took]) => `${name} ${took} ms (${budgetOf(name)})`).join(", ")
			console.log(`  measured${ENGINE === "chromium" ? "" : ` in ${ENGINE}`}: ${said}`)
			// (For the comparison with the live version, `tools/speed-vs-live.sh`.)
			console.log(`  speed: ${Object.entries(ms).map(([name, took]) => `${name}=${took}`).join(" ")}`)
			if (COMPARING || !over.length) break
			if (attempt === 3) assert.fail(`the app reacts slowly: ${over.map(([name, took]) => `${name} ${took} ms (budget ${budgetOf(name)})`).join(", ")}`)
		}
	})

	await test(page, "a link to a message far back shows it, lit up, and the way back brings the latest", async () => {
		// (Words the box will suggest, once typed again: see below.)
		for (let i = 0; i < 2; i++) await api(page, "POST", `/api/channels/${channelId}/messages`, {body: "Shall we meet at noon tomorrow?", thread_root: null})
		// Far more than a page of messages after the one linked: it is shown with those around it alone.
		const far = await api(page, "POST", `/api/channels/${channelId}/messages`, {body: "The message far back", thread_root: null})
		assert.ok(far.status < 300 && far.said?.id, `the message far back was not posted (${far.status})`)
		const LATER = 200
		for (let i = 0; i < LATER; i++) await api(page, "POST", `/api/channels/${channelId}/messages`, {body: `Later ${i}`, thread_root: null})
		await api(page, "POST", `/api/channels/${channelId}/messages`, {body: `See [the message far back](/?m=${far.said.id}).`, thread_root: null})
		// (The page loaded again, so that it holds only the latest messages, as one opened later would: those posted
		// while it watched are all in it.)
		await page.eval(`window.e2eOld = true`)
		await page.send("Page.reload")
		await page.until(`!window.e2eOld && !!document.querySelector(".pbx-editor")`, "the page again", LOAD_MS)
		const link = `[...document.querySelectorAll(".message-body a")].find((a) => a.textContent === "the message far back")`
		await page.until(`!!${link}`, "the link to it, shown as a link")
		await page.eval(`${link}.scrollIntoView({block: "center"})`)
		await page.eval(`${link}.click()`)
		const row = `document.querySelector('.msg[data-message="${far.said.id}"]')`
		await page.until(`!!${row} && ${row}.classList.contains("lit")`, "the message far back, lit up")
		await page.until(
			`(() => { const r = ${row}.getBoundingClientRect(); return r.top >= 0 && r.bottom <= innerHeight })()`,
			"the message far back in view"
		)
		// Only the messages around it are in the page, not the whole history: those around it, and the next page read
		// ahead as the list nears its end (two screens of short messages), never up to the latest.
		const rows = `[...document.querySelectorAll(".msg")].filter((m) => !m.closest(".thread-pane"))`
		const shown = await page.eval(`${rows}.length`)
		assert.ok(shown < LATER, `${shown} messages were shown for a link far back, not only those around it`)
		assert.ok(
			!(await page.eval(`${rows}.some((m) => m.textContent.includes("See the message far back"))`)),
			"the latest message was in the page as well, for a link far back"
		)
		await page.until(`!![...document.querySelectorAll(".to-latest.shown button")].length`, "the way back to the latest")
		// Wait for Back-to-latest to finish its entrance transition, then verify showing suggestion pills never
		// moves or jumps it vertically and never collides with it horizontally.
		await page.until(`document.querySelector(".to-latest.shown").getAnimations({subtree: true}).every((a) => a.playState === "finished")`, "the way back settled")
		const toLatestBefore = await page.eval(`(() => { const r = document.querySelector(".to-latest.shown button").getBoundingClientRect(); return {top: r.top, right: r.right, bottom: r.bottom} })()`)
		const editor = `document.querySelector(".pbx-editor")`
		const suggested = `document.querySelector(".composer-zone .pbx-suggest:not([hidden])")`
		await page.click(".pbx-editor")
		await page.key("End", "End", 35)
		await page.send("Input.insertText", {text: "Shall we me"})
		await page.until(`${suggested}?.getAnimations({subtree: true}).every((a) => a.playState === "finished")`, "the suggested words")
		const toLatestDuring = await page.eval(`(() => {
			const b = document.querySelector(".to-latest.shown button").getBoundingClientRect()
			const p = ${suggested}.getBoundingClientRect()
			return {top: b.top, right: b.right, pillsLeft: p.left}
		})()`)
		assert.ok(Math.abs(toLatestDuring.top - toLatestBefore.top) < 1, `Back-to-latest jumped vertically: ${toLatestBefore.top} -> ${toLatestDuring.top}`)
		assert.ok(toLatestDuring.pillsLeft >= toLatestDuring.right + 4, `suggestion pills collided with Back-to-latest: pillsLeft=${toLatestDuring.pillsLeft}, btnRight=${toLatestDuring.right}`)
		await page.click(".to-latest.shown button")
		await page.until(
			`[...document.querySelectorAll(".msg")].some((m) => m.textContent.includes("See the message far back"))`,
			"the latest messages back"
		)
		await page.until(`!${suggested}`, "the suggested words put away, the box no longer focused")
		// (The box emptied again, for the steps after: all of it chosen, then erased.)
		await page.click(".pbx-editor")
		for (let i = 0; i < 5 && (await page.eval(`${editor}.textContent.length`)) > 0; i++) {
			await page.eval(`(() => { const range = document.createRange(); range.selectNodeContents(${editor}); getSelection().removeAllRanges(); getSelection().addRange(range) })()`)
			await page.key("Backspace", "Backspace", 8)
		}
		await page.until(`${editor}.textContent === ""`, "the box emptied")
		const scroller = `document.querySelector('.msg[data-message]').closest("[class*=overflow-y-auto]")`
		await page.until(`(() => { const e = ${scroller}; return e.scrollHeight - e.scrollTop - e.clientHeight < 4 })()`, "the conversation at its end")
		await page.until(`!document.querySelector(".to-latest.shown")`, "the way back put away")
	})

	// (This server sets up no agent, so none can be made: Bo stands in for one, the page told he is an agent and given
	// his tabs, as the server would give an agent's. What the server does with an agent's tabs, its tests show.)
	await test(page, "an agent's browser opens from its conversation's header as a window in the stage, and closes from it", async () => {
		const {said} = await api(page, "GET", "/api/workspace")
		const agent = said?.users?.find((u) => u.username === "bo")?.id
		assert.ok(agent, "Bo is not in the workspace")
		// (A toggle: one name, pressed or not. Found by a selector, never by a mark put on it: the header may draw it anew.)
		const browserButton = `.main-head button[aria-pressed][aria-label="Browser"]`
		const button = `document.querySelector(${JSON.stringify(browserButton)})`
		const toChannel = async () => {
			await mark("a, button, [role=button], li", channel, "back-to-channel")
			await page.click('[data-e2e="back-to-channel"]')
			await page.until(`!!document.querySelector(".pbx-editor")`, "the conversation again")
		}
		// (Each page while the flags are set: Bo an agent in the workspace's answer; with "e2e-agent-tabs", one tab open,
		// which this page may watch. Its live view is not reached here.)
		await page.send("Page.enable")
		await page.send("Page.addScriptToEvaluateOnNewDocument", {
			source: `(() => {
				const id = sessionStorage.getItem("e2e-agent")
				if (!id) return
				const real = window.fetch
				const json = (body) => new Response(JSON.stringify(body), {status: 200, headers: {"content-type": "application/json"}})
				window.fetch = async function (input, init) {
					const path = new URL(input instanceof Request ? input.url : String(input), location.href)
					// (What was sent: the app's calls come as a \`Request\`, which holds their body, not \`init\`.)
					const sent = async () => init?.body ?? (input instanceof Request ? await input.clone().text() : undefined)
					if (/\\/api\\/(w\\/[^/]+\\/)?workspace$/.test(path.pathname)) {
						const answer = await real.call(window, input, init)
						if (!answer.ok) return answer
						const workspace = await answer.json()
						for (const user of workspace.users || []) if (user.id === id) user.is_agent = true
						return json(workspace)
					}
					if (/\\/api\\/(w\\/[^/]+\\/)?browser\\/tabs$/.test(path.pathname) && path.searchParams.get("agent") === id) {
						const tabs = sessionStorage.getItem("e2e-agent-tabs")
						if (tabs === "2") {
							return json([
								{id: 7, agent: id, name: "Docs", title: "Docs", url: "https://example.com/", used: Date.now(), shared_with: []},
								{id: 8, agent: id, name: "Status", title: "Status", url: "https://status.example.com/", used: Date.now() - 1000, shared_with: []},
							])
						}
						return json(tabs ? [{id: 7, agent: id, name: "Docs", title: "Docs", url: "https://example.com/", used: Date.now(), shared_with: []}] : [])
					}
					if (path.pathname.endsWith(\`/agents/\${id}/memory/mine\`)) {
						const now = Date.now()
						const base = {
							agent_id: id,
							audience: "member",
							audience_id: null,
							subject_id: null,
							due_at: null,
							source_channel: null,
							source_thread: null,
							source_message: null,
							asked_by: null,
							written_by: null,
							pinned: false,
							status: "active",
							imported: false,
							revision: 1,
							reason: null,
							created_at: now,
							updated_at: now,
							may_edit: true,
							may_erase: true,
							may_decide: false,
						}
						return json({
							memories: [
								{...base, id: "memfact00001", kind: "fact", key: "pref.coffee", summary: null, text: "Likes black espresso in the morning."},
								{...base, id: "memfact00002", kind: "fact", key: "pref.theme", summary: null, text: "Uses dark mode at night."},
								{...base, id: "memepis00001", kind: "episode", key: null, summary: null, text: "Reviewed the deployment checklist together."},
								{...base, id: "memskil00001", kind: "skill", key: "release-notes", summary: "Draft concise release notes", text: "List user-visible fixes first."},
							],
							private: [],
							proposed: 0,
						})
					}
					if (sessionStorage.getItem("e2e-replaced-cards")) {
						const newerCard = {
							id: "propcard0002",
							channel_id: ${JSON.stringify(channelId)},
							author_id: id,
							thread_root: null,
							body: "Newer proposal",
							created_at: Date.now(),
							edited_at: null,
							reply_count: 0,
							attachments: [],
							permission: {
								id: "propcard0002",
								tool: "AGENTS.md",
								action: "Change this channel's AGENTS.md",
								summary: "@@ -1 +1,2 @@\\n Be kind.\\n+Be calm.\\n",
								deciders: "leads",
								state: "pending",
								// (The server says whether the person shown it may decide it: here, a head.)
								may_decide: true,
								decided_by: null,
								replaced_by: null,
								replaced_by_clashed: false,
								replaces_waiting: true,
								replaced_clashed: true,
							},
						}
						const replacedCard = {
							id: "propcard0001",
							channel_id: ${JSON.stringify(channelId)},
							author_id: id,
							thread_root: null,
							body: "Older proposal",
							created_at: Date.now() - 2000,
							edited_at: null,
							reply_count: 0,
							attachments: [],
							permission: {
								id: "propcard0001",
								tool: "AGENTS.md",
								action: "Change this channel's AGENTS.md",
								summary: "@@ -1 +1,2 @@\\n Be kind.\\n+Be loud.\\n",
								deciders: "leads",
								state: "replaced",
								may_decide: false,
								decided_by: null,
								replaced_by: "propcard0002",
								replaced_by_clashed: true,
								replaces_waiting: false,
								replaced_clashed: false,
							},
						}
						if (/\\/api\\/(w\\/[^/]+\\/)?messages\\/propcard0002$/.test(path.pathname)) return json(newerCard)
						if (/\\/api\\/(w\\/[^/]+\\/)?channels\\/[^/]+\\/requests$/.test(path.pathname)) {
							return json(path.pathname.includes(${JSON.stringify(channelId)}) ? [newerCard] : [])
						}
						if (/\\/api\\/(w\\/[^/]+\\/)?channels\\/[^/]+\\/messages$/.test(path.pathname) && path.pathname.includes(${JSON.stringify(channelId)})) {
							const answer = await real.call(window, input, init)
							if (!answer.ok) return answer
							const payload = await answer.json()
							const list = Array.isArray(payload) ? payload : payload.messages || []
							const merged = [...list, replacedCard, newerCard]
							return json(Array.isArray(payload) ? merged : {...payload, messages: merged})
						}
					}
					if (sessionStorage.getItem("e2e-question-card")) {
						const answered = sessionStorage.getItem("e2e-question-answered")
						// (Deleted while it waited, by a head: withdrawn, its copy staying for the reply in its thread.)
						const withdrawn = sessionStorage.getItem("e2e-question-withdrawn")
						const question = {
							id: "qcard0000001",
							tool: "questions",
							action: "How should the report be sent?",
							summary: "",
							deciders: "",
							state: answered ? "answered" : withdrawn ? "withdrawn" : "pending",
							decided_by: answered || withdrawn ? "Ada Lovelace" : null,
							decided_at: answered || withdrawn ? Date.now() : null,
							replaced_by: null,
							replaced_by_clashed: false,
							replaces_waiting: false,
							replaced_clashed: false,
							kind: "questions",
							targets: ["Ada Lovelace", "Bo Builder"],
							waits_on_you: !answered && !withdrawn,
							questions: [
								{text: "Which format?", choices: ["PDF", "Markdown", "Markdown, every table and picture kept where it stands, with a short summary at the top of each section so that it reads well on a phone, and the sources listed at the end"], multiple: false, picked: answered ? [1] : [], recommended: []},
								{text: "To whom?", choices: ["The team", "The heads", "Only me"], multiple: true, picked: answered ? [0, 2] : [1], recommended: [1]},
							],
							may_decide: !answered && !withdrawn,
						}
						const card = {
							id: "qcard0000001",
							channel_id: ${JSON.stringify(channelId)},
							author_id: id,
							thread_root: null,
							body: "How should the report be sent?",
							created_at: Date.now() - 60 * 60 * 1000,
							edited_at: null,
							reply_count: withdrawn ? 1 : 0,
							attachments: [],
							permission: question,
						}
						const inChannel = path.pathname.includes(${JSON.stringify(channelId)})
						if (/\\/api\\/(w\\/[^/]+\\/)?channels\\/[^/]+\\/requests$/.test(path.pathname)) return json(inChannel && !answered && !withdrawn ? [card] : [])
						if (/\\/api\\/(w\\/[^/]+\\/)?messages\\/qcard0000001$/.test(path.pathname) && (init?.method ?? (input instanceof Request ? input.method : "GET")) === "DELETE") {
							sessionStorage.setItem("e2e-question-withdrawn", "1")
							return new Response(null, {status: 204})
						}
						if (/\\/agent\\/requests\\/qcard0000001\\/picked$/.test(path.pathname)) {
							// (Slow to answer, as a server far away: a pick made meanwhile must wait for this one.)
							const body = JSON.parse(await sent())
							const flying = JSON.parse(sessionStorage.getItem("e2e-picks-flying") || "[]")
							if (flying.includes(body.question)) sessionStorage.setItem("e2e-picks-overlap", "1")
							sessionStorage.setItem("e2e-picks-flying", JSON.stringify([...flying, body.question]))
							await new Promise((done) => setTimeout(done, 300))
							const picks = JSON.parse(sessionStorage.getItem("e2e-picks") || "[]")
							picks.push(body)
							sessionStorage.setItem("e2e-picks", JSON.stringify(picks))
							const left = JSON.parse(sessionStorage.getItem("e2e-picks-flying") || "[]")
							left.splice(left.indexOf(body.question), 1)
							sessionStorage.setItem("e2e-picks-flying", JSON.stringify(left))
							return json(question)
						}
						if (/\\/agent\\/requests\\/qcard0000001\\/answer$/.test(path.pathname)) {
							const answers = await sent()
							sessionStorage.setItem("e2e-answers", answers)
							const body = JSON.parse(answers)
							return json({
								...question,
								state: "answered",
								decided_by: "Ada Lovelace",
								decided_at: Date.now(),
								may_decide: false,
								questions: question.questions.map((q, i) => ({...q, picked: body.answers[i]})),
							})
						}
						if (/\\/api\\/(w\\/[^/]+\\/)?channels\\/[^/]+\\/messages$/.test(path.pathname) && inChannel) {
							const answer = await real.call(window, input, init)
							if (!answer.ok) return answer
							const payload = await answer.json()
							const list = Array.isArray(payload) ? payload : payload.messages || []
							const merged = [card, ...list]
							return json(Array.isArray(payload) ? merged : {...payload, messages: merged})
						}
					}
					return real.call(window, input, init)
				}
			})()`,
		})
		const reload = async () => {
			await page.eval(`window.e2eOld = true`)
			await page.send("Page.reload")
			await page.until(`!window.e2eOld && !!document.querySelector(".pbx-editor")`, "the page again", LOAD_MS)
		}
		try {
			await page.eval(`sessionStorage.setItem("e2e-agent", ${JSON.stringify(agent)})`)
			await reload()
			// With no tab open, its conversation's header has no browser's button.
			await partyRow(page, "Bo Builder", "bo-agent")
			await page.click('[data-e2e="bo-agent"]')
			await page.until(`[...document.querySelectorAll(".main-head h1")].some((h) => h.textContent.includes("Bo Builder"))`, "Bo's conversation")
			await sleep(500)
			assert.ok(await page.eval(`!(${button})`), "the browser's button shows while the agent has no tab")
			await toChannel()
			await page.eval(`sessionStorage.setItem("e2e-agent-tabs", "2")`)
			await reload()
			await page.until(`!!document.querySelector(".tickets-entry")`, "the sidebar's pills")
			const pillOrder = await page.eval(`[...document.querySelectorAll(".side-nav-pills .side-entry")].map((e) => [...e.classList].find((c) => c.endsWith("-entry") && c !== "side-entry"))`)
			assert.deepEqual(pillOrder, ["server-entry", "search-entry", "files-entry", "tickets-entry"], "the sidebar's own pills, and no other")
			await partyRow(page, "Bo Builder", "bo-agent")
			await page.click('[data-e2e="bo-agent"]')
			await page.until(`!!(${button})`, "the browser's button in the header")
			assert.equal(await page.eval(`(${button}).getAttribute("aria-pressed")`), "false")
			await page.click(browserButton)
			await page.until(`!!document.querySelector(".browser-window")`, "the browser's window")
			// Layered glass, blur gradients follow the shared method, and side margins match the sidebar's.
			await blursFollowTheMethod(page, ".browser-window")
			// Below the header, whole, down to the stage's foot as the sidebar goes, over the message box's place too,
			// over the conversation, which stays (never replaced), and its tabs switcher chooses between open tabs.
			const placed = await page.eval(`(() => {
				const head = document.querySelector(".main-head").getBoundingClientRect()
				const winEl = document.querySelector(".browser-window")
				const win = winEl.getBoundingClientRect()
				const stage = document.querySelector(".main-area").getBoundingClientRect()
				const side = document.querySelector(".sidebar-pane").getBoundingClientRect()
				const box = document.querySelector(".composer-zone .pbx-editor").getBoundingClientRect()
				const scroller = winEl.querySelector(".under-bars")
				const scrollerStyle = getComputedStyle(scroller)
				const tabs = [...winEl.querySelectorAll('[aria-label="Tabs"] button')].map((b) => b.textContent.trim())
				return {
					layered: winEl.classList.contains("layered"),
					below: win.top >= head.bottom - 1,
					tall: win.height > 100,
					foot: Math.abs(win.bottom - side.bottom) <= 2 && win.bottom >= box.bottom,
					margins: Math.abs((stage.right - win.right) - side.left) <= 2,
					padTop: parseFloat(scrollerStyle.paddingTop) >= 29,
					chat: !!document.querySelector(".pbx-editor"),
					tabs,
				}
			})()`)
			assert.deepEqual(
				placed,
				{layered: true, below: true, tall: true, foot: true, margins: true, padTop: true, chat: true, tabs: ["Docs", "Status"]},
				"the window's place, layered glass, margins, padding, and tabs"
			)
			// Switching tabs inside the window keeps it open and highlights the chosen tab.
			await page.eval(`[...document.querySelectorAll('.browser-window [aria-label="Tabs"] button')].find((b) => b.textContent.trim() === "Status").setAttribute("data-e2e", "tab-status")`)
			await page.click('[data-e2e="tab-status"]')
			await page.until(
				`[...document.querySelectorAll('.browser-window [aria-label="Tabs"] button')].find((b) => b.textContent.trim() === "Status")?.getAttribute("aria-pressed") === "true" && !!document.querySelector(".browser-window")`,
				"the second tab selected"
			)
			// Switching to the agent's profile keeps the floating browser window over the profile too.
			await mark(".main-head button, .main-head [role=radio], .main-head [role=tab]", "Bo Builder's profile", "agent-profile")
			await page.click('[data-e2e="agent-profile"]')
			await page.until(`!!document.querySelector(".profile-stage") && !!document.querySelector(".browser-window")`, "the browser's window floats over the agent's profile too")
			await mark(".main-head button, .main-head [role=radio], .main-head [role=tab]", "Chat", "agent-chat")
			await page.click('[data-e2e="agent-chat"]')
			await page.until(`!!document.querySelector(".pbx-editor") && !!document.querySelector(".browser-window")`, "back on the conversation with the window still there")
			assert.equal(await page.eval(`(${button}).getAttribute("aria-pressed")`), "true", "the button says the browser shows")
			// The same button hides it; no cross.
			await page.click(browserButton)
			await page.until(`!document.querySelector(".browser-window")`, "the browser's window gone")
			// Escape hides it too.
			await page.click(browserButton)
			await page.until(`!!document.querySelector(".browser-window")`, "the browser's window again")
			await page.eval(`document.activeElement?.blur()`)
			await page.key("Escape", "Escape", 27)
			await page.until(`!document.querySelector(".browser-window") && (${button})?.getAttribute("aria-pressed") === "false"`, "the browser's window gone on Escape")
			// Escape on another screen leaves it alone: it is there again on coming back.
			await page.click(browserButton)
			await page.until(`!!document.querySelector(".browser-window")`, "the browser's window before Search")
			await page.click(".search-pill")
			await page.until(`document.activeElement === document.querySelector(".search-field")`, "Search open")
			await page.eval(`document.activeElement?.blur()`)
			await page.key("Escape", "Escape", 27)
			await sleep(200)
			await partyRow(page, "Bo Builder", "bo-agent")
			await page.click('[data-e2e="bo-agent"]')
			await page.until(`!!document.querySelector(".browser-window") && (${button})?.getAttribute("aria-pressed") === "true"`, "the browser's window kept through Escape elsewhere")
			await page.click(browserButton)
			await page.until(`!document.querySelector(".browser-window")`, "the browser's window put away")
			// In the agent's profile, its memories show as folded sections by kind with counts and a live search.
			await mark(".main-head button, .main-head [role=radio], .main-head [role=tab]", "Bo Builder's profile", "agent-profile-mem")
			await page.click('[data-e2e="agent-profile-mem"]')
			await page.until(`document.querySelectorAll(".profile-stage .memory-group").length === 3`, "three folded memory groups in the agent's profile")
			const folded = await page.eval(`(() => {
				const stage = document.querySelector(".profile-stage")
				const groups = [...stage.querySelectorAll(".memory-group")].map((g) => ({
					kind: g.dataset.memoryKind,
					expanded: g.querySelector(".memory-group-toggle")?.getAttribute("aria-expanded"),
					count: g.querySelector(".role-tag")?.textContent?.trim(),
				}))
				return {groups, hasEspresso: stage.textContent.includes("espresso")}
			})()`)
			assert.deepEqual(
				folded.groups,
				[
					{kind: "fact", expanded: "false", count: "2"},
					{kind: "episode", expanded: "false", count: "1"},
					{kind: "skill", expanded: "false", count: "1"},
				],
				"memories start folded by kind with counts"
			)
			assert.equal(folded.hasEspresso, false, "folded memories are not rendered until opened")
			await page.click('.profile-stage [data-memory-kind="fact"] .memory-group-toggle')
			await page.until(
				`document.querySelector('.profile-stage [data-memory-kind="fact"] .memory-group-toggle')?.getAttribute("aria-expanded") === "true" && document.querySelector('.profile-stage')?.textContent.includes("Likes black espresso")`,
				"unfolding Facts shows the facts"
			)
			// Live search filters across kinds and unfolds matching groups.
			await page.click('.profile-stage input[type="search"][aria-label="Search memories"]')
			await page.send("Input.insertText", {text: "deployment"})
			await page.until(
				`(() => {
					const gs = [...document.querySelectorAll(".profile-stage .memory-group")]
					return gs.length === 1 && gs[0].dataset.memoryKind === "episode" && gs[0].querySelector(".memory-group-toggle")?.getAttribute("aria-expanded") === "true" && gs[0].textContent.includes("deployment checklist")
				})()`,
				"searching memories filters to matching kind and unfolds it"
			)
			await page.eval(`(() => { const i = document.querySelector('.profile-stage input[type="search"][aria-label="Search memories"]'); i.value = ""; i.dispatchEvent(new Event("input", {bubbles: true})) })()`)
			// Clearing it folds back what the search unfolded, and keeps open what one unfolded oneself (Facts, above).
			await page.until(
				`document.querySelectorAll(".profile-stage .memory-group").length === 3 && [...document.querySelectorAll(".profile-stage .memory-group")].every((g) => g.querySelector(".memory-group-toggle")?.getAttribute("aria-expanded") === String(g.dataset.memoryKind === "fact"))`,
				"clearing the search folds back what it unfolded, Facts kept open"
			)
			// A replaced proposal card shows Replaced + a jump button to the newer card, and the newer card shows its clash note.
			await page.eval(`sessionStorage.setItem("e2e-replaced-cards", "1")`)
			await reload()
			await toChannel()
			await page.until(`!!document.querySelector('[data-message="propcard0001"] .pull-card') && !!document.querySelector('[data-message="propcard0002"] .pull-card')`, "both proposal cards")
			const cardsInfo = await page.eval(`(() => {
				const oldCard = document.querySelector('[data-message="propcard0001"] .pull-card')
				const newCard = document.querySelector('[data-message="propcard0002"] .pull-card')
				return {
					oldState: oldCard.querySelector(".pull-state")?.textContent?.trim(),
					oldText: oldCard.textContent,
					oldButtons: [...oldCard.querySelectorAll("button.btn")].map((b) => b.textContent.trim()),
					newState: newCard.querySelector(".pull-state")?.textContent?.trim(),
					newText: newCard.textContent,
					newButtons: [...newCard.querySelectorAll("button.btn")].map((b) => b.textContent.trim()),
				}
			})()`)
			assert.equal(cardsInfo.oldState, "Replaced", "replaced card shows Replaced badge")
			assert.ok(cardsInfo.oldText.includes("Replaced by a newer proposal for AGENTS.md; where the two clashed, the newer one stands."), "replaced card notes clash")
			assert.deepEqual(cardsInfo.oldButtons, ["Open the newer proposal"], "replaced card has only the jump button")
			assert.equal(cardsInfo.newState, "Waiting", "newer card waits")
			assert.ok(cardsInfo.newText.includes("Replaces an earlier waiting proposal for this file; where the two clashed, this one stands."), "newer card notes clash")
			assert.deepEqual(cardsInfo.newButtons, ["Approve", "Deny"], "newer card has Approve and Deny")
			// (The conversation settles its initial scroll 160 ms after mount before a real click.)
			await sleep(250)
			await page.click('[data-message="propcard0001"] .pull-card button.btn')
			await page.until(`document.querySelector('[data-message="propcard0002"]')?.classList.contains("lit")`, "clicking Open the newer proposal lights up the newer card")
			// The waiting proposal is not among the messages by its moment but docked at the very end, above the box.
			assert.ok(await page.eval(`!!document.querySelector('.requests-dock [data-message="propcard0002"]') && !document.querySelector('.requests-dock [data-message="propcard0001"]')`), "only the waiting proposal is docked")
			// An agent's questions, posted an hour ago, wait at the end of the conversation: its prepared answers picked
			// (each pick kept as it is made, the one picked earlier shown again), sent once every question has one, and
			// then answered, for everyone it was asked of, back in its place among the messages.
			await page.eval(`sessionStorage.removeItem("e2e-replaced-cards"); sessionStorage.setItem("e2e-question-card", "1")`)
			await reload()
			await toChannel()
			const dockCard = '.requests-dock [data-message="qcard0000001"] .pull-card'
			await page.until(`!!document.querySelector(${JSON.stringify(dockCard)})`, "the questions' card, docked")
			const docked = await page.eval(`(() => {
				const dock = document.querySelector(".requests-dock")
				const rows = [...document.querySelectorAll("[data-message]")]
				const card = document.querySelector(${JSON.stringify(dockCard)})
				return {
					last: rows[rows.length - 1]?.dataset.message,
					afterEverything: rows.filter((r) => !dock.contains(r)).every((r) => r.compareDocumentPosition(dock) & Node.DOCUMENT_POSITION_FOLLOWING),
					once: document.querySelectorAll('[data-message="qcard0000001"]').length,
					state: card.querySelector(".pull-state")?.textContent?.trim(),
					pressed: [...card.querySelectorAll(".answer-choices .btn-option")].map((b) => b.getAttribute("aria-pressed")),
					send: card.querySelector("button.btn-primary")?.disabled,
					text: card.textContent,
				}
			})()`)
			assert.equal(docked.last, "qcard0000001", "the waiting card is the conversation's last row")
			assert.ok(docked.afterEverything, "the dock comes after every message")
			assert.equal(docked.once, 1, "the card shows once, docked, not also at its moment")
			assert.equal(docked.state, "Waiting")
			assert.deepEqual(docked.pressed, ["false", "false", "false", "false", "true", "false"], "the pick kept earlier shows again: the recommended answer, picked to start with")
			assert.equal(docked.send, true, "Send waits until every question has an answer")
			assert.ok(docked.text.includes("Waiting for Ada Lovelace and Bo Builder."), "it says whom it waits for")
			// Its state's tag stands alone in its top-left corner, the title below it; its answers line up, one under
			// another, each the card's width, a long one wrapping inside its own shape; and the one its agent
			// recommends says so. The same at a phone's width.
			const laidOut = async (width) => page.eval(`(() => {
				const card = document.querySelector(${JSON.stringify(dockCard)})
				card.style.width = ${JSON.stringify(width)}
				const box = (e) => e.getBoundingClientRect()
				const c = box(card), pill = box(card.querySelector(".card-head > .pull-state")), title = box(card.querySelector(".card-head > .card-title"))
				const buttons = [...card.querySelectorAll(".answer-choices .btn-option")]
				const options = buttons.map(box)
				const long = buttons.find((b) => b.textContent.includes("every table"))
				const recommended = buttons.filter((b) => b.querySelector(".pull-state"))
				const said = {
					pillAbove: pill.bottom <= title.top + 0.5,
					pillCorner: Math.abs(pill.left - c.left - parseFloat(getComputedStyle(card).paddingLeft)) < 1,
					edges: options.every((o) => Math.abs(o.left - options[0].left) < 1 && Math.abs(o.right - options[0].right) < 1),
					inside: options.every((o) => o.left >= c.left - 0.5 && o.right <= c.right + 0.5) && card.scrollWidth <= card.clientWidth,
					lines: Math.round((box(long).height - parseFloat(getComputedStyle(long).paddingTop) - parseFloat(getComputedStyle(long).paddingBottom)) / parseFloat(getComputedStyle(long).lineHeight)),
					recommended: recommended.map((b) => [b.querySelector("span.min-w-0").textContent.trim(), b.querySelector(".pull-state").textContent.trim()]),
				}
				card.style.width = ""
				return said
			})()`)
			for (const width of ["", "300px"]) {
				const said = await laidOut(width)
				assert.ok(said.pillAbove && said.pillCorner, `the state's tag alone in the top-left corner, above the title (${width || "wide"}): ${JSON.stringify(said)}`)
				assert.ok(said.edges && said.inside, `the answers line up inside the card (${width || "wide"}): ${JSON.stringify(said)}`)
				assert.ok(said.lines >= 2, `a long answer wraps onto several lines (${width || "wide"}): ${said.lines}`)
				assert.deepEqual(said.recommended, [["The heads", "Recommended"]], "the recommended answer is marked")
			}
			await sleep(250)
			await mark(`${dockCard} .answer-choices .btn-option`, "Markdown", "choice")
			await page.click('[data-e2e="choice"]')
			await page.until(`document.querySelector(${JSON.stringify(dockCard)}).querySelector("button.btn-primary")?.disabled === false`, "Send, once each question has an answer")
			// (Three quick picks of one question while the server is slow: sent one at a time, the latest last.)
			await mark(`${dockCard} .answer-choices .btn-option`, "The team", "choice")
			await page.click('[data-e2e="choice"]')
			await mark(`${dockCard} .answer-choices .btn-option`, "Only me", "choice")
			await page.click('[data-e2e="choice"]')
			// (Its words alone: the recommended answer carries its mark beside them.)
			await mark(`${dockCard} .answer-choices .btn-option > span.min-w-0`, "The heads", "choice")
			await page.click('[data-e2e="choice"]')
			assert.deepEqual(
				await page.eval(`[...document.querySelectorAll(${JSON.stringify(dockCard + " .answer-choices .btn-option")})].map((b) => b.getAttribute("aria-pressed"))`),
				["false", "true", "false", "true", "false", "true"],
				"each pick shows at once, before the server takes it",
			)
			await page.until(
				`(() => { const p = JSON.parse(sessionStorage.getItem("e2e-picks") || "[]"); const l = p[p.length - 1]; return !JSON.parse(sessionStorage.getItem("e2e-picks-flying") || "[]").length && l?.question === 1 && JSON.stringify(l.picked) === "[0,2]" })()`,
				"each pick kept as it is made, the latest last",
			)
			const picks = await page.eval(`JSON.parse(sessionStorage.getItem("e2e-picks"))`)
			assert.deepEqual(picks.slice(0, 2), [{question: 0, picked: [1]}, {question: 1, picked: [0, 1]}], "a single answer replaces, several add")
			assert.ok(picks.length <= 4, "no pick sent twice")
			assert.equal(await page.eval(`sessionStorage.getItem("e2e-picks-overlap")`), null, "never two picks of one question on their way at once")
			assert.deepEqual(
				await page.eval(`[...document.querySelectorAll(${JSON.stringify(dockCard + " .answer-choices .btn-option")})].map((b) => b.getAttribute("aria-pressed"))`),
				["false", "true", "false", "true", "false", "true"],
				"the server's answers to earlier picks leave the latest showing",
			)
			await page.click(`${dockCard} button.btn-primary`)
			await page.until(`!!sessionStorage.getItem("e2e-answers") && !document.querySelector(".requests-dock [data-message]")`, "the answers sent, and the dock empty")
			assert.deepEqual(await page.eval(`JSON.parse(sessionStorage.getItem("e2e-answers"))`), {answers: [[1], [0, 2]]})
			await page.until(`document.querySelector('[data-message="qcard0000001"] .pull-state')?.textContent.trim() === "Answered"`, "the card answered, in its place")
			const settled = await page.eval(`(() => {
				const card = document.querySelector('[data-message="qcard0000001"] .pull-card')
				return {
					text: card.textContent,
					pressed: [...card.querySelectorAll(".answer-choices .btn-option")].map((b) => b.getAttribute("aria-pressed")),
					disabled: [...card.querySelectorAll(".answer-choices .btn-option")].every((b) => b.disabled),
					send: !!card.querySelector("button.btn-primary"),
				}
			})()`)
			assert.ok(settled.text.includes("Answered by Ada Lovelace"), "it says who answered")
			assert.deepEqual(settled.pressed, ["false", "true", "false", "true", "false", "true"], "and what was picked")
			assert.ok(settled.disabled && !settled.send, "an answered card takes no more picks")
			// A card is a message: a head deletes one still waiting as any message, asked first in words that say its
			// request is withdrawn; then it waits on no one, and a copy someone replied to shows so. (The server stands in
			// here, as for the answers: what it does with a card deleted is in its own tests; this is how the page asks and
			// shows it.)
			await page.eval(`sessionStorage.removeItem("e2e-question-answered"); sessionStorage.removeItem("e2e-picks")`)
			await reload()
			await page.until(`!!document.querySelector(${JSON.stringify(dockCard)})`, "the questions' card, docked again")
			await page.eval(`window.confirm = (asked) => { window.e2eAsked = asked; return true }`)
			// (A headless browser says it cannot hover: the page loaded again is made to, as a computer with a mouse. The
			// mouse rests where its Delete button shows first: the card shows its tools under it, and the press then lands
			// on the button, never on what is under the tools while they are hidden.)
			await page.eval(HOVERING)
			await page.hover(`.requests-dock [data-message="qcard0000001"] button[aria-label="Delete"]`)
			await page.click(`.requests-dock [data-message="qcard0000001"] button[aria-label="Delete"]`)
			await page.until(`!!sessionStorage.getItem("e2e-question-withdrawn")`, "the card deleted")
			assert.ok((await page.eval(`window.e2eAsked`)).startsWith("Delete this card? Its request is withdrawn"), "asked in a card's own words")
			await reload()
			await page.until(`document.querySelector('[data-message="qcard0000001"] .pull-state')?.textContent.trim() === "Withdrawn"`, "the copy that stays, withdrawn, in its place")
			const withdrawn = await page.eval(`(() => {
				const card = document.querySelector('[data-message="qcard0000001"] .pull-card')
				return {
					docked: !!document.querySelector(".requests-dock [data-message]"),
					text: card.textContent,
					choices: card.querySelectorAll(".answer-choices .btn-option").length,
					disabled: [...card.querySelectorAll(".answer-choices .btn-option")].every((b) => b.disabled),
					send: !!card.querySelector("button.btn-primary"),
				}
			})()`)
			assert.equal(withdrawn.choices, 6, "a withdrawn card still shows its questions' answers")
			assert.ok(!withdrawn.docked, "a withdrawn card is docked no more")
			assert.ok(withdrawn.text.includes("Withdrawn by Ada Lovelace"), `it says who withdrew it: ${withdrawn.text}`)
			assert.ok(withdrawn.disabled && !withdrawn.send, "a withdrawn card takes no picks")
		} finally {
			await page.eval(`sessionStorage.removeItem("e2e-agent"); sessionStorage.removeItem("e2e-agent-tabs"); sessionStorage.removeItem("e2e-replaced-cards"); for (const k of ["e2e-question-card", "e2e-question-answered", "e2e-question-withdrawn", "e2e-picks", "e2e-picks-flying", "e2e-picks-overlap", "e2e-answers"]) sessionStorage.removeItem(k)`)
			await reload()
		}
		await toChannel()
	})

	await test(page, "the server's settings show the tools, one turned off and on again, a key never sent back, and the agents at work at once", async () => {
		await page.click(".server-pill")
		await page.until(heading("Server"), "the server's view")
		// The admin's side, where the server's settings are.
		await mark("button, [role=radio], [role=tab]", "Admin", "server-admin")
		await page.click('[data-e2e="server-admin"]')
		await page.until(`!!document.querySelector('[data-tool="wrangler"] [role=switch]')`, "the Tools card")
		// Every tool shows; those Polybius needs say they are included, with no switch.
		const shown = await page.eval(`[...document.querySelectorAll("[data-tool]")].map((t) => t.dataset.tool)`)
		for (const name of ["node", "wrangler", "uv", "python", "rust", "trunk", "playwright", "claude", "ffmpeg", "tailscale"]) {
			assert.ok(shown.includes(name), `the Tools card has no ${name}: ${shown}`)
		}
		assert.equal(await page.eval(`!!document.querySelector('[data-tool="playwright"] [role=switch]')`), false, "a switch for Playwright, which is always on")
		// Turned off, the server keeps it off (no container started from then on is given it); then on again.
		const wranglerOn = async () => (await api(page, "GET", "/api/tools")).said?.tools?.find((t) => t.name === "wrangler")?.on
		for (const on of [false, true]) {
			await page.click('[data-tool="wrangler"] [role=switch]')
			await page.until(`document.querySelector('[data-tool="wrangler"] [role=switch]').getAttribute("aria-checked") === "${on}"`, `Wrangler ${on ? "on" : "off"}`)
			for (let i = 0; i < 50 && (await wranglerOn()) !== on; i++) await sleep(100)
			assert.equal(await wranglerOn(), on, `the server keeps Wrangler ${on ? "on" : "off"}`)
		}
		// One always on cannot be turned off.
		const refused = await api(page, "PUT", "/api/tools", {name: "playwright", on: false})
		assert.equal(refused.status, 400, "Playwright turned off")
		// A key given is never sent back: only its hint.
		const secret = "cf-example-token-0123456789"
		const {status, said} = await api(page, "PUT", "/api/tools", {name: "wrangler", key: secret})
		assert.equal(status, 200, `the key refused: ${JSON.stringify(said)}`)
		assert.ok(said.tools.find((t) => t.name === "wrangler").key_hint, "no hint of the key")
		assert.ok(!JSON.stringify(said).includes(secret) && !JSON.stringify((await api(page, "GET", "/api/tools")).said).includes(secret), "the key sent back")
		await api(page, "PUT", "/api/tools", {name: "wrangler", key: ""})
		// How many agents may be at work at once: Unlimited until set; A limit, starting at as many as are at work (one
		// at least), then any number typed in its field or stepped, kept by the server; and Unlimited again; nothing else
		// is taken.
		const atOnce = async () => (await api(page, "GET", "/api/agents/at-once")).said
		assert.equal((await atOnce()).limit ?? null, null, "a limit on the agents at work before any was set")
		const pickAtOnce = async (choice) => {
			await page.until(
				`(() => { const pill = [...document.querySelectorAll("button.menu-pill")].find((b) => b.getClientRects().length && (b.getAttribute("aria-label") || "").startsWith("Agents at work at once"));
					if (!pill) return null; pill.setAttribute("data-e2e", "at-once"); return true })()`,
				"the Agents at work card"
			)
			await page.click('[data-e2e="at-once"]')
			await mark("[role=option]", choice, `at-once-${choice}`)
			await page.click(`[data-e2e="at-once-${choice}"]`)
		}
		const keeps = async (limit, what) => {
			for (let i = 0; i < 50 && ((await atOnce()).limit ?? null) !== limit; i++) await sleep(100)
			assert.equal((await atOnce()).limit ?? null, limit, `the server keeps ${what}`)
		}
		await pickAtOnce("A limit")
		await keeps(Math.max(1, (await atOnce()).at_work), "a limit of as many as are at work")
		const field = `[role=group][aria-label="The limit of agents at work at once"] .stepper-value`
		await page.until(`!!document.querySelector(${JSON.stringify(field)})`, "the limit's field")
		await page.click(field)
		await page.eval(`(() => { const f = document.querySelector(${JSON.stringify(field)}); f.select() })()`)
		await page.send("Input.insertText", {text: "23"})
		await page.key("Enter", "Enter", 13)
		await keeps(23, "a limit typed, above any number a menu offered")
		await page.click(`[role=group][aria-label="The limit of agents at work at once"] .stepper-step[aria-label="One more"]`)
		await keeps(24, "a limit stepped up")
		await pickAtOnce("Unlimited")
		await keeps(null, "Unlimited again")
		assert.equal((await api(page, "PUT", "/api/agents/at-once", {limit: 0})).status, 400, "no agent at work at once taken")
		await blursFollowTheMethod(page)
		// Back to the conversation.
		await mark("a, button, [role=button], li", channel, "back-to-channel")
		await page.click('[data-e2e="back-to-channel"]')
		await page.until(`!!document.querySelector(".pbx-editor") && !document.querySelector(".pbx-editor").closest(".view-layer.away, [inert]")`, "the conversation again")
	})

	await test(page, "the settings change the mode and the language", async () => {
		// The stage's two blurs keep the conversation's heights in the settings, and the settings draw none of their own.
		const stageBlurs = `[...document.querySelectorAll(".main-area > .stage-blur")].map((b) => getComputedStyle(b).visibility === "hidden" ? 0 : Math.round(b.getBoundingClientRect().height))`
		const inChat = await page.eval(stageBlurs)
		assert.ok(inChat.length === 2 && inChat.every((h) => h > 0), `the stage's blurs in the conversation: ${inChat}`)
		await mark("button", "Settings", "settings")
		await page.click('[data-e2e="settings"]')
		await page.until(heading("Settings"), "the settings")
		await sleep(500)
		assert.deepEqual(await page.eval(stageBlurs), inChat, "the stage's blurs as high in the settings as in the conversation")
		assert.equal(await page.eval(`[...document.querySelectorAll(".main-area > .view-layer:not(.away) [data-blur]")].filter((f) => f.getClientRects().length).length`), 0, "a blur of the settings' own")
		for (const [mode, shown] of [["Dark", "dark"], ["Light", "light"]]) {
			await mark("button, [role=radio], [role=tab]", mode, `mode-${shown}`)
			await page.click(`[data-e2e="mode-${shown}"]`)
			await page.until(`document.documentElement.getAttribute("data-mode") === "${shown}"`, `the ${shown} mode`)
		}
		// A language chosen in its menu is kept on the account, and the page comes back in it, on the settings.
		const languageMenu = async (name) => {
			await page.until(
				`(() => { const pill = [...document.querySelectorAll("button.menu-pill")].find((b) => b.getClientRects().length && (b.getAttribute("aria-label") || "").startsWith(${JSON.stringify(name)}));
					if (!pill) return null; pill.setAttribute("data-e2e", "language"); return true })()`,
				`the ${name} menu`
			)
			await page.click('[data-e2e="language"]')
		}
		await languageMenu("Language")
		await mark("[role=option]", "Français", "french")
		await page.click('[data-e2e="french"]')
		await page.until(heading("Paramètres"), "the settings in French", 30_000)
		await languageMenu("Langue")
		await mark("[role=option]", "English", "english")
		await page.click('[data-e2e="english"]')
		await page.until(heading("Settings"), "the settings in English again", 30_000)
	})

	// The page's `fetch` answered "no one is signed in" (401) for the calls a rule names ({method, path}: a regular
	// expression of the address's path, in a workspace or not), as when the session ends under the open app (signed out
	// elsewhere, expired, or its cookie taken by another server on the host): each step ends it on the one call it
	// chooses, and nothing else meets it. A rule that `hold`s keeps its answer until the step lets it go (a call that
	// comes back late). The calls refused are told in `refused`.
	const refusing = (rules) =>
		page.eval(`(() => {
			const fake = (window.e2eFake ??= {open: window.fetch, rules: [], held: [], refused: []})
			fake.rules = ${JSON.stringify(rules)}
			window.fetch = function (input, init) {
				const request = input instanceof Request ? input : null
				const path = new URL(request ? request.url : String(input), location.href).pathname
				const method = (init?.method || request?.method || "GET").toUpperCase()
				const rule = fake.rules.find((r) => r.method === method && new RegExp(r.path).test(path))
				if (!rule) return fake.open.call(window, input, init)
				fake.refused.push(method + " " + path)
				const refusal = () => new Response(JSON.stringify({error: "No one is signed in."}), {status: 401, headers: {"content-type": "application/json"}})
				return rule.hold ? new Promise((done) => fake.held.push(() => done(refusal()))) : Promise.resolve(refusal())
			}
			return true
		})()`)
	const apiPath = (rest) => `^/api/(w/[^/]+/)?${rest}$`
	const signInShows = heading("Sign in to Polybius")
	const appAgain = `document.readyState === "complete" && !!document.querySelector("aside, nav") && !(${signInShows})`
	// The page loaded again, once its requests are done (one begun as it goes, cut short, WebKit says as an error of the
	// page), and waited for until it is a new one (Chromium's reload answers as soon as it starts): the app in it, and
	// `also`, if given.
	const reloaded = async (also = "true", what = "the app, loaded again") => {
		await page.until(`(window.e2eUnderWay || []).length === 0`, "the page's requests done", 20_000)
		await page.eval(`window.e2eOld = true`)
		await page.send("Page.reload")
		await page.until(`!window.e2eOld && ${appAgain} && (${also})`, what, LOAD_MS)
	}
	// The sign-in shown, the person signs in again: on this page with their passkey where the browser has one to give
	// (Chromium's made-up authenticator), else by loading the page again with their session (the step's stand-in: the
	// session never really ended).
	const signInAgain = async () => {
		await page.until(signInShows, "the sign-in", 10_000)
		// (The calls of the view the sign-in took away, sent as it went, meet the ended session too; then nothing is refused.)
		await sleep(500)
		await page.eval(`window.e2eFake ? ((window.e2eFake.rules = []), true) : true`)
		if (ENGINE === "chromium") {
			await page.click('button[type="submit"]')
			await page.until(appAgain, "the app, signed in again", LOAD_MS)
		} else await reloaded("true", "the app, signed in again")
	}
	const unfaked = () => page.eval(`(() => { const fake = window.e2eFake; if (fake) { window.fetch = fake.open; delete window.e2eFake } return true })()`)
	// The conversation of the test's channel, in sight.
	const inChannel = async (name) => {
		if (!(await page.eval(`!!document.querySelector(".pbx-editor") && document.querySelector(".pbx-editor").getClientRects().length > 0`))) {
			await mark("a, button, [role=button], li", channel, name)
			await page.click(`[data-e2e="${name}"]`)
		}
		await page.until(`!!document.querySelector(".pbx-editor")`, "the conversation's message box")
	}

	await test(page, "the session cookie is the server's port's, and a session that ends shows the sign-in at once", async () => {
		// Browsers send a host's cookies to every port: named after the port its address shows, the session cookie of a
		// server beside this one on the host (a test server beside the live one) is another. (No port shown, or the
		// default one: the name it always had, so the sessions open keep.)
		const {cookies} = await page.send("Network.getCookies", {urls: [site]})
		const port = new URL(site).port
		const named = cookies.filter((c) => c.name.startsWith("polybius_session")).map((c) => c.name)
		assert.deepEqual(named, [port === "" || port === "3500" ? "polybius_session" : `polybius_session_${port}`], "the session cookie's name")
		// The session ends under the open app, met by a call whose code says nothing of a failure (where the person
		// stands in their places, asked again as the page comes back in front): the sign-in shows at once all the same.
		await page.until(appAgain, "the app")
		await refusing([{method: "GET", path: apiPath("reads")}])
		// (Asked at most every two seconds: the page comes back in front until it is.)
		for (let tries = 0; tries < 20 && !(await page.eval(signInShows)); tries++) {
			await page.eval(`document.dispatchEvent(new Event("visibilitychange"))`)
			await sleep(500)
		}
		await page.until(signInShows, "the sign-in", 10_000)
		assert.ok((await page.eval(`window.e2eFake.refused`)).every((r) => /reads$/.test(r)), "only the chosen call was refused")
		await reloaded()
	})

	await test(page, "a session that ends while the live connection is down shows the sign-in", async () => {
		// The live connection, cut, cannot open again; the server says then that the session ended: the sign-in shows.
		// (The page's sockets, kept to close; the live one refused while `e2eRefuseLive` is set. Chromium runs a script
		// for new pages only once its page events are on, which an earlier step may not have done.)
		await page.send("Page.enable")
		await page.send("Page.addScriptToEvaluateOnNewDocument", {
			source: `if (sessionStorage.getItem("e2e-sockets")) {
				const Open = window.WebSocket
				window.e2eSockets = []
				window.WebSocket = class extends Open {
					constructor(url, protocols) {
						super(window.e2eRefuseLive ? String(url).replace("/live?", "/e2e-no-live?") : url, protocols)
						window.e2eSockets.push(this)
					}
				}
			}`,
		})
		await page.eval(`sessionStorage.setItem("e2e-sockets", "1")`)
		try {
			await reloaded(`(window.e2eSockets || []).some((s) => s.readyState === 1 && s.url.includes("/live?"))`, "the app, its live connection open")
			await refusing([{method: "GET", path: apiPath("session")}])
			await page.eval(`(() => { window.e2eRefuseLive = true; for (const s of window.e2eSockets) if (s.url.includes("/live?")) s.close(); return true })()`)
			await page.until(signInShows, "the sign-in", 20_000)
			assert.ok((await page.eval(`window.e2eFake.refused`)).every((r) => /session$/.test(r)), "only the chosen call was refused")
		} finally {
			await page.eval(`sessionStorage.removeItem("e2e-sockets")`).catch(() => {})
		}
		await reloaded()
	})

	await test(page, "a file the session's end refused stays in the box, and goes once the person signs in again", async () => {
		await inChannel("channel-upload")
		await page.until(`!document.querySelector(".pbx-editor .pbx-chip")`, "an empty message box")
		// (Chromium: a call asked before the session ended comes back refused after the person signed in again; it says
		// nothing of the session now, which stays.)
		const late = ENGINE === "chromium"
		if (late) {
			await refusing([{method: "GET", path: apiPath("reads"), hold: true}])
			for (let tries = 0; tries < 20 && !(await page.eval(`window.e2eFake.held.length`)); tries++) {
				await page.eval(`document.dispatchEvent(new Event("visibilitychange"))`)
				await sleep(500)
			}
			assert.ok(await page.eval(`window.e2eFake.held.length`), "a call held, asked before the session ended")
		}
		try {
			await refusing([{method: "POST", path: apiPath("uploads")}])
			const {root} = await page.send("DOM.getDocument", {depth: 0})
			const {nodeId} = await page.send("DOM.querySelector", {nodeId: root.nodeId, selector: 'input[type="file"][multiple]'})
			await page.send("DOM.setFileInputFiles", {nodeId, files: [picture]})
			await signInAgain()
			if (late) {
				await page.eval(`(() => { for (const go of window.e2eFake.held.splice(0)) go(); return true })()`)
				await sleep(1500)
				assert.ok(await page.eval(appAgain), "a call asked before the person signed in again signed them out")
			}
			await inChannel("channel-upload-again")
			await page.until(`(() => { const chip = document.querySelector(".pbx-editor .pbx-chip"); return !!chip && !chip.hasAttribute("data-pending") })()`, "the picture in the box, uploaded", 30_000)
		} finally {
			await unfaked()
		}
		// It sends as any other.
		await page.eval(`document.querySelector(".pbx-editor").focus()`)
		await page.key("Enter", "Enter", 13)
		await page.until(`!document.querySelector(".pbx-editor .pbx-chip")`, "the picture sent")
	})

	await test(page, "a note's words the session's end kept from saving come back and are saved once the person signs in again", async () => {
		const words = "Kept through the session's end."
		// (The note's own text to edit, not another; and in sight: a view kept but hidden says nothing.)
		const planText = `[...document.querySelectorAll("textarea.font-mono")].find((t) => t.value.startsWith("# Plan"))`
		const planShown = `[...document.querySelectorAll(".note-body h1"), ${planText}].some((e) => !!e && (e.tagName === "TEXTAREA" || e.textContent.trim() === "Plan") && e.getClientRects().length > 0)`
		const openPlan = async () => {
			await inChannel("channel-note")
			await page.eval(`window.dispatchEvent(new CustomEvent("polybius-open-note", {detail: ".polybius/Plan.md"}))`)
			await page.until(planShown, "the note Plan, open")
		}
		await openPlan()
		await mark("button", "Edit", "edit-plan")
		await page.click('[data-e2e="edit-plan"]')
		await page.until(`!!${planText}`, "the note's text to edit")
		await page.eval(`(() => { const t = ${planText}; t.focus(); t.setSelectionRange(t.value.length, t.value.length) })()`)
		try {
			await refusing([{method: "PUT", path: apiPath("channels/[a-z0-9]+/note")}])
			await page.send("Input.insertText", {text: `\n\n${words}`})
			await signInAgain()
			// (Signed in again on the page, the note shows again as it was; loaded again, the conversation may show
			// instead: the note is opened then.)
			await page.until(
				`${planShown} || (!!document.querySelector(".pbx-editor") && document.querySelector(".pbx-editor").getClientRects().length > 0)`,
				"the note or the conversation, signed in again",
				LOAD_MS
			)
			if (!(await page.eval(planShown))) await openPlan()
			await page.until(
				`(async () => { const note = await fetch("/api/channels/${channelId}/note?path=.polybius/Plan.md"); return note.ok && (await note.json()).content.includes(${JSON.stringify(words)}) })()`,
				"the words saved on the server",
				30_000
			)
			await page.until(`[...document.querySelectorAll(".note-body p")].some((p) => p.textContent.includes(${JSON.stringify(words)}))`, "the note shown with them")
		} finally {
			await unfaked()
		}
		await mark("button, [role=tab], [role=radio]", "Chat", "chat-after-note")
		await page.click('[data-e2e="chat-after-note"]')
		await page.until(`!!document.querySelector(".pbx-editor")`, "the conversation again")
	})

	// Last, as on a phone: a phone's screen, touch for a pointer (the message box types with Polybius's own keyboard
	// there), the app loaded again.
	await test(page, "on a phone, Polybius's keyboard types and sends", async () => {
		await page.send("Emulation.setDeviceMetricsOverride", {width: 390, height: 844, deviceScaleFactor: 2, mobile: true, screenWidth: 390, screenHeight: 844})
		await page.send("Emulation.setTouchEmulationEnabled", {enabled: true, maxTouchPoints: 5})
		await page.eval(`location.reload()`).catch(() => {})
		await page.until(`document.readyState === "complete" && matchMedia("(pointer: coarse) and (hover: none)").matches && !!document.querySelector("aside, nav")`, "the app on a phone", 30_000)
		// (A phone shows the conversations first, or the last one opened.)
		if (!(await page.eval(`!!document.querySelector(".pbx-editor")`))) {
			await mark("a, button, [role=button], li", channel, "channel-phone")
			await page.tap('[data-e2e="channel-phone"]')
		}
		await page.tap(".pbx-editor")
		await page.until(`(() => { const k = document.querySelector(".pkb"); return k && k.getClientRects().length > 0 && document.documentElement.classList.contains("own-keyboard-up") })()`, "Polybius's keyboard up")
		// The system's caret is hidden, in the accent's colour: iOS tints a selection with it, and a hidden black (`transparent`)
		// made a selection unseen on a dark theme.
		const caret = await page.eval(`(() => {
			const probe = document.createElement("i")
			probe.style.color = "rgb(" + getComputedStyle(document.documentElement).getPropertyValue("--accent").trim() + " / 0)"
			document.body.append(probe)
			const hidden = getComputedStyle(probe).color
			probe.remove()
			return {caret: getComputedStyle(document.querySelector(".pbx-editor")).caretColor, hidden}
		})()`)
		assert.equal(caret.caret, caret.hidden, "the hidden caret keeps the accent's colour")
		for (const letter of ["h", "i"]) await page.tap(`.pkb-key[aria-label="${letter}"], .pkb-key[aria-label="${letter.toUpperCase()}"]`)
		// (A sentence starts with a capital.)
		await page.until(`document.querySelector(".pbx-editor").textContent.includes("Hi")`, "the words typed in the box")
		// Two quick taps on the bar above the keyboard send. (Sent all four at once, not each after the browser's answer
		// to the one before: on a busy server, those answers alone could leave the taps further apart than a double
		// tap's 400 ms.)
		const bar = await page.still(".pkb-grip")
		const touches = ["touchStart", "touchEnd", "touchStart", "touchEnd"]
		await Promise.all(touches.map((type) => page.send("Input.dispatchTouchEvent", {type, touchPoints: type === "touchStart" ? [bar] : []})))
		await page.until(
			`!document.querySelector(".pbx-editor").textContent.includes("Hi") &&
				[...document.querySelectorAll("p, div")].some((e) => !e.closest(".pbx") && e.textContent.trim() === "Hi")`,
			"the message sent from the keyboard"
		)
	})

	// A finger's tap on a suggested word takes it as a click does, and the box keeps its focus, its caret after the word
	// and Polybius's keyboard up (the tap takes no focus).
	await test(page, "on a phone, a tap on a suggested word takes it, the keyboard staying up", async () => {
		await page.tap(".pbx-editor")
		await page.until(`document.documentElement.classList.contains("own-keyboard-up")`, "the keyboard up")
		for (const letter of ["s", "h"]) await page.tap(`.pkb-key[aria-label="${letter}"], .pkb-key[aria-label="${letter.toUpperCase()}"]`)
		const pill = `.composer-zone .pbx-suggest:not([hidden]) .pbx-suggest-pill[data-likeliest]`
		await page.until(`document.querySelector(${JSON.stringify(pill)})?.textContent === "Shall"`, "the word under way, finished, as a pill")
		await page.until(`document.querySelector(".composer-zone .pbx-suggest").getAnimations({subtree: true}).every((a) => a.playState === "finished")`, "the pills come in")
		await page.tap(pill)
		await page.until(`document.querySelector(".pbx-editor").textContent.replace(/\u00a0/g, " ") === "Shall "`, "the word taken, a space after it")
		const after = await page.eval(`(() => {
			const editor = document.querySelector(".pbx-editor")
			const selection = getSelection()
			const range = selection.rangeCount ? selection.getRangeAt(0) : null
			const end = range && range.collapsed && (() => { const r = document.createRange(); r.selectNodeContents(editor); r.setEnd(range.endContainer, range.endOffset); return r.toString().length })()
			return {focused: document.activeElement === editor, end, keyboard: document.documentElement.classList.contains("own-keyboard-up")}
		})()`)
		assert.deepEqual(after, {focused: true, end: 6, keyboard: true}, "the box keeps its focus, its caret after the word, and the keyboard")
		for (let i = 0; i < 6; i++) await page.tap('.pkb-key[aria-label="Delete"]')
		await page.until(`document.querySelector(".pbx-editor").textContent.trim() === ""`, "the box emptied")
	})

	// On the symbols and emoji sections, the categories sit between Shift and delete; when more than seven exist (emoji's
	// nine Unicode groups), the categories row itself swipes in a circle and tapping one jumps the main strip there.
	await test(page, "on a phone, the keyboard's categories jump the strip and swipe in a circle when wider than the row", async () => {
		await page.tap(".pbx-editor")
		await page.until(`document.documentElement.classList.contains("own-keyboard-up")`, "the keyboard up")
		await page.tap('.pkb-key[aria-label="Symbols"]')
		await page.until(`document.querySelector(".pkb-keys")?.dataset.layer === "symbols"`, "the symbols section")
		const symCats = await page.eval(`[...document.querySelectorAll('.pkb-key[data-kind="category"]')].map((b) => b.getAttribute("aria-label"))`)
		assert.deepEqual(symCats, ["Punctuation", "Maths", "Arrows", "Currencies", "Accented letters", "Signs"], "the symbols' categories")
		await page.tap('.pkb-key[aria-label="Arrows"]')
		await page.until(`document.querySelector('.pkb-key[aria-label="Arrows"]')?.hasAttribute("data-on")`, "Arrows lit")
		await page.tap('.pkb-key[aria-label="Emoji"]')
		await page.until(`document.querySelector(".pkb-keys")?.dataset.layer === "emoji" && !!document.querySelector(".pkb-cat-strip")`, "the emoji categories' looping strip")
		// Swipe the categories' strip right so Flags wraps into view from the end, then tap Flags.
		const catBox = await page.eval(`(() => { const r = document.querySelector(".pkb-cat-strip .pkb-strip-room").getBoundingClientRect(); return {x: r.left + r.width / 2, y: r.top + r.height / 2, step: r.width / 7} })()`)
		const catPosBefore = await page.eval(`document.querySelector(".pkb-cat-strip .pkb-strip-track").style.transform`)
		await page.send("Input.dispatchTouchEvent", {type: "touchStart", touchPoints: [{x: catBox.x, y: catBox.y}]})
		for (const dx of [12, 26, Math.round(catBox.step * 1.4)]) {
			await page.send("Input.dispatchTouchEvent", {type: "touchMove", touchPoints: [{x: catBox.x + dx, y: catBox.y}]})
			await sleep(25)
		}
		await sleep(120)
		await page.send("Input.dispatchTouchEvent", {type: "touchEnd", touchPoints: []})
		await page.until(
			`(() => { const el = document.querySelector(".pkb-cat-strip"); return el && !el.hasAttribute("data-moving") && el.querySelector(".pkb-strip-track").style.transform !== ${JSON.stringify(catPosBefore)} })()`,
			"the categories' strip swiped and settled"
		)
		await page.tap('.pkb-cat-strip .pkb-key[aria-label="Flags"]')
		await page.until(`document.querySelector('.pkb-cat-strip .pkb-key[aria-label="Flags"]')?.hasAttribute("data-on")`, "Flags lit after tap")
		// Active emoji category icon shows in full colour with no surrounding button pill; inactive icons stay grey. (Once
		// the tap's own tint has faded: a key pressed lights, then fades back.)
		await page.until(`!document.querySelector(".pkb-cat-strip .pkb-key[data-pressed]") && document.querySelector('.pkb-cat-strip .pkb-key[data-on] .pkb-face')?.getAnimations().length === 0`, "the tap's tint faded")
		const emojiCatLook = await page.eval(`(() => {
			const on = document.querySelector('.pkb-cat-strip .pkb-key[data-on] .pkb-face')
			const off = document.querySelector('.pkb-cat-strip .pkb-key:not([data-on]) .pkb-face')
			const onStyle = getComputedStyle(on)
			const offStyle = getComputedStyle(off)
			return {onBg: onStyle.backgroundColor, onFilter: onStyle.filter, offFilter: offStyle.filter}
		})()`)
		assert.equal(emojiCatLook.onBg, "rgba(0, 0, 0, 0)", "active emoji category has no surrounding button pill")
		assert.equal(emojiCatLook.onFilter, "none", "active emoji category shows in full colour")
		assert.ok(emojiCatLook.offFilter.includes("grayscale"), `inactive emoji category stays grey (${emojiCatLook.offFilter})`)
		await page.tap('.pkb-key[aria-label="Emoji"]')
		await page.tap('.pkb-key[aria-label="Symbols"]')
		await page.until(`document.querySelector(".pkb-keys")?.dataset.layer === "letters"`, "back to the letters")
		// Bottom row keeps Shift/Symbols and Delete/Emoji aligned while widening Space to 5× Return/Tab.
		const bottomGeom = await page.eval(`(() => {
			// (Plain numbers: a DOMRect comes back from the page empty.)
			const r = (sel) => {
				const {left, right, width} = document.querySelector(sel).getBoundingClientRect()
				return {left, right, width}
			}
			return {
				shift: r('.pkb-key[data-kind="shift"]'),
				del: r('.pkb-key[data-kind="backspace"]'),
				sym: r('.pkb-key[data-to="symbols"]'),
				space: r('.pkb-key[data-kind="space"]'),
				ret: r('.pkb-key[data-kind="return"]'),
				emoji: r('.pkb-key[data-to="emoji"]'),
			}
		})()`)
		assert.ok(bottomGeom.space.width > bottomGeom.ret.width * 4.2, `Space wider than Return: ${bottomGeom.space.width} vs ${bottomGeom.ret.width}`)
		assert.ok(Math.abs(bottomGeom.sym.right - bottomGeom.shift.right) < 2, "Symbols aligned under Shift")
		assert.ok(Math.abs(bottomGeom.emoji.left - bottomGeom.del.left) < 2, "Emoji aligned under Delete")
	})

	// On a touch screen a playing mark is a stop square beating softly, its bars never drawn; its beat rests while the
	// sidebar is closed, as the red dot's does (nothing shows them then).
	await test(page, "on a phone, a playing mark beats only while the sidebar shows it", async () => {
		// (The beat is a touch screen's, a screen without hover. Gecko and WebKit under Playwright cannot be made one:
		// in Chromium, a phone's page without it is a failure, never skipped.)
		if (!(await page.eval(`matchMedia("(hover: none)").matches`))) {
			if (ENGINE !== "chromium") throw new Unsupported("no touch screen's hover here")
			throw new Error("the phone's page has a mouse's hover")
		}
		const beat = `(() => { const m = document.querySelector(".side-row .play-mark"); m.classList.add("on"); const a = getComputedStyle(m).animationName; m.classList.remove("on"); return a })()`
		assert.equal(await page.eval(`!!document.querySelector(".sidebar-pane.closed")`), true, "the sidebar closed in the conversation")
		assert.equal(await page.eval(beat), "none", "the mark beats while the sidebar is closed")
		await page.eval(`document.querySelector(".sidebar-pane").classList.remove("closed")`)
		try {
			assert.equal(await page.eval(beat), "rec-mark-beat", "the mark's beat on a touch screen")
		} finally {
			await page.eval(`document.querySelector(".sidebar-pane").classList.add("closed")`)
		}
	})

	// (It stood partly under the blur, as if there were more to scroll to, and only sometimes: tried at several lengths
	// and with the server's answer coming before, during and after the box shrinks back.)
	await test(page, "on a phone, a message just sent stands whole above the box", async () => {
		await page.tap(".pbx-editor")
		await page.until(`document.documentElement.classList.contains("own-keyboard-up")`, "the keyboard up")
		let delay = 0
		let on = true
		const answers = (async () => {
			while (on) {
				const requestId = page.held.shift()
				if (!requestId) {
					await sleep(10)
					continue
				}
				const wait = delay
				sleep(wait).then(() => page.send("Fetch.continueRequest", {requestId}).catch(() => {}))
			}
		})()
		await page.send("Fetch.enable", {patterns: [{urlPattern: "*/messages"}]})
		const wrong = []
		try {
			let n = 0
			for (const length of [3, 30, 150]) {
				for (delay of [0, 120, 350, 800]) {
					const end = `end${n++}x`
					const words = [...Array.from({length}, (_, i) => `word${i}`), end].join(" ")
					await page.send("Input.insertText", {text: words})
					await page.until(`document.querySelector(".pbx-editor").textContent.includes(${JSON.stringify(end)})`, "the message in the box")
					const bar = await page.still(".pkb-grip")
					const touches = ["touchStart", "touchEnd", "touchStart", "touchEnd"]
					await Promise.all(touches.map((type) => page.send("Input.dispatchTouchEvent", {type, touchPoints: type === "touchStart" ? [bar] : []})))
					const placed = `(() => {
						const found = [...document.querySelectorAll(".message-body")].filter((e) => !e.closest(".pbx, [data-sending]") && e.textContent.includes(${JSON.stringify(end)})).at(-1)
						if (!found || document.querySelector("[data-sending], [data-gliding]")) return null
						if (document.querySelector(".pbx-editor").textContent.includes(${JSON.stringify(end)})) return null
						const blur = [...document.querySelectorAll(".menu-blur.lower")].find((e) => e.getClientRects().length > 0 && e.getBoundingClientRect().width > 0)
						return {message: found.getBoundingClientRect().bottom, box: document.querySelector(".pbx").getBoundingClientRect().top, blur: blur ? blur.getBoundingClientRect().top : null}
					})()`
					await page.until(placed, "the message sent, and the list settled", 30_000)
					await sleep(900)
					const {message, box, blur} = await page.eval(placed)
					const limit = Math.min(box, blur ?? box)
					if (message > limit + 1) wrong.push(`${length} words, answer after ${delay} ms: its end at ${message}, the blur at ${blur}, the box at ${box}`)
				}
			}
		} finally {
			on = false
			await answers
			for (const requestId of page.held.splice(0)) await page.send("Fetch.continueRequest", {requestId}).catch(() => {})
			await page.send("Fetch.disable")
		}
		assert.deepEqual(wrong, [], "each message stands whole above the box and its blur")
	})

	// (Tapped, a transcript brought up the system's keyboard; a terminal kept it on purpose.)
	await test(page, "on a phone, a transcript and a terminal type with Polybius's keyboard", async () => {
		const chip = ".pbx-editor .pbx-chip[data-voice]"
		const said = ".pbx-preview .voice-said-text[data-editable]"
		const text = `document.querySelector(${JSON.stringify(said)}).textContent`
		await page.tap(".pbx-record")
		await page.until(`!!document.querySelector(".pbx-rec-chip, .pbx-rec:not([hidden])")`, "the recording to start")
		await sleep(1500)
		await page.tap(".pbx-rec:not([hidden]), .pbx-record")
		await page.until(`!!document.querySelector(${JSON.stringify(chip)})`, "the voice message in the box", 30_000)
		await page.tap(`${chip} .pbx-voice-text`)
		await page.until(`!!document.querySelector(${JSON.stringify(said)})`, "its transcript", 30_000)
		await page.tap(said)
		await page.until(
			`(() => {
				const field = document.querySelector(${JSON.stringify(said)})
				return document.activeElement === field && field.getAttribute("inputmode") === "none" &&
					document.documentElement.classList.contains("own-keyboard-up")
			})()`,
			"Polybius's keyboard on the transcript"
		)
		// (Its scroller took a keyboard's height of room under it, a large empty space: the box rises on its own.)
		assert.equal(await page.eval(`document.querySelector(".pbx-preview .voice-said-scroll").hasAttribute("data-keyboard-room")`), false, "no keyboard's room under the transcript")
		// Wait for the keyboard slide animation to finish before measuring the word's screen coordinates.
		await page.until(`!document.documentElement.classList.contains("own-keyboard-moving")`, "Polybius's keyboard settled")
		await page.still(said)
		// Two quick taps on its first word select that word, and only it (an iPhone selected all that followed).
		const first = await page.eval(`(() => {
			const field = document.querySelector(${JSON.stringify(said)})
			const node = field.firstChild
			const word = node.data.match(/[\\p{L}\\p{N}]+/u)
			const range = document.createRange()
			range.setStart(node, word.index)
			range.setEnd(node, word.index + word[0].length)
			const box = range.getBoundingClientRect()
			return {x: box.left + box.width / 2, y: box.top + box.height / 2, word: word[0]}
		})()`)
		for (let i = 0; i < 2; i++) {
			await page.send("Input.dispatchTouchEvent", {type: "touchStart", touchPoints: [{x: first.x, y: first.y}]})
			await sleep(40)
			await page.send("Input.dispatchTouchEvent", {type: "touchEnd", touchPoints: []})
			await sleep(80)
		}
		await page.until(`getSelection().toString() === ${JSON.stringify(first.word)}`, `the word "${first.word}" alone selected`)
		await page.eval(`getSelection().collapseToEnd()`)
		const before = await page.eval(`${text}.length`)
		await page.tap('.pkb-key[aria-label="x"], .pkb-key[aria-label="X"]')
		await page.until(`${text}.length === ${before + 1} && /x/i.test(${text})`, "the key typed into the transcript")
		page.healthy()
		await page.eval(`(() => {
			const script = document.createElement("script")
			script.src = "/vendor/xterm/xterm.js"
			document.head.append(script)
		})()`)
		await page.until(`!!window.Terminal`, "xterm.js")
		await page.eval(`(() => {
			const host = document.createElement("div")
			host.id = "e2e-terminal"
			host.style = "position:fixed;inset:0 0 auto 0;height:120px;z-index:1"
			document.body.append(host)
			const terminal = new (window.Terminal.Terminal || window.Terminal)()
			terminal.open(host)
			const field = host.querySelector("textarea")
			window.e2eTyped = ""
			field.polybiusType = (data) => { window.e2eTyped += data }
			field.focus()
		})()`)
		await page.until(
			`document.querySelector("#e2e-terminal textarea").getAttribute("inputmode") === "none" &&
				document.activeElement === document.querySelector("#e2e-terminal textarea")`,
			"Polybius's keyboard on the terminal"
		)
		for (const letter of ["a", "b"]) await page.tap(`.pkb-key[aria-label="${letter}"], .pkb-key[aria-label="${letter.toUpperCase()}"]`)
		await page.until(`window.e2eTyped.toLowerCase() === "ab"`, "the keys sent to the terminal")
		await page.eval(`document.querySelector("#e2e-terminal").remove()`)
	})

	await test(page, "on a phone, the caret stays after the words typed, a voice message following below them", async () => {
		// (Only where the steps before made a phone of the page.)
		if (!(await page.eval(`matchMedia("(pointer: coarse) and (hover: none)").matches`))) throw new Unsupported("no phone's screen here")
		// (Focused as a tap beside the voice message it holds would, not on it.)
		await page.eval(`document.querySelector(".pbx-editor").focus()`)
		await page.until(`document.documentElement.classList.contains("own-keyboard-up")`, "Polybius's keyboard up")
		await caretBesideVoice(page, true)
	})

	await test(page, "on a phone, a voice message picked is never typed over by Polybius's keyboard", async () => {
		if (!(await page.eval(`matchMedia("(pointer: coarse) and (hover: none)").matches`))) throw new Unsupported("no phone's screen here")
		await page.until(`document.documentElement.classList.contains("own-keyboard-up")`, "Polybius's keyboard up")
		await typedBesidePicked(page, "tap")
	})

	await test(page, "on a phone, the unified sending bar works both up and retracted, and keyboard drag + voice tap work reliably", async () => {
		if (!(await page.eval(`matchMedia("(pointer: coarse) and (hover: none)").matches`))) throw new Unsupported("no phone's screen here")
		// Put text in the box while the keyboard is up: only the keyboard's bar shows (never both at once).
		await page.tap(".pbx-editor")
		await page.until(`document.documentElement.classList.contains("own-keyboard-up")`, "keyboard up")
		// (The steps before left a voice message in the box: all of it chosen, then erased with the keyboard's Delete, as
		// a person would, so that what is typed starts a sentence.)
		const editor = `document.querySelector(".pbx-editor")`
		for (let i = 0; i < 5 && (await page.eval(`${editor}.textContent.length || ${editor}.querySelectorAll(".pbx-chip").length`)) > 0; i++) {
			await page.eval(`(() => { const range = document.createRange(); range.selectNodeContents(${editor}); getSelection().removeAllRanges(); getSelection().addRange(range) })()`)
			await page.tap('.pkb-key[aria-label="Delete"]')
		}
		await page.until(`${editor}.textContent === "" && !${editor}.querySelector(".pbx-chip") && document.documentElement.classList.contains("own-keyboard-up")`, "the box emptied, the keyboard still up")
		for (const letter of ["o", "k"]) await page.tap(`.pkb-key[aria-label="${letter}"], .pkb-key[aria-label="${letter.toUpperCase()}"]`)
		await page.until(`document.querySelector(".pbx-editor").textContent.includes("Ok")`, "typed Ok")
		const upBars = await page.eval(`(() => {
			const gripLine = document.querySelector(".pkb-grip-line")
			const sendBar = document.querySelector(".pbx-sendbar")
			const g = gripLine?.getBoundingClientRect()
			const s = sendBar ? getComputedStyle(sendBar).display : "none"
			return {gripW: g ? Math.round(g.width) : 0, gripH: g ? Math.round(g.height) : 0, retractedDisplay: s}
		})()`)
		assert.deepEqual(upBars, {gripW: 56, gripH: 4, retractedDisplay: "none"}, "keyboard up shows one 56x4 sending bar and hides retracted bar")
		// Drag the keyboard down cleanly via its grip to retract it; then the single unified retracted sending bar appears.
		const grip = await page.still(".pkb-grip")
		await page.send("Input.dispatchTouchEvent", {type: "touchStart", touchPoints: [{x: grip.x, y: grip.y}]})
		for (const dy of [22, 60, 120, 180]) {
			await page.send("Input.dispatchTouchEvent", {type: "touchMove", touchPoints: [{x: grip.x, y: grip.y + dy}]})
			await sleep(20)
		}
		await page.send("Input.dispatchTouchEvent", {type: "touchEnd", touchPoints: []})
		await page.until(`!document.documentElement.classList.contains("own-keyboard")`, "keyboard retracted cleanly after drag")
		await page.until(`getComputedStyle(document.querySelector(".pbx-sendbar")).display !== "none"`, "retracted unified sending bar shown")
		const retractedBars = await page.eval(`(() => {
			const bar = document.querySelector(".pbx-sendbar")
			const line = document.querySelector(".pbx-sendbar-line")
			const br = bar.getBoundingClientRect()
			const lr = line.getBoundingClientRect()
			return {hitH: Math.round(br.height), lineW: Math.round(lr.width), lineH: Math.round(lr.height)}
		})()`)
		assert.deepEqual(retractedBars, {hitH: 28, lineW: 56, lineH: 4}, "retracted bar matches 56x4 pill with 28px touch zone")
		// Double-tap the retracted sending bar: sends the message cleanly.
		const sbar = await page.still(".pbx-sendbar")
		await Promise.all(
			["touchStart", "touchEnd", "touchStart", "touchEnd"].map((type) =>
				page.send("Input.dispatchTouchEvent", {type, touchPoints: type === "touchStart" ? [sbar] : []})
			)
		)
		await page.until(
			`!document.querySelector(".pbx-editor").textContent.trim() && [...document.querySelectorAll(".msg .message-body")].some((e) => e.textContent.trim() === "Ok")`,
			"message sent from retracted sending bar"
		)
		// Tapping a sent voice chip's transcript icon on phone opens its transcript menu on the first tap and closes on the second.
		if (await page.eval(`!!document.querySelector('.voice-chip[data-voice] [data-part="text"]')`)) {
			await page.tap('.voice-chip[data-voice] [data-part="text"]')
			await page.until(`(() => { const p = document.querySelector(".file-preview"); return p && !p.hidden && !!p.querySelector(".voice-said-text") })()`, "phone tap opened sent voice transcript")
			await page.tap('.voice-chip[data-voice] [data-part="text"]')
			await page.until(`document.querySelector(".file-preview")?.hidden !== false`, "second phone tap closed sent voice transcript")
		}
	})
}

// Ends the run now, with all it started (the server, the browsers): said so (`why`), as a failure.
function stopNow(why) {
	console.error(`FAIL ${why}${stepNow ? `, in the step "${stepNow}"` : ""}`)
	console.log(`${checks} passed, ${failures + 1} failed`)
	for (const cleanup of [...cleanups].reverse()) {
		try {
			cleanup()
		} catch {}
	}
	process.exit(1)
}

// Stopped from outside (a time limit, Ctrl-C): what it started goes too.
for (const signal of ["SIGTERM", "SIGINT", "SIGHUP"]) process.on(signal, () => stopNow(`stopped from outside (${signal})`))
// Its own time limit, its waits for a quiet machine left out.
if (RUN_AT_MOST_MS) {
	const limit = RUN_AT_MOST_MS >= 120_000 ? `${Math.round(RUN_AT_MOST_MS / 60000)} min` : `${RUN_AT_MOST_MS / 1000} s`
	deadline(RUN_AT_MOST_MS, () => stopNow(`the run in ${ENGINE} stopped answering after ${limit} (its waits for a quiet machine left out): stopped, with all it started`))
}

try {
	await main()
} catch (error) {
	failures++
	// (A new server that does not start is the version's fault, never the machine's.)
	if (!checks && !stopped && !error.message.startsWith("the server ")) unready = true
	console.error(`FAIL ${error.stack || error.message}`)
} finally {
	// (What the server said after the last step looked: a panic then fails the run too.)
	const panics = panicsIn(serverSaid().slice(serverHeard))
	if (panics.length) {
		failures++
		console.error(`FAIL the server panicked after the steps:\n  ${panics.join("\n  ")}`)
	}
	for (const cleanup of [...cleanups].reverse()) {
		try {
			cleanup()
		} catch {}
	}
}
console.log(`${checks} passed, ${failures} failed`)
process.exit(unready ? 2 : failures ? 1 : 0)
