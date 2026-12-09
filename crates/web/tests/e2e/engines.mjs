// The browser test's page in another engine than Chromium: Gecko (Firefox) or WebKit, through Playwright, which drives
// each over its own protocol. The steps speak Chromium's DevTools protocol to their page (`page.send`); this page
// answers the part of it they use, in Playwright's words, so the same steps run in Gecko and WebKit. What has no
// counterpart there (a virtual passkey, touch, the profiler and the trace, the layout counter, a phone's screen) is
// refused with `Unsupported`, and the steps that need it say so and leave it out in that engine.
//
//   POLYBIUS_E2E_ENGINE=firefox|webkit POLYBIUS_PLAYWRIGHT=<folder holding node_modules/playwright-core>
//
// Playwright is not a dependency of Polybius: it is looked for where `POLYBIUS_PLAYWRIGHT` says, with its browsers
// where `PLAYWRIGHT_BROWSERS_PATH` says (`npx playwright-core install firefox webkit` puts them there).

import {createRequire} from "node:module"
import {join} from "node:path"

export class Unsupported extends Error {}

// `promise`, or a failure once `ms` have passed without its answer (`what` gave none): for what a stuck page or engine
// would never answer.
export function within(promise, ms, what) {
	let timer
	const lapsed = new Promise((_, fail) => (timer = setTimeout(() => fail(new Error(`${what} gave no answer in ${ms / 1000} s`)), ms)))
	return Promise.race([promise, lapsed]).finally(() => clearTimeout(timer))
}

// The longest one command to a page waits for its answer, in any engine (an evaluation awaited included): past it, it
// fails, naming the command, rather than holding its step until the step's limit, what went wrong before it lost
// (POLYBIUS_E2E_SEND_S, in seconds).
export const SEND_AT_MOST_MS = Number(process.env.POLYBIUS_E2E_SEND_S || 300) * 1000

// Playwright's module for `engine` ("firefox", "webkit").
export function engineOf(engine) {
	const folder = process.env.POLYBIUS_PLAYWRIGHT
	if (!folder) throw new Error(`the ${engine} pass needs POLYBIUS_PLAYWRIGHT: a folder with playwright-core installed`)
	const playwright = createRequire(join(folder, "package.json"))("playwright-core")
	const kind = playwright[engine]
	if (!kind) throw new Error(`Playwright has no engine "${engine}"`)
	return kind
}

// A key's DevTools modifiers (Alt 1, Control 2, Meta 4, Shift 8) as Playwright's key names.
const MODIFIERS = [
	[1, "Alt"],
	[2, "Control"],
	[4, "Meta"],
	[8, "Shift"],
]

// In the page: its `fetch` holds the requests to an address that one of `sources` (regular expressions) matches, each
// told by its id to `e2eHeld` (the test's), until `e2eHold.go(id)` lets it go on; `UNHOLD` lets every one go and puts
// the page's own `fetch` back.
const HOLD = (sources) => {
	const hold = (window.e2eHold ??= {open: window.fetch, patterns: [], waiting: new Map(), next: 0})
	hold.patterns.push(...sources.map((s) => new RegExp(s)))
	hold.go = (id) => {
		const go = hold.waiting.get(id)
		hold.waiting.delete(id)
		if (go) go()
	}
	window.fetch = function (input, init) {
		const url = new URL(input instanceof Request ? input.url : String(input), location.href).href
		if (!hold.patterns.some((p) => p.test(url))) return hold.open.call(this, input, init)
		const id = `p${hold.next++}`
		return new Promise((done) => {
			hold.waiting.set(id, () => done(hold.open.call(window, input, init)))
			window.e2eHeld(id)
		})
	}
}
const UNHOLD = () => {
	const hold = window.e2eHold
	if (!hold) return
	delete window.e2eHold
	window.fetch = hold.open
	for (const go of hold.waiting.values()) go()
}

// Run in each new page before its own scripts: the addresses of the page's `fetch` requests under way
// (`window.e2eUnderWay`, each address as many times as it is under way), told to the test as the page goes, whoever
// makes it go (the step, or the app itself: a new language, say), through `e2eLeaving`. The page's own word, as
// Playwright is not told of every request in every engine: WebKit shows it none that goes by the page's service worker.
// A request begun once the page is going (after `beforeunload`, the new page still on its way) WebKit refuses at
// once, long before `pagehide`: it is told as it fails, while the page can still tell it, not with those under way
// as the page goes, where it is no more (and the new page, slow to come, would tell it too late).
const UNDER_WAY = `(() => {
	const open = window.fetch, underWay = (window.e2eUnderWay = [])
	let leaving = false, hidden = false
	window.fetch = function (input, init) {
		const url = new URL(input instanceof Request ? input.url : String(input), location.href).href
		const begunLeaving = leaving
		underWay.push(url)
		const done = () => underWay.splice(underWay.indexOf(url), 1)
		const answer = open.call(this, input, init)
		answer.then(done, () => {
			done()
			if (begunLeaving && !hidden) window.e2eLeaving?.([url])
		})
		return answer
	}
	// (Kept in the tab's session as the page goes, a word to the test then being lost, and told by the next page: those
	// under way as it starts to go, when they are not cut short yet, and those begun since; those the test was told of
	// already, as the step left the page, are not kept again.)
	const less = (all, some) => {
		const taken = [...some]
		return all.filter((url) => (taken.includes(url) ? (taken.splice(taken.indexOf(url), 1), false) : true))
	}
	let going = []
	addEventListener("beforeunload", () => {
		leaving = true
		going = underWay.slice()
	})
	addEventListener("pagehide", () => {
		hidden = true
		const left = less([...going, ...less(underWay, going)], window.e2eTold || [])
		if (left.length) sessionStorage.setItem("e2e-left-behind", JSON.stringify(left))
	})
	const was = sessionStorage.getItem("e2e-left-behind")
	if (was) {
		sessionStorage.removeItem("e2e-left-behind")
		window.e2eLeaving?.(JSON.parse(was))
	}
})()`

// How long after the page went a request it left behind may still be heard of, in milliseconds: WebKit says it at
// times well after. And how long a request cut short waits to be found left behind, told by the next page.
const LEFT_BEHIND_MS = 60_000
const TOLD_WITHIN_MS = 5_000

export class EnginePage {
	// A page of `browser` (Playwright's), signed in with `cookies` (as Chromium's `Storage.getCookies` gives them), at
	// 1280 by 800 as the Chromium pass's window; `options`, more of its context's (Playwright's `newContext`).
	static async open(browser, cookies, site, options = {}) {
		const context = await browser.newContext({viewport: {width: 1280, height: 800}, ...options})
		await context.addCookies(
			cookies.map((c) => ({name: c.name, value: c.value, domain: c.domain, path: c.path || "/", httpOnly: !!c.httpOnly, secure: !!c.secure, sameSite: c.sameSite === "Strict" ? "Strict" : c.sameSite === "None" ? "None" : "Lax"}))
		)
		let page = null
		await context.exposeFunction("e2eLeaving", (urls) => page?.left(urls))
		await context.addInitScript(UNDER_WAY)
		const tab = await context.newPage()
		page = new EnginePage(tab, context)
		await tab.goto(site)
		// (Until the app has done loading, its workspace's data in and its address settled: a click while it starts,
		// on a busy machine, was lost.)
		await tab.waitForLoadState("networkidle").catch(() => {})
		return page
	}

	constructor(tab, context) {
		this.tab = tab
		this.context = context
		this.engine = context.browser()?.browserType().name() || "other"
		this.crashes = []
		// (Requests cut short, as WebKit said, that no page has said it left behind yet: each its address, its words
		// and when.)
		this.unexplained = []
		// (The requests the pages that went left behind: each its address, and when.)
		this.leftBehind = []
		this.console = []
		this.held = []
		this.nodes = new Map()
		this.routes = []
		this.scripts = 0
		tab.on("console", (m) => {
			const text = m.text()
			this.console.push(`${m.type()}: ${text}`)
			if (text.includes("Polybius stopped")) this.crashes.push(text)
		})
		tab.on("pageerror", (e) => {
			// (The browser's own word that a size observer's notices waited for the next frame is no error of the
			// app's: Chromium's pass never hears it, and WebKit says it where Gecko and Chromium keep quiet.)
			if (/^ResizeObserver loop/.test(e.message)) return this.console.push(`note: ${e.message}`)
			// (Nor is WebKit's word for a request a page left behind as it went: a reload or a new address cuts the
			// old page's requests short, and WebKit says each "cannot load … due to access control checks", as an error
			// of the page, where Gecko and Chromium keep quiet, at times long after. Only for a request that was under
			// way as a page went, in the minute after, each once: any other request cut short is the app's or the
			// server's failure. Its words are read whole, from the stack's first line or, with no stack, from its name
			// and message put together again: Playwright cuts WebKit's at its first colon, the address's ("http:"), and
			// drops the slash after it.)
			const said = e.stack ? String(e.stack).split("\n")[0] : `${e.name}:/${e.message}`
			const cut = /^Fetch API cannot load (\S+) due to access control checks/.exec(said)
			if (cut && !this.excuse(cut[1], said)) this.unexplained.push({url: cut[1], said: e.stack || said, at: Date.now()})
			else if (!cut) this.crashes.push(e.stack || e.message)
		})
	}

	// The requests `urls` a page left behind as it went; those already said cut short are excused.
	left(urls) {
		const at = Date.now()
		for (const url of urls) {
			const cut = this.unexplained.findIndex((u) => u.url === url)
			if (cut >= 0) this.console.push(`note (a page left it behind): ${this.unexplained.splice(cut, 1)[0].said.split("\n")[0]}`)
			else this.leftBehind.push({url, at})
		}
	}

	// Whether the request to `url`, cut short (WebKit's words `said`), was left behind by a page, each once.
	excuse(url, said) {
		this.leftBehind = this.leftBehind.filter((b) => Date.now() - b.at < LEFT_BEHIND_MS)
		const behind = this.leftBehind.findIndex((b) => b.url === url)
		if (behind < 0) return false
		this.leftBehind.splice(behind, 1)
		this.console.push(`note (a page left it behind): ${said}`)
		return true
	}

	// The crashes heard: a request cut short that no page said it left behind, in the moments it had to, is one.
	get crashes() {
		const late = this.unexplained.filter((u) => Date.now() - u.at >= TOLD_WITHIN_MS)
		this.unexplained = this.unexplained.filter((u) => !late.includes(u))
		this.heard.push(...late.map((u) => u.said))
		return this.heard
	}

	set crashes(crashes) {
		this.heard = crashes
	}

	// The page about to be left by the step: the requests under way are its, left behind (told here, before it goes,
	// rather than by the page as it goes, which might come late).
	async leave() {
		this.left(await this.tab.evaluate("(window.e2eTold = [...(window.e2eUnderWay || [])])").catch(() => []))
	}

	// The DevTools methods the steps use, done in this engine (each given `SEND_AT_MOST_MS`).
	send(method, params = {}) {
		return within(this.done(method, params), SEND_AT_MOST_MS, `${this.engine}'s ${method}`)
	}

	async done(method, params) {
		const tab = this.tab
		switch (method) {
			case "Runtime.enable":
			case "Performance.enable":
			case "Page.enable":
				return {}
			case "Runtime.evaluate": {
				try {
					return {result: {value: await tab.evaluate(params.expression)}}
				} catch (e) {
					return {exceptionDetails: {text: String(e.message || e)}}
				}
			}
			case "Input.insertText":
				await tab.keyboard.insertText(params.text)
				return {}
			case "Input.dispatchKeyEvent": {
				const held = MODIFIERS.filter(([bit]) => (params.modifiers || 0) & bit).map(([, name]) => name)
				// (A modifier is pressed by its place, `AltRight` say, as Playwright names them: its "AltGraph" is no key
				// Gecko takes, and the app tells the keys by their place.)
				const key = /^(Alt|AltGraph|Control|Shift|Meta)$/.test(params.key) && params.code ? params.code : params.key
				if (params.type === "keyDown" || params.type === "rawKeyDown") {
					for (const m of held) await tab.keyboard.down(m)
					await tab.keyboard.down(key)
				} else {
					await tab.keyboard.up(key)
					for (const m of held.reverse()) await tab.keyboard.up(m)
				}
				return {}
			}
			case "Input.dispatchMouseEvent": {
				if (params.type === "mouseMoved") await tab.mouse.move(params.x, params.y)
				else if (params.type === "mousePressed") {
					await tab.mouse.move(params.x, params.y)
					await tab.mouse.down()
				} else if (params.type === "mouseReleased") {
					await tab.mouse.move(params.x, params.y)
					await tab.mouse.up()
				} else if (params.type === "mouseWheel") await tab.mouse.wheel(params.deltaX || 0, params.deltaY || 0)
				return {}
			}
			case "Page.addScriptToEvaluateOnNewDocument":
				await this.context.addInitScript(params.source)
				return {identifier: String(++this.scripts)}
			case "Page.reload":
				await this.leave()
				await tab.reload()
				return {}
			case "Page.navigate":
				await this.leave()
				await tab.goto(params.url)
				return {}
			case "Page.captureScreenshot":
				return {data: (await tab.screenshot()).toString("base64")}
			case "DOM.getDocument":
				return {root: {nodeId: 0}}
			case "DOM.querySelector": {
				const nodeId = this.nodes.size + 1
				this.nodes.set(nodeId, params.selector)
				return {nodeId}
			}
			case "DOM.setFileInputFiles":
				await tab.setInputFiles(this.nodes.get(params.nodeId), params.files)
				return {}
			case "Fetch.enable": {
				// (Held until let go, as Chromium's `Fetch.requestPaused`: each by an id, let go by `go`.)
				this.waiting ??= new Map()
				const hold = (go) => {
					const requestId = `r${Math.random().toString(36).slice(2)}`
					this.waiting.set(requestId, go)
					this.held.push(requestId)
				}
				const patterns = (params.patterns || [{urlPattern: "*"}]).map(
					({urlPattern}) => new RegExp("^" + urlPattern.split("*").map((p) => p.replace(/[.+?^${}()|[\]\\]/g, "\\$&")).join(".*") + "$")
				)
				// (WebKit never shows Playwright a request that went by the page's service worker, even one it let through
				// untouched, as Polybius's does every request but a GET of the app's own files: while a service worker
				// holds the page there, the page's own `fetch` holds the requests instead, where the app makes them.)
				if (this.engine === "webkit" && (await tab.evaluate("!!navigator.serviceWorker?.controller"))) {
					if (!this.holding) {
						await tab.exposeFunction("e2eHeld", (id) => hold(() => tab.evaluate(`window.e2eHold?.go(${JSON.stringify(id)})`)))
						this.holding = true
					}
					await tab.evaluate(HOLD, patterns.map((p) => p.source))
					return {}
				}
				for (const pattern of patterns) {
					const handler = (route) => hold(() => route.continue())
					await tab.route(pattern, handler)
					this.routes.push([pattern, handler])
				}
				return {}
			}
			case "Fetch.continueRequest": {
				const go = this.waiting?.get(params.requestId)
				this.waiting?.delete(params.requestId)
				if (go) await go()
				return {}
			}
			case "Network.getCookies":
				return {cookies: await this.context.cookies(params.urls)}
			case "Fetch.disable":
				for (const [pattern, handler] of this.routes.splice(0)) await tab.unroute(pattern, handler)
				for (const go of this.waiting?.values() || []) await go().catch(() => {})
				this.waiting?.clear()
				await tab.evaluate(UNHOLD).catch(() => {})
				return {}
			default:
				throw new Unsupported(`${method} has no counterpart in ${this.engine}`)
		}
	}

	async close() {
		await this.context.close().catch(() => {})
	}
}
