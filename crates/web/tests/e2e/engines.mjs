// The browser test's page in another engine than Chromium: Gecko (Firefox), through Playwright, which drives it over
// its own protocol. The steps speak Chromium's DevTools protocol to their page (`page.send`); this page answers the part
// of it they use, in Playwright's words, so the same steps run in Gecko. What has no counterpart there (a virtual
// passkey, touch, the profiler and the trace, the layout counter, a phone's screen) is refused with `Unsupported`, and
// the steps that need it say so and leave it out in that engine.
//
//   POLYBIUS_E2E_ENGINE=firefox POLYBIUS_PLAYWRIGHT=<folder holding node_modules/playwright-core>
//
// Playwright is not a dependency of Polybius: it is looked for where `POLYBIUS_PLAYWRIGHT` says, with its browsers
// where `PLAYWRIGHT_BROWSERS_PATH` says (`npx playwright-core install firefox` puts them there).

import {createRequire} from "node:module"
import {join} from "node:path"

export class Unsupported extends Error {}

const sleep = (ms) => new Promise((done) => setTimeout(done, ms))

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

export class EnginePage {
	// A page of `browser` (Playwright's), signed in with `cookies` (as Chromium's `Storage.getCookies` gives them), at
	// 1280 by 800 as the Chromium pass's window.
	static async open(browser, cookies, site) {
		const context = await browser.newContext({viewport: {width: 1280, height: 800}})
		await context.addCookies(
			cookies.map((c) => ({name: c.name, value: c.value, domain: c.domain, path: c.path || "/", httpOnly: !!c.httpOnly, secure: !!c.secure, sameSite: c.sameSite === "Strict" ? "Strict" : c.sameSite === "None" ? "None" : "Lax"}))
		)
		const tab = await context.newPage()
		const page = new EnginePage(tab, context)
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
		this.console = []
		this.held = []
		this.target = null
		this.nodes = new Map()
		this.routes = []
		tab.on("console", (m) => {
			const text = m.text()
			this.console.push(`${m.type()}: ${text}`)
			if (text.includes("Polybius stopped")) this.crashes.push(text)
		})
		// (The browser's own word that a size observer's notices waited for the next frame is no error of the app's:
		// Chromium's pass never hears it, and WebKit says it where Gecko and Chromium keep quiet.)
		tab.on("pageerror", (e) => {
			if (/^ResizeObserver loop/.test(e.message)) return this.console.push(`note: ${e.message}`)
			this.crashes.push(e.stack || e.message)
		})
	}

	// The DevTools methods the steps use, done in this engine.
	async send(method, params = {}) {
		const tab = this.tab
		switch (method) {
			case "Runtime.enable":
			case "Performance.enable":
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
			case "Page.reload":
				await tab.reload()
				return {}
			case "Page.navigate":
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
				// (Held until let go, as Chromium's `Fetch.requestPaused`: each by an id.)
				for (const {urlPattern} of params.patterns || [{urlPattern: "*"}]) {
					const pattern = new RegExp("^" + urlPattern.split("*").map((p) => p.replace(/[.+?^${}()|[\]\\]/g, "\\$&")).join(".*") + "$")
					const handler = (route) => {
						const requestId = `r${Math.random().toString(36).slice(2)}`
						this.waiting ??= new Map()
						this.waiting.set(requestId, route)
						this.held.push(requestId)
					}
					await tab.route(pattern, handler)
					this.routes.push([pattern, handler])
				}
				return {}
			}
			case "Fetch.continueRequest": {
				const route = this.waiting?.get(params.requestId)
				this.waiting?.delete(params.requestId)
				if (route) await route.continue()
				return {}
			}
			case "Fetch.disable":
				for (const [pattern, handler] of this.routes.splice(0)) await tab.unroute(pattern, handler)
				for (const route of this.waiting?.values() || []) await route.continue().catch(() => {})
				this.waiting?.clear()
				return {}
			default:
				throw new Unsupported(`${method} has no counterpart in ${this.engine}`)
		}
	}

	async close() {
		await this.context.close().catch(() => {})
	}
}

// What a step that needs only Chromium says in another engine.
export async function onlyIn(page, what) {
	if (page instanceof EnginePage) {
		console.log(`  (left out in ${page.engine}: ${what})`)
		return true
	}
	return false
}

export {sleep}
