// What a page keeps through a reload, in IndexedDB (public/ui/keep.js): a file's bytes come back as the blob they were,
// kept as a blob where the browser takes one, else as its bytes and type (WebKit's private sessions keep no blob), up to
// a size; what was kept under the keys of before moves to the keys of now; and the operations run in the order asked.
// node crates/web/tests/ui/keep.test.mjs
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

// An IndexedDB of one database, enough for keep.js: its requests answer a moment later, a transaction completes once
// they did. `blobs`: "kept" (as Chromium and Gecko), "thrown" (put refuses a blob at once) or "failed" (the request
// fails, and its transaction with it).
function indexedDb(blobs) {
	const kept = new Map()
	const later = (work) => setTimeout(work, 0)
	const transaction = () => {
		let pending = 0
		let failed = false
		const t = {}
		const request = (work) => {
			const r = {}
			pending++
			later(() => {
				pending--
				if (failed) return
				try {
					r.result = work()
					r.onsuccess?.({target: r})
				} catch (error) {
					failed = true
					r.error = error
					r.onerror?.({target: r})
					t.onerror?.()
					t.onabort?.()
					return
				}
				if (pending === 0) later(() => !failed && t.oncomplete?.())
			})
			return r
		}
		const sorted = (range) => [...kept.keys()].filter((k) => k >= range.lower && k <= range.upper).sort()
		t.objectStore = () => ({
			put(value, key) {
				if (value instanceof Blob && blobs === "thrown") throw new DOMException("No blob here.", "DataCloneError")
				return request(() => {
					if (value instanceof Blob && blobs === "failed") throw new DOMException("No blob here.", "DataCloneError")
					kept.set(key, value instanceof Blob ? value : {type: value.type, bytes: value.bytes.slice(0)})
					return key
				})
			},
			get: (key) => request(() => kept.get(key)),
			getAll: (range) => request(() => sorted(range).map((k) => kept.get(k))),
			delete: (key) => request(() => kept.delete(key)),
			openKeyCursor(range) {
				const keys = sorted(range)
				const r = {}
				const step = () =>
					request(() => {
						const key = keys.shift()
						r.onsuccess?.({target: {result: key === undefined ? null : {key, primaryKey: key, continue: step}}})
					})
				step()
				return r
			},
			openCursor(range) {
				const keys = sorted(range)
				const r = {}
				const step = () =>
					request(() => {
						const key = keys.shift()
						const result = key === undefined ? null : {key, primaryKey: key, value: kept.get(key), continue: step}
						r.onsuccess?.({target: {result}})
					})
				step()
				return r
			},
		})
		return t
	}
	const db = {transaction}
	return {
		kept,
		open() {
			const r = {result: db}
			later(() => r.onsuccess?.())
			return r
		},
	}
}

function keep(blobs) {
	const idb = indexedDb(blobs)
	const window = {indexedDB: idb, IDBKeyRange: {bound: (lower, upper) => ({lower, upper})}, Blob, DOMException, setTimeout, Promise}
	window.window = window
	vm.runInNewContext(fs.readFileSync(new URL("../../public/ui/keep.js", import.meta.url), "utf8"), window)
	return {api: window.polybiusKeep, kept: idb.kept}
}

const picture = () => new Blob(["not really a picture"], {type: "image/png"})

for (const blobs of ["kept", "thrown", "failed"]) {
	await test(`a file's bytes come back as the blob they were (blobs ${blobs})`, async () => {
		const {api, kept} = keep(blobs)
		assert.equal(await api.put("1:up:a", picture()), true)
		// (A blob stays a blob where it may: a large file is never read into memory to be kept.)
		assert.equal(kept.get("1:up:a") instanceof Blob, blobs === "kept")
		const back = await api.get("1:up:a")
		assert.ok(back instanceof Blob, "a blob comes back")
		assert.equal(back.type, "image/png")
		assert.equal(await back.text(), "not really a picture")
		assert.equal(await api.get("1:up:none"), null)
		await api.put("1:up:b", new Blob(["second"]))
		const all = await api.list("1:up:")
		assert.deepEqual(await Promise.all(all.map((b) => b.text())), ["not really a picture", "second"])
		await api.clean("1:up:", ["1:up:b"])
		assert.deepEqual([...kept.keys()], ["1:up:b"])
	})

	// A piece written, then the recording's pieces removed: never the other way round, even when keeping the piece
	// waits on its bytes being read.
	await test(`the operations run in the order asked (blobs ${blobs})`, async () => {
		const {api} = keep(blobs)
		const put = api.put("1:rec:a", picture())
		const removed = api.remove("1:rec:a")
		assert.equal(await put, true)
		await removed
		// (Once everything asked is done.)
		await new Promise((done) => setTimeout(done, 20))
		assert.equal(await api.get("1:rec:a"), null, "the piece removed was kept again after")
	})
}

// Where the browser keeps no blob, a file larger than 32 MiB is not read into memory to be kept: it is not kept.
for (const blobs of ["kept", "thrown", "failed"]) {
	await test(`a large file is kept only as a blob (blobs ${blobs})`, async () => {
		const {api, kept} = keep(blobs)
		const big = new Blob([new Uint8Array(32 * 1024 * 1024 + 1)])
		let read = false
		big.arrayBuffer = () => {
			read = true
			return Blob.prototype.arrayBuffer.call(big)
		}
		assert.equal(await api.put("1:up:big", big), blobs === "kept")
		assert.equal(read, false, "the large file's bytes were read into memory")
		assert.equal(kept.has("1:up:big"), blobs === "kept")
		// (One at the most is kept as its bytes.)
		assert.equal(await api.put("1:up:most", new Blob([new Uint8Array(32 * 1024 * 1024)])), true)
		assert.equal((await api.get("1:up:most")).size, 32 * 1024 * 1024)
	})
}

// What was kept before the keys named the workspace takes the key it has now; another person's stays as it was.
await test("what was kept under the keys of before moves to the keys of now", async () => {
	const {api, kept} = keep("thrown")
	await api.put("5:up:a", picture())
	await api.put("5:rec:4-0:9:000001", new Blob(["piece"]))
	await api.put("6:up:c", new Blob(["another's"]))
	await api.move("5:up:", "5@2:up:")
	await api.move("5:rec:", "5@2:rec:")
	assert.deepEqual([...kept.keys()].sort(), ["5@2:rec:4-0:9:000001", "5@2:up:a", "6:up:c"])
	const back = await api.get("5@2:up:a")
	assert.equal(back.type, "image/png")
	assert.equal(await back.text(), "not really a picture")
	assert.deepEqual(await Promise.all((await api.list("5@2:rec:4-0:9:")).map((b) => b.text())), ["piece"])
})

console.log(`keep.test.mjs: ${checks} passed, ${failures} failed`)
if (failures) process.exitCode = 1
