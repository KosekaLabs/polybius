// Notifications on this device (Web Push): the browser's side of subscribing, for the app (Rust) to call. Each
// function returns a promise. A device subscribes with the server's public key; the subscription (where to send and
// the keys to encrypt with) is then given to the server, which pushes direct messages, mentions and replies.

const supported = () => "serviceWorker" in navigator && "PushManager" in window && "Notification" in window

// The service worker, once ready; a browser that never registers one (some private modes) gives up after a while.
function worker() {
	return Promise.race([
		navigator.serviceWorker.ready,
		new Promise((_, reject) => setTimeout(() => reject(new Error("no-worker")), 8000)),
	])
}

// The server's key, in base64url, as the bytes the browser wants.
function keyBytes(base64url) {
	const base64 = base64url.replace(/-/g, "+").replace(/_/g, "/")
	const raw = atob(base64 + "=".repeat((4 - (base64.length % 4)) % 4))
	return Uint8Array.from(raw, (c) => c.charCodeAt(0))
}

function described(subscription) {
	const json = subscription.toJSON()
	return {endpoint: json.endpoint, p256dh: json.keys.p256dh, auth: json.keys.auth}
}

window.polybiusPush = {
	// "unsupported", "blocked", "off" or "on".
	async status() {
		if (!supported()) return "unsupported"
		if (Notification.permission === "denied") return "blocked"
		// (No subscription without the permission: the push service is asked only once it is granted. A WebKit with no
		// push service behind it, as in the browser test, never answers that question, and holds the whole page meanwhile.)
		if (Notification.permission !== "granted") return "off"
		try {
			const registration = await worker()
			return (await registration.pushManager.getSubscription()) ? "on" : "off"
		} catch {
			return "unsupported"
		}
	},
	// Asks for permission and subscribes; resolves to the subscription to give the server.
	async enable(publicKey) {
		if (!supported()) throw new Error("unsupported")
		const permission = await Notification.requestPermission()
		if (permission !== "granted") throw new Error(permission === "denied" ? "blocked" : "dismissed")
		const registration = await worker()
		const existing = await registration.pushManager.getSubscription()
		const subscription =
			existing || (await registration.pushManager.subscribe({userVisibleOnly: true, applicationServerKey: keyBytes(publicKey)}))
		return described(subscription)
	},
	// The current subscription, to give the server again (after signing in on this device), or null.
	async current() {
		if (!supported() || Notification.permission !== "granted") return null
		try {
			const subscription = await (await worker()).pushManager.getSubscription()
			return subscription ? described(subscription) : null
		} catch {
			return null
		}
	},
	// Unsubscribes; resolves to the endpoint the server should forget, or null.
	async disable() {
		if (!supported()) return null
		const subscription = await (await worker()).pushManager.getSubscription()
		if (!subscription) return null
		const endpoint = subscription.endpoint
		await subscription.unsubscribe()
		return endpoint
	},
	// Whether this is an iPhone or iPad not running Polybius from the Home Screen (where Safari allows notifications).
	needsHomeScreen() {
		const apple =
			/iPhone|iPad|iPod/.test(navigator.userAgent) || (navigator.platform === "MacIntel" && navigator.maxTouchPoints > 1)
		const installed = matchMedia("(display-mode: standalone)").matches || navigator.standalone === true
		return apple && !installed
	},
}
