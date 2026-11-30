// Scrolling stays in what actually scrolls (public/ui/scroll.js, with styles.css's `data-scroll-held` rules): in a
// headless Chrome, the wheel turned over an empty field, a choice of a few or a text as tall as its box scrolls the page
// around it; over a list with more than it shows, scrolled to its end, it stays in the list.
// node crates/web/tests/ui/scroll.test.mjs (Chrome for Testing's headless shell: target/e2e-browser, as the e2e test
// downloads it, or POLYBIUS_BROWSER).
import assert from "node:assert/strict"
import {spawn} from "node:child_process"
import {existsSync, mkdtempSync, readFileSync, rmSync} from "node:fs"
import {tmpdir} from "node:os"
import {join, resolve} from "node:path"
import {fileURLToPath} from "node:url"

const repo = resolve(fileURLToPath(new URL("../../../../", import.meta.url)))
const program = process.env.POLYBIUS_BROWSER || join(repo, "target/e2e-browser/chrome-headless-shell-linux64/chrome-headless-shell")
if (!existsSync(program)) {
	console.log("SKIP scroll: no headless Chrome (run the e2e test once, or set POLYBIUS_BROWSER)")
	process.exit(0)
}
const script = readFileSync(join(repo, "crates/web/public/ui/scroll.js"), "utf8")
const css = readFileSync(join(repo, "crates/web/styles.css"), "utf8")
const rules = css.match(/body \[data-scroll-held~="x"\] \{[^}]*\}\s*body \[data-scroll-held~="y"\] \{[^}]*\}/)?.[0]
assert.ok(rules, "styles.css holds the data-scroll-held rules")

const page = `<!doctype html><html><head><style>
html, body { margin: 0; height: 100%; overscroll-behavior: none; }
${rules}
#page { position: absolute; inset: 0; overflow-y: auto; }
#tall { height: 3000px; padding-top: 50px; }
.box { display: block; width: 300px; height: 80px; margin: 20px; }
#seg { overflow-x: auto; overflow-y: hidden; white-space: nowrap; }
#list { overflow-y: auto; }
#short { overflow-y: auto; }
</style></head><body><div id="page"><div id="tall">
<textarea id="bio" class="box"></textarea>
<div id="seg" class="box"><button>Automatic</button><button>English</button><button>French</button></div>
<div id="short" class="box">One line.</div>
<div id="list" class="box">${"<p>Line</p>".repeat(40)}</div>
</div></div><script type="module">${script}</script></body></html>`

const data = mkdtempSync(join(tmpdir(), "scroll-test-"))
const browser = spawn(program, ["--headless", "--remote-debugging-port=0", `--user-data-dir=${data}`, "--no-sandbox", "--disable-gpu", "--disable-dev-shm-usage", "--window-size=800,600", "about:blank"])
let failures = 0
let checks = 0
try {
	const endpoint = await new Promise((done, fail) => {
		let output = ""
		const timer = setTimeout(() => fail(new Error(`no browser:\n${output}`)), 20_000)
		browser.stderr.on("data", (chunk) => {
			output += chunk
			const found = output.match(/DevTools listening on (ws:\/\/\S+)/)
			if (found) {
				clearTimeout(timer)
				done(found[1])
			}
		})
	})
	const socket = new WebSocket(endpoint)
	await new Promise((done, fail) => ((socket.onopen = done), (socket.onerror = fail)))
	let next = 1
	const waiting = new Map()
	socket.onmessage = (event) => {
		const message = JSON.parse(event.data)
		const waiter = waiting.get(message.id)
		if (!waiter) return
		waiting.delete(message.id)
		message.error ? waiter.fail(new Error(message.error.message)) : waiter.done(message.result)
	}
	let session
	const send = (method, params = {}) =>
		new Promise((done, fail) => {
			const id = next++
			waiting.set(id, {done, fail})
			socket.send(JSON.stringify({id, method, params, sessionId: session}))
		})
	const {targetId} = await send("Target.createTarget", {url: "about:blank"})
	;({sessionId: session} = await send("Target.attachToTarget", {targetId, flatten: true}))
	await send("Page.enable")
	const {frameTree} = await send("Page.getFrameTree")
	await send("Page.setDocumentContent", {frameId: frameTree.frame.id, html: page})
	const value = async (expression) => (await send("Runtime.evaluate", {expression, returnByValue: true, awaitPromise: true})).result.value
	const sleep = (ms) => new Promise((done) => setTimeout(done, ms))
	await sleep(300)

	// The wheel turned down over `id` (its middle), the pointer moved there first: how far the page and it scrolled.
	async function wheel(id) {
		await value(`document.getElementById("page").scrollTop = 0`)
		const box = await value(`(() => { const r = document.getElementById("${id}").getBoundingClientRect(); return {x: r.x + r.width / 2, y: r.y + r.height / 2} })()`)
		await send("Input.dispatchMouseEvent", {type: "mouseMoved", x: box.x - 5, y: box.y})
		await send("Input.dispatchMouseEvent", {type: "mouseMoved", x: box.x, y: box.y})
		await sleep(50)
		for (let i = 0; i < 3; i++) {
			await send("Input.dispatchMouseEvent", {type: "mouseWheel", x: box.x, y: box.y, deltaX: 0, deltaY: 120})
			await sleep(80)
		}
		await sleep(300)
		return {page: await value(`document.getElementById("page").scrollTop`), own: await value(`document.getElementById("${id}").scrollTop`)}
	}

	const check = async (name, body) => {
		try {
			await body()
			checks++
		} catch (error) {
			failures++
			console.error(`FAIL ${name}\n  ${error.message}`)
		}
	}
	await check("an empty field lets the page scroll", async () => {
		const moved = await wheel("bio")
		assert.ok(moved.page > 0, JSON.stringify(moved))
	})
	await check("a choice of a few lets the page scroll", async () => {
		const moved = await wheel("seg")
		assert.ok(moved.page > 0, JSON.stringify(moved))
	})
	await check("a text as tall as its box lets the page scroll", async () => {
		const moved = await wheel("short")
		assert.ok(moved.page > 0, JSON.stringify(moved))
	})
	await check("a list with more holds the wheel at its end", async () => {
		await value(`document.getElementById("list").scrollTop = 1e6`)
		const moved = await wheel("list")
		assert.equal(moved.page, 0, JSON.stringify(moved))
		assert.equal(await value(`document.getElementById("list").getAttribute("data-scroll-held")`), "y")
	})
	await check("a field filled past its height holds the wheel too", async () => {
		await value(`(() => { const bio = document.getElementById("bio"); bio.focus(); bio.value = "Line\\n".repeat(40); bio.dispatchEvent(new Event("input", {bubbles: true})); bio.scrollTop = 1e6 })()`)
		const moved = await wheel("bio")
		assert.equal(moved.page, 0, JSON.stringify(moved))
	})
	socket.close()
} finally {
	// Its profile is removed only once it has gone: a browser still exiting writes in it.
	if (browser.exitCode === null && browser.signalCode === null) {
		const gone = new Promise((done) => browser.once("exit", done))
		browser.kill()
		await Promise.race([gone, new Promise((done) => setTimeout(done, 10_000))])
	}
	rmSync(data, {recursive: true, force: true, maxRetries: 5, retryDelay: 200})
}
console.log(`${checks} passed, ${failures} failed`)
process.exit(failures ? 1 : 0)
