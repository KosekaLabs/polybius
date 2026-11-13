// The service worker: it makes the app installable (a PWA needs one), always goes to the network, and shows the
// notifications the server pushes (a direct message, a mention, a reply in a thread), opening the conversation they
// come from when one is tapped. Offline support (caching the shell, queueing messages) is planned; see the Blueprint in
// the vault.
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
			data: {channel: data.channel || null, thread: data.thread || null},
		})
	)
})

// Tapping a notification brings Polybius forward (or opens it) on the conversation it came from.
self.addEventListener("notificationclick", (event) => {
	event.notification.close()
	const {channel, thread} = event.notification.data || {}
	const url = channel ? `/?c=${channel}${thread ? `&t=${thread}` : ""}` : "/"
	event.waitUntil(
		(async () => {
			const windows = await self.clients.matchAll({type: "window", includeUncontrolled: true})
			for (const client of windows) {
				if (new URL(client.url).origin !== self.location.origin) continue
				if (channel) client.postMessage({type: "open", channel, thread})
				return client.focus()
			}
			return self.clients.openWindow(url)
		})()
	)
})
