// The microphone's sound for the recorder of browsers with no `MediaRecorder` of their own (record.js), taken on the
// audio thread: each block mixed down to one channel and handed to the page in batches of about 21 milliseconds (a few
// messages a second rather than hundreds). It plays nothing.

const BATCH = 1024

class CaptureProcessor extends AudioWorkletProcessor {
	constructor() {
		super()
		this.batch = new Float32Array(BATCH)
		this.filled = 0
	}

	process(inputs) {
		const input = inputs[0]
		// (No channel: the stream gives nothing now, the device taken back say. Nothing is counted for it.)
		if (!input || !input.length) return true
		const frames = input[0].length
		for (let i = 0; i < frames; i++) {
			let sum = 0
			for (let c = 0; c < input.length; c++) sum += input[c][i]
			this.batch[this.filled++] = sum / input.length
			if (this.filled === BATCH) {
				this.port.postMessage(this.batch, [this.batch.buffer])
				this.batch = new Float32Array(BATCH)
				this.filled = 0
			}
		}
		return true
	}
}

registerProcessor("polybius-capture", CaptureProcessor)
