// The stretching processor (public/audio/stretch.js): a voice message played at any speed with its pitch kept, a speed
// or a place changed at once, without a gap, a click, an echo or a jump back. node crates/web/tests/voice/stretch.test.mjs
import assert from "node:assert/strict"
import {done, loadStretcher, test} from "./load.mjs"

const Stretcher = loadStretcher()
const RATE = 48000
const SPEEDS = [1, 1.5, 2, 2.5, 3]
const BLOCK = 128

function tone(hz, seconds, amplitude = 0.5) {
	const sound = new Float32Array(Math.round(seconds * RATE))
	for (let i = 0; i < sound.length; i++) sound[i] = amplitude * Math.sin((2 * Math.PI * hz * i) / RATE)
	return sound
}

// A voice-like sound: a few harmonics of a pitch gliding between 110 and 160 Hz, its loudness moving as syllables.
function voice(seconds) {
	const sound = new Float32Array(Math.round(seconds * RATE))
	let phase = 0
	for (let i = 0; i < sound.length; i++) {
		const t = i / RATE
		const pitch = 135 + 25 * Math.sin(2 * Math.PI * 0.7 * t)
		phase += (2 * Math.PI * pitch) / RATE
		const syllable = 0.55 + 0.45 * Math.sin(2 * Math.PI * 4 * t)
		sound[i] = 0.25 * syllable * (Math.sin(phase) + 0.5 * Math.sin(2 * phase) + 0.3 * Math.sin(3 * phase))
	}
	return sound
}

function made(sound, speed = 1) {
	const stretcher = new Stretcher(RATE)
	let seq = 0
	const send = (message) => stretcher.command({...message, seq: ++seq})
	send({type: "load", sound, at: 0})
	send({type: "speed", speed})
	stretcher.take()
	return {stretcher, send}
}

// Renders `seconds` of output (or until it stops), block by block; `each(block index, stretcher)` may send commands
// between blocks. Answers the sound and the place heard after each block.
function play(stretcher, seconds, each = () => {}, block = BLOCK) {
	const blocks = Math.ceil((seconds * RATE) / block)
	const out = new Float32Array(blocks * block)
	const places = []
	const buffer = new Float32Array(block)
	for (let b = 0; b < blocks; b++) {
		each(b, stretcher)
		stretcher.render(buffer)
		out.set(buffer, b * block)
		places.push(stretcher.heard())
	}
	return {out, places}
}

// The dominant frequency of a stretch of sound, from its zero crossings.
function frequency(sound, from, to) {
	let crossings = 0
	for (let i = from + 1; i < to; i++) if ((sound[i - 1] < 0) !== (sound[i] < 0)) crossings++
	return (crossings / 2) * (RATE / (to - from))
}

function rms(sound, from = 0, to = sound.length) {
	let sum = 0
	for (let i = from; i < to; i++) sum += sound[i] * sound[i]
	return Math.sqrt(sum / Math.max(1, to - from))
}

// The largest step between two samples: a click is a step far larger than the sound's own.
function largestStep(sound, from = 1, to = sound.length) {
	let largest = 0
	for (let i = Math.max(1, from); i < to; i++) largest = Math.max(largest, Math.abs(sound[i] - sound[i - 1]))
	return largest
}

function playedUntilEnd(out) {
	let last = 0
	for (let i = 0; i < out.length; i++) if (out[i] !== 0) last = i
	return last + 1
}

await test("at 1×, the recording as it is, sample for sample (past its first 15 ms, which rise from silence)", () => {
	const sound = voice(2)
	const {stretcher, send} = made(sound)
	send({type: "play"})
	const {out} = play(stretcher, 2.2)
	const hop = stretcher.hop
	let worst = 0
	for (let i = hop; i < sound.length; i++) worst = Math.max(worst, Math.abs(out[i] - sound[i]))
	assert.ok(worst < 1e-5, `differs by ${worst}`)
	for (let i = 1; i < hop; i++) assert.ok(Math.abs(out[i]) <= Math.abs(sound[i]) + 1e-6)
})

for (const speed of SPEEDS.slice(1)) {
	await test(`at ${speed}×, a tone keeps its pitch and its loudness, and lasts ${1 / speed} of its length`, () => {
		const sound = tone(220, 3)
		const {stretcher, send} = made(sound, speed)
		send({type: "play"})
		const {out} = play(stretcher, 3)
		const length = playedUntilEnd(out)
		const expected = sound.length / speed
		assert.ok(Math.abs(length - expected) <= stretcher.hop + BLOCK, `lasted ${length} samples, not ${expected}`)
		const from = Math.round(0.1 * RATE)
		const to = Math.round(length - 0.1 * RATE)
		const hz = frequency(out, from, to)
		assert.ok(Math.abs(hz - 220) < 220 * 0.01, `pitch ${hz} Hz`)
		const loudness = rms(out, from, to) / rms(sound)
		assert.ok(loudness > 0.9 && loudness < 1.1, `loudness ${loudness}`)
		assert.ok(largestStep(out, from, to) < 0.5 * ((2 * Math.PI * 220) / RATE) * 1.6, "a click")
	})

	await test(`at ${speed}×, a short burst is heard once, with no echo after it`, () => {
		const sound = new Float32Array(2 * RATE)
		const burst = Math.round(0.02 * RATE)
		const at = RATE
		for (let i = 0; i < burst; i++) sound[at + i] = 0.8 * Math.sin((2 * Math.PI * 1000 * i) / RATE)
		const {stretcher, send} = made(sound, speed)
		send({type: "play"})
		const {out} = play(stretcher, 2)
		const loud = []
		for (let i = 0; i < out.length; i++) if (Math.abs(out[i]) > 0.05) loud.push(i)
		assert.ok(loud.length > 0, "the burst is not heard")
		const span = loud[loud.length - 1] - loud[0]
		assert.ok(span <= burst / speed + stretcher.frame, `heard over ${span} samples`)
		const where = loud[0] / RATE
		assert.ok(Math.abs(where - 1 / speed) < 0.03, `heard at ${where}s`)
	})
}

await test("a speed changes at once (within one 15 ms frame), and the place never goes back", () => {
	const sound = voice(6)
	const {stretcher, send} = made(sound)
	send({type: "play"})
	const changeAt = Math.round((0.5 * RATE) / BLOCK)
	const {places} = play(stretcher, 2, (b) => {
		if (b === changeAt) send({type: "speed", speed: 2})
	})
	for (let b = 1; b < places.length; b++) assert.ok(places[b] >= places[b - 1], `went back at block ${b}`)
	// Within a frame and a block of the change, the place moves twice as fast.
	const settle = Math.ceil((stretcher.hop + BLOCK) / BLOCK) + 1
	// (Over 40 blocks: within a frame, the place moves by the frames' joins, up to 10 ms either way.)
	const before = places[changeAt - 1] - places[changeAt - 41]
	const after = places[changeAt + settle + 40] - places[changeAt + settle]
	const slack = stretcher.tolerance + 1
	assert.ok(Math.abs(before - 40 * BLOCK) <= slack, `before: ${before}`)
	assert.ok(Math.abs(after - 80 * BLOCK) <= 2 * slack, `after: ${after}`)
})

await test("changing the speed as it plays keeps the pitch, with no click and no gap", () => {
	const sound = tone(200, 8)
	const {stretcher, send} = made(sound)
	send({type: "play"})
	let next = 0
	const {out} = play(stretcher, 3, (b) => {
		// (Every 30 blocks, about 80 ms: through every speed, many times.)
		if (b % 30 === 0) send({type: "speed", speed: SPEEDS[next++ % SPEEDS.length]})
	})
	const from = stretcher.hop
	const to = Math.round(2.9 * RATE)
	assert.ok(largestStep(out, from, to) < 0.5 * ((2 * Math.PI * 200) / RATE) * 1.6, "a click")
	for (let at = from; at + 2400 < to; at += 2400) {
		const loudness = rms(out, at, at + 2400) / rms(sound)
		assert.ok(loudness > 0.85 && loudness < 1.15, `a dip or a gap at ${at}: ${loudness}`)
	}
	// (Its pitch over 200 ms at a time: zero crossings count it to a crossing.)
	for (let at = from; at + 9600 < to; at += 4800) {
		const hz = frequency(out, at, at + 9600)
		assert.ok(Math.abs(hz - 200) < 200 * 0.03, `pitch ${hz} Hz at ${at}`)
	}
})

await test("the place said is the sound heard: a mark in the recording is heard when the place reaches it", () => {
	// Silence with a click every 0.25 s; played at speeds changing as it goes.
	const sound = new Float32Array(12 * RATE)
	const marks = []
	for (let t = 0.25; t < 11.5; t += 0.25) {
		const at = Math.round(t * RATE)
		marks.push(at)
		for (let i = 0; i < 96; i++) sound[at + i] = 0.9 * Math.sin((2 * Math.PI * 2000 * i) / RATE) * Math.sin((Math.PI * i) / 96)
	}
	const {stretcher, send} = made(sound)
	send({type: "play"})
	let next = 1
	const block = 16
	const {out, places} = play(
		stretcher,
		5,
		(b) => {
			if (b > 0 && b % 3000 === 0) send({type: "speed", speed: SPEEDS[next++ % SPEEDS.length]})
		},
		block
	)
	// Each mark heard: where the place was said to be then.
	let checked = 0
	let i = 0
	while (i < out.length) {
		if (Math.abs(out[i]) > 0.2) {
			const said = places[Math.floor(i / block)]
			const nearest = marks.reduce((a, b) => (Math.abs(b - said) < Math.abs(a - said) ? b : a))
			assert.ok(Math.abs(said - nearest) < 0.02 * RATE, `a mark heard at ${said / RATE}s, nearest ${nearest / RATE}s`)
			checked++
			i += Math.round(0.05 * RATE)
		} else i++
	}
	assert.ok(checked >= 20, `only ${checked} marks heard`)
})

await test("a pause fades out in a few milliseconds, and playing on starts from exactly where it was heard", () => {
	const sound = tone(300, 4)
	const {stretcher, send} = made(sound, 1.5)
	send({type: "play"})
	play(stretcher, 1)
	send({type: "pause"})
	const {out: fading} = play(stretcher, 0.05)
	const silentFrom = fading.findIndex((_, i) => fading.subarray(i).every((s) => s === 0))
	assert.ok(silentFrom > 0 && silentFrom <= 0.012 * RATE, `silent after ${silentFrom} samples`)
	assert.ok(largestStep(fading) < 0.5 * ((2 * Math.PI * 300) / RATE) * 1.6, "a click as it pauses")
	assert.equal(stretcher.playing, false)
	const reports = stretcher.take()
	const stopped = reports[reports.length - 1]
	assert.equal(stopped.playing, false)
	assert.ok(Math.abs(stopped.at - stretcher.pos / RATE) < 1e-9)
	const where = stretcher.pos
	send({type: "play"})
	assert.ok(Math.abs(stretcher.heard() - where) < 1e-6, "it moved while paused")
	const {out} = play(stretcher, 0.1)
	assert.ok(Math.abs(out[0]) < 0.01, "it starts with a click")
	assert.ok(largestStep(out) < 0.5 * ((2 * Math.PI * 300) / RATE) * 1.6, "a click as it starts")
})

await test("playing on during a pause's fade rises back, without a click and without stopping", () => {
	const sound = tone(250, 3)
	const {stretcher, send} = made(sound)
	send({type: "play"})
	play(stretcher, 0.5)
	send({type: "pause"})
	const {out: a} = play(stretcher, 0.004)
	send({type: "play"})
	const {out: b} = play(stretcher, 0.1)
	const both = new Float32Array(a.length + b.length)
	both.set(a)
	both.set(b, a.length)
	assert.ok(largestStep(both) < 0.5 * ((2 * Math.PI * 250) / RATE) * 1.6, "a click")
	assert.ok(rms(b, b.length - 2400) > 0.3, "it did not play on")
})

await test("a place set as it plays is said at once, then heard after a crossfade, without a click", () => {
	const sound = tone(220, 10)
	const {stretcher, send} = made(sound, 2)
	send({type: "play"})
	play(stretcher, 0.5)
	send({type: "seek", at: 7})
	const reports = stretcher.take()
	assert.equal(reports[reports.length - 1].at, 7)
	const {out, places} = play(stretcher, 0.2)
	assert.ok(places.every((p) => p >= 7 * RATE), "the place went back")
	assert.ok(largestStep(out) < 0.5 * ((2 * Math.PI * 220) / RATE) * 1.6, "a click")
	// (Heard from 7 s once the hop under way ends, at most 15 ms later, after a frame's crossfade: 7.4 s, less that.)
	const last = places[places.length - 1] / RATE
	assert.ok(last > 7.3 && last <= 7.4, `at ${last}s`)
})

await test("a place set while paused is where it starts", () => {
	const sound = voice(5)
	const {stretcher, send} = made(sound)
	send({type: "seek", at: 3})
	send({type: "play"})
	const {places} = play(stretcher, 0.1)
	assert.ok(Math.abs(places[places.length - 1] / RATE - 3.1) < 0.005)
})

for (const speed of SPEEDS) {
	await test(`at ${speed}×, it ends at the recording's end, says so, and starts over when played again`, () => {
		const sound = voice(1)
		const {stretcher, send} = made(sound, speed)
		send({type: "play"})
		const {out} = play(stretcher, 1.2)
		assert.equal(stretcher.ended, true)
		assert.equal(stretcher.playing, false)
		const reports = stretcher.take()
		const last = reports[reports.length - 1]
		assert.equal(last.ended, true)
		assert.ok(Math.abs(last.at - 1) < 1e-6, `ended at ${last.at}`)
		assert.ok(Math.abs(playedUntilEnd(out) - sound.length / speed) < stretcher.hop + BLOCK)
		send({type: "play"})
		assert.equal(stretcher.ended, false)
		assert.ok(stretcher.heard() === 0)
	})
}

await test("each report carries the latest command's number", () => {
	const {stretcher, send} = made(voice(2))
	send({type: "play"})
	play(stretcher, 0.1)
	stretcher.take()
	send({type: "seek", at: 1})
	const n = stretcher.seq
	play(stretcher, 0.1)
	const reports = stretcher.take()
	assert.ok(reports.length >= 4)
	assert.ok(reports.every((r) => r.seq === n))
})

await test("loading another sound stops the one before, at the place asked", () => {
	const {stretcher, send} = made(voice(3), 2)
	send({type: "play"})
	play(stretcher, 0.2)
	send({type: "load", sound: tone(440, 2), at: 0.5})
	assert.equal(stretcher.playing, false)
	const {out} = play(stretcher, 0.05)
	assert.ok(out.every((s) => s === 0))
	send({type: "play"})
	const {places} = play(stretcher, 0.1)
	// (Its speed stays the one chosen.)
	assert.ok(Math.abs(places[places.length - 1] / RATE - 0.7) < 0.01)
})

await test("it keeps up easily: a minute played at every speed takes a small part of the time it lasts", () => {
	const sound = voice(60)
	for (const speed of SPEEDS) {
		const {stretcher, send} = made(sound, speed)
		send({type: "play"})
		// Its own processor time, not the clock's: what else runs on the machine does not count.
		const started = process.cpuUsage()
		play(stretcher, 60 / speed + 0.1)
		const used = process.cpuUsage(started)
		const took = (used.user + used.system) / 1e6
		assert.ok(took < (60 / speed) * 0.1, `${took}s for ${60 / speed}s at ${speed}×`)
	}
})

done("stretch.test.mjs")
