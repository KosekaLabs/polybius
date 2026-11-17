// The service worker: it makes the app installable (a PWA needs one), always goes to the network, and shows the
// notifications the server pushes (a direct message, a mention, a reply in a thread), opening the conversation they
// come from when one is tapped. Offline support (caching the shell, queueing messages) is planned; see the project's
// Blueprint.
self.addEventListener("install", () => self.skipWaiting())
self.addEventListener("activate", (event) => event.waitUntil(self.clients.claim()))
self.addEventListener("fetch", () => {})

self.addEventListener("push", (event) => {
	let data = {}
	try {
		data = event.data ? event.data.json() : {}
	} catch {}
	event.waitUntil(
		self.registration.showNotification(data.title || "Polybius", {
			body: data.body || "",
			icon: "/icons/icon-192.png",
			badge: "/icons/icon-192.png",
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
	if (channel) params.set("c", channel)
	if (channel && thread) params.set("t", thread)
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
