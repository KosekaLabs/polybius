// Headless checks of Polybius's own keyboard's pure parts (public/prompt/keyboard.js): its layouts, what a key held
// offers and what a sentence starts with; then the keyboard driven on a fake phone. node crates/web/tests/prompt/keyboard.test.mjs [path]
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
	"nextLayer",
	"stripOf",
	"stripRows",
	"categoryAt",
	"columnToward",
	"categoryWindowTarget",
	"tonesOf",
	"expectedBoosts",
	"keyBonus",
	"hitScore",
	"DEFAULTS",
]

// Loads the island in a sandbox with just enough of a page (it only reads its choices and listens as it loads).
function load(stored = null) {
	let source = fs.readFileSync(file, "utf8")
	source = source.replaceAll("import.meta.url", JSON.stringify("http://test/prompt/keyboard.js"))
	source += `\n;globalThis.__pkb = {${NAMES.map((name) => `${name}: typeof ${name} === "undefined" ? undefined : ${name}`).join(", ")}}\n`
	// (The whole set of emoji, as emoji.js brings it once loaded: given here, as a page's import would.)
	source += `;globalThis.__pkb.emojiCame = (set) => { emojiSet = set }\n`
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
	assert.deepEqual(plain(K.readPrefs('{"on": true, "layout": "azerty", "haptics": false}')), {
		layout: "azerty",
		haptics: false,
	})
	// (A choice of suggestions kept from before is passed over: it suggests nothing.)
	assert.equal(plain(K.readPrefs('{"on": true, "suggestions": "smart"}')).suggestions, undefined)
	// (Whether it was on, kept from when it could be off, is passed over too: it always is, on a phone.)
	assert.equal(plain(K.readPrefs('{"on": false}')).on, undefined)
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

test("every row of every section is ten units wide", () => {
	for (const layout of ["qwerty", "azerty"]) {
		for (const layer of ["letters", "symbols", "emoji"]) {
			K.rowsOf(layout, layer).forEach((row, index) => {
				assert.ok(Math.abs(width(row) - 10) < 1e-9, `${layout} ${layer} row ${index}: ${width(row)}`)
			})
		}
	}
})

const kinds = (row) => row.map((key) => key.kind).join(" ")

test("QWERTY and AZERTY lay their letters out as phones do, under the digits", () => {
	assert.deepEqual(plain(letters(K.rowsOf("qwerty", "letters")).slice(0, 4)), ["1234567890", "qwertyuiop", "asdfghjkl", "zxcvbnm"])
	assert.deepEqual(plain(letters(K.rowsOf("azerty", "letters")).slice(0, 4)), ["1234567890", "azertyuiop", "qsdfghjklm", "wxcvbn’"])
	// QWERTY's middle row is indented by half a key at each end, the end keys keeping that room.
	const middle = K.rowsOf("qwerty", "letters")[2]
	assert.equal(middle[0].lead, 0.5)
	assert.equal(middle[8].trail, 0.5)
})

test("Shift and delete sit above the sections' keys, in the corners of a bottom row that never moves", () => {
	for (const layout of ["qwerty", "azerty"]) {
		for (const layer of ["letters", "symbols", "emoji"]) {
			const rows = K.rowsOf(layout, layer)
			assert.equal(rows.length, 5)
			assert.equal(letters(rows)[0], "1234567890", `${layout} ${layer}: the digits on top`)
			const third = rows[3]
			assert.equal(third[0].kind, "shift", `${layout} ${layer}`)
			assert.equal(third.at(-1).kind, "backspace", `${layout} ${layer}`)
			assert.equal(kinds(rows[4]), "layer tab space return layer", `${layout} ${layer}`)
			assert.deepEqual(plain(rows[4].map((k) => k.w)), [1.5, 1, 5, 1, 1.5], `${layout} ${layer}: bottom row widths`)
			assert.equal(rows[4][0].to, "symbols")
			assert.equal(rows[4][4].to, "emoji")
			// Every character's key is the same size.
			for (const row of rows) for (const key of row.filter((k) => k.kind === "char")) assert.equal(key.w - (key.lead || 0) - (key.trail || 0), 1)
		}
	}
})

test("the symbols give what code and chat need, and each section leads back", () => {
	const symbols = letters(K.rowsOf("qwerty", "symbols")).join("")
	// (The first page, as the strip opens: what chat, Markdown and code need most.)
	for (const char of ".,?!'\"-/:;()@&$#%*_`") assert.ok(symbols.includes(char), char)
	assert.ok(letters(K.rowsOf("azerty", "symbols")).join("").includes("€"))
	assert.equal(K.nextLayer("symbols", "letters"), "symbols")
	assert.equal(K.nextLayer("symbols", "symbols"), "letters")
	assert.equal(K.nextLayer("emoji", "letters"), "emoji")
	assert.equal(K.nextLayer("emoji", "emoji", "symbols"), "symbols", "back where the emoji were opened from")
	assert.equal(K.nextLayer("symbols", "emoji"), "symbols")
})

test("the characters' strip: every character once, never a letter the letters have, in categories", () => {
	for (const layout of ["qwerty", "azerty"]) {
		const columns = K.stripOf(layout, "symbols")
		const all = plain(columns).flat()
		assert.equal(new Set(all).size, all.length, `${layout}: no character twice`)
		for (const value of all) {
			assert.equal([...value].length, 1, `${value}: one character`)
			assert.ok(!/[A-Za-z]/.test(value), `${value}: a letter the letters have`)
		}
		// What a phone's keyboard lacks is there, on its own key: the caret first; accented letters too.
		for (const value of "^{}\\|`<>~€£¥°§±×÷≠≤≥←→…«»éèçœß") assert.ok(all.includes(value), `${layout}: ${value}`)
		// Its categories, in order, each where its characters begin.
		const categories = plain(columns.categories)
		assert.deepEqual(
			categories.map((c) => c.name),
			["Punctuation", "Maths", "Arrows", "Currencies", "Accented letters", "Signs"]
		)
		assert.equal(categories[0].at, 0)
		const begins = (name, value) => {
			const at = categories.find((c) => c.name === name).at
			assert.ok(plain(columns[at]).includes(value), `${name} begins with ${value}: ${plain(columns[at])}`)
		}
		begins("Arrows", "←")
		begins("Accented letters", "à")
		begins("Maths", "±")
	}
	// AZERTY's first page has the euro and the typographic apostrophe where QWERTY has the dollar and the straight one.
	const first = (layout) => plain(K.stripRows(K.stripOf(layout, "symbols"))).flat().join("")
	assert.ok(first("qwerty").includes("$") && !first("qwerty").includes("€"))
	assert.ok(first("azerty").includes("€") && !first("azerty").includes("$"))
	// The ten columns from anywhere, wrapping around the end.
	const columns = K.stripOf("qwerty", "symbols")
	const rows = plain(K.stripRows(columns, columns.length - 2))
	assert.deepEqual(rows[0].slice(2, 4), [".", ","], "past the end, the start again")
	assert.deepEqual(plain(K.stripRows(columns, -columns.length)), plain(K.stripRows(columns, 0)))
})

test("the category a strip stands in, and the nearest way to one", () => {
	const columns = K.stripOf("qwerty", "symbols")
	const {categories} = columns
	const maths = categories.find((c) => c.name === "Maths").at
	assert.equal(K.categoryAt(columns, 0), 0)
	assert.equal(K.categoryAt(columns, maths - 1), 0, "the column before Maths: still Punctuation")
	assert.equal(K.categoryAt(columns, maths), 1)
	assert.equal(K.categoryAt(columns, columns.length + maths), 1, "the strip loops")
	assert.equal(K.categoryAt(columns, -1), categories.length - 1, "before its start, its last category")
	// To a category: the nearest place its first column stands at, never the long way round.
	assert.equal(K.columnToward(columns, 0, maths), maths)
	const last = categories.at(-1).at
	assert.equal(K.columnToward(columns, 0, last), last - columns.length, "back past the start, the shorter way")
	assert.equal(K.columnToward(columns, columns.length * 3 + 2, maths), columns.length * 3 + maths)
})

test("the emoji's categories, once the whole set has come: each where its group begins, with its icon", () => {
	const data = fs.readFileSync(new URL("../../public/prompt/emoji.js", `file://${file}`), "utf8")
	const list = JSON.parse(/export const EMOJI = (".*")/.exec(data)[1]).split(" ")
	const groups = JSON.parse(/export const GROUPS = (.*)/.exec(data)[1])
	const {K: full} = load()
	full.emojiCame({list, tonable: new Set(), groups})
	const columns = full.stripOf("qwerty", "emoji")
	const categories = plain(columns.categories)
	assert.deepEqual(categories.map((c) => c.name), groups.map(([name]) => name))
	for (const [index, {name, icon, at}] of categories.entries()) {
		assert.equal(columns[at][0], list[groups[index][1]], `${name} begins with its group's first emoji`)
		assert.equal(full.categoryAt(columns, at), index, `${name} stands where it begins`)
		assert.ok(icon && icon !== "", `${name} has an icon`)
		// A jump to it from anywhere lands where it begins (the strip looping, the nearest way).
		assert.equal(((full.columnToward(columns, 5, at) % columns.length) + columns.length) % columns.length, at, `a jump to ${name}`)
	}
	assert.equal(categories[0].icon, "😀")
	assert.equal(categories.at(-1).icon, "🏁")
	// With more than seven categories, the category row itself loops in a 7-slot window, taking the nearest way round.
	assert.equal(full.categoryWindowTarget(9, 7, 0, 0), null, "first category already in view")
	assert.equal(full.categoryWindowTarget(9, 7, 0, 6), null, "seventh category already in view")
	assert.equal(full.categoryWindowTarget(9, 7, 0, 7), 1, "eighth slides forward by one")
	assert.equal(full.categoryWindowTarget(9, 7, 0, 8), -1, "ninth wraps backward by one, the shorter way")
	assert.equal(full.categoryWindowTarget(9, 7, 1, 8), 2, "from slot 1, ninth slides forward by one")
	assert.equal(full.categoryWindowTarget(9, 7, 2, 0), 3, "from slot 2, first wraps forward across the seam")
	assert.equal(full.categoryWindowTarget(9, 7, 0.5, 0), 0, "half-clipped slot snaps wholly into view")
	assert.equal(full.categoryWindowTarget(6, 7, 0, 5), null, "six categories fit with no sliding")
})

test("an emoji's skin tones, and the whole set of emoji", () => {
	assert.deepEqual(plain(K.tonesOf("👍")), ["👍", "👍🏻", "👍🏼", "👍🏽", "👍🏾", "👍🏿"])
	// (A presentation selector after the first character gives way to the tone.)
	assert.equal(plain(K.tonesOf("✌️"))[1], "✌🏻")
	assert.equal(plain(K.tonesOf("🏌️‍♀️"))[3], "🏌🏽‍♀️")
	// The set (emoji.js): every emoji once, none with a tone of its own, those that take tones among them.
	const data = fs.readFileSync(new URL("../../public/prompt/emoji.js", `file://${file}`), "utf8")
	const list = JSON.parse(/export const EMOJI = (".*")/.exec(data)[1]).split(" ")
	const tonable = JSON.parse(/export const TONABLE = (".*")/.exec(data)[1]).split(" ")
	assert.ok(list.length > 1500, `${list.length} emoji`)
	assert.equal(new Set(list).size, list.length, "no emoji twice")
	assert.ok(!list.some((emoji) => /[\u{1F3FB}-\u{1F3FF}]/u.test(emoji)), "no tone in the set itself")
	for (const emoji of tonable) assert.ok(list.includes(emoji), emoji)
	assert.equal(list[0], "😀", "smileys first")
	for (const emoji of ["😂", "❤️", "👍", "🙏", "😭", "🔥", "🎉"]) assert.ok(list.includes(emoji), emoji)
	// Unicode's groups: where each begins, in order, the first at the start; smileys first, flags last.
	const groups = JSON.parse(/export const GROUPS = (.*)/.exec(data)[1])
	assert.deepEqual(groups[0], ["Smileys & Emotion", 0])
	assert.equal(groups.at(-1)[0], "Flags")
	assert.equal(groups.length, 9)
	for (const [index, [, from]] of groups.entries()) if (index) assert.ok(from > groups[index - 1][1], "in order")
	assert.equal(list[groups.find(([name]) => name === "Flags")[1]], "🏁", "the flags begin with the chequered one")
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

// The island on a phone, turned on, with frames and timers run by hand. (Its pane stands 300 pixels tall.)
Object.defineProperty(FakeElement.prototype, "offsetHeight", {
	get() {
		return this.className === "pkb" ? 300 : 0
	},
	configurable: true,
})
function phone() {
	let source = fs.readFileSync(file, "utf8")
	source = source.replaceAll("import.meta.url", JSON.stringify("http://test/prompt/keyboard.js"))
	source += `\n;globalThis.__pkbPhone = {emojiCame: (set) => { emojiSet = set; emojiCame() }, keyBonus, expectedBoosts}\n`
	const frames = []
	const timers = []
	const buzzes = []
	const listeners = new Map()
	const observers = []
	const window = {
		innerHeight: 800,
		addEventListener: (type, handler) => listeners.set(type, [...(listeners.get(type) || []), handler]),
		removeEventListener() {},
		dispatchEvent: (event) => (listeners.get(event.type) || []).forEach((handler) => handler(event)),
	}
	const context = vm.createContext({
		window,
		document: Object.assign(fakeDocument, {documentElement: Object.assign(new FakeElement("html"), {lang: "en"}), elementFromPoint: () => null}),
		localStorage: {getItem: () => JSON.stringify({on: false, layout: "auto", haptics: true})},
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
		// (The page's root watched for its classes: `observed()` tells the watchers they changed.)
		MutationObserver: class {
			constructor(callback) {
				observers.push(callback)
			}
			observe() {}
		},
		URL,
		Promise,
		Event: class {
			constructor(type, init = {}) {
				Object.assign(this, init, {type})
			}
		},
		KeyboardEvent: class {
			constructor(type, init = {}) {
				Object.assign(this, init, {type})
			}
		},
		console,
	})
	vm.runInContext(source, context, {filename: file})
	const flush = () => {
		for (let round = 0; round < 50 && frames.length; round++) for (const frame of frames.splice(0)) frame(Date.now())
	}
	// The keyboard's clock, to set by hand (`clock.at(ms)`), or back to the real one (`clock.at(null)`).
	const ContextDate = vm.runInContext("Date", context)
	const realNow = ContextDate.now
	const clock = {at: (ms) => (ContextDate.now = ms === null ? realNow : () => ms)}
	const observed = () => observers.forEach((callback) => callback([]))
	return {keyboard: window.polybiusKeyboard, window, flush, timers, buzzes, clock, observed, emojiCame: context.__pkbPhone.emojiCame, phoneK: context.__pkbPhone}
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
		ready: () => state.text.trim() !== "",
		send: () => {
			state.sent = (state.sent || 0) + 1
			state.text = ""
			state.caret = 0
		},
		blur() {},
	}
	return {hooks, state, editor}
}

const {keyboard, window: page, flush, timers, buzzes, clock, observed, emojiCame, phoneK} = phone()
const {hooks, state, editor} = box()
fakeDocument.activeElement = editor
keyboard.show(hooks)
// (Its stylesheet loads: the keyboard is made.)
for (const link of fakeDocument.head.childNodes) link.dispatch?.("load")
flush()
const panel = fakeDocument.body.childNodes.find((node) => node.className === "pkb")
const keys = panel?.childNodes.find((node) => node.className === "pkb-keys")
const keyOf = (label) => keys.querySelectorAll(".pkb-key").find((button) => button.getAttribute("aria-label") === label || button.firstChild.textContent === label)
let pointer = 1
// A finger down and up on a key (`hold` first: its timers run, as when it is held).
function tap(label, {hold = false, moveTo = null} = {}) {
	const button = keyOf(label)
	assert.ok(button, `no key ${label}`)
	const id = pointer++
	panel.dispatch("pointerdown", {target: button, pointerId: id, clientX: 0, clientY: 0})
	if (hold) for (const timer of timers.splice(0)) timer()
	if (moveTo !== null) panel.dispatch("pointermove", {target: panel, pointerId: id, clientX: moveTo, clientY: 0})
	panel.dispatch("pointerup", {target: panel, pointerId: id, clientX: 0, clientY: 0})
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
	panel.dispatch("pointerdown", {target: button, pointerId: 99, clientX: 0, clientY: 0})
	assert.equal(state.text, "Hi. O")
	panel.dispatch("pointerup", {target: panel, pointerId: 99, clientX: 0, clientY: 0})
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

test("the symbols' section, and back to the letters after a space", () => {
	tap("Symbols")
	assert.equal(keys.dataset.layer, "symbols")
	tap("#")
	tap("Space")
	assert.equal(keys.dataset.layer, "letters")
	assert.equal(state.text, "Hi. ABcè# ")
	tap("4")
	assert.equal(state.text, "Hi. ABcè# 4", "the digits are always there")
})

test("the emoji's section, and back where it was opened from", () => {
	tap("Emoji")
	assert.equal(keys.dataset.layer, "emoji")
	tap("🎉")
	tap("Emoji")
	assert.equal(keys.dataset.layer, "letters")
	assert.equal(state.text, "Hi. ABcè# 4🎉")
})

// The strip of the section shown, measured as standing 360 pixels wide (columns of 36) and two rows of 46 high, from
// (10, 100); and its columns, by their place.
function stripShown() {
	const el = keys.childNodes.find((node) => node.className === "pkb-strip")
	assert.ok(el, "a strip")
	const room = el.childNodes[0]
	room.getBoundingClientRect = () => ({left: 10, top: 100, right: 370, bottom: 192, width: 360, height: 92})
	const track = room.childNodes[0]
	const column = (k) => track.childNodes.find((node) => node.style.transform === `translateX(${k * 100}%)`)
	const shownAt = (k) => column(k)?.childNodes.map((key) => key.firstChild.textContent)
	return {el, track, column, shownAt}
}
// The categories between Shift and delete: each its label and its face; and those lit.
const categories = () =>
	keys.childNodes[2].childNodes
		.filter((key) => key.dataset.kind === "category")
		.map((key) => ({label: key.getAttribute("aria-label"), face: key.firstChild.textContent}))
const lit = () =>
	keys.childNodes[2].childNodes.filter((key) => key.dataset.kind === "category" && key.hasAttribute("data-on")).map((key) => key.getAttribute("aria-label"))
// A finger on the strip's key `key`, at (x, 120), slid through `xs` (one move every `step` ms) and let go a `step` later
// (slowly, by default: it does not coast).
let slidAt = 100_000
function slide(key, x, xs, {step = 200} = {}) {
	const id = pointer++
	let time = (slidAt += 10_000)
	clock.at(time)
	panel.dispatch("pointerdown", {target: key, pointerId: id, isPrimary: true, clientX: x, clientY: 120})
	for (const to of xs) {
		clock.at((time += step))
		panel.dispatch("pointermove", {target: panel, pointerId: id, clientX: to, clientY: 121})
	}
	clock.at((time += step))
	panel.dispatch("pointerup", {target: panel, pointerId: id, clientX: xs.at(-1), clientY: 121})
	clock.at(null)
	flush()
}

test("the symbols' two rows under the digits slide sideways together, in a loop, and type nothing as they do", () => {
	tap("Symbols")
	assert.equal(keys.dataset.layer, "symbols")
	const {track, shownAt} = stripShown()
	assert.equal(keys.childNodes[0].childNodes.map((key) => key.firstChild.textContent).join(""), "1234567890", "the digits stay")
	assert.deepEqual(shownAt(0), [".", "("], "a column: a symbol over another")
	assert.deepEqual(shownAt(9), [";", "`"])
	assert.equal(track.style.transform, "translateX(0.0000%)")
	const before = state.text
	// Slid left by a column and a little: it follows the finger, then settles on the nearest whole column.
	slide(keyOf("-"), 100, [90, 80, 60, 50])
	assert.equal(state.text, before, "nothing typed")
	assert.equal(track.style.transform, "translateX(-10.0000%)", "one column on")
	assert.deepEqual(shownAt(10), ["[", "+"], "the next page's first column came in at the right")
	// A key tapped there types its symbol.
	tap("[")
	assert.equal(state.text, `${before}[`)
	// Slid right by two columns: before the start, the end (a loop).
	slide(keyOf("/"), 100, [110, 150, 172])
	assert.equal(track.style.transform, "translateX(10.0000%)")
	assert.deepEqual(shownAt(-1), ["♣", "◊"], "the strip's last column")
	// Not far enough sideways (a tap that rolls a little) types the key tapped and slides nothing.
	slide(keyOf("/"), 100, [104])
	assert.equal(state.text, `${before}[/`)
	assert.equal(track.style.transform, "translateX(10.0000%)")
	// A flick coasts on many columns, and stops on a whole one.
	slide(keyOf("/"), 300, [290, 260, 200], {step: 10})
	const moved = -Number(/translateX\((-?[\d.]+)%\)/.exec(track.style.transform)[1]) / 10
	assert.ok(moved > 10, `coasted to column ${moved}`)
	assert.equal(moved, Math.round(moved), "on a whole column")
	assert.equal(state.text, `${before}[/`, "nothing typed")
	// Down, it neither slides nor takes the keyboard with it.
	const id = pointer++
	const stood = track.style.transform
	panel.dispatch("pointerdown", {target: keyOf("1"), pointerId: id, isPrimary: true, clientX: 100, clientY: 120})
	panel.dispatch("pointermove", {target: panel, pointerId: id, clientX: 102, clientY: 170})
	assert.ok(!panel.hasAttribute("data-dragging"))
	assert.equal(track.style.transform, stood)
	panel.dispatch("pointerup", {target: panel, pointerId: id, clientX: 102, clientY: 170})
	flush()
	state.text = before
	state.caret = before.length
})

test("between Shift and delete, the characters' categories: a tap brings the strip there, the one it stands in lit", () => {
	assert.equal(keys.dataset.layer, "symbols")
	const shown = categories()
	assert.deepEqual(shown.map((c) => c.label), ["Punctuation", "Maths", "Arrows", "Currencies", "Accented letters", "Signs"])
	const {shownAt, track} = stripShown()
	// (Where the strip stands, in columns: its track's move.)
	const standing = () => Math.round(-parseFloat(/translateX\((-?[\d.]+)%\)/.exec(track.style.transform)[1]) / 10)
	// (Brought back to its start: where an earlier test left it.)
	clock.at(200_000)
	tap("Punctuation")
	clock.at(201_000)
	flush()
	assert.deepEqual(lit(), ["Punctuation"], "the strip's first category lit")
	clock.at(202_000)
	tap("Arrows")
	clock.at(203_000)
	flush()
	clock.at(null)
	assert.equal(shownAt(standing())[0], "←", "the arrows shown first")
	assert.deepEqual(lit(), ["Arrows"])
	assert.equal(keyOf("Arrows").getAttribute("aria-pressed"), "true")
	// A tap types nothing.
	assert.ok(!state.text.endsWith("Arrows"))
	tap("Symbols")
	assert.equal(keys.dataset.layer, "letters")
})

test("the emoji: a strip of them, Unicode's groups between Shift and delete", () => {
	tap("Emoji")
	const {shownAt} = stripShown()
	assert.ok(categories().length >= 1, "a category at least, before the whole set comes")
	assert.equal(categories()[0].label, "Smileys & Emotion")
	assert.equal(categories()[0].face, "😀")
	assert.deepEqual(shownAt(0), ["😀", "😂"], "column by column")
	tap("😎")
	assert.ok(state.text.endsWith("😎"))
	// Once all nine Unicode emoji groups arrive (> 7), the categories row itself becomes a looping circular strip.
	const data = fs.readFileSync(new URL("../../public/prompt/emoji.js", `file://${file}`), "utf8")
	const list = JSON.parse(/export const EMOJI = (".*")/.exec(data)[1]).split(" ")
	const groups = JSON.parse(/export const GROUPS = (.*)/.exec(data)[1])
	emojiCame({list, tonable: new Set(), groups})
	flush()
	const catEl = keys.childNodes[2].childNodes.find((node) => node.className === "pkb-cat-strip")
	assert.ok(catEl, "more than seven categories sit in a looping strip")
	const catRoom = catEl.childNodes[0]
	// Seven slots across 252 px -> 36 px per category slot.
	catRoom.getBoundingClientRect = () => ({left: 64, top: 192, right: 316, bottom: 238, width: 252, height: 46})
	const catTrack = catRoom.childNodes[0]
	const catAt = (k) => catTrack.childNodes.find((node) => node.style.transform === `translateX(${k * 100}%)`)?.childNodes[0]
	assert.equal(catAt(0)?.getAttribute("aria-label"), "Smileys & Emotion")
	assert.equal(catAt(0)?.hasAttribute("data-on"), true, "first category lit")
	assert.equal(catAt(6)?.getAttribute("aria-label"), "Objects")
	assert.equal(catAt(-1)?.getAttribute("aria-label"), "Flags", "last category wraps right before the first")
	// Swiping the categories' row right by one slot brings Flags into slot 0 without moving the emoji strip.
	const {track: emojiTrack} = stripShown()
	const emojiBefore = emojiTrack.style.transform
	slide(catAt(1), 120, [130, 145, 156])
	assert.equal(emojiTrack.style.transform, emojiBefore, "swiping the categories' row alone does not jump the emoji strip")
	const catPos = () => Math.round(-parseFloat(/translateX\((-?[\d.]+)%\)/.exec(catTrack.style.transform)[1]) / (100 / 7)) || 0
	assert.equal(catPos(), -1, "category strip wrapped backward by one slot")
	// Tapping Flags inside the category strip jumps the emoji strip to Flags and lights Flags.
	tap("Flags")
	assert.equal(catAt(-1)?.hasAttribute("data-on"), true, "Flags lit after tap")
	assert.equal(catAt(-1)?.getAttribute("aria-pressed"), "true")
	assert.notEqual(emojiTrack.style.transform, emojiBefore, "tapping Flags jumped the emoji strip")
	// Tapping Smileys & Emotion brings both strips back cleanly.
	tap("Smileys & Emotion")
	assert.equal(catAt(0)?.hasAttribute("data-on"), true)
	// Scrolling the main emoji strip backward past column 0 into Flags brings Flags into view on the category strip too.
	slide(catAt(0), 120, [110, 95, 84])
	assert.equal(catPos(), 0, "category strip back at slot 0")
	const emojiCol0 = stripShown().column(0).childNodes[0]
	slide(emojiCol0, 100, [115, 136])
	assert.equal(catAt(-1)?.hasAttribute("data-on"), true, "Flags lit as the main strip wrapped backward into it")
	assert.equal(catPos(), -1, "category strip glided backward so Flags is in view")
	tap("Emoji")
})

test("return breaks the line through the box", () => {
	tap("New line")
	assert.equal(state.entered, 1)
})

test("the bar above the keys: swiped up far enough it sends, not far enough or with nothing it does not", () => {
	const bar = panel.childNodes.find((node) => node.className === "pkb-grip")
	const pull = fakeDocument.body.childNodes.find((node) => node.className === "pkb-pull")
	assert.ok(bar && pull, "the bar and its tint")
	assert.equal(bar.getAttribute("aria-label"), "Send")
	// (Slowly: a flick sends from less far.)
	const swipe = (to, id) => {
		clock.at(70_000 + id * 2_000)
		panel.dispatch("pointerdown", {target: bar, pointerId: id, clientX: 100, clientY: 500})
		// (Past the start's threshold, 6 px, then `to` further.)
		panel.dispatch("pointermove", {target: panel, pointerId: id, clientX: 100, clientY: 500 - 7})
		panel.dispatch("pointermove", {target: panel, pointerId: id, clientX: 100, clientY: 500 - 6 - to})
		const shown = Number(pull.style.opacity)
		clock.at(70_000 + id * 2_000 + 1_000)
		panel.dispatch("pointerup", {target: panel, pointerId: id, clientX: 100, clientY: 500 - 6 - to})
		clock.at(null)
		for (const timer of timers.splice(0)) timer()
		for (const timer of timers.splice(0)) timer()
		return shown
	}
	const before = state.text
	assert.ok(before.length > 0)
	// Not far enough: the tint shows, half, and nothing goes; nothing was typed either.
	assert.ok(Math.abs(swipe(55, 70) - 0.5) < 0.01)
	assert.equal(state.sent, undefined)
	assert.equal(state.text, before)
	assert.equal(pull.hidden, true, "the tint gone once let go")
	// Far enough: it goes.
	assert.equal(swipe(200, 71), 1)
	assert.equal(state.sent, 1)
	// Nothing to send: the tint stays faint, and nothing goes.
	assert.ok(swipe(200, 72) <= 0.31)
	assert.equal(state.sent, 1)
	// Down from the bar: the keyboard follows the finger, and nothing is typed.
	panel.dispatch("pointerdown", {target: bar, pointerId: 73, clientX: 100, clientY: 500})
	panel.dispatch("pointermove", {target: panel, pointerId: 73, clientX: 100, clientY: 520})
	panel.dispatch("pointermove", {target: panel, pointerId: 73, clientX: 100, clientY: 540})
	assert.ok(panel.hasAttribute("data-dragging"))
	assert.equal(panel.style.transform, "translateY(20.0px)")
	panel.dispatch("pointerup", {target: panel, pointerId: 73, clientX: 100, clientY: 540})
	flush()
	assert.ok(!panel.hasAttribute("data-dragging"), "not far: it springs back")
	assert.equal(state.text, "")
})

test("a gesture whose lift never came never leaves the keyboard stuck", () => {
	const bar = panel.childNodes.find((node) => node.className === "pkb-grip")
	const typed = () => state.text
	// The bar held, its lift lost: the next first finger on a key types all the same.
	panel.dispatch("pointerdown", {target: bar, pointerId: 200, isPrimary: true, clientX: 100, clientY: 500})
	assert.ok(bar.hasAttribute("data-active"))
	const before = typed()
	const key = keyOf("q")
	panel.dispatch("pointerdown", {target: key, pointerId: 201, isPrimary: true, clientX: 0, clientY: 0})
	panel.dispatch("pointerup", {target: panel, pointerId: 201, clientX: 0, clientY: 0})
	flush()
	assert.ok(!bar.hasAttribute("data-active"), "the bar let go of")
	assert.equal(typed().length, before.length + 1, "the key typed")
	// The keyboard dragged down, its lift lost: the same, and it settles back.
	panel.dispatch("pointerdown", {target: bar, pointerId: 202, isPrimary: true, clientX: 100, clientY: 500})
	panel.dispatch("pointermove", {target: panel, pointerId: 202, clientX: 100, clientY: 560})
	assert.ok(panel.hasAttribute("data-dragging"))
	panel.dispatch("pointerdown", {target: key, pointerId: 203, isPrimary: true, clientX: 0, clientY: 0})
	panel.dispatch("pointerup", {target: panel, pointerId: 203, clientX: 0, clientY: 0})
	flush()
	assert.ok(!panel.hasAttribute("data-dragging"), "settled back")
	assert.equal(typed().length, before.length + 2)
	// A lift that went to another element ends the gesture as the keyboard's own would.
	panel.dispatch("pointerdown", {target: bar, pointerId: 204, isPrimary: true, clientX: 100, clientY: 500})
	fakeDocument.dispatch("pointerup", {target: new FakeElement("div"), pointerId: 204, clientX: 100, clientY: 500})
	assert.ok(!bar.hasAttribute("data-active"), "ended by the page's lift")
	// The last finger off the screen: nothing held any more.
	panel.dispatch("pointerdown", {target: bar, pointerId: 205, isPrimary: true, clientX: 100, clientY: 500})
	fakeDocument.dispatch("touchend", {target: new FakeElement("div"), touches: [], changedTouches: [{clientX: 100, clientY: 500}]})
	assert.ok(!bar.hasAttribute("data-active"), "ended when no finger is left")
	for (const timer of timers.splice(0)) timer()
	for (const timer of timers.splice(0)) timer()
})

test("the bar: two quick taps send, one alone or two slow ones do not, nor taps that moved", () => {
	const bar = panel.childNodes.find((node) => node.className === "pkb-grip")
	const pull = fakeDocument.body.childNodes.find((node) => node.className === "pkb-pull")
	const settle = () => {
		for (const timer of timers.splice(0)) timer()
		for (const timer of timers.splice(0)) timer()
	}
	let id = 400
	// A finger down on the bar at `at` ms, up `long` ms later, `moved` px lower, with the events a browser gives in their
	// order: its pointer's, then its touch's (the only one on the screen), and the click it adds.
	const tapBar = (at, {long = 80, moved = 0} = {}) => {
		const finger = id++
		clock.at(at)
		panel.dispatch("pointerdown", {target: bar, pointerId: finger, isPrimary: true, clientX: 100, clientY: 500})
		panel.dispatch("touchstart", {target: bar, touches: [{clientX: 100, clientY: 500}], cancelable: true})
		clock.at(at + long)
		panel.dispatch("pointerup", {target: panel, pointerId: finger, clientX: 100, clientY: 500 + moved})
		fakeDocument.dispatch("touchend", {target: bar, touches: [], changedTouches: [{clientX: 100, clientY: 500 + moved}]})
		panel.dispatch("click", {target: bar})
	}
	const write = () => {
		state.text = "hello"
		state.caret = 5
	}
	try {
		write()
		const sent = state.sent || 0
		// One tap: nothing goes.
		tapBar(10_000)
		settle()
		assert.equal(state.sent || 0, sent, "one tap sends nothing")
		// A second soon after: it goes, once, with a buzz and the tint's flare.
		const buzzed = buzzes.length
		tapBar(10_250)
		assert.equal(state.sent, sent + 1, "two quick taps send")
		assert.equal(pull.hidden, false, "the tint flares")
		assert.ok(buzzes.length > buzzed, "a buzz")
		settle()
		assert.equal(pull.hidden, true, "the tint gone after")
		// A third right after starts a new pair: nothing more goes (and there is nothing left to send anyway).
		write()
		tapBar(10_500)
		settle()
		assert.equal(state.sent, sent + 1, "a third tap is the first of a new pair")
		// Two slow taps: nothing.
		tapBar(20_000)
		tapBar(20_900)
		settle()
		assert.equal(state.sent, sent + 1, "two slow taps send nothing")
		// A tap held long, then a quick one: nothing.
		tapBar(30_000, {long: 900})
		tapBar(31_000)
		settle()
		assert.equal(state.sent, sent + 1, "a press held long is no tap")
		// A tap that slid down a little more than a tap does: no tap.
		tapBar(40_000, {moved: 12})
		tapBar(40_200)
		settle()
		assert.equal(state.sent, sent + 1, "a finger that moved is no tap")
		// The pair again, now: it goes.
		tapBar(40_500)
		assert.equal(state.sent, sent + 2, "two quick taps send again")
		settle()
		// Nothing to send: two quick taps do nothing, and no tint.
		tapBar(50_000)
		tapBar(50_200)
		assert.equal(state.sent, sent + 2)
		assert.equal(pull.hidden, true, "no tint with nothing to send")
		settle()
	} finally {
		clock.at(null)
	}
})

test("the bar: a flick up sends where it is let go, however few moves the browser reported", () => {
	const bar = panel.childNodes.find((node) => node.className === "pkb-grip")
	const settle = () => {
		for (const timer of timers.splice(0)) timer()
		for (const timer of timers.splice(0)) timer()
	}
	const write = () => {
		state.text = "hello"
		state.caret = 5
	}
	write()
	const sent = state.sent || 0
	// No move at all, the finger let go far above: it goes.
	panel.dispatch("pointerdown", {target: bar, pointerId: 500, isPrimary: true, clientX: 100, clientY: 500})
	panel.dispatch("pointerup", {target: panel, pointerId: 500, clientX: 100, clientY: 300})
	settle()
	assert.equal(state.sent, sent + 1, "a flick with no move")
	// One small move, then let go far above: it goes.
	write()
	panel.dispatch("pointerdown", {target: bar, pointerId: 501, isPrimary: true, clientX: 100, clientY: 500})
	panel.dispatch("pointermove", {target: panel, pointerId: 501, clientX: 100, clientY: 490})
	panel.dispatch("pointerup", {target: panel, pointerId: 501, clientX: 100, clientY: 330})
	settle()
	assert.equal(state.sent, sent + 2, "a flick with one move")
	// Let go not far enough above, slowly: nothing goes.
	write()
	clock.at(90_000)
	panel.dispatch("pointerdown", {target: bar, pointerId: 502, isPrimary: true, clientX: 100, clientY: 500})
	clock.at(90_800)
	panel.dispatch("pointerup", {target: panel, pointerId: 502, clientX: 100, clientY: 440})
	clock.at(null)
	settle()
	assert.equal(state.sent, sent + 2, "not far enough")
	// Its lift lost, the last finger off the screen far above: it goes all the same.
	panel.dispatch("pointerdown", {target: bar, pointerId: 503, isPrimary: true, clientX: 100, clientY: 500})
	fakeDocument.dispatch("touchend", {target: new FakeElement("div"), touches: [], changedTouches: [{clientX: 100, clientY: 300}]})
	settle()
	assert.equal(state.sent, sent + 3, "sent at the touch's end")
	state.text = ""
	state.caret = 0
})

// (The bar lit up and nothing went: a quick swipe short of the whole pull used to send nothing.)
test("the bar: a quick flick sends from less far than a slow pull, a short or slow one does not", () => {
	const bar = panel.childNodes.find((node) => node.className === "pkb-grip")
	const settle = () => {
		for (const timer of timers.splice(0)) timer()
		for (const timer of timers.splice(0)) timer()
	}
	const flick = (id, at, way, took, rest = 0) => {
		state.text = "hello"
		state.caret = 5
		clock.at(at)
		panel.dispatch("pointerdown", {target: bar, pointerId: id, isPrimary: true, clientX: 100, clientY: 500})
		if (rest) clock.at(at + rest)
		panel.dispatch("pointermove", {target: panel, pointerId: id, clientX: 100, clientY: 499})
		clock.at(at + rest + took)
		panel.dispatch("pointermove", {target: panel, pointerId: id, clientX: 100, clientY: 500 - way})
		panel.dispatch("pointerup", {target: panel, pointerId: id, clientX: 100, clientY: 500 - way})
		settle()
	}
	try {
		const sent = state.sent || 0
		flick(600, 200_000, 60, 80)
		assert.equal(state.sent, sent + 1, "60 px in 80 ms sends")
		flick(601, 201_000, 60, 700)
		assert.equal(state.sent, sent + 1, "the same, slowly, does not")
		flick(602, 202_000, 25, 30)
		assert.equal(state.sent, sent + 1, "too short to be a flick")
		flick(603, 203_000, 60, 80, 900)
		assert.equal(state.sent, sent + 2, "a finger that rested on the bar first flicks all the same")
	} finally {
		clock.at(null)
		state.text = ""
		state.caret = 0
	}
})

test("a lost lift never blocks the next finger, even one the browser gives the same number", () => {
	const bar = panel.childNodes.find((node) => node.className === "pkb-grip")
	const settle = () => {
		for (const timer of timers.splice(0)) timer()
		for (const timer of timers.splice(0)) timer()
	}
	state.text = "hello"
	state.caret = 5
	const sent = state.sent || 0
	// The bar held, its lift lost; the next finger comes with the same number, on the bar, and swipes up: it goes.
	panel.dispatch("pointerdown", {target: bar, pointerId: 600, isPrimary: true, clientX: 100, clientY: 500})
	panel.dispatch("pointerdown", {target: bar, pointerId: 600, isPrimary: true, clientX: 100, clientY: 500})
	panel.dispatch("pointermove", {target: panel, pointerId: 600, clientX: 100, clientY: 490})
	panel.dispatch("pointermove", {target: panel, pointerId: 600, clientX: 100, clientY: 300})
	panel.dispatch("pointerup", {target: panel, pointerId: 600, clientX: 100, clientY: 300})
	settle()
	assert.equal(state.sent, sent + 1, "the swipe after a lost lift sends")
	// A key held, its lift lost; the next finger, same number, on the bar: it swipes up and sends.
	state.text = "hello"
	state.caret = 5
	panel.dispatch("pointerdown", {target: keyOf("q"), pointerId: 601, isPrimary: true, clientX: 0, clientY: 0})
	panel.dispatch("pointerdown", {target: bar, pointerId: 601, isPrimary: true, clientX: 100, clientY: 500})
	panel.dispatch("pointermove", {target: panel, pointerId: 601, clientX: 100, clientY: 300})
	panel.dispatch("pointerup", {target: panel, pointerId: 601, clientX: 100, clientY: 300})
	settle()
	assert.equal(state.sent, sent + 2, "the swipe after a key's lost lift sends")
	// The keyboard dragged down, its lift lost; the next finger, same number, on a key: it types.
	panel.dispatch("pointerdown", {target: bar, pointerId: 602, isPrimary: true, clientX: 100, clientY: 500})
	panel.dispatch("pointermove", {target: panel, pointerId: 602, clientX: 100, clientY: 560})
	assert.ok(panel.hasAttribute("data-dragging"))
	const before = state.text.length
	panel.dispatch("pointerdown", {target: keyOf("q"), pointerId: 602, isPrimary: true, clientX: 0, clientY: 0})
	panel.dispatch("pointerup", {target: panel, pointerId: 602, clientX: 0, clientY: 0})
	flush()
	assert.ok(!panel.hasAttribute("data-dragging"), "settled back")
	assert.equal(state.text.length, before + 1, "the key typed")
	settle()
	state.text = ""
	state.caret = 0
})

test("a finger sliding on the keys never moves the keyboard: only the bar does", () => {
	const blurred = []
	const was = hooks.blur
	hooks.blur = () => blurred.push(true)
	try {
		state.text = ""
		state.caret = 0
		const id = pointer++
		panel.dispatch("pointerdown", {target: keyOf("q"), pointerId: id, isPrimary: true, clientX: 100, clientY: 500})
		// Straight down, far, and fast: as a thumb slips while typing.
		for (const y of [510, 525, 560, 640, 760]) {
			panel.dispatch("pointermove", {target: panel, pointerId: id, clientX: 100, clientY: y})
			assert.ok(!panel.hasAttribute("data-dragging"), `not taken at ${y}`)
			assert.equal(panel.style.transform || "", "", `not moved at ${y}`)
		}
		panel.dispatch("pointerup", {target: panel, pointerId: id, clientX: 100, clientY: 760})
		flush()
		assert.equal(state.text, "q", "the key typed all the same")
		assert.equal(blurred.length, 0, "the keyboard stays")
		assert.equal(panel.style.transform || "", "")
	} finally {
		hooks.blur = was
		state.text = ""
		state.caret = 0
	}
})

test("the bar: a tap that rolls a little is still a tap, whichever way", () => {
	const bar = panel.childNodes.find((node) => node.className === "pkb-grip")
	const pull = fakeDocument.body.childNodes.find((node) => node.className === "pkb-pull")
	const settle = () => {
		for (const timer of timers.splice(0)) timer()
		for (const timer of timers.splice(0)) timer()
	}
	let id = 700
	const tap = (at, rolled) => {
		const finger = id++
		clock.at(at)
		panel.dispatch("pointerdown", {target: bar, pointerId: finger, isPrimary: true, clientX: 100, clientY: 500})
		panel.dispatch("pointermove", {target: panel, pointerId: finger, clientX: 100, clientY: 500 + rolled})
		assert.ok(!panel.hasAttribute("data-dragging"), "a tap never takes the keyboard")
		clock.at(at + 70)
		panel.dispatch("pointerup", {target: panel, pointerId: finger, clientX: 100, clientY: 500 + rolled})
		panel.dispatch("click", {target: bar})
	}
	try {
		for (const [first, second] of [[8, 8], [-8, -8], [9, -7], [-9, 10]]) {
			state.text = "hello"
			state.caret = 5
			const sent = state.sent || 0
			const at = 60_000 + Math.abs(first) * 10_000 + second * 100
			tap(at, first)
			assert.equal(state.sent || 0, sent, "one tap sends nothing")
			tap(at + 200, second)
			assert.equal(state.sent, sent + 1, `two taps rolled ${first} and ${second} send`)
			settle()
			assert.equal(pull.hidden, true, "the tint gone after")
		}
	} finally {
		clock.at(null)
		state.text = ""
		state.caret = 0
	}
})

test("the bar: the panel losing the finger before its lift loses nothing", () => {
	const bar = panel.childNodes.find((node) => node.className === "pkb-grip")
	const settle = () => {
		for (const timer of timers.splice(0)) timer()
		for (const timer of timers.splice(0)) timer()
	}
	const blurred = []
	const was = hooks.blur
	hooks.blur = () => blurred.push(true)
	try {
		// Swiped up: it goes.
		state.text = "hello"
		state.caret = 5
		const sent = state.sent || 0
		panel.dispatch("pointerdown", {target: bar, pointerId: 800, isPrimary: true, clientX: 100, clientY: 500})
		panel.dispatch("pointermove", {target: panel, pointerId: 800, clientX: 100, clientY: 300})
		panel.dispatch("lostpointercapture", {target: panel, pointerId: 800})
		assert.ok(bar.hasAttribute("data-active"), "still held")
		panel.dispatch("pointerup", {target: panel, pointerId: 800, clientX: 100, clientY: 300})
		settle()
		assert.equal(state.sent, sent + 1, "a swipe up sends")
		// Two taps: it goes.
		state.text = "hello"
		state.caret = 5
		for (const [finger, at] of [[801, 90_000], [802, 90_200]]) {
			clock.at(at)
			panel.dispatch("pointerdown", {target: bar, pointerId: finger, isPrimary: true, clientX: 100, clientY: 500})
			clock.at(at + 60)
			panel.dispatch("lostpointercapture", {target: panel, pointerId: finger})
			panel.dispatch("pointerup", {target: panel, pointerId: finger, clientX: 100, clientY: 500})
		}
		clock.at(null)
		settle()
		assert.equal(state.sent, sent + 2, "two taps send")
		// Taken down far: it goes.
		panel.dispatch("pointerdown", {target: bar, pointerId: 803, isPrimary: true, clientX: 100, clientY: 400})
		panel.dispatch("pointermove", {target: panel, pointerId: 803, clientX: 100, clientY: 430})
		panel.dispatch("pointermove", {target: panel, pointerId: 803, clientX: 100, clientY: 700})
		panel.dispatch("lostpointercapture", {target: panel, pointerId: 803})
		assert.ok(panel.hasAttribute("data-dragging"), "still following")
		panel.dispatch("pointerup", {target: panel, pointerId: 803, clientX: 100, clientY: 700})
		flush()
		assert.equal(blurred.length, 1, "the keyboard goes")
		assert.ok(!panel.hasAttribute("data-dragging"))
		// Its lift gone elsewhere, the last finger off the screen far down: it goes all the same.
		panel.dispatch("pointerdown", {target: bar, pointerId: 804, isPrimary: true, clientX: 100, clientY: 400})
		panel.dispatch("pointermove", {target: panel, pointerId: 804, clientX: 100, clientY: 430})
		panel.dispatch("pointermove", {target: panel, pointerId: 804, clientX: 100, clientY: 700})
		fakeDocument.dispatch("touchend", {target: new FakeElement("div"), touches: [], changedTouches: [{clientX: 100, clientY: 700}]})
		flush()
		assert.equal(blurred.length, 2, "the keyboard goes at the touch's end")
		assert.ok(!panel.hasAttribute("data-dragging"))
	} finally {
		clock.at(null)
		hooks.blur = was
		state.text = ""
		state.caret = 0
	}
})

test("the bar: a tap while the tint fades leaves no tint behind", () => {
	const bar = panel.childNodes.find((node) => node.className === "pkb-grip")
	const pull = fakeDocument.body.childNodes.find((node) => node.className === "pkb-pull")
	state.text = "hello"
	state.caret = 5
	const sent = state.sent || 0
	// Pulled up a little and let go: the tint starts to fade.
	panel.dispatch("pointerdown", {target: bar, pointerId: 900, isPrimary: true, clientX: 100, clientY: 500})
	panel.dispatch("pointermove", {target: panel, pointerId: 900, clientX: 100, clientY: 440})
	panel.dispatch("pointerup", {target: panel, pointerId: 900, clientX: 100, clientY: 440})
	for (const timer of timers.splice(0)) timer()
	// A finger comes down on the bar as it ends, and stays a moment.
	panel.dispatch("pointerdown", {target: bar, pointerId: 901, isPrimary: true, clientX: 100, clientY: 500})
	for (const timer of timers.splice(0)) timer()
	panel.dispatch("pointerup", {target: panel, pointerId: 901, clientX: 100, clientY: 500})
	for (const timer of timers.splice(0)) timer()
	assert.equal(pull.hidden, true, "the tint is gone")
	assert.equal(state.sent || 0, sent)
	state.text = ""
	state.caret = 0
})

// A finger down on the page, as the browser sends it: pointer, mouse and touch, each asking whether it was refused.
function fingerDown(target, x, y) {
	return ["pointerdown", "mousedown", "touchstart"].map((type) => {
		const at = type === "touchstart" ? {touches: [{clientX: x, clientY: y}]} : {clientX: x, clientY: y}
		return fakeDocument.dispatch(type, {target, cancelable: true, ...at}).defaultPrevented
	})
}

test("a finger beside or under the keyboard is refused, but what lies over the keyboard always takes its taps", () => {
	// The keyboard at the screen's bottom (800 tall), 10 pixels from its edges; the sidebar's foot, with the settings'
	// button, comes in over it on a phone.
	panel.getBoundingClientRect = () => ({left: 10, top: 480, right: 380, bottom: 790, width: 370, height: 310})
	const conversation = new FakeElement("div")
	const sidebar = new FakeElement("aside")
	const settings = new FakeElement("button")
	sidebar.append(settings)
	fakeDocument.body.append(conversation, sidebar)
	const blurred = []
	hooks.blur = () => blurred.push(true)
	const key = keyOf("New line")
	try {
		// Nothing over the keyboard: beside it and under it, the finger missed a key, and nothing happens.
		fakeDocument.elementFromPoint = () => key
		assert.deepEqual(fingerDown(conversation, 4, 600), [true, true, true], "beside")
		assert.deepEqual(fingerDown(conversation, 200, 796), [true, true, true], "under")
		// Above its top, the page is the page's (its press takes no focus from the box: its `mousedown` is refused, so
		// the keyboard stays; its click is the page's).
		assert.deepEqual(fingerDown(conversation, 200, 470), [false, true, false], "above")
		// The sidebar over the keyboard: its settings' button takes the tap wherever it lies, on the band or the keys
		// (its press takes no focus from the box: the browser's `mousedown` is refused, its click is not).
		fakeDocument.elementFromPoint = () => settings
		for (const [x, y] of [[40, 760], [4, 600], [200, 796], [200, 500]]) {
			assert.deepEqual(fingerDown(settings, x, y), [false, true, false], `the settings at ${x},${y}`)
			fakeDocument.dispatch("pointerdown", {target: settings, clientX: x, clientY: y})
			fakeDocument.dispatch("pointerup", {target: settings, clientX: x, clientY: y})
		}
		assert.equal(blurred.length, 0, "a button tapped is the button's: the keyboard is not put away for it")
		// Nor is it for a tap on what is no control (a message's text): only its bar puts it away.
		fakeDocument.elementFromPoint = () => conversation
		fakeDocument.dispatch("pointerdown", {target: conversation, clientX: 200, clientY: 300})
		fakeDocument.dispatch("pointerup", {target: conversation, clientX: 200, clientY: 300})
		assert.equal(blurred.length, 0, "a tap on a message's text leaves the keyboard up")
		// A dialog or a menu over the keyboard: the same.
		const dialog = new FakeElement("div")
		fakeDocument.body.append(dialog)
		fakeDocument.elementFromPoint = () => dialog
		assert.deepEqual(fingerDown(dialog, 200, 700), [false, true, false], "a dialog")
		// Another message box (the thread's, beside the conversation's) keeps its press: it takes the keyboard over.
		const otherBox = new FakeElement("div")
		otherBox.className = "pbx-editor"
		otherBox.setAttribute?.("contenteditable", "true")
		fakeDocument.body.append(otherBox)
		fakeDocument.elementFromPoint = () => otherBox
		assert.deepEqual(fingerDown(otherBox, 200, 300), [false, false, false], "another message box")
		// While the keyboard is dragged down, or slides away, the same holds; and once it is gone, nothing is refused.
		fakeDocument.elementFromPoint = () => settings
		const bar = panel.childNodes.find((node) => node.className === "pkb-grip")
		panel.dispatch("pointerdown", {target: bar, pointerId: 90, clientX: 100, clientY: 500})
		panel.dispatch("pointermove", {target: panel, pointerId: 90, clientX: 100, clientY: 540})
		assert.deepEqual(fingerDown(settings, 40, 760), [false, true, false], "while dragged")
		panel.dispatch("pointerup", {target: panel, pointerId: 90, clientX: 100, clientY: 540})
		flush()
	} finally {
		fakeDocument.elementFromPoint = () => null
		hooks.blur = () => {}
	}
})

// A field of text of the page (an input, as the sign-up page's), with its caret.
function field({type = "text", capitals = "off"} = {}) {
	const input = new FakeElement("input")
	input.type = type
	input.setAttribute("type", type)
	input.value = ""
	input.selectionStart = 0
	input.selectionEnd = 0
	input.readOnly = false
	input.disabled = false
	input.setAttribute("autocapitalize", capitals)
	const heard = []
	input.dispatchEvent = (event) => {
		heard.push(event.type)
		return true
	}
	input.setRangeText = (text, start, end) => {
		input.value = input.value.slice(0, start) + text + input.value.slice(end)
		input.selectionStart = input.selectionEnd = start + text.length
	}
	input.setSelectionRange = (start, end) => {
		input.selectionStart = start
		input.selectionEnd = end
	}
	const sent = []
	input.form = {requestSubmit: () => sent.push(true)}
	input.blur = () => {
		if (fakeDocument.activeElement === input) fakeDocument.activeElement = null
		fakeDocument.dispatch("focusout", {target: input})
	}
	input.focus = () => {
		fakeDocument.activeElement = input
		fakeDocument.dispatch("focusin", {target: input})
	}
	return {input, heard, sent}
}

test("a page's field of text types with it: no capital by itself where it starts none, new line sends its form", () => {
	const {input, heard, sent} = field()
	fakeDocument.activeElement = input
	fakeDocument.dispatch("focusout", {target: editor})
	fakeDocument.dispatch("focusin", {target: input})
	flush()
	assert.equal(input.getAttribute("inputmode"), "none", "the system's keyboard asked for none")
	assert.equal(panel.hidden, false, "the keyboard is up")
	assert.equal(keys.dataset.layer, "letters")
	assert.equal(keys.querySelector('.pkb-key[data-kind="shift"]').dataset.state, "off", "a username starts with no capital")
	for (const letter of "ada") tap(letter)
	tap("Space")
	tap("Space")
	assert.equal(input.value, "ada  ", "no sentence's end from two spaces")
	tap("Delete")
	tap("Delete")
	assert.equal(input.value, "ada")
	assert.equal(heard.filter((type) => type === "input").length, 7, "the page told of each change")
	tap("New line")
	assert.ok(heard.includes("keydown"), "Enter pressed, for the page to take")
	assert.equal(sent.length, 1, "its form sent")
	// A name's field starts with a capital.
	const name = field({capitals: "words"})
	name.input.focus()
	flush()
	assert.equal(keys.querySelector('.pkb-key[data-kind="shift"]').dataset.state, "once")
	tap("B")
	tap("o")
	assert.equal(name.input.value, "Bo")
	// The box again: it types there.
	fakeDocument.activeElement = editor
	fakeDocument.dispatch("focusout", {target: name.input})
	keyboard.show(hooks)
	flush()
	const before = state.text
	tap(keyOf("x") ? "x" : "X")
	assert.equal(state.text.toLowerCase(), `${before}x`.toLowerCase())
	assert.equal(name.input.value, "Bo")
	tap("Delete")
})

test("a terminal's field types with Polybius's keyboard, sending what each key sends; a dialog's field raises the keyboard over the dialogs", () => {
	const terminal = new FakeElement("div")
	terminal.className = "xterm"
	const {input: helper} = field()
	terminal.append(helper)
	const sent = []
	helper.polybiusType = (data) => sent.push(data)
	helper.focus()
	flush()
	assert.equal(helper.getAttribute("inputmode"), "none", "never the system's keyboard")
	assert.ok(!panel.hasAttribute("data-raised"))
	tap("l")
	tap("Delete")
	assert.deepEqual(sent, ["l", "\x7f"], "the terminal gets the keys, the shell keeps the text")
	assert.equal(helper.value, "")
	fakeDocument.dispatch("focusout", {target: helper})
	const frame = new FakeElement("div")
	frame.className = "dialog-frame"
	const {input} = field()
	frame.append(input)
	input.focus()
	flush()
	assert.equal(input.getAttribute("inputmode"), "none")
	assert.ok(panel.hasAttribute("data-raised"), "over the dialogs")
	tap("o")
	assert.equal(input.value, "o")
	// The box again: under them.
	fakeDocument.activeElement = editor
	fakeDocument.dispatch("focusout", {target: input})
	keyboard.show(hooks)
	flush()
	assert.ok(!panel.hasAttribute("data-raised"))
})

test("a field's delete takes a whole emoji, and a field with no caret of its own is written whole", () => {
	const {input} = field()
	input.focus()
	flush()
	input.value = "hi 👍🏽"
	input.selectionStart = input.selectionEnd = input.value.length
	tap("Delete")
	assert.equal(input.value, "hi ")
	// An address field keeps no caret (the browser refuses it): what is typed goes at its end.
	const address = field({type: "email"})
	address.input.setRangeText = () => {
		throw new Error("InvalidStateError")
	}
	address.input.selectionStart = address.input.selectionEnd = null
	address.input.focus()
	flush()
	tap("a")
	tap("b")
	assert.equal(address.input.value, "ab")
	fakeDocument.activeElement = editor
	fakeDocument.dispatch("focusout", {target: address.input})
	keyboard.show(hooks)
	flush()
})

test("a keyboard plugged in types as on a computer, until the system's keyboard comes up again", () => {
	const html = fakeDocument.documentElement
	assert.equal(keyboard.wanted(), true)
	// A word being composed, or a key the page cannot name, tells nothing; nor does a key the system's keyboard sends.
	fakeDocument.dispatch("keydown", {isTrusted: true, key: "Process", keyCode: 229})
	fakeDocument.dispatch("keydown", {isTrusted: true, key: "a", isComposing: true})
	html.classList.add("system-keyboard")
	fakeDocument.dispatch("keydown", {isTrusted: true, key: "a"})
	html.classList.remove("system-keyboard")
	assert.equal(html.classList.contains("hard-keys"), false)
	// A key with no keyboard on screen (this one sends none): one is plugged in, and this keyboard goes.
	fakeDocument.dispatch("keydown", {isTrusted: true, key: "a"})
	flush()
	for (const timer of timers.splice(0)) timer()
	assert.equal(html.classList.contains("hard-keys"), true)
	assert.equal(keyboard.wanted(), false)
	assert.equal(panel.hidden, true)
	// Unplugged, a tap brings the system's keyboard up: this one is wanted again, and shows at the box's focus.
	html.classList.add("system-keyboard")
	observed()
	assert.equal(html.classList.contains("hard-keys"), false)
	assert.equal(keyboard.wanted(), true)
	html.classList.remove("system-keyboard")
	keyboard.show(hooks)
	flush()
	assert.equal(panel.hidden, false)
})

test("two-thumb rollover, early lostpointercapture, and touchend never drop letters", () => {
	state.text = ""
	state.caret = 0
	const charKey = (c) => keyOf(c) || keyOf(c.toUpperCase())
	// Standard two-thumb rollover (second finger non-primary) commits the first before lifting it.
	clock.at(300_000)
	panel.dispatch("pointerdown", {target: charKey("t"), pointerId: 1100, isPrimary: true, pointerType: "touch", clientX: 0, clientY: 0})
	clock.at(300_035)
	panel.dispatch("pointerdown", {target: charKey("h"), pointerId: 1101, isPrimary: false, pointerType: "touch", clientX: 0, clientY: 0})
	assert.equal(state.text, "T", "first thumb committed on rollover")
	panel.dispatch("pointerup", {target: panel, pointerId: 1100, clientX: 0, clientY: 0})
	panel.dispatch("pointerup", {target: panel, pointerId: 1101, clientX: 0, clientY: 0})
	assert.equal(state.text, "Th", "both thumbs typed once")
	// WebKit early-primary rollover: second finger arrives with isPrimary=true before first finger's pointerup.
	clock.at(300_100)
	panel.dispatch("pointerdown", {target: charKey("e"), pointerId: 1102, isPrimary: true, pointerType: "touch", clientX: 0, clientY: 0})
	clock.at(300_140)
	panel.dispatch("pointerdown", {target: keyOf("Space"), pointerId: 1103, isPrimary: true, pointerType: "touch", clientX: 0, clientY: 0})
	assert.equal(state.text, "The", "isPrimary rollover still commits the first thumb")
	panel.dispatch("pointerup", {target: panel, pointerId: 1102, clientX: 0, clientY: 0})
	panel.dispatch("pointerup", {target: panel, pointerId: 1103, clientX: 0, clientY: 0})
	assert.equal(state.text, "The ", "no double-type from late first lift, space typed cleanly")
	// Early lostpointercapture (iOS Safari quirk) before pointerup never cancels a key press.
	clock.at(300_200)
	panel.dispatch("pointerdown", {target: charKey("o"), pointerId: 1104, isPrimary: true, pointerType: "touch", clientX: 0, clientY: 0})
	panel.dispatch("lostpointercapture", {target: panel, pointerId: 1104})
	panel.dispatch("pointerup", {target: panel, pointerId: 1104, clientX: 0, clientY: 0})
	assert.equal(state.text, "The o", "lostpointercapture never dropped the key")
	// Lost pointerup recovered on touchend, while touchcancel drops without typing.
	clock.at(300_260)
	panel.dispatch("pointerdown", {target: charKey("k"), pointerId: 1105, isPrimary: true, pointerType: "touch", clientX: 0, clientY: 0})
	fakeDocument.dispatch("touchend", {target: new FakeElement("div"), touches: [], changedTouches: [{clientX: 0, clientY: 0}]})
	assert.equal(state.text, "The ok", "touchend committed press whose pointerup was lost")
	clock.at(300_320)
	panel.dispatch("pointerdown", {target: charKey("x"), pointerId: 1106, isPrimary: true, pointerType: "touch", clientX: 0, clientY: 0})
	fakeDocument.dispatch("touchcancel", {target: new FakeElement("div"), touches: [], changedTouches: [{clientX: 0, clientY: 0}]})
	assert.equal(state.text, "The ok", "touchcancel never typed")
	clock.at(null)
	state.text = ""
	state.caret = 0
	flush()
})

test("laid-out touch accuracy: edge forwarding, thumb parallax, hysteresis, dynamic hitboxes (letters + symbols), and Space/letter priority", () => {
	// Give every row of the keyboard real phone geometry (370x230 inside panel at left=10, top=560, right=380, bottom=790).
	const left0 = 10
	const top0 = 560
	const unit = 37
	const rowH = 46
	const layoutCurrentKeys = () => {
		panel.getBoundingClientRect = () => ({left: left0, top: top0, right: left0 + 10 * unit, bottom: top0 + 5 * rowH, width: 10 * unit, height: 5 * rowH})
		let y = top0
		for (const row of keys.childNodes) {
			const rowY = y
			if (row.className === "pkb-strip") {
				const room = row.childNodes[0]
				room.getBoundingClientRect = () => ({left: left0, top: rowY, right: left0 + 10 * unit, bottom: rowY + 2 * rowH, width: 10 * unit, height: 2 * rowH})
				y += 2 * rowH
				continue
			}
			let x = left0
			for (const child of row.childNodes) {
				const colX = x
				if (child.className === "pkb-cat-strip") {
					const room = child.childNodes[0]
					room.getBoundingClientRect = () => ({left: colX, top: rowY, right: colX + 7 * unit, bottom: rowY + rowH, width: 7 * unit, height: rowH})
					x += 7 * unit
					continue
				}
				const w = (child.key?.w || 1) * unit
				const rect = {left: colX, top: rowY, right: colX + w, bottom: rowY + rowH, width: w, height: rowH}
				child.getBoundingClientRect = () => rect
				if (child.firstChild) child.firstChild.getBoundingClientRect = () => rect
				x += w
			}
			y += rowH
		}
		page.dispatchEvent({type: "resize"})
	}
	const touchAt = (x, y, {target = panel, holdMs = 40, move = []} = {}) => {
		const id = pointer++
		let t = (slidAt += 10_000)
		clock.at(t)
		const ev = {target, pointerId: id, isPrimary: true, pointerType: "touch", cancelable: true, clientX: x, clientY: y}
		if (panel.contains(target)) panel.dispatch("pointerdown", ev)
		else fakeDocument.dispatch("pointerdown", ev)
		for (const step of move) {
			t += step.dt ?? 20
			clock.at(t)
			panel.dispatch("pointermove", {target: panel, pointerId: id, pointerType: "touch", clientX: step.x, clientY: step.y})
		}
		clock.at(t + holdMs)
		const end = move.at(-1) ?? {x, y}
		if (panel.contains(target)) panel.dispatch("pointerup", {target: panel, pointerId: id, pointerType: "touch", clientX: end.x, clientY: end.y})
		else fakeDocument.dispatch("pointerup", {target, pointerId: id, pointerType: "touch", clientX: end.x, clientY: end.y})
		clock.at(null)
		flush()
	}

	const savedRect = panel.getBoundingClientRect
	const savedElemAt = fakeDocument.elementFromPoint
	const outside = new FakeElement("div")
	fakeDocument.body.append(outside)
	try {
		state.text = ""
		state.caret = 0
		layoutCurrentKeys()
		fakeDocument.elementFromPoint = () => keyOf("q") || keyOf("Q")

		// 1. Outer 10 px screen-edge tap beside 'q' (left margin x=4) and under Space (y=796) forward to outer keys.
		touchAt(4, top0 + rowH + 23, {target: outside})
		assert.equal(state.text, "Q", "left screen-edge tap forwarded to q")
		touchAt(left0 + 5 * unit, top0 + 5 * rowH + 8, {target: outside})
		assert.equal(state.text, "Q ", "bottom screen-edge tap forwarded to Space")
		// Far away on a tablet (100 px left of panel): does NOT type.
		touchAt(left0 - 100, top0 + rowH + 23, {target: outside})
		assert.equal(state.text, "Q ", "far outside tap ignored")

		// 2. Dynamic bigram hitbox: after "q", a tap 3 px into 'y' on the y/u seam resolves to 'u'!
		state.text = "q"
		state.caret = 1
		// Row 1 (qwertyuiop): y is col 5 [left0 + 5*37 .. 6*37], u is col 6 [left0 + 6*37 .. 7*37].
		const yuSeam = left0 + 6 * unit
		touchAt(yuSeam - 3, top0 + rowH + 23)
		assert.equal(state.text, "qu", "q -> u dynamic hitbox saved seam tap")
		// Direct center tap on 'y' still types 'y'.
		state.text = "q"
		state.caret = 1
		touchAt(left0 + 5.5 * unit, top0 + rowH + 23)
		assert.equal(state.text, "qy", "center tap on y always hits y")

		// 3. Space vs Return seam priority: grazing 4 px into Return's left edge after a word types Space,
		// while tapping Return's center still inserts a newline.
		state.text = "hello"
		state.caret = 5
		const enteredBefore = state.entered
		// Bottom row: symbols(1.5) tab(1) space(5) return(1) emoji(1.5) -> Space/Return seam at 7.5 * unit.
		const spaceReturnSeam = left0 + 7.5 * unit
		touchAt(spaceReturnSeam + 4, top0 + 4 * rowH + 23)
		assert.equal(state.text, "hello ", "Space seam priority prevented accidental Return")
		assert.equal(state.entered, enteredBefore)
		// Tapping Return's center (col 8.0 * unit) hits Return cleanly.
		touchAt(left0 + 8.0 * unit, top0 + 4 * rowH + 23)
		assert.equal(state.entered, enteredBefore + 1, "center tap on Return always hits Return")

		// 4. Upward thumb-parallax offset: with neutral context (after 'q', none of w/a/s is boosted), touching 2 px
		// below top of row 2 ('a'/'s' seam) hits row 1 ('w') thanks to upward thumb bias.
		state.text = "q"
		state.caret = 1
		// 'w' is col 1 [left0 + 1*37 .. 2*37], row 1 bottom = top0 + 2*rowH. Touch 2 px into row 2:
		touchAt(left0 + 1.5 * unit, top0 + 2 * rowH + 2)
		assert.equal(state.text, "qw", "upward thumb parallax shifted 2 px low touch back to w")

		// 4b. Letter priority over Delete: grazing 2 px into Delete's left edge next to 'm' types 'm', while tapping
		// Delete's center deletes 'm'.
		state.text = "co"
		state.caret = 2
		// Row 3: shift(1.5) z x c v b n m (7) backspace(1.5) -> m/backspace seam at 8.5 * unit.
		touchAt(left0 + 8.5 * unit + 2, top0 + 3 * rowH + 23)
		assert.equal(state.text, "com", "m seam priority over Delete saved grazing tap")
		touchAt(left0 + 9.25 * unit, top0 + 3 * rowH + 23)
		assert.equal(state.text, "co", "center tap on Delete deletes")

		// 5. Quick-tap slide lock vs deliberate slide-to-neighbor:
		// Quick 50 ms tap starting on 'e' (col 2) rolling 8 px across seam into 'r' (col 3) stays 'e'.
		state.text = "a"
		state.caret = 1
		const erSeam = left0 + 3 * unit
		touchAt(erSeam - 4, top0 + rowH + 23, {holdMs: 25, move: [{x: erSeam + 4, y: top0 + rowH + 23, dt: 25}]})
		assert.equal(state.text, "ae", "quick-tap roll never flipped to neighbor r")
		// Deliberate slow slide (>140 ms, >14 px, well inside 'r') switches to 'r'.
		state.text = "a"
		state.caret = 1
		touchAt(left0 + 2.5 * unit, top0 + rowH + 23, {holdMs: 40, move: [{x: left0 + 3.5 * unit, y: top0 + rowH + 23, dt: 180}]})
		assert.equal(state.text, "ar", "deliberate slide switched cleanly to r")

		// 6. Dynamic hitboxes on Symbols layer too: after "(", unclosed "(" boosts ")"; after ":", boosts "/".
		const symBoostsParen = K.expectedBoosts("func(x", "symbols")
		assert.ok((symBoostsParen.chars.get(")") || 0) >= 7, "unclosed ( boosts )")
		const symBoostsColon = K.expectedBoosts("https:", "symbols")
		assert.ok((symBoostsColon.chars.get("/") || 0) >= 8, "after : boosts /")
		const symBoostsDigits = K.expectedBoosts("12", "symbols")
		assert.ok((symBoostsDigits.chars.get(".") || 0) >= 7 && (symBoostsDigits.chars.get("%") || 0) >= 7, "digits boost . and %")
		// Verify on the actual laid-out symbols layer that tapping on the seam next to ')' after "func(" picks ')'.
		touchAt(left0 + 0.75 * unit, top0 + 4 * rowH + 23)
		assert.equal(keys.dataset.layer, "symbols", "switched to symbols via laid-out Symbols key")
		layoutCurrentKeys()
		// Bring the symbols strip back to Punctuation (column 0, where '(' and ')' live on row 1 cols 0-1).
		clock.at((slidAt += 10_000))
		touchAt(left0 + 2 * unit, top0 + 3 * rowH + 23)
		clock.at(slidAt + 2_000)
		flush()
		clock.at(null)
		state.text = "func("
		state.caret = 5
		// First page of symbols: row 0 = ". , ? ! ' \" - / : ;", row 1 = "( ) @ & $ # % * _ `"
		// '(' is col 0 row 1, ')' is col 1 row 1 -> seam at left0 + 1 * unit. Touch 2 px left of seam:
		touchAt(left0 + unit - 2, top0 + 2 * rowH + 23)
		assert.equal(state.text, "func()", "symbols dynamic hitbox favored matching ) across seam")
		touchAt(left0 + 0.75 * unit, top0 + 4 * rowH + 23)
		assert.equal(keys.dataset.layer, "letters")
	} finally {
		panel.getBoundingClientRect = savedRect
		fakeDocument.elementFromPoint = savedElemAt
		for (const row of keys.childNodes) {
			for (const child of row.childNodes || []) {
				delete child.getBoundingClientRect
				if (child.firstChild) delete child.firstChild.getBoundingClientRect
			}
		}
		page.dispatchEvent({type: "resize"})
		state.text = ""
		state.caret = 0
		flush()
	}
})

test("emoji & category accuracy, stale grip/drag recovery, rapid pull cancellation, and smooth drag dismiss", () => {
	// 1. Emoji and category keys participate in invisible seam bias (popular + recent emoji > regular > Delete/Shift).
	const neutral = phoneK.expectedBoosts("", "emoji")
	assert.ok(phoneK.keyBonus({kind: "char", char: "😂"}, true, neutral) > phoneK.keyBonus({kind: "char", char: "🦭"}, true, neutral), "popular emoji outranks rare emoji on exact seam")
	assert.ok(phoneK.keyBonus({kind: "char", char: "🦭"}, true, neutral) > 0, "regular emoji still beats Delete/Shift on seams")
	assert.ok(phoneK.keyBonus({kind: "category", label: "Flags"}, false, neutral) > 0, "category icons get positive seam bias")
	// Tapping an emoji remembers it in recentEmoji so it jumps ahead of non-recent emojis on seams.
	tap("Emoji")
	tap("😀")
	assert.equal(phoneK.keyBonus({kind: "char", char: "😀"}, true, neutral), 4, "recently tapped emoji receives +4 seam boost")
	tap("Emoji")

	// 2. Stale grip/drag recovery: a fresh touchstart or non-primary grip press unsticks stale state instead of freezing.
	const bar = panel.childNodes.find((node) => node.className === "pkb-grip")
	const pull = fakeDocument.body.childNodes.find((node) => node.className === "pkb-pull")
	state.text = "hello"
	state.caret = 5
	panel.dispatch("pointerdown", {target: bar, pointerId: 1200, isPrimary: true, clientX: 100, clientY: 500})
	panel.dispatch("pointermove", {target: panel, pointerId: 1200, clientX: 100, clientY: 460})
	assert.equal(bar.hasAttribute("data-active"), true)
	// Suppose iOS lost pointerup 1200: the next finger (one WebKit may not call primary) comes down, and its touch, the only
	// one on the screen, clears the stale grip at once.
	panel.dispatch("pointerdown", {target: keyOf("q"), pointerId: 1199, isPrimary: false, clientX: 0, clientY: 0})
	panel.dispatch("touchstart", {target: panel, touches: [{clientX: 0, clientY: 0}], cancelable: true})
	assert.equal(bar.hasAttribute("data-active"), false, "fresh touchstart cleared stale grip")
	panel.dispatch("pointerup", {target: panel, pointerId: 1199, clientX: 0, clientY: 0})
	state.text = "hello"
	state.caret = 5
	// Even a non-primary pointerdown on the bar recovers stale state and starts a working pull.
	panel.dispatch("pointerdown", {target: bar, pointerId: 1201, isPrimary: true, clientX: 100, clientY: 500})
	panel.dispatch("pointerdown", {target: bar, pointerId: 1202, isPrimary: false, clientX: 100, clientY: 500})
	panel.dispatch("pointermove", {target: panel, pointerId: 1202, clientX: 100, clientY: 440})
	assert.equal(pull.hidden, false, "non-primary press on bar still drives the send pull cleanly")
	panel.dispatch("pointerup", {target: panel, pointerId: 1202, clientX: 100, clientY: 440})

	// 3. Rapid second pull-up cancels the previous pull's hide timer so the active glow is never hidden mid-drag.
	const pendingAfterFirst = timers.splice(0)
	// Start a second pull BEFORE the previous fade/hide timers run.
	panel.dispatch("pointerdown", {target: bar, pointerId: 1203, isPrimary: true, clientX: 100, clientY: 500})
	panel.dispatch("pointermove", {target: panel, pointerId: 1203, clientX: 100, clientY: 430})
	assert.equal(pull.hidden, false)
	for (const t of pendingAfterFirst) t()
	assert.equal(pull.hidden, false, "old timers never hide a newly started pull")
	panel.dispatch("pointerup", {target: panel, pointerId: 1203, clientX: 100, clientY: 430})
	for (const t of timers.splice(0)) t()
	for (const t of timers.splice(0)) t()
	assert.equal(pull.hidden, true)

	// 4. Smooth half-retraction of keyboard sets proportional --keyboard-drag-ms and settles cleanly both ways.
	const savedBlur = hooks.blur
	try {
		// Partial drag down then release (bounce back up): sets --keyboard-drag-ms and keeps panel visible.
		panel.dispatch("pointerdown", {target: bar, pointerId: 1204, isPrimary: true, clientX: 100, clientY: 500})
		panel.dispatch("pointermove", {target: panel, pointerId: 1204, clientX: 100, clientY: 520})
		panel.dispatch("pointermove", {target: panel, pointerId: 1204, clientX: 100, clientY: 550})
		assert.equal(panel.hasAttribute("data-dragging"), true)
		panel.dispatch("pointerup", {target: panel, pointerId: 1204, clientX: 100, clientY: 550})
		assert.equal(panel.hasAttribute("data-dragging"), false, "data-dragging removed on release")
		assert.ok(/^\d+ms$/.test(panel.style.getPropertyValue("--keyboard-drag-ms")), "bounce-back sets --keyboard-drag-ms")
		assert.equal(panel.hidden, false, "bounce-back keeps keyboard shown")
		for (const t of timers.splice(0)) t()

		// Full drag down past dismiss threshold: calls blur -> hide synchronously with drag duration (no rAF pause).
		hooks.blur = () => {
			fakeDocument.activeElement = null
			keyboard.hide(hooks)
		}
		panel.dispatch("pointerdown", {target: bar, pointerId: 1205, isPrimary: true, clientX: 100, clientY: 500})
		panel.dispatch("pointermove", {target: panel, pointerId: 1205, clientX: 100, clientY: 520})
		panel.dispatch("pointermove", {target: panel, pointerId: 1205, clientX: 100, clientY: 640})
		panel.dispatch("pointerup", {target: panel, pointerId: 1205, clientX: 100, clientY: 640})
		assert.equal(panel.hasAttribute("data-shown"), false, "dismiss started synchronously without waiting for rAF")
		assert.equal(panel.hidden, false, "panel stays visible until slide-out finishes")
		assert.ok(/^\d+ms$/.test(panel.style.getPropertyValue("--keyboard-drag-ms")), "dismiss uses drag settle duration")
		for (const t of timers.splice(0)) t()
		assert.equal(panel.hidden, true, "panel hidden once slide-out timer ends")
		// Show again for the final test.
		fakeDocument.activeElement = editor
		keyboard.show(hooks)
		flush()
	} finally {
		hooks.blur = savedBlur
		state.text = ""
		state.caret = 0
		flush()
	}
})

test("it goes when the box loses the focus, and gives the app its room back", () => {
	fakeDocument.activeElement = null
	keyboard.hide(hooks)
	flush()
	for (const timer of timers.splice(0)) timer()
	assert.equal(page.polybiusOwnKeyboard, 0)
	assert.equal(panel.hidden, true)
	// Gone, it refuses nothing, wherever the finger comes down.
	assert.deepEqual(fingerDown(new FakeElement("button"), 40, 760), [false, false, false])
	// (Turned off, it is not wanted any more.)
})

await run()
console.log(`${checks} passed, ${failures} failed`)
process.exit(failures ? 1 : 0)
