// The voice messages' sound, played at any speed with its pitch kept: an AudioWorklet (`polybius-stretch`) that holds
// a voice message's sound, decoded (voice.js), and plays it itself, stretched as it goes (WSOLA, the
// waveform-similarity overlap-add that suits speech). A speed or a place changes on the next few milliseconds, with
// no gap, no click and no jump: nothing is reloaded, and the sound goes on from exactly where it was.
//
// How: the sound is laid down in overlapping frames (30 ms, Hann-windowed, one every 15 ms of output). Each next frame
// is taken from where the speed puts it in the recording (`pos`, moving `speed` samples a sample), moved by up to
// 10 ms to where it best continues the frame before (their waveforms most alike), so the pieces join without a seam
// or a doubled sound. At 1× each frame is taken exactly where the one before continues: the recording as it is.
//
// The processor answers its node with where the sound heard is, in the recording's seconds (`at`), every 20 ms while
// it plays (`sounding`) and after every command, with the latest command's number (`seq`), so the page never takes a place from
// before its own last command.
//
// The core (`Stretcher`) needs no browser: tests/voice/*.test.mjs run it in Node.

const FRAME = 0.03
const TOLERANCE = 0.01
// The rough search's step, in samples (then refined around the best, sample by sample).
const COARSE = 4
// How long a pause takes to fade out, and a fade back in when playing on during it (seconds).
const FADE = 0.008
// How often the place is told while it plays (seconds).
const REPORT = 0.02

class Stretcher {
	constructor(rate) {
		this.rate = rate
		this.frame = Math.max(16, Math.floor((FRAME * rate) / 2) * 2)
		this.hop = this.frame / 2
		this.tolerance = Math.max(1, Math.floor(TOLERANCE * rate))
		this.window = new Float32Array(this.frame)
		for (let n = 0; n < this.frame; n++) this.window[n] = 0.5 - 0.5 * Math.cos((2 * Math.PI * n) / this.frame)
		this.fadeStep = 1 / Math.max(1, Math.round(FADE * rate))
		this.reportEvery = Math.max(1, Math.round(REPORT * rate))
		this.sound = new Float32Array(0)
		this.speed = 1
		// Whether it plays (a pause fading out still plays until silent), and where it is going (`target`: 1 to
		// play, 0 to pause), the gain moving towards it a fade's step a sample.
		this.playing = false
		this.gain = 0
		this.target = 0
		this.ended = false
		// Where the next frame is taken from, nominally (in samples of the recording; fractional).
		this.pos = 0
		// Where the frame laid down last starts (-1: none, the sound starts or jumps: the next frame is not searched).
		this.previous = -1
		// The frames overlapping, summed; its first hop is final once the next frame is in (`ready`).
		this.sum = new Float32Array(this.frame)
		this.ready = new Float32Array(this.hop)
		this.read = this.hop
		// Where the frame before the one laid down last starts (-1: none): the two sound together in `ready`.
		this.before = -1
		// A jump asked while it plays: the hop under way ends first, but the place is already the new one.
		this.jumped = false
		this.sinceReport = 0
		this.seq = 0
		this.reports = []
	}

	// Where the sound heard now is, in samples of the recording: within a hop, two frames sound together, the one
	// before fading out as the next rises, so the place is theirs weighed by their windows (it moves on smoothly, and
	// never goes back).
	heard() {
		if (this.jumped || this.previous < 0) return this.pos
		const ahead = this.previous + this.read
		if (this.read >= this.hop || this.before < 0) return ahead
		const rising = this.window[this.read]
		return rising * ahead + (1 - rising) * (this.before + this.hop + this.read)
	}

	// A sample of the recording (silence around it).
	at(i) {
		return i >= 0 && i < this.sound.length ? this.sound[i] : 0
	}

	// Forgets the frames under way (a new sound, a jump, a stop): the next frame starts afresh.
	clear() {
		this.previous = -1
		this.before = -1
		this.jumped = false
		this.sum.fill(0)
		this.read = this.hop
	}

	// Tells where it is; `sounding`: from the sound made (it really plays), not in answer to a command.
	report(sounding = false) {
		this.sinceReport = 0
		const playing = this.playing && this.target === 1
		this.reports.push({seq: this.seq, at: this.heard() / this.rate, playing, sounding: sounding && playing, ended: this.ended})
	}

	// A command from the page: {type: load | play | pause | seek | speed | stop, seq, …}.
	command(message) {
		if (typeof message.seq === "number") this.seq = message.seq
		switch (message.type) {
			case "load":
				this.sound = message.sound instanceof Float32Array ? message.sound : new Float32Array(0)
				this.playing = false
				this.gain = 0
				this.target = 0
				this.ended = false
				this.pos = Math.max(0, (message.at || 0) * this.rate)
				this.clear()
				break
			case "play":
				if (this.ended || this.pos >= this.sound.length) {
					this.pos = 0
					this.ended = false
				}
				if (!this.playing) {
					// (From silence: the first frame's window rises from zero, so it starts without a click.)
					this.clear()
					this.gain = 1
				}
				this.playing = true
				this.target = 1
				break
			case "pause":
				if (this.playing) this.target = 0
				break
			case "stop":
				this.pos = this.heard()
				this.playing = false
				this.gain = 0
				this.target = 0
				this.clear()
				break
			case "seek":
				this.pos = Math.max(0, (message.at || 0) * this.rate)
				this.ended = false
				// (Playing, the hop under way ends as it was, and the next frame is laid over the end of the one before: a
				// crossfade, not a click. Meanwhile, the sound heard is said to be where it goes.)
				this.previous = -1
				if (this.playing) this.jumped = true
				else this.clear()
				break
			case "speed":
				if (message.speed > 0 && Number.isFinite(message.speed)) this.speed = message.speed
				break
		}
		this.report()
	}

	// Lays down the next frame, and makes the next hop of sound final (`ready`).
	nextHop() {
		const {frame, hop, sum, window} = this
		const nominal = Math.round(this.pos)
		let start
		if (this.previous < 0) {
			start = nominal
		} else {
			const natural = this.previous + hop
			if (this.speed === 1 && Math.abs(natural - nominal) <= this.tolerance) {
				// (At 1×, the recording as it is: the frame continues the one before exactly.)
				start = natural
				this.pos = natural
			} else {
				start = this.bestJoin(natural, nominal - this.tolerance, nominal + this.tolerance)
			}
		}
		const sound = this.sound
		const length = sound.length
		if (start >= 0 && start + frame <= length) {
			for (let n = 0; n < frame; n++) sum[n] += sound[start + n] * window[n]
		} else {
			for (let n = 0; n < frame; n++) sum[n] += this.at(start + n) * window[n]
		}
		this.ready.set(sum.subarray(0, hop))
		sum.copyWithin(0, hop)
		sum.fill(0, hop)
		this.read = 0
		this.jumped = false
		this.before = this.previous
		this.previous = start
		this.pos += hop * this.speed
	}

	// Where, between `low` and `high`, a frame's first half is most like the sound that naturally follows the frame
	// before (from `natural`): normalised cross-correlation, every `COARSE` samples, then sample by sample around the
	// best.
	bestJoin(natural, low, high) {
		const overlap = this.hop
		const sound = this.sound
		const length = sound.length
		const likeness = (start, step) => {
			let dot = 0
			let energy = 0
			if (start >= 0 && start + overlap <= length && natural >= 0 && natural + overlap <= length) {
				for (let i = 0; i < overlap; i += step) {
					const c = sound[start + i]
					dot += c * sound[natural + i]
					energy += c * c
				}
			} else {
				for (let i = 0; i < overlap; i += step) {
					const c = this.at(start + i)
					dot += c * this.at(natural + i)
					energy += c * c
				}
			}
			return energy <= 1e-12 ? 0 : dot / Math.sqrt(energy)
		}
		let best = low
		let bestScore = -Infinity
		for (let start = low; start <= high; start += COARSE) {
			const score = likeness(start, 2)
			if (score > bestScore) {
				bestScore = score
				best = start
			}
		}
		const from = Math.max(low, best - COARSE)
		const to = Math.min(high, best + COARSE)
		bestScore = -Infinity
		for (let start = from; start <= to; start++) {
			const score = likeness(start, 1)
			if (score > bestScore) {
				bestScore = score
				best = start
			}
		}
		return best
	}

	// Fills `out` with the next samples of sound (silence when it does not play).
	render(out) {
		const n = out.length
		for (let i = 0; i < n; i++) {
			if (!this.playing) {
				out[i] = 0
				continue
			}
			if (this.heard() >= this.sound.length) {
				// Played to its end.
				this.pos = this.sound.length
				this.playing = false
				this.gain = 0
				this.target = 0
				this.ended = true
				this.clear()
				this.report()
				out[i] = 0
				continue
			}
			if (this.read >= this.hop) this.nextHop()
			let sample = this.ready[this.read] * this.gain
			this.read++
			if (this.gain !== this.target) {
				this.gain = this.target > this.gain ? Math.min(1, this.gain + this.fadeStep) : Math.max(0, this.gain - this.fadeStep)
				if (this.gain === 0 && this.target === 0) {
					// Paused: silent now, it holds the place heard.
					this.pos = this.heard()
					this.playing = false
					this.clear()
					this.report()
				}
			}
			out[i] = sample
		}
		if (this.playing) {
			this.sinceReport += n
			if (this.sinceReport >= this.reportEvery) this.report(true)
		}
	}

	// The reports since last asked.
	take() {
		const reports = this.reports
		this.reports = []
		return reports
	}
}

if (typeof AudioWorkletProcessor !== "undefined" && typeof registerProcessor === "function") {
	class StretchProcessor extends AudioWorkletProcessor {
		constructor() {
			super()
			this.stretcher = new Stretcher(sampleRate)
			this.port.onmessage = (event) => {
				this.stretcher.command(event.data)
				this.flush()
			}
		}

		flush() {
			for (const report of this.stretcher.take()) this.port.postMessage(report)
		}

		process(_inputs, outputs) {
			const output = outputs[0]
			if (output && output.length) {
				this.stretcher.render(output[0])
				for (let channel = 1; channel < output.length; channel++) output[channel].set(output[0])
			}
			this.flush()
			return true
		}
	}
	registerProcessor("polybius-stretch", StretchProcessor)
}
