// What this device keeps through a reload: the bytes of files still uploading into a draft, and the pieces of a voice
// message being recorded, in IndexedDB, for the app (Rust, `keep.rs`) to call. Each function returns a promise, and
// none fails: a browser without IndexedDB (some private modes) simply keeps nothing. The operations run in the order
// they are asked (a piece written, then the recording's pieces removed, never the other way round).

const NAME = "polybius-keep"
const STORE = "blobs"

let opening = null

// The database, opened once.
function open() {
	if (!opening) {
		opening = new Promise((resolve, reject) => {
			const request = indexedDB.open(NAME, 1)
			request.onupgradeneeded = () => request.result.createObjectStore(STORE)
			request.onsuccess = () => resolve(request.result)
			request.onerror = () => reject(request.error)
			request.onblocked = () => reject(new Error("blocked"))
		})
		opening.catch(() => (opening = null))
	}
	return opening
}

// The keys that start with `prefix`.
const under = (prefix) => IDBKeyRange.bound(prefix, `${prefix}￿`)

// Runs `work` on the store in a transaction, and resolves once it is done (`fallback` if anything fails).
async function run(mode, work, fallback) {
	try {
		const db = await open()
		return await new Promise((resolve) => {
			const transaction = db.transaction(STORE, mode)
			let result = fallback
			transaction.oncomplete = () => resolve(result)
			transaction.onerror = () => resolve(fallback)
			transaction.onabort = () => resolve(fallback)
			work(transaction.objectStore(STORE), (value) => (result = value))
		})
	} catch {
		return fallback
	}
}

window.polybiusKeep = {
	// Keeps a blob under `key`; resolves to whether it was kept.
	put(key, blob) {
		return run("readwrite", (store, done) => (store.put(blob, key).onsuccess = () => done(true)), false)
	},
	// The blob kept under `key`, or null.
	get(key) {
		return run("readonly", (store, done) => (store.get(key).onsuccess = (e) => done(e.target.result || null)), null)
	},
	// The blobs kept under keys starting with `prefix`, in the order of their keys.
	list(prefix) {
		return run("readonly", (store, done) => (store.getAll(under(prefix)).onsuccess = (e) => done(e.target.result)), [])
	},
	// Forgets the blob under `key`.
	remove(key) {
		return run("readwrite", (store) => store.delete(key), undefined)
	},
	// Forgets every blob under a key starting with `prefix`, but those under the keys in `keep`.
	clean(prefix, keep) {
		const kept = new Set(keep || [])
		return run(
			"readwrite",
			(store) => {
				store.openKeyCursor(under(prefix)).onsuccess = (e) => {
					const cursor = e.target.result
					if (!cursor) return
					if (!kept.has(cursor.key)) store.delete(cursor.primaryKey)
					cursor.continue()
				}
			},
			undefined
		)
	},
}
