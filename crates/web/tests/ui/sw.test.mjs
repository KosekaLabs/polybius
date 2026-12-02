// The service worker (public/sw.js) answers the page first and keeps its copies afterwards: a copy that cannot be kept
// (the device's storage full, a browser that keeps nothing) never fails what was asked, so a second page or a reload
// still loads. node crates/web/tests/ui/sw.test.mjs
import assert from "node:assert/strict"
import fs from "node:fs"
import vm from "node:vm"

let checks = 0
let failures = 0
async function test(name, body) {
	try {
		await body()
		checks++
	} catch (error) {
		failures++
		console.error(`FAIL ${name}\n  ${(error.stack || error.message).split("\n").slice(0, 5).join("\n  ")}`)
	}
}

const source = fs.readFileSync(new URL("../../public/sw.js", import.meta.url), "utf8")
const ORIGIN = "https://polybius.test"

// A worker loaded with a cache whose `put` does what `put` says (a function of the request), and a network answering
// every request with its path.
function worker({put = async () => {}, open = null} = {}) {
	const listeners = {}
	const kept = new Map()
	const cache = {
		match: async (request) => kept.get(typeof request === "string" ? request : new URL(request.url).pathname),
		put: async (request, response) => {
			await put(request)
			kept.set(typeof request === "string" ? request : new URL(request.url).pathname, response)
		},
		keys: async () => [...kept.keys()].map((path) => ({url: ORIGIN + path})),
		delete: async (key) => kept.delete(new URL(key.url).pathname),
	}
	const fetched = []
	const context = {
		self: {
			location: {origin: ORIGIN},
			addEventListener: (type, listener) => (listeners[type] = listener),
			skipWaiting() {},
			clients: {claim: async () => {}},
		},
		caches: {open: open || (async () => cache), keys: async () => []},
		fetch: async (request) => {
			const path = new URL(request.url).pathname
			fetched.push(path)
			return new Response(path === "/" ? '<script src="/app-0123456789abcdef.js"></script>' : `body of ${path}`, {
				status: 200,
				headers: {"content-type": "text/plain"},
			})
		},
		Response,
		URL,
		Set,
		Map,
	}
	vm.runInNewContext(source, context)
	// A page's request: the answer the worker gives, and what it keeps the worker alive for after.
	function dispatch(path, mode = "no-cors") {
		const request = {method: "GET", url: ORIGIN + path, mode}
		let answer = null
		const later = []
		listeners.fetch({request, respondWith: (p) => (answer = p), waitUntil: (p) => later.push(p)})
		assert.ok(answer, `the worker answers ${path}`)
		return {answer, later}
	}
	// What a page asks: the answer (or its failure), once every copy kept after is settled, none of them failing.
	async function ask(path, mode) {
		const {answer, later} = dispatch(path, mode)
		const response = await answer
		const results = await Promise.allSettled(later)
		assert.ok(results.every((r) => r.status === "fulfilled"), "what it keeps after never fails")
		return response
	}
	return {ask, dispatch, kept, fetched}
}

// (The `Response` of the test needs its type, as a same-origin answer has.)
Object.defineProperty(Response.prototype, "type", {get: () => "basic", configurable: true})

await test("a build's file comes from the network, and is kept for next time", async () => {
	const w = worker()
	const response = await w.ask("/app-0123456789abcdef_bg.wasm")
	assert.equal(await response.text(), "body of /app-0123456789abcdef_bg.wasm")
	assert.ok(w.kept.has("/app-0123456789abcdef_bg.wasm"))
	await w.ask("/app-0123456789abcdef_bg.wasm")
	assert.deepEqual(w.fetched, ["/app-0123456789abcdef_bg.wasm"], "the second time from the copy")
})

await test("a copy the device cannot keep still answers the page, again and again", async () => {
	const w = worker({put: async () => Promise.reject(new DOMException("Quota exceeded", "QuotaExceededError"))})
	for (const time of [1, 2]) {
		const response = await w.ask("/app-0123456789abcdef_bg.wasm")
		assert.equal(await response.text(), "body of /app-0123456789abcdef_bg.wasm", `load ${time}`)
	}
	assert.equal((await w.ask("/fonts/sans.woff2")).status, 200)
	assert.equal((await w.ask("/icons/mark-192.png")).status, 200)
	const page = await w.ask("/", "navigate")
	assert.match(await page.text(), /app-0123456789abcdef/)
	assert.equal(w.kept.size, 0)
})

await test("a copy kept slowly never holds the answer up", async () => {
	let release
	const w = worker({put: () => new Promise((resolve) => (release = resolve))})
	const {answer, later} = w.dispatch("/app-0123456789abcdef.js")
	const response = await answer
	assert.equal(await response.text(), "body of /app-0123456789abcdef.js", "answered while the copy is still being kept")
	assert.equal(later.length, 1, "the worker is kept alive until the copy is in")
	assert.ok(release, "the copy is being kept")
	release()
	await Promise.all(later)
	assert.ok(w.kept.has("/app-0123456789abcdef.js"))
})

await test("a browser that gives no cache: everything from the network", async () => {
	const w = worker({open: async () => Promise.reject(new Error("no storage"))})
	assert.equal(await (await w.ask("/app-0123456789abcdef.js")).text(), "body of /app-0123456789abcdef.js")
	assert.equal((await w.ask("/", "navigate")).status, 200)
})

console.log(`${checks} passed, ${failures} failed`)
process.exit(failures ? 1 : 0)
