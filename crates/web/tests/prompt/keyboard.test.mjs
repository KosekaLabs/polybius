// Headless checks of Polybius's own keyboard's pure parts (public/prompt/keyboard.js): its layouts, what a key held
// offers, what a sentence starts with, and its suggestions. node crates/web/tests/prompt/keyboard.test.mjs [path]
import assert from "node:assert/strict"
import fs from "node:fs"
import vm from "node:vm"
import {fileURLToPath} from "node:url"
import {FakeElement, document as fakeDocument} from "./fakedom.mjs"

const file = process.argv[2] || fileURLToPath(new URL("../../public/prompt/keyboard.js", import.meta.url))

const NAMES = [
	"readPrefs",
	"layoutFor",
	"rowsOf",
	"alternativesFor",
	"startsSentence",
	"endsSentence",
	"inInlineCode",
	"fold",
	"contextOf",
	"completion",
	"matchCase",
	"sentencesOf",
	"buildVocabulary",
	"rankLocal",
	"draftWords",
	"mergeSuggestions",
	"DEFAULTS",
]

// Loads the island in a sandbox with just enough of a page (it only reads its choices and listens as it loads).
function load(stored = null) {
	let source = fs.readFileSync(file, "utf8")
	source = source.replaceAll("import.meta.url", JSON.stringify("http://test/prompt/keyboard.js"))
	source += `\n;globalThis.__pkb = {${NAMES.map((name) => `${name}: typeof ${name} === "undefined" ? undefined : ${name}`).join(", ")}}\n`
	const heard = []
	const window = {
		addEventListener: (type) => heard.push(type),
		removeEventListener() {},
		dispatchEvent() {},
	}
	const context = vm.createContext({
		window,
		document: {documentElement: {lang: "en"}},
		localStorage: {getItem: (key) => (key === "polybius-keyboard" ? stored : null)},
		matchMedia: () => ({matches: false, addEventListener() {}}),
		screen: {width: 390, height: 844},
		navigator: {},
		CustomEvent: class {
			constructor(type) {
				this.type = type
			}
		},
		URL,
		console,
	})
	vm.runInContext(source, context, {filename: file})
	return {K: context.__pkb, window, heard}
}

const {K, window, heard} = load()
let checks = 0
let failures = 0

const queue = []
function test(name, body) {
	queue.push([name, body])
}
async function run() {
	for (const [name, body] of queue) {
		try {
			await body()
			checks++
		} catch (error) {
			failures++
			console.error(`FAIL ${name}\n  ${error.message.split("\n").join("\n  ")}`)
		}
	}
}

// Plain copies of what the sandbox made (its arrays and objects are another realm's).
const plain = (value) => JSON.parse(JSON.stringify(value))

test("it hands its handle to the page, and listens for the settings", () => {
	assert.equal(typeof window.polybiusKeyboard.show, "function")
	assert.equal(typeof window.polybiusKeyboard.hide, "function")
	assert.equal(window.polybiusKeyboard.wanted(), false, "not on a computer, nor while off")
	assert.ok(heard.includes("polybius-keyboard"))
})

test("the choices read back, each unknown one at its default", () => {
	assert.deepEqual(plain(K.readPrefs(null)), plain(K.DEFAULTS))
	assert.deepEqual(plain(K.readPrefs("oops")), plain(K.DEFAULTS))
	assert.deepEqual(plain(K.readPrefs('{"on": true, "layout": "azerty", "suggestions": "smart", "haptics": false}')), {
		on: true,
		layout: "azerty",
		suggestions: "smart",
		haptics: false,
	})
	assert.deepEqual(plain(K.readPrefs('{"on": "yes", "layout": "dvorak"}')), plain(K.DEFAULTS))
})

test("the layout follows the interface's language unless chosen", () => {
	assert.equal(K.layoutFor("auto", "fr"), "azerty")
	assert.equal(K.layoutFor("auto", "fr-CA"), "azerty")
	assert.equal(K.layoutFor("auto", "en"), "qwerty")
	assert.equal(K.layoutFor("auto", undefined), "qwerty")
	assert.equal(K.layoutFor("qwerty", "fr"), "qwerty")
	assert.equal(K.layoutFor("azerty", "en"), "azerty")
})

const width = (row) => row.reduce((sum, key) => sum + key.w, 0)
const letters = (rows) => rows.map((row) => row.filter((key) => key.kind === "char").map((key) => key.char).join(""))

test("every row of every layer is ten units wide", () => {
	for (const layout of ["qwerty", "azerty"]) {
		for (const layer of ["letters", "digits", "symbols", "emoji"]) {
			for (const send of [false, true]) {
				K.rowsOf(layout, layer, send).forEach((row, index) => {
					assert.ok(Math.abs(width(row) - 10) < 1e-9, `${layout} ${layer} ${send ? "with send " : ""}row ${index}: ${width(row)}`)
				})
			}
		}
	}
})

test("QWERTY and AZERTY lay their letters out as phones do", () => {
	assert.deepEqual(plain(letters(K.rowsOf("qwerty", "letters")).slice(0, 3)), ["qwertyuiop", "asdfghjkl", "zxcvbnm"])
	assert.deepEqual(plain(letters(K.rowsOf("azerty", "letters")).slice(0, 3)), ["azertyuiop", "qsdfghjklm", "wxcvbn’"])
	// QWERTY's middle row is indented by half a key at each end, the end keys keeping that room.
	const middle = K.rowsOf("qwerty", "letters")[1]
	assert.equal(middle[0].lead, 0.5)
	assert.equal(middle[8].trail, 0.5)
	// The third row between Shift and delete, the last with the layers, space and return.
	const kinds = (row) => row.map((key) => key.kind).join(" ")
	assert.equal(kinds(K.rowsOf("azerty", "letters")[2]), "shift char char char char char char char backspace")
	assert.equal(kinds(K.rowsOf("qwerty", "letters")[3]), "layer layer space return")
	// The box's send on the keyboard: a send key after return, in every layer.
	for (const layer of ["letters", "digits", "symbols", "emoji"]) {
		const last = K.rowsOf("qwerty", layer, true).at(-1)
		assert.equal(kinds(last.slice(-2)), "return send", layer)
	}
	assert.equal(K.rowsOf("qwerty", "letters")[3][0].to, "digits")
	assert.equal(K.rowsOf("qwerty", "letters")[3][1].to, "emoji")
})

test("the digits and symbols give what code and chat need", () => {
	const digits = letters(K.rowsOf("qwerty", "digits")).join("")
	for (const char of "1234567890-/:;()$&@\".,?!'") assert.ok(digits.includes(char), char)
	assert.ok(letters(K.rowsOf("azerty", "digits")).join("").includes("€"))
	const symbols = letters(K.rowsOf("qwerty", "symbols")).join("")
	for (const char of "[]{}#%^*+=_\\|~<>`") assert.ok(symbols.includes(char), char)
	// Each layer leads back to the letters and on to the other.
	const back = K.rowsOf("qwerty", "symbols")
	assert.equal(back[2][0].to, "digits")
	assert.equal(back[3][0].to, "letters")
	assert.equal(K.rowsOf("qwerty", "digits")[2][0].to, "symbols")
	// The emoji: a delete key in the bottom row, and back to the letters.
	assert.deepEqual(plain(K.rowsOf("qwerty", "emoji")[3].map((key) => key.kind)), ["layer", "backspace", "space", "return"])
})

test("a letter held offers its accents, in capitals with Shift", () => {
	assert.deepEqual(plain(K.alternativesFor("azerty", "e", false)), ["é", "è", "ê", "ë"])
	assert.deepEqual(plain(K.alternativesFor("azerty", "e", true)), ["É", "È", "Ê", "Ë"])
	assert.deepEqual(plain(K.alternativesFor("azerty", "o", false)), ["ô", "œ", "ö"])
	// Every French accent the spec asks for is under AZERTY's keys.
	const all = ["a", "c", "e", "i", "o", "u"].flatMap((key) => plain(K.alternativesFor("azerty", key, false)))
	for (const char of "éèêëàâçùûôîïœ") assert.ok(all.includes(char), char)
	// QWERTY has the common ones too; a ß stays out of capitals (it has no single one).
	assert.ok(plain(K.alternativesFor("qwerty", "n", false)).includes("ñ"))
	assert.ok(plain(K.alternativesFor("qwerty", "s", false)).includes("ß"))
	assert.ok(!plain(K.alternativesFor("qwerty", "s", true)).includes("SS"))
	// Punctuation's kin, and nothing for a letter without accents.
	assert.deepEqual(plain(K.alternativesFor("qwerty", ".", false)), ["…"])
	assert.deepEqual(plain(K.alternativesFor("azerty", '"', false)), ["«", "»", "“", "”"])
	assert.deepEqual(plain(K.alternativesFor("qwerty", "q", false)), [])
})

test("a sentence starts with a capital", () => {
	assert.equal(K.startsSentence(""), true)
	assert.equal(K.startsSentence("  "), true)
	assert.equal(K.startsSentence("Hello. "), true)
	assert.equal(K.startsSentence("Vraiment ? "), false, "a non-breaking space is no sentence's end")
	assert.equal(K.startsSentence("Done!  "), true)
	assert.equal(K.startsSentence('He said "go." '), true)
	assert.equal(K.startsSentence("line one\n"), true)
	assert.equal(K.startsSentence("Hello"), false)
	assert.equal(K.startsSentence("Hello "), false)
	assert.equal(K.startsSentence("e.g."), false)
	assert.equal(K.startsSentence("3.14"), false)
})

test("two spaces after a word end its sentence", () => {
	assert.equal(K.endsSentence("Hello "), true)
	assert.equal(K.endsSentence("42 "), true)
	assert.equal(K.endsSentence("(see this) "), true)
	assert.equal(K.endsSentence("Hello. "), false)
	assert.equal(K.endsSentence("Hello, "), false)
	assert.equal(K.endsSentence("Hello  "), false)
	assert.equal(K.endsSentence(""), false)
})

test("code inline is told apart", () => {
	assert.equal(K.inInlineCode("run `cargo "), true)
	assert.equal(K.inInlineCode("run `cargo` and "), false)
	assert.equal(K.inInlineCode("one `a`\nthen `b"), true)
})

test("what is being typed: the word under way and the words before it", () => {
	assert.deepEqual(plain(K.contextOf("See you to")), {partial: "to", start: 8, words: ["see", "you"]})
	assert.deepEqual(plain(K.contextOf("See you ")), {partial: "", start: 8, words: ["see", "you"]})
	// A sentence's end leaves its words out; an apostrophe or a hyphen inside a word is part of it.
	assert.deepEqual(plain(K.contextOf("Fine. Aujourd’h")), {partial: "Aujourd’h", start: 6, words: []})
	assert.deepEqual(plain(K.contextOf("c'est peut-ê")), {partial: "peut-ê", start: 6, words: ["c'est"]})
	// A word starts with a letter or a digit.
	assert.equal(K.contextOf("say 'hel").partial, "hel")
	assert.equal(K.contextOf("").partial, "")
})

test("a suggestion takes the word under way's place, with a space", () => {
	assert.deepEqual(plain(K.completion("See you to", "", "tomorrow")), {before: 2, after: 0, text: "tomorrow "})
	// In the middle of a word, the whole of it goes.
	assert.deepEqual(plain(K.completion("See you to", "mrw please", "tomorrow")), {before: 2, after: 3, text: "tomorrow"})
	// No space before what follows already is one, or a mark.
	assert.deepEqual(plain(K.completion("See you to", ".", "tomorrow")), {before: 2, after: 0, text: "tomorrow"})
	// A word after the word before: after a space as it is, else with one.
	assert.deepEqual(plain(K.completion("See you ", "", "soon")), {before: 0, after: 0, text: "soon "})
	assert.deepEqual(plain(K.completion("See you,", "", "Ada")), {before: 0, after: 0, text: " Ada "})
	assert.deepEqual(plain(K.completion("", "", "Hello")), {before: 0, after: 0, text: "Hello "})
})

test("a suggestion is written in the case of what is typed", () => {
	assert.equal(K.matchCase("tomorrow", "to", false), "tomorrow")
	assert.equal(K.matchCase("tomorrow", "To", false), "Tomorrow")
	assert.equal(K.matchCase("tomorrow", "TO", false), "TOMORROW")
	assert.equal(K.matchCase("tomorrow", "", true), "Tomorrow")
	assert.equal(K.matchCase("Polybius", "po", false), "Polybius", "a name keeps its capital")
	assert.equal(K.matchCase("déjà", "D", false), "Déjà")
})

test("the words of messages, sentence by sentence, without code, addresses or mentions", () => {
	const sentences = plain(K.sentencesOf("Run `cargo test` now. See https://example.com and ask @ada!\n```\nfn main() {}\n```\nOK"))
	assert.deepEqual(sentences, [["Run", "now"], ["See", "and", "ask"], ["OK"]])
})

const vocabulary = K.buildVocabulary([
	{text: "See you tomorrow. See you soon. Tomorrow works.", mine: false},
	{text: "I will see you tomorrow at the office", mine: true},
	{text: "Polybius ships today. We ship Polybius.", mine: false},
	{text: "On se voit demain. Déjà fait.", mine: false},
])

test("a vocabulary counts words, one's own twice, and which follows which", () => {
	assert.equal(vocabulary.words.get("tomorrow").count, 4)
	assert.equal(vocabulary.words.get("see").count, 4)
	assert.equal(vocabulary.pairs.get("you").get("tomorrow"), 3)
	assert.equal(vocabulary.pairs.get("you").get("soon"), 1)
	// No pair across a sentence's end.
	assert.equal(vocabulary.pairs.get("soon"), undefined)
})

test("suggestions: words starting with what is typed, those that follow the word before first", () => {
	const rank = (before, extra) => plain(K.rankLocal(vocabulary, K.contextOf(before), 3, extra))
	// (After "you", "soon" first; then the most used; then, as often used, the shorter.)
	assert.deepEqual(rank("See you s"), ["soon", "see", "se"])
	assert.deepEqual(rank("I will t"), ["tomorrow", "the", "today"])
	// How a word is usually written, a name with its capital (not as it stands at a sentence's start).
	assert.deepEqual(rank("we ship p"), ["Polybius"])
	assert.deepEqual(rank("let's go t").slice(0, 1), ["tomorrow"])
	// Accents aside: "deja" finds "déjà"; the word itself as typed is no suggestion.
	assert.deepEqual(rank("c'est deja"), ["déjà"])
	assert.deepEqual(rank("see you soon"), [])
	// No word under way: the words that follow the one before.
	assert.deepEqual(rank("Ok see you "), ["tomorrow", "soon"])
	assert.deepEqual(rank(""), [])
	// The message being written counts too.
	const extra = K.draftWords("Bring the xylophone and the xy", "", "xy")
	assert.deepEqual(rank("Bring the xylophone and the xy", extra), ["xylophone"])
})

test("this device's suggestions and the server's, by turns, each once", () => {
	assert.deepEqual(plain(K.mergeSuggestions(["soon", "see"], ["Soon", "sometime", "seven"])), ["soon", "see", "sometime"])
	assert.deepEqual(plain(K.mergeSuggestions([], ["a", "b", "c", "d"])), ["a", "b", "c"])
	assert.deepEqual(plain(K.mergeSuggestions(["déjà"], ["deja", "demain"])), ["déjà", "demain"])
})

// ====================================================================================================================
// The keyboard on a phone, driven: keys pressed with synthetic pointer events in the fake DOM, typing into a fake box.
// ====================================================================================================================

// Selectors such as `.pkb-key[data-kind="char"]`, read from the elements' data (the fake DOM keeps it apart).
const allOf = FakeElement.prototype._all
FakeElement.prototype._all = function (selector) {
	const found = /^\.([\w-]+)\[data-([\w-]+)="([^"]*)"\]$/.exec(selector)
	if (!found) return allOf.call(this, selector)
	const [, cls, name, value] = found
	const key = name.replace(/-(\w)/g, (_, c) => c.toUpperCase())
	const out = []
	const walk = (node) => {
		for (const kid of node.childNodes) {
			if (kid.nodeType !== 1) continue
			if (kid.classList.contains(cls) && kid.dataset[key] === value) out.push(kid)
			walk(kid)
		}
	}
	walk(this)
	return out
}

// The island on a phone, turned on, with frames and timers run by hand.
function phone() {
	let source = fs.readFileSync(file, "utf8")
	source = source.replaceAll("import.meta.url", JSON.stringify("http://test/prompt/keyboard.js"))
	const frames = []
	const timers = []
	const buzzes = []
	const listeners = new Map()
	const window = {
		innerHeight: 800,
		addEventListener: (type, handler) => listeners.set(type, [...(listeners.get(type) || []), handler]),
		removeEventListener() {},
		dispatchEvent: (event) => (listeners.get(event.type) || []).forEach((handler) => handler(event)),
	}
	const context = vm.createContext({
		window,
		document: Object.assign(fakeDocument, {documentElement: {lang: "en"}, elementFromPoint: () => null}),
		localStorage: {getItem: () => JSON.stringify({on: true, layout: "auto", suggestions: "smart", haptics: true})},
		matchMedia: (query) => ({matches: /coarse|reduce/.test(query), addEventListener() {}}),
		screen: {width: 390, height: 844},
		navigator: {vibrate: (ms) => buzzes.push(ms)},
		performance: {now: () => Date.now()},
		requestAnimationFrame: (callback) => frames.push(callback),
		cancelAnimationFrame() {},
		setTimeout: (callback) => {
			const timer = () => callback()
			timers.push(timer)
			return timer
		},
		clearTimeout: (timer) => {
			const at = timers.indexOf(timer)
			if (at >= 0) timers.splice(at, 1)
		},
		CustomEvent: class {
			constructor(type) {
				this.type = type
			}
		},
		URL,
		Promise,
		console,
	})
	vm.runInContext(source, context, {filename: file})
	const flush = () => {
		for (let round = 0; round < 50 && frames.length; round++) for (const frame of frames.splice(0)) frame(Date.now())
	}
	return {keyboard: window.polybiusKeyboard, window, flush, timers, buzzes}
}

// A message box as the keyboard sees it: its text and caret.
function box() {
	const editor = new FakeElement("div")
	const root = new FakeElement("div")
	root.append(editor)
	const state = {text: "", caret: 0, entered: 0, asked: []}
	const write = (start, end, words) => {
		state.text = state.text.slice(0, start) + words + state.text.slice(end)
		state.caret = start + words.length
	}
	const hooks = {
		root,
		editor,
		text: () => ({before: state.text.slice(0, state.caret), after: state.text.slice(state.caret), code: false}),
		insert: (words) => write(state.caret, state.caret, words),
		backspace: (byWord) => {
			if (!state.caret) return
			const from = byWord ? state.text.slice(0, state.caret).replace(/\S+\s*$/, "").length : state.caret - 1
			write(from, state.caret, "")
		},
		enter: () => state.entered++,
		replace: (before, after, words) => write(state.caret - before, state.caret + after, words),
		move: (steps) => {
			state.caret = Math.max(0, Math.min(state.text.length, state.caret + steps))
			return true
		},
		corpus: (known) => (known === "v1" ? null : {version: "v1", items: [{text: "See you tomorrow. See you tomorrow.", mine: true}]}),
		suggest: (before) => {
			state.asked.push(before)
			return Promise.resolve(["tonight"])
		},
		blur() {},
	}
	return {hooks, state, editor}
}

const {keyboard, window: page, flush, timers, buzzes} = phone()
const {hooks, state, editor} = box()
fakeDocument.activeElement = editor
keyboard.show(hooks)
// (Its stylesheet loads: the keyboard is made.)
for (const link of fakeDocument.head.childNodes) link.dispatch?.("load")
flush()
const panel = fakeDocument.body.childNodes.find((node) => node.className === "pkb")
const keys = panel?.childNodes.find((node) => node.className === "pkb-keys")
const bar = panel?.childNodes.find((node) => node.className === "pkb-bar")
const keyOf = (label) => keys.querySelectorAll(".pkb-key").find((button) => button.getAttribute("aria-label") === label || button.firstChild.textContent === label)
let pointer = 1
// A finger down and up on a key (`hold` first: its timers run, as when it is held).
function tap(label, {hold = false, moveTo = null} = {}) {
	const button = keyOf(label)
	assert.ok(button, `no key ${label}`)
	const id = pointer++
	keys.dispatch("pointerdown", {target: button, pointerId: id, clientX: 0, clientY: 0})
	if (hold) for (const timer of timers.splice(0)) timer()
	if (moveTo !== null) keys.dispatch("pointermove", {target: keys, pointerId: id, clientX: moveTo, clientY: 0})
	keys.dispatch("pointerup", {target: keys, pointerId: id, clientX: 0, clientY: 0})
	flush()
}

test("on a phone, turned on, it shows and leaves the app its room", () => {
	assert.equal(keyboard.wanted(), true)
	assert.ok(panel, "the keyboard is in the page")
	assert.equal(panel.hidden, false)
	assert.equal(panel.getAttribute("aria-label"), "Keyboard")
	assert.ok(page.polybiusOwnKeyboard > 0, "the app stands above it")
	assert.equal(keys.dataset.layer, "letters")
})

test("a sentence starts with a capital, then letters are small", () => {
	assert.equal(keys.querySelector('.pkb-key[data-kind="shift"]').dataset.state, "once")
	tap("H")
	tap("i")
	assert.equal(state.text, "Hi")
	assert.ok(buzzes.length >= 2, "a light tap at each key")
})

test("two spaces end a sentence, and the next starts with a capital", () => {
	tap("Space")
	tap("Space")
	assert.equal(state.text, "Hi. ")
	tap("O")
	tap("k")
	assert.equal(state.text, "Hi. Ok")
})

test("delete takes a character away as the finger comes down", () => {
	const button = keyOf("Delete")
	keys.dispatch("pointerdown", {target: button, pointerId: 99, clientX: 0, clientY: 0})
	assert.equal(state.text, "Hi. O")
	keys.dispatch("pointerup", {target: keys, pointerId: 99, clientX: 0, clientY: 0})
	flush()
	tap("Delete")
	assert.equal(state.text, "Hi. ")
})

test("Shift twice quickly locks capitals, once more frees them", () => {
	assert.equal(keys.querySelector('.pkb-key[data-kind="shift"]').dataset.state, "once", "on by itself after a sentence")
	tap("Shift")
	assert.equal(keys.querySelector('.pkb-key[data-kind="shift"]').dataset.state, "off")
	tap("Shift")
	assert.equal(keys.querySelector('.pkb-key[data-kind="shift"]').dataset.state, "lock")
	tap("A")
	tap("B")
	assert.equal(state.text, "Hi. AB")
	tap("Capitals on")
	tap("c")
	assert.equal(state.text, "Hi. ABc")
})

test("a letter held offers its accents, one chosen as the finger slides", () => {
	tap("e", {hold: true, moveTo: 50})
	assert.equal(state.text, "Hi. ABcè")
})

test("the digits' layer, and back to the letters after a space", () => {
	tap("Digits and punctuation")
	assert.equal(keys.dataset.layer, "digits")
	tap("4")
	tap("Space")
	assert.equal(keys.dataset.layer, "letters")
	assert.equal(state.text, "Hi. ABcè4 ")
})

test("return breaks the line through the box", () => {
	tap("New line")
	assert.equal(state.entered, 1)
})

test("suggestions: the conversation's words at once, the server's once typing pauses", async () => {
	state.text = "See you "
	state.caret = state.text.length
	state.asked = []
	tap("t")
	tap("o")
	const slots = bar.childNodes.filter((node) => node.className === "pkb-suggestion")
	assert.equal(slots[1].textContent, "tomorrow", "the best in the middle")
	// The server is asked once typing pauses, and its words join this device's.
	for (const timer of timers.splice(0)) timer()
	assert.deepEqual(state.asked, ["See you to"])
	await Promise.resolve()
	await Promise.resolve()
	assert.deepEqual(
		slots.map((slot) => slot.textContent),
		["tonight", "tomorrow", ""]
	)
	// Chosen, a suggestion takes the word under way's place, with a space.
	bar.dispatch("pointerdown", {target: slots[1], pointerId: 50})
	bar.dispatch("pointerup", {target: slots[1], pointerId: 50})
	assert.equal(state.text, "See you tomorrow ")
})

test("it goes when the box loses the focus, and gives the app its room back", () => {
	fakeDocument.activeElement = null
	keyboard.hide(hooks)
	flush()
	assert.equal(page.polybiusOwnKeyboard, 0)
	assert.equal(panel.hidden, true)
	// (Turned off, it is not wanted any more.)
})

await run()
console.log(`${checks} passed, ${failures} failed`)
process.exit(failures ? 1 : 0)
