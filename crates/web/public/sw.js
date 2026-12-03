// The service worker: it makes the app installable (a PWA needs one), keeps the app's own files on the device so it
// starts without waiting for the network, and shows the notifications the server pushes (a direct message, a mention,
// a reply in a thread), opening the conversation they come from when one is tapped.
//
// What it keeps (one cache): the files each build names by their content (`polybius-web-1a2b…_bg.wasm`, its script, its
// stylesheets: they never change, so a copy is good for ever), the fonts and the icon set. They come from the cache,
// the network only the first time; the app's own marks (its logo) come from the network, a copy kept for when it fails. The page itself always comes from the network, so it always names the build the server
// serves (an update shows at once, and the "Polybius was updated" pill's Reload is a plain reload); only when the
// network fails is the last page used. Each page that comes in says which build files are current: the copies of
// others are let go. Nothing else is kept (the API, the scripts that change in place, uploads).
// (The cache's name changes when all it keeps must go: the worker keeps this one alone, and deletes any other.)
const CACHE = "polybius-app-2"
const BUILT = /-[0-9a-f]{8,16}(_bg)?\.(js|wasm|css)$/
const KEPT = /^\/(fonts|icons\/solar)\//
// The app's own marks (its logo, its icons, the favicon): from the network, so a new one shows at the next load; the
// copy kept only when the network fails.
const FRESH = /^\/icons\/[^/]+$/

self.addEventListener("install", () => self.skipWaiting())
self.addEventListener("activate", (event) =>
	event.waitUntil(
		(async () => {
			for (const name of await caches.keys()) if (name !== CACHE) await caches.delete(name)
			await self.clients.claim()
		})()
	)
)

self.addEventListener("fetch", (event) => {
	const request = event.request
	if (request.method !== "GET") return
	const url = new URL(request.url)
	if (url.origin !== self.location.origin || url.pathname.startsWith("/api/")) return
	if (request.mode === "navigate") {
		event.respondWith(page(request, event))
	} else if (BUILT.test(url.pathname) || KEPT.test(url.pathname)) {
		event.respondWith(kept(request, event))
	} else if (FRESH.test(url.pathname)) {
		event.respondWith(fresh(request, event))
	}
})

// Keeps a copy once the page is answered (the worker kept alive until it is in): a copy that cannot be kept (the
// device's storage full, a browser that keeps nothing) is only not kept, and never fails what was asked.
function keep(event, put) {
	const kept = put().catch(() => {})
	try {
		event.waitUntil(kept)
	} catch {}
}

// The cache, if the browser gives one (none: nothing is kept, everything comes from the network).
async function opened() {
	try {
		return await caches.open(CACHE)
	} catch {
		return null
	}
}

// A build's file, a font or an icon: the copy kept, else the network's, kept for next time once it is answered.
async function kept(request, event) {
	const cache = await opened()
	const copy = await cache?.match(request, {ignoreSearch: false}).catch(() => undefined)
	if (copy) return copy
	const response = await fetch(request)
	if (cache && response.ok && response.type === "basic") {
		const copy = response.clone()
		keep(event, () => cache.put(request, copy))
	}
	return response
}

// One of the app's marks: the network's, kept for when it fails; else the copy kept.
async function fresh(request, event) {
	const cache = await opened()
	try {
		const response = await fetch(request, {cache: "no-cache"})
		if (cache && response.ok && response.type === "basic") {
			const copy = response.clone()
			keep(event, () => cache.put(request, copy))
		}
		return response
	} catch (problem) {
		const copy = await cache?.match(request).catch(() => undefined)
		if (copy) return copy
		throw problem
	}
}

// The page: from the network (the last one kept when it fails), the build files it does not name let go.
async function page(request, event) {
	const cache = await opened()
	try {
		const response = await fetch(request)
		if (cache && response.ok && new URL(request.url).pathname === "/") {
			const copy = response.clone()
			keep(event, async () => {
				const html = await copy.text()
				await cache.put("/", new Response(html, {headers: {"content-type": "text/html; charset=utf-8"}}))
				const named = new Set(html.match(/[\w.-]+-[0-9a-f]{8,16}(_bg)?\.(js|wasm|css)/g) || [])
				for (const key of await cache.keys()) {
					const file = new URL(key.url).pathname.split("/").pop()
					if (BUILT.test(file) && !named.has(file)) await cache.delete(key)
				}
			})
		}
		return response
	} catch (problem) {
		const last = await cache?.match("/").catch(() => undefined)
		if (last) return last
		throw problem
	}
}

self.addEventListener("push", (event) => {
	let data = {}
	try {
		data = event.data ? event.data.json() : {}
	} catch {}
	event.waitUntil(
		self.registration.showNotification(data.title || "Polybius", {
			body: data.body || "",
			icon: "/icons/icon-192.png",
			badge: "/icons/mark-192.png",
			// A newer notification from the same conversation (or thread) replaces the one before it.
			tag: data.tag || undefined,
			renotify: Boolean(data.tag),
			data: {channel: data.channel || null, thread: data.thread || null, workspace: data.workspace || null},
		})
	)
})

// Tapping a notification brings Polybius forward (or opens it) on the conversation it came from, in its workspace: a
// window showing that workspace opens the conversation; one showing another goes to it.
self.addEventListener("notificationclick", (event) => {
	event.notification.close()
	const {channel, thread, workspace} = event.notification.data || {}
	const params = new URLSearchParams()
	if (workspace) params.set("w", workspace)
	if (channel) params.set("open", channel)
	if (channel && thread) params.set("thread", thread)
	const url = params.toString() ? `/?${params}` : "/"
	event.waitUntil(
		(async () => {
			const windows = await self.clients.matchAll({type: "window", includeUncontrolled: true})
			for (const client of windows) {
				const shown = new URL(client.url)
				if (shown.origin !== self.location.origin) continue
				// (A window that names no workspace shows the person's first: it is told, and goes on if it is the one.)
				const there = !workspace || !shown.searchParams.get("w") || shown.searchParams.get("w") === workspace
				if (!there && "navigate" in client) {
					await client.focus()
					return client.navigate(url)
				}
				if (channel) client.postMessage({type: "open", channel, thread, workspace})
				return client.focus()
			}
			return self.clients.openWindow(url)
		})()
	)
})
