// A recorder for browsers with no `MediaRecorder` of their own but with WebCodecs' `AudioEncoder` able to make Opus
// (WebKit on Linux: GNOME Web, Playwright's WebKit). It stands in as `window.MediaRecorder`, before the app starts, so
// the app's recorder (attachments.rs, `Recorder`) records there as anywhere else: the same object, the same events.
//
// The microphone's stream is taken through Web Audio (an AudioWorklet, capture.js; a ScriptProcessor where there is
// none), mixed down to one channel, encoded by `AudioEncoder` (Opus, 48 kHz, 32 kb/s) and written into an Ogg Opus
// file by the small writer below (`OggOpusWriter`, RFC 7845): its headers first, then pages of about a second each.
// Each piece the recorder gives (`dataavailable`, every `timeslice`) holds whole pages only, so its pieces put end to
// end, in order, are the recording's file so far, as a browser's own recorder's are; the last one ends the stream.
//
// Its audio takes a moment to open (a context to run, its worklet to load), begun at once as `start` is called: the
// start event comes once the sound is taken, and the app counts the recording from then (attachments.rs, `begin`), so
// nothing said before it shows as recorded is lost.
//
// What the app relies on behaves as a browser's own recorder: `start(timeslice)`, `pause`, `resume`, `requestData`,
// `stop`, `state`, `mimeType` ("audio/ogg; codecs=opus"), the events dataavailable (a `BlobEvent`, or an event with its
// `data` where there is no such class), start, pause, resume, stop and error, each also as an `on…` property, and
// `MediaRecorder.isTypeSupported`. Paused, nothing is taken, and the time paused is not in the file. Stopped, the
// encoder gives what it holds, the last piece comes, then stop. The microphone taken back by the device (its track
// ended): the same, by itself.
//
// Installed only where `MediaRecorder` is missing and `AudioEncoder` exists; taken away again if the encoder turns out
// unable to make Opus, so that the app says this browser cannot record sound, as it does where neither exists.

const RATE = 48000
const BITRATE = 32000
const MIME = "audio/ogg; codecs=opus"
// The pre-skip when the encoder does not say its own: libopus's look-ahead at 48 kHz (RFC 7845, 4.2).
const PRE_SKIP = 312
// A page is closed once it holds this much sound (48 kHz samples), or 255 segments, whichever comes first.
const PAGE_SAMPLES = RATE
// How often the microphone's track is looked at (milliseconds): a track stopped by the page says nothing.
const TRACK_EVERY_MS = 250

// ---- Ogg ------------------------------------------------------------------------------------------------------------

// The Ogg checksum (RFC 3533): CRC-32 with the polynomial 0x04C11DB7, most significant bit first, from 0, nothing
// added at the end.
const CRC_TABLE = (() => {
	const table = new Uint32Array(256)
	for (let i = 0; i < 256; i++) {
		let r = i << 24
		for (let k = 0; k < 8; k++) r = r & 0x80000000 ? (r << 1) ^ 0x04c11db7 : r << 1
		table[i] = r >>> 0
	}
	return table
})()

function oggCrc(bytes) {
	let crc = 0
	for (let i = 0; i < bytes.length; i++) crc = ((crc << 8) ^ CRC_TABLE[((crc >>> 24) ^ bytes[i]) & 0xff]) >>> 0
	return crc
}

// How many 48 kHz samples an Opus packet decodes to, from its first byte (RFC 6716, 3.1): its frames' length by its
// configuration, times how many frames it holds. Zero for an empty packet.
function opusSamples(packet) {
	if (!packet.length) return 0
	const toc = packet[0]
	const config = toc >> 3
	let frame
	if (config < 12) frame = [480, 960, 1920, 2880][config & 3]
	else if (config < 16) frame = [480, 960][config & 1]
	else frame = [120, 240, 480, 960][config & 3]
	const code = toc & 3
	const frames = code === 0 ? 1 : code === 3 ? (packet.length > 1 ? packet[1] & 0x3f : 0) : 2
	return frame * frames
}

// The pre-skip an encoder's Opus description says (an OpusHead, as WebCodecs gives it), if it does.
function preSkipOf(description) {
	if (!description) return null
	const bytes =
		description instanceof ArrayBuffer
			? new Uint8Array(description)
			: new Uint8Array(description.buffer, description.byteOffset, description.byteLength)
	if (bytes.length < 19 || String.fromCharCode(...bytes.subarray(0, 8)) !== "OpusHead") return null
	return bytes[10] | (bytes[11] << 8)
}

const text = (words) => new TextEncoder().encode(words)

// Writes one Opus stream into Ogg pages. `headers()` first (the OpusHead and OpusTags pages), then each packet as it
// comes (`packet`, which answers the bytes of the pages it closed, if any), and `flush()` for the pages of what is left
// but the last packet, held back for the end; `flush(end)` closes the stream: its last page marked, its granule position
// the end of the sound (`end`, in samples after the pre-skip) where that is short of what the packets decode to (the
// encoder's padding, cut off). A granule position counts the samples the packets ended so far decode to, the
// pre-skip's included (RFC 7845, 4), and never goes back: so the last page always holds a packet (the one held back,
// if no other came), whose samples it can cut.
class OggOpusWriter {
	constructor({serial = 0, preSkip = PRE_SKIP, channels = 1, inputRate = RATE, vendor = "Polybius"} = {}) {
		this.serial = serial >>> 0
		this.preSkip = preSkip
		this.channels = channels
		this.inputRate = inputRate
		this.vendor = vendor
		this.sequence = 0
		// The samples of the packets already in pages, and the granule position of the last page written.
		this.paged = 0
		this.lastGranule = 0
		// The packets not yet in a page, each with the samples it decodes to.
		this.waiting = []
		this.ended = false
	}

	headers() {
		const head = new Uint8Array(19)
		const view = new DataView(head.buffer)
		head.set(text("OpusHead"), 0)
		head[8] = 1
		head[9] = this.channels
		view.setUint16(10, this.preSkip, true)
		view.setUint32(12, this.inputRate, true)
		view.setInt16(16, 0, true)
		head[18] = 0
		const vendor = text(this.vendor)
		const tags = new Uint8Array(8 + 4 + vendor.length + 4)
		const tagsView = new DataView(tags.buffer)
		tags.set(text("OpusTags"), 0)
		tagsView.setUint32(8, vendor.length, true)
		tags.set(vendor, 12)
		tagsView.setUint32(12 + vendor.length, 0, true)
		return concat([this.pages([{data: head, samples: 0}], 0x02), this.pages([{data: tags, samples: 0}], 0)])
	}

	// One packet more; answers the bytes of the pages it closed (none, mostly): those waiting go into a page before it
	// once they hold a second of sound, or it would take them past 255 segments. (So one always waits after it.)
	packet(data) {
		if (this.ended) throw new Error("the stream has ended")
		const segments = (p) => Math.floor(p.data.length / 255) + 1
		const packet = {data, samples: opusSamples(data)}
		const samples = this.waiting.reduce((n, p) => n + p.samples, 0)
		const taken = this.waiting.reduce((n, p) => n + segments(p), 0)
		const full = this.waiting.length > 0 && (samples >= PAGE_SAMPLES || taken + segments(packet) > 255)
		const pages = full ? this.pages(this.waiting.splice(0), 0) : new Uint8Array(0)
		this.waiting.push(packet)
		return pages
	}

	// The pages of the packets waiting but the last (held back for the stream's last page); with `end` (a number of
	// samples, or true), the stream's last, with them all.
	flush(end) {
		const last = end !== undefined && end !== false
		if (this.ended) throw new Error("the stream has ended")
		if (this.waiting.length < 2 && !last) return new Uint8Array(0)
		const packets = this.waiting
		this.waiting = last ? [] : [packets.pop()]
		if (last) this.ended = true
		const most = typeof end === "number" ? this.preSkip + Math.max(0, Math.round(end)) : Infinity
		return this.pages(packets, last ? 0x04 : 0, most)
	}

	// Pages for `packets`, at most 255 segments each: a packet longer than a page goes on in the next (marked as
	// continued), and a page where no packet ends has no granule position (-1). `flags` for the last page (2 first, 4
	// last); `most`, the most its granule position may be (the stream's end), never less than the page's before.
	pages(packets, flags, most = Infinity) {
		const segments = []
		for (const p of packets) {
			for (let n = p.data.length; ; n -= 255) {
				segments.push({size: Math.min(n, 255), samples: n < 255 ? p.samples : -1})
				if (n < 255) break
			}
		}
		const body = concat(packets.map((p) => p.data))
		const pages = []
		let at = 0
		let from = 0
		let continued = false
		do {
			const these = segments.slice(from, from + 255)
			from += these.length
			const size = these.reduce((n, s) => n + s.size, 0)
			const ends = these.filter((s) => s.samples >= 0)
			this.paged += ends.reduce((n, s) => n + s.samples, 0)
			const final = from >= segments.length
			let granule = ends.length || !these.length ? this.paged : -1
			if (final && granule >= 0) granule = Math.max(this.lastGranule, Math.min(granule, most))
			if (granule >= 0) this.lastGranule = granule
			const marks = (continued ? 0x01 : 0) | (final ? flags : 0)
			pages.push(this.page(body.subarray(at, at + size), these.map((s) => s.size), granule, marks))
			at += size
			continued = these.length > 0 && these[these.length - 1].samples < 0
		} while (from < segments.length)
		return concat(pages)
	}

	// One page: its body, its segments' sizes, its granule position (-1: none) and flags (1 continued, 2 first, 4 last).
	page(body, lacing, granule, flags) {
		const page = new Uint8Array(27 + lacing.length + body.length)
		const view = new DataView(page.buffer)
		page.set(text("OggS"), 0)
		page[4] = 0
		page[5] = flags
		if (granule < 0) {
			view.setUint32(6, 0xffffffff, true)
			view.setUint32(10, 0xffffffff, true)
		} else {
			view.setUint32(6, granule % 0x100000000, true)
			view.setUint32(10, Math.floor(granule / 0x100000000), true)
		}
		view.setUint32(14, this.serial, true)
		view.setUint32(18, this.sequence++, true)
		page[26] = lacing.length
		page.set(lacing, 27)
		page.set(body, 27 + lacing.length)
		view.setUint32(22, oggCrc(page), true)
		return page
	}
}

function concat(parts) {
	const all = new Uint8Array(parts.reduce((n, p) => n + p.length, 0))
	let at = 0
	for (const p of parts) {
		all.set(p, at)
		at += p.length
	}
	return all
}

// ---- The recorder ---------------------------------------------------------------------------------------------------

const ENCODER = {codec: "opus", sampleRate: RATE, numberOfChannels: 1, bitrate: BITRATE}
// Whether the encoder makes Opus here: known a moment after the page loads (`supported`), true until then.
let opus = null
let opusKnown = null

function supported() {
	opusKnown ??= AudioEncoder.isConfigSupported(ENCODER).then(
		(answer) => (opus = !!answer.supported),
		() => (opus = false)
	)
	return opusKnown
}

const isOgg = (type) => /^audio\/ogg\s*(;\s*codecs\s*=\s*"?opus"?\s*)?$/i.test(String(type).trim())

function blobEvent(data, timecode) {
	if (typeof BlobEvent === "function") {
		try {
			return new BlobEvent("dataavailable", {data, timecode})
		} catch {
			// (A BlobEvent class that cannot be made here: a plain event below.)
		}
	}
	const event = new Event("dataavailable")
	Object.defineProperty(event, "data", {value: data, enumerable: true})
	Object.defineProperty(event, "timecode", {value: timecode, enumerable: true})
	return event
}

const sleep = (ms) => new Promise((done) => setTimeout(done, ms))

class OggRecorder extends EventTarget {
	static isTypeSupported(type) {
		return opus !== false && isOgg(type)
	}

	constructor(stream, options = {}) {
		super()
		if (!stream || typeof stream.getAudioTracks !== "function") throw new TypeError("MediaRecorder needs a MediaStream")
		if (options.mimeType && !isOgg(options.mimeType)) {
			throw new DOMException(`${options.mimeType} cannot be recorded here`, "NotSupportedError")
		}
		if (opus === false) throw new DOMException("This browser cannot encode Opus", "NotSupportedError")
		this.stream = stream
		this.mimeType = MIME
		this.audioBitsPerSecond = BITRATE
		this.videoBitsPerSecond = 0
		this.state = "inactive"
		for (const type of ["dataavailable", "start", "pause", "resume", "stop", "error"]) {
			this[`on${type}`] = null
			this.addEventListener(type, (event) => this[`on${type}`]?.call(this, event))
		}
	}

	start(timeslice) {
		if (this.state !== "inactive") throw new DOMException("The recorder has started already", "InvalidStateError")
		if (!this.stream.getAudioTracks().some((t) => t.readyState === "live")) {
			throw new DOMException("The stream has no sound", "NotSupportedError")
		}
		this.state = "recording"
		this.bytes = []
		this.started = performance.now()
		this.fed = 0
		this.writer = null
		this.pending = Promise.resolve()
		this.stopping = false
		this.ready = this.open().then(
			() => {
				if (this.stopping) return
				this.fire(new Event("start"))
				const every = Number(timeslice)
				if (every > 0) this.slicer = setInterval(() => this.state === "recording" && this.emit(false), Math.max(every, 100))
			},
			(problem) => this.fail(problem)
		)
	}

	pause() {
		if (this.state === "inactive") throw new DOMException("The recorder is not recording", "InvalidStateError")
		if (this.state === "paused") return
		this.state = "paused"
		this.fire(new Event("pause"))
	}

	resume() {
		if (this.state === "inactive") throw new DOMException("The recorder is not recording", "InvalidStateError")
		if (this.state === "recording") return
		this.state = "recording"
		this.fire(new Event("resume"))
	}

	requestData() {
		if (this.state === "inactive") throw new DOMException("The recorder is not recording", "InvalidStateError")
		this.emit(true)
	}

	stop() {
		if (this.state === "inactive") return
		this.state = "inactive"
		this.stopping = true
		this.finish()
	}

	// ---- Inside ----

	fire(event) {
		this.dispatchEvent(event)
	}

	// The microphone into the encoder: an audio context at 48 kHz (where the browser makes one), the stream's sound
	// mixed down to one channel by the worklet (or a script processor), handed over in blocks. The context is made and
	// set running at once, as `start` is called, and its worklet loaded meanwhile: the recording starts (`start`) as
	// soon as both are, the sound taken from then on.
	async open() {
		const Context = globalThis.AudioContext || globalThis.webkitAudioContext
		if (!Context) throw new DOMException("This browser has no Web Audio", "NotSupportedError")
		let context
		try {
			context = new Context({sampleRate: RATE, latencyHint: "interactive"})
		} catch {
			context = new Context()
		}
		this.context = context
		const running = context.state === "running" ? Promise.resolve() : context.resume().catch(() => {})
		const worklet = context.audioWorklet && typeof AudioWorkletNode === "function" ? this.worklet(context) : Promise.resolve(false)
		if ((await supported()) === false) throw new DOMException("This browser cannot encode Opus", "NotSupportedError")
		const config = {...ENCODER, sampleRate: context.sampleRate}
		if (context.sampleRate !== RATE && !(await AudioEncoder.isConfigSupported(config).catch(() => ({}))).supported) {
			throw new DOMException(`Opus cannot be encoded from ${context.sampleRate} Hz here`, "NotSupportedError")
		}
		this.rate = context.sampleRate
		this.encoder = new AudioEncoder({output: (chunk, metadata) => this.encoded(chunk, metadata), error: (e) => this.fail(e)})
		this.encoder.configure(config)
		this.source = context.createMediaStreamSource(this.stream)
		const take = (block) => this.take(block)
		if (await worklet) {
			const shape = {numberOfInputs: 1, numberOfOutputs: 1, outputChannelCount: [1]}
			this.node = new AudioWorkletNode(context, "polybius-capture", shape)
			this.node.port.onmessage = (event) => take(event.data)
		} else {
			this.node = context.createScriptProcessor(4096, 1, 1)
			this.node.onaudioprocess = (event) => {
				const input = event.inputBuffer
				const block = new Float32Array(input.length)
				for (let c = 0; c < input.numberOfChannels; c++) {
					const channel = input.getChannelData(c)
					for (let i = 0; i < block.length; i++) block[i] += channel[i] / input.numberOfChannels
				}
				take(block)
			}
		}
		// (Silent: a node is only run when it leads to the speakers.)
		this.source.connect(this.node)
		this.node.connect(context.destination)
		// (A context the browser will not run, with no sound out to run it by or no press to let it, would record
		// nothing: said as an error instead.)
		if (context.state !== "running") await Promise.race([running, sleep(1000)])
		if (context.state !== "running") throw new DOMException("The browser does not run Web Audio here", "NotSupportedError")
		// The device taking the microphone back ends the track: the recording ends with it.
		this.ended = () => this.state !== "inactive" && this.stop()
		for (const track of this.stream.getAudioTracks()) track.addEventListener("ended", this.ended)
		this.watcher = setInterval(() => {
			if (!this.stream.getAudioTracks().some((t) => t.readyState === "live")) this.ended()
		}, TRACK_EVERY_MS)
	}

	async worklet(context) {
		try {
			await context.audioWorklet.addModule(new URL("./capture.js", import.meta.url).href)
			return true
		} catch {
			return false
		}
	}

	// A block of sound from the microphone: encoded, unless paused (its time is then not in the file).
	take(block) {
		if (this.state !== "recording" || !this.encoder || this.encoder.state !== "configured") return
		const data = new AudioData({
			format: "f32-planar",
			sampleRate: this.rate,
			numberOfFrames: block.length,
			numberOfChannels: 1,
			timestamp: Math.round((this.fed / this.rate) * 1e6),
			data: block,
		})
		this.fed += block.length
		this.encoder.encode(data)
		data.close()
	}

	encoded(chunk, metadata) {
		if (!this.writer) {
			const preSkip = preSkipOf(metadata?.decoderConfig?.description) ?? PRE_SKIP
			this.writer = new OggOpusWriter({serial: (Math.random() * 0x100000000) >>> 0, preSkip, inputRate: this.rate})
			this.bytes.push(this.writer.headers())
		}
		const packet = new Uint8Array(chunk.byteLength)
		chunk.copyTo(packet)
		const pages = this.writer.packet(packet)
		if (pages.length) this.bytes.push(pages)
	}

	// Hands over what was recorded since the last piece, once the encoder gave what it was handed: each piece whole
	// pages, so the pieces end to end are the file. `always`: even an empty piece (as `requestData` gives one).
	emit(always) {
		this.pending = this.pending.then(async () => {
			await this.settle()
			if (this.writer && !this.writer.ended) {
				const pages = this.writer.flush()
				if (pages.length) this.bytes.push(pages)
			}
			this.hand(always)
		}).catch((problem) => this.fail(problem))
		return this.pending
	}

	hand(always) {
		const parts = this.bytes.splice(0)
		if (!parts.length && !always) return
		this.fire(blobEvent(new Blob(parts, {type: MIME}), performance.now() - this.started))
	}

	// Until the encoder has given out what it was handed.
	async settle() {
		for (let i = 0; i < 50 && this.encoder?.state === "configured" && this.encoder.encodeQueueSize > 0; i++) await sleep(4)
		await sleep(0)
	}

	// The end: nothing more taken, the encoder emptied, the stream closed, the last piece, then stop.
	finish() {
		clearInterval(this.slicer)
		clearInterval(this.watcher)
		const before = this.pending
		// (Whatever fails on the way is said, and stop comes all the same.)
		this.pending = this.ready
			.then(() => before)
			.then(async () => {
				this.release()
				// (Nothing taken, nothing to give: no file of the encoder's padding alone.)
				if (this.fed > 0 && this.encoder?.state === "configured") await this.encoder.flush().catch(() => {})
				if (this.writer && !this.writer.ended) {
					// (The end of the sound in 48 kHz samples: the encoder's padding after it is cut.)
					this.bytes.push(this.writer.flush((this.fed * RATE) / this.rate))
				}
				this.hand(true)
			})
			.catch((problem) => this.fail(problem))
			.finally(() => {
				try {
					this.close()
				} catch {
					// (Closed already, or unable to: nothing more to free.)
				}
				this.fire(new Event("stop"))
			})
	}

	// Something went amiss: said (error), then ended as a stop is.
	fail(problem) {
		if (this.failed) return
		this.failed = true
		const error =
			problem instanceof DOMException ? problem : new DOMException(String(problem?.message || problem), "UnknownError")
		let event
		try {
			event = new ErrorEvent("error", {error, message: error.message})
		} catch {
			event = new Event("error")
		}
		if (!("error" in event)) Object.defineProperty(event, "error", {value: error})
		this.fire(event)
		if (this.state !== "inactive") this.stop()
	}

	release() {
		for (const track of this.stream.getAudioTracks()) track.removeEventListener("ended", this.ended)
		if (this.node) {
			this.node.onaudioprocess = null
			if (this.node.port) this.node.port.onmessage = null
		}
		try {
			this.source?.disconnect()
			this.node?.disconnect()
		} catch {
			// (Disconnected already.)
		}
	}

	close() {
		if (this.encoder && this.encoder.state !== "closed") this.encoder.close()
		this.context?.close().catch(() => {})
		this.encoder = this.context = this.source = this.node = null
	}
}

const missing = typeof window !== "undefined" && typeof window.MediaRecorder === "undefined"
if (missing && typeof AudioEncoder === "function" && typeof AudioData === "function") {
	window.MediaRecorder = OggRecorder
	supported().then((yes) => {
		if (!yes && window.MediaRecorder === OggRecorder) delete window.MediaRecorder
	})
}
