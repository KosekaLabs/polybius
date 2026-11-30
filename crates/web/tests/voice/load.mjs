// Loads the voice messages' scripts (public/audio/stretch.js, public/audio/voice.js, public/audio/record.js) in a sandbox, for the tests beside
// this file. Run them with Node: for test in crates/web/tests/voice/*.test.mjs; do node "$test"; done
import fs from "node:fs"
import vm from "node:vm"

const here = (name) => new URL(`../../public/audio/${name}`, import.meta.url)

// The stretching core (`Stretcher`), as the processor runs it.
export function loadStretcher() {
	const source = fs.readFileSync(here("stretch.js"), "utf8") + "\n;globalThis.__voice = {Stretcher}\n"
	const context = vm.createContext({Math, Float32Array, Number, Infinity})
	vm.runInContext(source, context)
	return context.__voice.Stretcher
}

// The page's player (voice.js), with the browser it needs (`browser`: AudioContext, AudioWorkletNode, fetch, Audio…).
export function loadVoice(browser) {
	let source = fs.readFileSync(here("voice.js"), "utf8")
	source = source.replaceAll("import.meta.url", JSON.stringify("http://test/audio/voice.js"))
	const window = {}
	const context = vm.createContext({
		window,
		globalThis: undefined,
		URL,
		Event,
		EventTarget,
		DOMException,
		Promise,
		Map,
		Math,
		Number,
		String,
		Float32Array,
		Date: browser.Date || Date,
		setTimeout: browser.setTimeout || setTimeout,
		clearTimeout: browser.clearTimeout || clearTimeout,
		...browser,
	})
	context.globalThis = context
	vm.runInContext(source, context)
	return window.polybiusVoice
}

// The recorder for browsers with no `MediaRecorder` (record.js): its Ogg writer and its parts, and the recorder itself
// with the browser it needs (`browser`: AudioContext, AudioEncoder, AudioData…); `installed`, what it set as
// `window.MediaRecorder` (if `browser.window` has none).
export function loadRecord(browser = {}) {
	let source = fs.readFileSync(here("record.js"), "utf8")
	source = source.replaceAll("import.meta.url", JSON.stringify("http://test/audio/record.js"))
	source += "\n;globalThis.__record = {OggOpusWriter, OggRecorder, oggCrc, opusSamples, preSkipOf}\n"
	const context = vm.createContext({
		URL,
		Event,
		EventTarget,
		DOMException,
		TextEncoder,
		Blob,
		Promise,
		Math,
		Number,
		String,
		DataView,
		ArrayBuffer,
		Uint8Array,
		Uint32Array,
		Float32Array,
		Infinity,
		performance,
		setTimeout,
		clearTimeout,
		setInterval,
		clearInterval,
		...browser,
	})
	context.globalThis = context
	vm.runInContext(source, context)
	return {...context.__record, installed: browser.window?.MediaRecorder}
}

let checks = 0
let failures = 0

export async function test(name, body) {
	try {
		await body()
		checks++
	} catch (error) {
		failures++
		console.error(`FAIL ${name}\n  ${(error.stack || error.message).split("\n").slice(0, 6).join("\n  ")}`)
	}
}

export function done(file) {
	console.log(`${file}: ${checks} passed, ${failures} failed`)
	if (failures) process.exitCode = 1
}
