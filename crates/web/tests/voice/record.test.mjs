// The recorder for browsers with no `MediaRecorder` of their own (public/audio/record.js): its Ogg checksum against
// known values, the Ogg Opus file it writes read back by a strict reader below (pages, checksums, headers, granule
// positions, the last page), its pieces end to end as one file, and the recorder itself over a made-up browser (its
// events, a pause left out of the file, the end when stopped and when the microphone is taken back).
// node crates/web/tests/voice/record.test.mjs
import assert from "node:assert/strict"
import {done, loadRecord, test} from "./load.mjs"

const {OggOpusWriter, OggRecorder, oggCrc, opusSamples, preSkipOf} = loadRecord()

const bytes = (hex) => Uint8Array.from(hex.match(/../g), (h) => parseInt(h, 16))
const ascii = (b) => String.fromCharCode(...b)

// The Ogg checksum, one bit at a time, straight from RFC 3533: what the table-driven one is checked against.
function crcByBits(data) {
	let crc = 0
	for (const byte of data) {
		crc ^= byte << 24
		for (let k = 0; k < 8; k++) crc = crc & 0x80000000 ? (crc << 1) ^ 0x04c11db7 : crc << 1
	}
	return crc >>> 0
}

// A strict reader of an Ogg Opus file: every page's capture pattern, version, checksum, serial number and sequence;
// the first page alone marked first, the last alone marked last; packets put back together across pages; granule
// positions never going back. Answers the pages and packets.
function readOgg(file) {
	const pages = []
	const packets = []
	let partial = null
	let at = 0
	while (at < file.length) {
		assert.equal(ascii(file.subarray(at, at + 4)), "OggS", `a page at byte ${at}`)
		const view = new DataView(file.buffer, file.byteOffset + at)
		assert.equal(file[at + 4], 0, "version 0")
		const flags = file[at + 5]
		const low = view.getUint32(6, true)
		const high = view.getUint32(10, true)
		const granule = low === 0xffffffff && high === 0xffffffff ? -1 : high * 0x100000000 + low
		const count = file[at + 26]
		const lacing = [...file.subarray(at + 27, at + 27 + count)]
		const size = lacing.reduce((n, l) => n + l, 0)
		const length = 27 + count + size
		const page = file.slice(at, at + length)
		const stored = new DataView(page.buffer).getUint32(22, true)
		page.fill(0, 22, 26)
		assert.equal(oggCrc(page), stored, `page ${pages.length}'s checksum`)
		assert.equal(crcByBits(page), stored, `page ${pages.length}'s checksum, bit by bit`)
		pages.push({flags, granule, serial: view.getUint32(14, true), sequence: view.getUint32(18, true), lacing, packetsEnded: 0})
		let body = at + 27 + count
		if (flags & 1) assert.ok(partial, "a continued page follows an unfinished packet")
		else assert.equal(partial, null, "an unfinished packet goes on in the next page")
		for (const l of lacing) {
			const piece = file.subarray(body, body + l)
			body += l
			partial = partial ? concat(partial, piece) : piece
			if (l < 255) {
				packets.push(partial)
				pages[pages.length - 1].packetsEnded++
				partial = null
			}
		}
		at += length
	}
	assert.equal(at, file.length, "the file ends with a page")
	pages.forEach((p, i) => {
		assert.equal(p.serial, pages[0].serial, "one stream")
		assert.equal(p.sequence, i, "pages in sequence")
		assert.equal(!!(p.flags & 2), i === 0, `only the first page marked first (page ${i})`)
	})
	let granule = 0
	for (const p of pages) {
		if (p.granule === -1) {
			assert.equal(p.packetsEnded, 0, "no granule position only where no packet ends")
			continue
		}
		assert.ok(p.granule >= granule, `granule positions never go back (${p.granule} after ${granule})`)
		granule = p.granule
	}
	return {pages, packets}
}

function concat(...parts) {
	const all = new Uint8Array(parts.reduce((n, p) => n + p.length, 0))
	let at = 0
	for (const p of parts) {
		all.set(p, at)
		at += p.length
	}
	return all
}

// An Opus packet of one 20 ms CELT frame (configuration 31, mono, one frame): 960 samples.
const frame = (size = 80, fill = 0x55) => {
	const packet = new Uint8Array(size).fill(fill)
	packet[0] = 0xf8
	return packet
}

// Checks a whole file's Opus headers and last page; answers what was read.
function readOpus(file, {preSkip = 312} = {}) {
	const read = readOgg(file)
	const {pages, packets} = read
	assert.equal(pages[0].lacing.length, 1, "the OpusHead alone on the first page")
	assert.equal(pages[0].granule, 0)
	const head = packets[0]
	assert.equal(ascii(head.subarray(0, 8)), "OpusHead")
	assert.equal(head.length, 19)
	assert.equal(head[8], 1, "version 1")
	assert.equal(head[9], 1, "one channel")
	assert.equal(head[10] | (head[11] << 8), preSkip, "the pre-skip")
	assert.equal(new DataView(head.buffer, head.byteOffset).getUint32(12, true), 48000, "the input rate")
	assert.equal(head[18], 0, "mapping family 0")
	assert.equal(ascii(packets[1].subarray(0, 8)), "OpusTags")
	assert.equal(pages[1].granule, 0)
	assert.equal(pages[1].packetsEnded, 1, "the OpusTags alone on the second page")
	assert.equal(pages[2]?.flags & 1, 0, "the sound starts on a page of its own")
	return read
}

await test("the Ogg checksum gives the check value of its parameters", () => {
	// (CRC-32 with this polynomial, from 0, nothing added at the end, nothing reflected: the CRC-32/POSIX catalogue
	// entry, 0x765E7680, without its final inversion.)
	assert.equal(oggCrc(new TextEncoder().encode("123456789")), 0x89a1897f)
	assert.equal(oggCrc(new Uint8Array(0)), 0)
	const noise = Uint8Array.from({length: 4096}, (_, i) => (i * 2654435761) >>> 24)
	assert.equal(oggCrc(noise), crcByBits(noise))
})

await test("the Ogg checksum matches the pages of another muxer (Firefox's recorder)", () => {
	// The first two pages of a recording made by Firefox's own MediaRecorder (libogg), checksums and all.
	for (const hex of [
		"4f6767530002000000000000000081cfb7250000000070144d4601134f707573486561640101380144ac0000000000",
		"4f6767530000000000000000000081cfb725010000006c85da3101374f707573546167730f0000006c69626f70757320756e6b6e6f776e0100000014000000454e434f4445523d4d6f7a696c6c613135392e30",
	]) {
		const page = bytes(hex)
		const stored = new DataView(page.buffer).getUint32(22, true)
		page.fill(0, 22, 26)
		assert.equal(oggCrc(page), stored)
	}
})

await test("the headers are laid out as RFC 7845 says", () => {
	const writer = new OggOpusWriter({serial: 0x25b7cf81, preSkip: 312})
	const headers = writer.headers()
	// The first page: "OggS", version 0, first of its stream, granule 0, the serial, sequence 0, its checksum, one
	// segment of 19 bytes, then the OpusHead: version 1, one channel, pre-skip 312, 48 kHz, no gain, family 0.
	const first = headers.subarray(0, 47)
	assert.equal(
		Buffer.from(first).toString("hex").replace(/^(.{44}).{8}/, "$1________"),
		"4f6767530002000000000000000081cfb72500000000________01134f707573486561640101380180bb0000000000"
	)
	// The second: OpusTags with the vendor and no comment.
	const tags = readOgg(headers).packets[1]
	assert.equal(ascii(tags), "OpusTags\x08\0\0\0Polybius\0\0\0\0")
})

await test("an Opus packet's length comes from its first byte", () => {
	const of = (...b) => opusSamples(Uint8Array.from(b))
	// SILK 10, 20, 40, 60 ms; hybrid 10, 20; CELT 2.5, 5, 10, 20 (one frame each).
	assert.deepEqual([0, 1, 2, 3].map((c) => of(c << 3)), [480, 960, 1920, 2880])
	assert.deepEqual([12, 13].map((c) => of(c << 3)), [480, 960])
	assert.deepEqual([16, 17, 18, 19].map((c) => of(c << 3)), [120, 240, 480, 960])
	// Two frames (codes 1 and 2), and any number (code 3: the count in the second byte).
	assert.equal(of((31 << 3) | 1, 0), 1920)
	assert.equal(of((31 << 3) | 2, 0), 1920)
	assert.equal(of((31 << 3) | 3, 0x83), 2880)
	assert.equal(of(), 0)
})

await test("the encoder's own pre-skip is read from its description", () => {
	const head = bytes("4f707573486561640101380144ac0000000000")
	assert.equal(preSkipOf(head), 312)
	assert.equal(preSkipOf(head.buffer), 312)
	const other = head.slice()
	other[10] = 0x00
	other[11] = 0x02
	assert.equal(preSkipOf(other), 512)
	assert.equal(preSkipOf(new Uint8Array(19)), null)
	assert.equal(preSkipOf(undefined), null)
})

await test("pages of about a second, granule positions in 48 kHz samples, the last page marked and trimmed", () => {
	const writer = new OggOpusWriter({serial: 7, preSkip: 312})
	const parts = [writer.headers()]
	// Three and a half seconds of 20 ms packets.
	for (let i = 0; i < 175; i++) parts.push(writer.packet(frame(60 + (i % 40))))
	// The sound itself was 3.49 s: the end trims what the encoder padded.
	parts.push(writer.flush(Math.round(3.49 * 48000)))
	const {pages, packets} = readOpus(concat(...parts))
	assert.equal(packets.length, 177)
	const sound = pages.slice(2)
	assert.deepEqual(
		sound.map((p) => p.granule),
		[48000, 96000, 144000, 312 + Math.round(3.49 * 48000)]
	)
	assert.deepEqual(sound.map((p) => p.packetsEnded), [50, 50, 50, 25])
	assert.equal(pages.at(-1).flags & 4, 4, "the last page marked last")
	assert.ok(pages.slice(0, -1).every((p) => !(p.flags & 4)), "no other page marked last")
	assert.throws(() => writer.packet(frame()), /ended/)
})

await test("a page never holds more than 255 segments, and a long packet goes on in the next", () => {
	const writer = new OggOpusWriter({serial: 1})
	const parts = [writer.headers()]
	// Small packets: the page closes at 255 segments, before a second of sound.
	for (let i = 0; i < 300; i++) parts.push(writer.packet(Uint8Array.of(0xa0, 1)))
	// A packet longer than a page holds (255 segments of 255 bytes).
	const long = new Uint8Array(70_000).fill(9)
	long[0] = 0xf8
	parts.push(writer.packet(long))
	parts.push(writer.flush(true))
	const {pages, packets} = readOpus(concat(...parts), {preSkip: 312})
	assert.ok(pages.every((p) => p.lacing.length <= 255))
	assert.equal(pages[2].lacing.length, 255)
	assert.equal(pages[2].granule, 255 * 120)
	assert.deepEqual(packets.at(-1), long)
	const spanned = pages.filter((p) => p.flags & 1)
	assert.ok(spanned.length >= 1, "a page continues the long packet")
	assert.equal(pages.at(-1).granule, 300 * 120 + 960)
})

await test("a flush before the end holds the last packet back, so the last page can still trim", () => {
	const writer = new OggOpusWriter({serial: 3})
	const parts = [writer.headers()]
	for (let i = 0; i < 10; i++) parts.push(writer.packet(frame()))
	// (A piece handed over: every packet but the last.)
	const piece = writer.flush()
	parts.push(piece)
	assert.equal(readOgg(concat(parts[0], piece)).packets.length - 2, 9)
	assert.equal(writer.flush().length, 0, "the one held back stays held")
	// Nothing more came: the last page holds the one held back, and trims it to the end of the sound.
	parts.push(writer.flush(9000))
	const {pages, packets} = readOpus(concat(...parts))
	assert.equal(packets.length - 2, 10)
	assert.equal(pages.at(-1).packetsEnded, 1)
	assert.equal(pages.at(-1).flags & 4, 4)
	assert.equal(pages.at(-1).granule, 312 + 9000, "the encoder's padding cut")
})

await test("the end of a stream with no sound is an empty last page", () => {
	const writer = new OggOpusWriter({serial: 4})
	const {pages} = readOpus(concat(writer.headers(), writer.flush(true)))
	assert.equal(pages.length, 3)
	assert.equal(pages.at(-1).lacing.length, 0)
	assert.equal(pages.at(-1).flags & 4, 4)
	assert.equal(pages.at(-1).granule, 0)
})

// ---- The recorder, over a made-up browser ----------------------------------------------------------------------------

// A made-up browser: a microphone whose track can be stopped, an audio context with a worklet whose node the test
// feeds, and an encoder that makes a 20 ms "packet" of every 960 samples it is given (its first byte the Opus TOC,
// then its number), 312 samples late as libopus is (its look-ahead), giving its OpusHead with that pre-skip with the
// first; flushed, it pads what it holds into whole packets.
function browser({workletFails = false, contextRuns = true, contextStarts = false} = {}) {
	const made = {nodes: [], encoders: [], contexts: [], said: []}
	class Track extends EventTarget {
		readyState = "live"
		stop() {
			this.readyState = "ended"
		}
	}
	const track = new Track()
	const stream = {getAudioTracks: () => [track], getTracks: () => [track]}
	const connectable = () => ({connect() {}, disconnect() {}})
	class AudioContext {
		constructor({sampleRate = 48000} = {}) {
			this.sampleRate = sampleRate
			this.state = contextRuns && !contextStarts ? "running" : "suspended"
			this.destination = {}
			this.audioWorklet = {
				addModule: async (url) => {
					made.said.push("loading")
					await new Promise((done) => setTimeout(done, 5))
					made.said.push("loaded")
					if (workletFails) throw new Error(url)
				},
			}
			made.contexts.push(this)
		}
		createMediaStreamSource() {
			return connectable()
		}
		createScriptProcessor() {
			const node = {...connectable(), onaudioprocess: null, script: true}
			made.nodes.push(node)
			return node
		}
		async resume() {
			made.said.push("resume")
			if (contextStarts) this.state = "running"
		}
		async close() {
			this.state = "closed"
		}
	}
	class AudioWorkletNode {
		constructor(context, name) {
			Object.assign(this, connectable(), {name, port: {onmessage: null}})
			made.nodes.push(this)
		}
	}
	class AudioData {
		constructor(init) {
			this.samples = init.data.slice()
			this.timestamp = init.timestamp
		}
		close() {}
	}
	class AudioEncoder {
		static async isConfigSupported(config) {
			return {supported: config.codec === "opus", config}
		}
		constructor({output, error}) {
			Object.assign(this, {output, error, state: "unconfigured", encodeQueueSize: 0, held: 312, given: 0, stamps: []})
			made.encoders.push(this)
		}
		configure(config) {
			this.config = config
			this.state = "configured"
		}
		encode(data) {
			this.stamps.push(data.timestamp)
			this.held += data.samples.length
			while (this.held >= 960) {
				this.held -= 960
				this.give()
			}
		}
		give() {
			const packet = Uint8Array.of(0xf8, ...new TextEncoder().encode(String(this.given++)))
			const chunk = {byteLength: packet.length, copyTo: (to) => to.set(packet)}
			const head = Uint8Array.from(Buffer.from("4f707573486561640101380144ac0000000000", "hex"))
			this.output(chunk, this.given === 1 ? {decoderConfig: {description: head}} : undefined)
		}
		async flush() {
			for (; this.held > 0; this.held -= 960) this.give()
			this.held = 0
		}
		close() {
			this.state = "closed"
		}
	}
	const window = {}
	const recorder = loadRecord({window, AudioContext, AudioWorkletNode, AudioData, AudioEncoder})
	return {...recorder, made, track, stream, window}
}

const tick = (ms = 0) => new Promise((done) => setTimeout(done, ms))
const block = (n = 1024) => new Float32Array(n).fill(0.1)

// Records with `b` (a made-up browser): its events, in order, and the pieces' bytes.
function listen(recorder) {
	const events = []
	const pieces = []
	recorder.ondataavailable = (e) => {
		events.push(`data:${e.data.size}`)
		pieces.push(e.data)
	}
	for (const type of ["start", "pause", "resume", "stop", "error"]) recorder[`on${type}`] = () => events.push(type)
	return {events, pieces}
}

const fileOf = async (pieces) => new Uint8Array(await new Blob(pieces).arrayBuffer())

await test("installed as MediaRecorder where there is none, with the Ogg type", () => {
	const b = browser()
	assert.equal(b.installed, b.OggRecorder)
	assert.equal(b.OggRecorder.isTypeSupported("audio/ogg; codecs=opus"), true)
	assert.equal(b.OggRecorder.isTypeSupported("audio/ogg;codecs=opus"), true)
	assert.equal(b.OggRecorder.isTypeSupported("audio/ogg"), true)
	assert.equal(b.OggRecorder.isTypeSupported("audio/webm"), false)
	const recorder = new b.OggRecorder(b.stream)
	assert.equal(recorder.mimeType, "audio/ogg; codecs=opus")
	assert.equal(recorder.state, "inactive")
	assert.throws(() => new b.OggRecorder(b.stream, {mimeType: "audio/webm"}), (e) => e.name === "NotSupportedError")
	assert.throws(() => recorder.pause(), (e) => e.name === "InvalidStateError")
})

await test("records, leaves a pause out, and ends with its last piece before stop", async () => {
	const b = browser()
	const recorder = new b.OggRecorder(b.stream)
	const {events, pieces} = listen(recorder)
	recorder.start(1000)
	assert.equal(recorder.state, "recording")
	await tick(5)
	const node = b.made.nodes[0]
	assert.equal(node.name, "polybius-capture", "the worklet takes the sound")
	const feed = (n) => {
		for (let i = 0; i < n; i++) node.port.onmessage({data: block(960)})
	}
	feed(50)
	recorder.pause()
	recorder.requestData()
	assert.equal(recorder.state, "paused")
	// (What comes while paused is not taken.)
	feed(30)
	await tick(10)
	recorder.resume()
	feed(25)
	recorder.stop()
	assert.equal(recorder.state, "inactive", "inactive at once")
	await tick(20)
	assert.deepEqual(
		events.map((e) => e.replace(/:\d+$/, "")),
		["start", "pause", "data", "resume", "data", "stop"]
	)
	assert.ok(events.filter((e) => e.startsWith("data")).every((e) => e !== "data:0"))
	const file = await fileOf(pieces)
	const {pages, packets} = readOpus(file)
	assert.equal(packets.length - 2, 76, "only what was recorded, the pause left out (and the look-ahead)")
	assert.equal(pages.at(-1).flags & 4, 4)
	assert.equal(pages.at(-1).granule, 312 + 75 * 960, "the length recorded, in samples, after the pre-skip")
	// The timestamps given the encoder run on across the pause.
	const stamps = b.made.encoders[0].stamps
	assert.equal(stamps.at(-1), Math.round((74 * 960 * 1e6) / 48000))
	assert.equal(b.made.encoders[0].state, "closed")
	assert.equal(b.made.contexts[0].state, "closed")
})

await test("each piece is whole pages: the pieces so far, end to end, are a file", async () => {
	const b = browser()
	const recorder = new b.OggRecorder(b.stream)
	const {pieces} = listen(recorder)
	recorder.start(1000)
	await tick(5)
	const node = b.made.nodes[0]
	for (let round = 0; round < 3; round++) {
		for (let i = 0; i < 20; i++) node.port.onmessage({data: block(960)})
		recorder.requestData()
		await tick(10)
	}
	// (Before it ends, as a reload would find them: no last page yet, every page whole, every packet but the last,
	// held back for the end.)
	const sofar = readOpus(await fileOf(pieces))
	assert.equal(sofar.packets.length - 2, 59)
	assert.ok(sofar.pages.every((p) => !(p.flags & 4)))
	for (const piece of pieces.slice(1)) {
		assert.equal(ascii(new Uint8Array(await piece.slice(0, 4).arrayBuffer())), "OggS", "a piece starts with a page")
	}
	recorder.stop()
	await tick(20)
	assert.equal(readOpus(await fileOf(pieces)).pages.at(-1).flags & 4, 4)
})

await test("the microphone taken back ends the recording as stop does", async () => {
	const b = browser()
	const recorder = new b.OggRecorder(b.stream)
	const {events, pieces} = listen(recorder)
	recorder.start(1000)
	await tick(5)
	for (let i = 0; i < 40; i++) b.made.nodes[0].port.onmessage({data: block(960)})
	b.track.stop()
	await tick(400)
	assert.equal(recorder.state, "inactive")
	assert.deepEqual(events.map((e) => e.replace(/:\d+$/, "")), ["start", "data", "stop"])
	assert.equal(readOpus(await fileOf(pieces)).packets.length - 2, 41)
})

await test("without a worklet, a script processor takes the sound", async () => {
	const b = browser({workletFails: true})
	const recorder = new b.OggRecorder(b.stream)
	const {pieces} = listen(recorder)
	recorder.start()
	await tick(5)
	const node = b.made.nodes[0]
	assert.equal(node.script, true)
	const input = {length: 4096, numberOfChannels: 2, getChannelData: () => new Float32Array(4096).fill(0.2)}
	for (let i = 0; i < 3; i++) node.onaudioprocess({inputBuffer: input})
	recorder.stop()
	await tick(20)
	// 12288 samples and the look-ahead: 13 whole packets and the last one padded, trimmed back by the last granule
	// position.
	const {pages, packets} = readOpus(await fileOf(pieces))
	assert.equal(packets.length - 2, 14)
	assert.equal(pages.at(-1).granule, 312 + 12288)
})

await test("its audio is set running as it starts, while its worklet loads, and start comes once both are", async () => {
	const b = browser({contextStarts: true})
	const recorder = new b.OggRecorder(b.stream)
	const {events} = listen(recorder)
	recorder.start(1000)
	assert.deepEqual(b.made.said, ["resume", "loading"], "set running at once, beside the worklet")
	assert.deepEqual(events, [], "not started yet")
	await tick(20)
	assert.deepEqual(b.made.said, ["resume", "loading", "loaded"])
	assert.deepEqual(events, ["start"])
	recorder.stop()
	await tick(20)
})

await test("whatever fails as it ends is said, and stop comes all the same", async () => {
	const b = browser()
	const recorder = new b.OggRecorder(b.stream)
	const {events} = listen(recorder)
	recorder.start(1000)
	await tick(10)
	for (let i = 0; i < 10; i++) b.made.nodes[0].port.onmessage({data: block(960)})
	recorder.writer.flush = () => {
		throw new Error("broken")
	}
	recorder.stop()
	await tick(20)
	assert.deepEqual(events, ["start", "error", "stop"])
	assert.equal(b.made.encoders[0].state, "closed", "freed all the same")
	assert.equal(b.made.contexts[0].state, "closed")
})

await test("an audio context that never runs is an error, then stop", async () => {
	const b = browser({contextRuns: false})
	const recorder = new b.OggRecorder(b.stream)
	const {events} = listen(recorder)
	recorder.start(1000)
	await tick(1100)
	assert.deepEqual(events, ["error", "data:0", "stop"])
	assert.equal(recorder.state, "inactive")
})

done("record.test.mjs")
