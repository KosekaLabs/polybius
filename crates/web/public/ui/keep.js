// What this device keeps through a reload: the bytes of files still uploading into a draft, and the pieces of a voice
// message being recorded, in IndexedDB, for the app (Rust, `keep.rs`) to call. Each function returns a promise, and
// none fails: a browser without IndexedDB (some private modes) simply keeps nothing. The operations run in the order
// they are asked (a piece written, then the recording's pieces removed, never the other way round), one after another.
// A blob is kept as it is; where the browser keeps no blob in IndexedDB (WebKit's private sessions), its bytes are kept
// instead, with its type, and given back as a blob all the same, up to `FALLBACK_MOST` bytes: reading a file's bytes
// holds them all in memory, so a larger one is not kept there (it still uploads, but a reload loses it).

const NAME = "polybius-keep"
const STORE = "blobs"
// The largest file kept as its bytes where the browser keeps no blob: 32 MiB, the largest file the app adds to a
// repository itself (`MAX_UPLOAD` in `edit.rs`), well within a phone's memory.
const FALLBACK_MOST = 32 * 1024 * 1024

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

// The operations, one after another in the order asked: one that waits on something else (a blob's bytes read) never
// lets a later one pass it.
let queue = Promise.resolve()
function inTurn(operation) {
	const done = queue.then(operation)
	queue = done.catch(() => {})
	return done
}

// Keeps `value` under `key`; resolves to whether it was kept.
const putValue = (key, value) => run("readwrite", (store, done) => (store.put(value, key).onsuccess = () => done(true)), false)

// A kept value as a blob (kept as a blob, or as its bytes and type), or null.
const blobOf = (value) => (value instanceof Blob ? value : value && value.bytes ? new Blob([value.bytes], {type: value.type || ""}) : null)

window.polybiusKeep = {
	// Keeps a blob under `key`; resolves to whether it was kept.
	put(key, blob) {
		return inTurn(async () => {
			if (await putValue(key, blob)) return true
			if (blob.size > FALLBACK_MOST) return false
			try {
				return await putValue(key, {type: blob.type, bytes: await blob.arrayBuffer()})
			} catch {
				return false
			}
		})
	},
	// The blob kept under `key`, or null.
	get(key) {
		return inTurn(() => run("readonly", (store, done) => (store.get(key).onsuccess = (e) => done(blobOf(e.target.result))), null))
	},
	// The blobs kept under keys starting with `prefix`, in the order of their keys.
	list(prefix) {
		return inTurn(() =>
			run("readonly", (store, done) => (store.getAll(under(prefix)).onsuccess = (e) => done(e.target.result.map(blobOf).filter(Boolean))), [])
		)
	},
	// Forgets the blob under `key`.
	remove(key) {
		return inTurn(() => run("readwrite", (store) => store.delete(key), undefined))
	},
	// Moves every blob under a key starting with `from` to the same key starting with `to` instead (what was kept before
	// the keys named the workspace takes the key it has now).
	move(from, to) {
		return inTurn(() =>
			run(
				"readwrite",
				(store) => {
					store.openCursor(under(from)).onsuccess = (e) => {
						const cursor = e.target.result
						if (!cursor) return
						store.put(cursor.value, to + cursor.key.slice(from.length))
						store.delete(cursor.primaryKey)
						cursor.continue()
					}
				},
				undefined
			)
		)
	},
	// Forgets every blob under a key starting with `prefix`, but those under the keys in `keep`.
	clean(prefix, keep) {
		const kept = new Set(keep || [])
		return inTurn(() =>
			run(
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
		)
	},
}
