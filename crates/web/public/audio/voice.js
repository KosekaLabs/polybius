// The voice messages' player, below player.rs: an object that behaves as an audio element (`src`, `currentTime`,
// `duration`, `paused`, `ended`, `playbackRate`, `play()`, `pause()`, and the same events: play, playing, pause,
// ended, timeupdate, durationchange, loadedmetadata, error), but plays the voice message itself, through Web Audio.
//
// Why: an audio element changes its speed as Safari likes (a method made for music, which smears speech into an
// echo, and glitches at the change), and a voice made faster here had to be swapped in, seconds later, at a place
// that could slip back. Here the voice message is decoded ahead (`prepare`, as it shows), handed whole to the
// stretching processor (stretch.js) and played by it: a speed, a pause, a place changes on the next few milliseconds,
// from exactly where the sound is, without anything reloaded.
//
// Where the browser has no AudioWorklet, or cannot decode a file, an audio element plays it instead, behind the same
// object (the browser's own rate, its pitch kept).
//
// window.polybiusVoice = {create, prepare}: `create()` makes the player (one per page), `prepare(url)` decodes a
// file ahead. window.polybiusVoicePause() pauses the voice message playing (an audio file starting: one sound at a
// time).

// How much decoded sound is kept ahead, in samples (about six minutes at 48 kHz): the one playing is always kept.
const KEPT_SAMPLES = 48000 * 60 * 6
// How often the place is told to the page while it plays (milliseconds), as an audio element's timeupdate.
const TIME_EVERY_MS = 100
// How long the audio stays awake once nothing plays (milliseconds): then it sleeps (no work, no battery), and the next
// press wakes it.
const SLEEP_AFTER_MS = 15000

let context = null
let worklet = null
const decoded = new Map()

// The audio context (made once; it starts suspended, and plays from a press).
function audioContext() {
	if (context) return context
	const Context = globalThis.AudioContext || globalThis.webkitAudioContext
	if (!Context) return null
	try {
		context = new Context({latencyHint: "interactive"})
	} catch {
		try {
			context = new Context()
		} catch {
			return null
		}
	}
	return context
}

// The stretching processor's module, loaded once: true when it can be used.
function processor() {
	if (worklet) return worklet
	const ctx = audioContext()
	if (!ctx || !ctx.audioWorklet || typeof AudioWorkletNode === "undefined") {
		worklet = Promise.resolve(false)
		return worklet
	}
	worklet = ctx.audioWorklet.addModule(new URL("./stretch.js", import.meta.url).href).then(
		() => true,
		() => false
	)
	return worklet
}

// A file's sound, decoded at the context's rate, mono (a Float32Array), or null if the browser cannot decode it.
// Kept by its URL, the latest used last; past `KEPT_SAMPLES` in all, the oldest go (but `keep`).
function decode(url, keep) {
	let entry = decoded.get(url)
	if (entry) {
		decoded.delete(url)
		decoded.set(url, entry)
		return entry.sound
	}
	const ctx = audioContext()
	if (!ctx) return Promise.resolve(null)
	entry = {length: 0, sound: null}
	entry.sound = (async () => {
		try {
			const response = await fetch(url)
			if (!response.ok) return null
			const bytes = await response.arrayBuffer()
			const buffer = await new Promise((resolve, reject) => {
				const promise = ctx.decodeAudioData(bytes, resolve, reject)
				if (promise && promise.then) promise.then(resolve, reject)
			})
			const channels = buffer.numberOfChannels
			const sound = new Float32Array(buffer.length)
			for (let channel = 0; channel < channels; channel++) {
				const data = buffer.getChannelData(channel)
				for (let i = 0; i < data.length; i++) sound[i] += data[i] / channels
			}
			entry.length = sound.length
			trim(keep)
			return sound
		} catch {
			return null
		}
	})()
	decoded.set(url, entry)
	return entry.sound
}

function trim(keep) {
	let total = 0
	for (const entry of decoded.values()) total += entry.length
	for (const [url, entry] of decoded) {
		if (total <= KEPT_SAMPLES) break
		if (url === keep || url === playing || !entry.length) continue
		decoded.delete(url)
		total -= entry.length
	}
}

// The file the player holds (never let go of while it does).
let playing = null
// While the microphone is open (recording a voice message), never suspend or wake the shared AudioContext: on iOS
// Safari, suspending AudioContext 15 s after pausing playback (SLEEP_AFTER_MS) or decoding audio mid-recording
// disrupts AVAudioSession and causes MediaRecorder to fire `onstop` spontaneously.
let recordingActive = false
const deferredPrepare = new Set()

// Decodes a file ahead (a voice message shown), so that it plays at once. Deferred while recording.
function prepare(url) {
	if (typeof url !== "string" || !url) return
	if (recordingActive) {
		if (deferredPrepare.size < 8) deferredPrepare.add(url)
		return
	}
	processor().then((ok) => {
		if (ok && !recordingActive) decode(url)
	})
}

function setRecording(active) {
	recordingActive = Boolean(active)
	if (recordingActive) {
		if (made) clearTimeout(made._sleep)
		return
	}
	if (made && made._paused) made.rest()
	if (deferredPrepare.size) {
		const queued = [...deferredPrepare]
		deferredPrepare.clear()
		for (const url of queued) prepare(url)
	}
}

class Voice extends EventTarget {
	constructor() {
		super()
		this._src = ""
		this._time = 0
		this._duration = NaN
		this._paused = true
		this._ended = false
		this._rate = 1
		this._defaultRate = 1
		// Each command to the processor has a number; what it answers to an earlier one is let go.
		this._seq = 0
		// The sound is in the processor (else it is being decoded, or an element plays this file).
		this._loaded = false
		// Waiting for the sound to start after play().
		this._starting = false
		this._lastTime = 0
		this._element = null
		this._node = null
		this._node_made = null
	}

	// The processor's node (made once, when the module is in), or null where there is none.
	node() {
		if (this._node_made) return this._node_made
		this._node_made = processor().then((ok) => {
			if (!ok) return null
			try {
				const node = new AudioWorkletNode(context, "polybius-stretch", {
					numberOfInputs: 0,
					numberOfOutputs: 1,
					outputChannelCount: [1],
				})
				node.connect(context.destination)
				node.port.onmessage = (event) => this.heard(event.data)
				this._node = node
				context.onstatechange = () => {
					// (The system took the sound away, a call or the page hidden say: it is paused, as an element would
					// be, rather than showing it plays in silence. The next press plays on, waking it.)
					if (context.state !== "running" && !this._paused) this.pause()
				}
				return node
			} catch {
				return null
			}
		})
		return this._node_made
	}

	send(message) {
		this._seq++
		if (this._node) this._node.port.postMessage({...message, seq: this._seq})
	}

	fire(type) {
		this.dispatchEvent(new Event(type))
	}

	// Nothing plays: the audio sleeps a while later, unless something plays again meanwhile or the microphone is active.
	rest() {
		clearTimeout(this._sleep)
		if (recordingActive) return
		this._sleep = setTimeout(() => {
			if (!recordingActive && this._paused && context && context.state === "running") context.suspend().catch(() => {})
		}, SLEEP_AFTER_MS)
	}

	// What the processor says: where the sound heard is.
	heard(report) {
		if (!report || report.seq !== this._seq || this._element || !this._loaded) return
		if (Number.isFinite(report.at)) this._time = Math.min(report.at, Number.isFinite(this._duration) ? this._duration : report.at)
		if (report.ended && !this._ended && !this._paused) {
			this._ended = true
			this._paused = true
			this._starting = false
			this.fire("timeupdate")
			this.fire("pause")
			this.fire("ended")
			this.rest()
			return
		}
		if (this._paused) return
		if (this._starting && report.sounding) {
			this._starting = false
			this.fire("playing")
		}
		const now = Date.now()
		if (now - this._lastTime >= TIME_EVERY_MS) {
			this._lastTime = now
			this.fire("timeupdate")
		}
	}

	get src() {
		return this._src
	}

	set src(url) {
		url = String(url || "")
		// (As an element: loading another file stops the one before, without a pause event of its own.)
		this._paused = true
		this._starting = false
		this._ended = false
		this._time = 0
		this._loaded = false
		const hadDuration = Number.isFinite(this._duration)
		this._duration = NaN
		this._src = url
		playing = url || null
		if (this._element) {
			this._element.pause()
			this._element.removeAttribute("src")
			this._element.load()
			this._element = null
		}
		this.send({type: "stop"})
		if (hadDuration) this.fire("durationchange")
		if (!url) return
		this.node().then(async (node) => {
			const sound = node ? await decode(url, url) : null
			if (this._src !== url) return
			if (!sound) {
				this.toElement(url)
				return
			}
			this._loaded = true
			this._duration = sound.length / context.sampleRate
			this.send({type: "load", sound, at: this._time})
			this.send({type: "speed", speed: this._rate})
			this.fire("durationchange")
			this.fire("loadedmetadata")
			if (!this._paused) {
				this.send({type: "play"})
			}
		})
	}

	// Plays this file with an audio element instead (no processor here, or a file it cannot decode).
	toElement(url) {
		const element = new Audio()
		element.preload = "auto"
		element.preservesPitch = true
		element.webkitPreservesPitch = true
		for (const type of ["play", "playing", "pause", "ended", "timeupdate", "durationchange", "loadedmetadata", "error"]) {
			element.addEventListener(type, () => {
				if (this._element === element) this.fire(type)
			})
		}
		this._element = element
		element.src = url
		element.defaultPlaybackRate = this._rate
		element.playbackRate = this._rate
		if (this._time > 0) element.currentTime = this._time
		if (!this._paused) {
			this._paused = true
			element.play().catch(() => {})
		}
	}

	get currentTime() {
		return this._element ? this._element.currentTime : this._time
	}

	set currentTime(seconds) {
		if (this._element) {
			this._element.currentTime = seconds
			return
		}
		seconds = Math.max(0, Number(seconds) || 0)
		if (Number.isFinite(this._duration)) seconds = Math.min(seconds, this._duration)
		this._time = seconds
		this._ended = false
		if (this._loaded) this.send({type: "seek", at: seconds})
	}

	get duration() {
		return this._element ? this._element.duration : this._duration
	}

	get paused() {
		return this._element ? this._element.paused : this._paused
	}

	get ended() {
		return this._element ? this._element.ended : this._ended
	}

	get playbackRate() {
		return this._rate
	}

	set playbackRate(rate) {
		rate = Number(rate)
		if (!(rate > 0) || !Number.isFinite(rate)) return
		this._rate = rate
		if (this._element) this._element.playbackRate = rate
		else if (this._loaded) this.send({type: "speed", speed: rate})
	}

	get defaultPlaybackRate() {
		return this._defaultRate
	}

	set defaultPlaybackRate(rate) {
		this._defaultRate = rate
		if (this._element) this._element.defaultPlaybackRate = rate
	}

	play() {
		// (An audio file playing pauses: one sound at a time.)
		window.polybiusAudioFiles?.pause()
		if (this._element) return this._element.play()
		// (Within the press: a context wakes only then.)
		const ctx = audioContext()
		clearTimeout(this._sleep)
		const waking = ctx && ctx.state !== "running" ? ctx.resume() : Promise.resolve()
		if (!this._src) return Promise.reject(new DOMException("No voice message", "NotSupportedError"))
		if (!this._paused) return Promise.resolve()
		if (this._ended) {
			this._ended = false
			this._time = 0
			if (this._loaded) this.send({type: "seek", at: 0})
		}
		this._paused = false
		this._starting = true
		this.fire("play")
		if (this._loaded) this.send({type: "play"})
		return Promise.resolve(waking).then(
			() => undefined,
			(error) => {
				if (!this._paused) {
					this._paused = true
					this._starting = false
					this.send({type: "pause"})
					this.fire("pause")
				}
				throw error
			}
		)
	}

	pause() {
		if (this._element) {
			this._element.pause()
			return
		}
		if (this._paused) return
		this._paused = true
		this._starting = false
		if (this._loaded) this.send({type: "pause"})
		this.fire("pause")
		this.rest()
	}
}

let made = null

function create() {
	if (!made) made = new Voice()
	return made
}

window.polybiusVoice = {create, prepare, setRecording}

// Pauses the voice message playing, if one is (an audio file starting: one sound at a time).
window.polybiusVoicePause = () => {
	if (made && !made.paused) made.pause()
}
