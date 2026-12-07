// The page's voice player (public/audio/voice.js), with the real stretching processor behind a fake Web Audio: it
// behaves as an audio element, plays from the sound decoded ahead, and a speed, a pause or a place takes effect at
// once, never going back. node crates/web/tests/voice/voice.test.mjs
import assert from "node:assert/strict"
import {done, loadStretcher, loadVoice, test} from "./load.mjs"

const Stretcher = loadStretcher()
const RATE = 48000

function voiceSound(seconds) {
	const sound = new Float32Array(Math.round(seconds * RATE))
	for (let i = 0; i < sound.length; i++) sound[i] = 0.3 * Math.sin((2 * Math.PI * 140 * i) / RATE)
	return sound
}

// A fake browser: the files it can fetch and decode (`sounds`, by URL), an audio context whose processor node runs
// the real stretcher, rendered on `tick`; reports reach the page when `deliver` is called (or at each tick).
function browser({sounds = {}, worklet = true} = {}) {
	const world = {fetched: [], nodes: [], elements: [], resumed: 0, clock: 0, held: false, timers: []}
	class FakeContext {
		constructor() {
			this.sampleRate = RATE
			this.state = "suspended"
			this.destination = {}
			this.onstatechange = null
			if (worklet) this.audioWorklet = {addModule: async () => {}}
			world.context = this
		}
		resume() {
			world.resumed++
			this.state = "running"
			return Promise.resolve()
		}
		suspend() {
			world.suspended = (world.suspended || 0) + 1
			this.state = "suspended"
			this.onstatechange?.()
			return Promise.resolve()
		}
		decodeAudioData(bytes, ok, fail) {
			const sound = sounds[bytes.url]
			if (!sound) {
				fail(new Error("cannot decode"))
				return Promise.reject(new Error("cannot decode")).catch(() => {})
			}
			const buffer = {numberOfChannels: 1, length: sound.length, getChannelData: () => sound}
			ok(buffer)
			return Promise.resolve(buffer)
		}
	}
	class FakeNode {
		constructor(context, name) {
			assert.equal(name, "polybius-stretch")
			this.stretcher = new Stretcher(context.sampleRate)
			this.queue = []
			this.commands = []
			const node = this
			this.port = {
				onmessage: null,
				postMessage(message) {
					node.commands.push(message)
					node.stretcher.command(message)
					node.queue.push(...node.stretcher.take())
					if (!world.held) node.deliver()
				},
			}
			world.nodes.push(this)
		}
		connect() {}
		deliver() {
			const queue = this.queue
			this.queue = []
			for (const data of queue) this.port.onmessage?.({data})
		}
		render(seconds) {
			const block = new Float32Array(128)
			const blocks = Math.round((seconds * RATE) / 128)
			const out = []
			for (let b = 0; b < blocks; b++) {
				this.stretcher.render(block)
				out.push(...block)
				this.queue.push(...this.stretcher.take())
				world.clock += (128 / RATE) * 1000
				if (!world.held) this.deliver()
			}
			return out
		}
	}
	class FakeAudio extends EventTarget {
		constructor() {
			super()
			this.src = ""
			this.currentTime = 0
			this.duration = NaN
			this.paused = true
			this.ended = false
			this.playbackRate = 1
			this.defaultPlaybackRate = 1
			world.elements.push(this)
		}
		play() {
			this.paused = false
			this.dispatchEvent(new Event("play"))
			return Promise.resolve()
		}
		pause() {
			this.paused = true
			this.dispatchEvent(new Event("pause"))
		}
		removeAttribute() {
			this.src = ""
		}
		load() {}
	}
	const env = {
		AudioContext: FakeContext,
		Audio: FakeAudio,
		fetch: async (url) => {
			world.fetched.push(url)
			return {ok: true, arrayBuffer: async () => ({url})}
		},
		Date: {now: () => world.clock},
		// (Timers run when the test says: `world.timers`.)
		setTimeout: (run, ms) => {
			world.timers.push({run, ms})
			return world.timers.length
		},
		clearTimeout: (id) => {
			if (id && world.timers[id - 1]) world.timers[id - 1].run = null
		},
	}
	if (worklet) env.AudioWorkletNode = FakeNode
	return {env, world}
}

// Lets the page's promises (fetch, decoding, the module) settle.
async function settle() {
	for (let i = 0; i < 20; i++) await new Promise((resolve) => setImmediate(resolve))
}

function events(target) {
	const seen = []
	for (const type of ["play", "playing", "pause", "ended", "timeupdate", "durationchange", "loadedmetadata", "error"]) {
		target.addEventListener(type, () => seen.push(type))
	}
	return seen
}

async function loaded(sounds, url, options = {}) {
	const {env, world} = browser({sounds, ...options})
	const api = loadVoice(env)
	const voice = api.create()
	const seen = events(voice)
	voice.src = url
	await settle()
	return {api, voice, world, seen, node: () => world.nodes[world.nodes.length - 1]}
}

await test("a file set is decoded, then says its length as an audio element does", async () => {
	const {voice, seen} = await loaded({a: voiceSound(4)}, "a")
	assert.equal(voice.src, "a")
	assert.equal(voice.duration, 4)
	assert.equal(voice.paused, true)
	assert.ok(seen.includes("durationchange") && seen.includes("loadedmetadata"))
	assert.equal(voice.currentTime, 0)
})

await test("a place set as the file is set is where it starts", async () => {
	const {env, world} = browser({sounds: {a: voiceSound(10)}})
	const voice = loadVoice(env).create()
	voice.src = "a"
	voice.currentTime = 6
	await settle()
	voice.play()
	world.nodes[0].render(0.2)
	assert.ok(voice.currentTime >= 6 && voice.currentTime < 6.25, `at ${voice.currentTime}`)
})

await test("play wakes the audio within the press, says play at once and playing once the sound starts", async () => {
	const {voice, world, seen, node} = await loaded({a: voiceSound(4)}, "a")
	seen.length = 0
	const resumedBefore = world.resumed
	const promise = voice.play()
	assert.equal(world.resumed, resumedBefore + 1, "the context was not woken within the press")
	assert.deepEqual(seen, ["play"])
	assert.equal(voice.paused, false)
	await promise
	node().render(0.05)
	assert.ok(seen.includes("playing"))
	assert.ok(voice.currentTime > 0.02)
})

await test("pressed before its file is decoded, it plays as soon as it is", async () => {
	const {env, world} = browser({sounds: {a: voiceSound(4)}})
	const voice = loadVoice(env).create()
	const seen = events(voice)
	voice.src = "a"
	voice.play()
	assert.deepEqual(seen, ["play"])
	await settle()
	world.nodes[0].render(0.1)
	assert.ok(seen.includes("playing"))
	assert.ok(voice.currentTime > 0.05)
})

await test("a speed takes effect at once: the processor has it before the next sound is made", async () => {
	const {voice, node} = await loaded({a: voiceSound(20)}, "a")
	voice.play()
	node().render(1)
	const at = voice.currentTime
	voice.playbackRate = 2
	assert.equal(node().stretcher.speed, 2, "the speed did not reach the processor at once")
	assert.equal(voice.playbackRate, 2)
	node().render(1)
	const moved = voice.currentTime - at
	assert.ok(moved > 1.9 && moved < 2.05, `moved ${moved}s in a second at 2×`)
})

await test("changing speeds as it plays: the place never goes back", async () => {
	const {voice, node} = await loaded({a: voiceSound(60)}, "a")
	voice.play()
	let last = 0
	const speeds = [1.5, 2, 2.5, 3, 1, 2, 1.5, 3, 1]
	for (let round = 0; round < 40; round++) {
		voice.playbackRate = speeds[round % speeds.length]
		for (let step = 0; step < 5; step++) {
			node().render(0.0213)
			assert.ok(voice.currentTime >= last, `went back from ${last} to ${voice.currentTime}`)
			last = voice.currentTime
		}
	}
})

await test("a pause says pause at once, keeps the place, and plays on from it", async () => {
	const {voice, seen, node} = await loaded({a: voiceSound(10)}, "a")
	voice.play()
	node().render(1)
	seen.length = 0
	voice.pause()
	assert.deepEqual(seen, ["pause"])
	assert.equal(voice.paused, true)
	node().render(0.1)
	const kept = voice.currentTime
	assert.ok(Math.abs(kept - 1) < 0.03, `kept ${kept}`)
	node().render(0.5)
	assert.equal(voice.currentTime, kept, "it moved while paused")
	voice.play()
	node().render(0.1)
	assert.ok(voice.currentTime > kept && voice.currentTime < kept + 0.12)
})

await test("a place set while it plays is said at once, and a late report from before never takes it back", async () => {
	const {voice, world, node} = await loaded({a: voiceSound(20)}, "a")
	voice.play()
	node().render(1)
	world.held = true
	node().render(0.1)
	voice.currentTime = 12
	assert.equal(voice.currentTime, 12)
	// (Reports made before the place was set reach the page late.)
	node().deliver()
	assert.ok(voice.currentTime >= 12, `went back to ${voice.currentTime}`)
	world.held = false
	node().render(0.1)
	assert.ok(voice.currentTime >= 12 && voice.currentTime < 12.25)
})

await test("played to its end: timeupdate, pause, ended, as an element; played again, it starts over", async () => {
	const {voice, seen, node} = await loaded({a: voiceSound(1)}, "a")
	voice.play()
	seen.length = 0
	node().render(1.2)
	const tail = seen.filter((type) => type !== "timeupdate" && type !== "playing")
	assert.deepEqual(tail, ["pause", "ended"])
	assert.equal(seen[seen.indexOf("pause") - 1], "timeupdate")
	assert.equal(voice.ended, true)
	assert.equal(voice.paused, true)
	assert.equal(voice.currentTime, 1)
	voice.play()
	assert.equal(voice.ended, false)
	node().render(0.1)
	assert.ok(voice.currentTime > 0 && voice.currentTime < 0.15)
})

await test("another file set while one plays stops it without a pause event, and its reports are let go", async () => {
	const {voice, world, seen, node} = await loaded({a: voiceSound(10), b: voiceSound(3)}, "a")
	voice.play()
	node().render(1)
	world.held = true
	node().render(0.1)
	seen.length = 0
	voice.src = "b"
	assert.equal(voice.paused, true)
	assert.ok(!seen.includes("pause"))
	node().deliver()
	assert.equal(voice.currentTime, 0)
	world.held = false
	await settle()
	assert.equal(voice.duration, 3)
	voice.play()
	node().render(0.2)
	assert.ok(voice.currentTime > 0.1 && voice.currentTime < 0.25)
})

await test("timeupdate is said about ten times a second while it plays, not at every report", async () => {
	const {voice, seen, node} = await loaded({a: voiceSound(10)}, "a")
	voice.play()
	seen.length = 0
	node().render(2)
	const updates = seen.filter((type) => type === "timeupdate").length
	assert.ok(updates >= 15 && updates <= 22, `${updates} timeupdates in 2 s`)
})

await test("a voice message decoded ahead plays from what was decoded, without fetching it again", async () => {
	const {env, world} = browser({sounds: {a: voiceSound(3)}})
	const api = loadVoice(env)
	api.prepare("a")
	await settle()
	assert.deepEqual(world.fetched, ["a"])
	const voice = api.create()
	voice.src = "a"
	await settle()
	assert.deepEqual(world.fetched, ["a"])
	assert.equal(voice.duration, 3)
})

await test("a file the browser cannot decode plays with an audio element, its pitch kept at its speed", async () => {
	const {voice, world, seen} = await loaded({}, "odd")
	const element = world.elements[0]
	assert.ok(element, "no element")
	assert.equal(element.src, "odd")
	assert.equal(element.preservesPitch, true)
	voice.playbackRate = 2
	assert.equal(element.playbackRate, 2)
	seen.length = 0
	voice.play()
	assert.deepEqual(seen, ["play"])
	assert.equal(voice.paused, false)
	element.currentTime = 1.5
	assert.equal(voice.currentTime, 1.5)
	voice.pause()
	assert.equal(voice.paused, true)
	assert.deepEqual(seen, ["play", "pause"])
})

await test("without an AudioWorklet, every file plays with an audio element", async () => {
	const {voice, world} = await loaded({a: voiceSound(3)}, "a", {worklet: false})
	assert.equal(world.elements.length, 1)
	assert.equal(world.elements[0].src, "a")
	assert.equal(voice.src, "a")
})

await test("the next file after one played with an element goes back to the processor", async () => {
	const {voice, world} = await loaded({b: voiceSound(2)}, "odd")
	assert.equal(world.elements.length, 1)
	voice.src = "b"
	await settle()
	assert.equal(world.elements[0].src, "")
	assert.equal(voice.duration, 2)
	voice.play()
	world.nodes[0].render(0.1)
	assert.ok(voice.currentTime > 0.05)
})

await test("the system taking the sound away (a call) pauses it, as an element", async () => {
	const {voice, world, seen, node} = await loaded({a: voiceSound(5)}, "a")
	voice.play()
	node().render(0.5)
	seen.length = 0
	world.context.state = "interrupted"
	world.context.onstatechange()
	assert.equal(voice.paused, true)
	assert.deepEqual(seen, ["pause"])
})

await test("the page's audio put to sleep by the system while it plays pauses it, and a press plays on", async () => {
	const {voice, world, seen, node} = await loaded({a: voiceSound(5)}, "a")
	voice.play()
	node().render(0.5)
	world.context.state = "suspended"
	world.context.onstatechange()
	assert.equal(voice.paused, true)
	node().render(0.05)
	const kept = voice.currentTime
	seen.length = 0
	voice.play()
	assert.equal(world.context.state, "running")
	assert.deepEqual(
		seen.filter((type) => type !== "timeupdate"),
		["play"]
	)
	node().render(0.1)
	assert.ok(voice.currentTime > kept)
})

await test("a speed chosen before the file is decoded is the one it plays at", async () => {
	const {env, world} = browser({sounds: {a: voiceSound(10)}})
	const voice = loadVoice(env).create()
	voice.src = "a"
	voice.playbackRate = 2.5
	voice.play()
	await settle()
	world.nodes[0].render(1)
	assert.ok(voice.currentTime > 2.3 && voice.currentTime < 2.55, `at ${voice.currentTime}`)
})

await test("a speed kept from one file to the next, as an element's default rate", async () => {
	const {voice, world, node} = await loaded({a: voiceSound(5), b: voiceSound(5)}, "a")
	voice.playbackRate = 2
	voice.src = "b"
	await settle()
	voice.play()
	node().render(1)
	assert.ok(voice.currentTime > 1.8 && voice.currentTime < 2.05, `at ${voice.currentTime}`)
	assert.equal(world.nodes.length, 1, "one processor for the page")
})

await test("paused a while, the audio sleeps, and the next press wakes it; playing again meanwhile, it does not", async () => {
	const {voice, world, node} = await loaded({a: voiceSound(5)}, "a")
	const runTimers = () => {
		for (const timer of world.timers.splice(0)) timer.run?.()
	}
	voice.play()
	node().render(0.3)
	voice.pause()
	voice.play()
	runTimers()
	assert.equal(world.context.state, "running", "it slept while playing")
	assert.equal(voice.paused, false)
	voice.pause()
	runTimers()
	assert.equal(world.context.state, "suspended")
	assert.equal(voice.paused, true)
	const kept = voice.currentTime
	voice.play()
	assert.equal(world.context.state, "running")
	node().render(0.1)
	assert.ok(voice.currentTime > kept)
})

await test("setRecording(true) prevents delayed AudioContext.suspend() and defers prepare() decoding until recording ends", async () => {
	const {env, world} = browser({sounds: {a: voiceSound(5), b: voiceSound(4)}})
	const api = loadVoice(env)
	const voice = api.create()
	voice.src = "a"
	await settle()
	voice.play()
	world.nodes[0].render(0.2)
	// Pausing schedules the 15s sleep suspend timer — starting a recording must cancel it so iOS AVAudioSession isn't disrupted.
	voice.pause()
	assert.ok(world.timers.some((t) => typeof t.run === "function"), "pause scheduled sleep timer")
	api.setRecording(true)
	for (const timer of world.timers.splice(0)) timer.run?.()
	assert.equal(world.context.state, "running", "AudioContext never suspended while recording")
	assert.equal(world.suspended || 0, 0, "suspend() was never called during recording")
	// prepare() while recording is deferred (neither fetches nor decodes until setRecording(false)).
	const fetchedBefore = world.fetched.length
	api.prepare("b")
	await settle()
	assert.equal(world.fetched.length, fetchedBefore, "prepare() deferred while recording")
	// Ending the recording flushes deferred prepare() and lets rest() sleep again normally.
	api.setRecording(false)
	await settle()
	assert.ok(world.fetched.includes("b"), "deferred prepare() flushed after recording ended")
	for (const timer of world.timers.splice(0)) timer.run?.()
	assert.equal(world.context.state, "suspended", "AudioContext sleeps normally once recording has ended")
})

done("voice.test.mjs")
