// Headless checks of Polybius's own keyboard's pure parts (public/prompt/keyboard.js): its layouts, what a key held
// offers, what a sentence starts with, and its suggestions. node crates/web/tests/prompt/keyboard.test.mjs [path]
import assert from "node:assert/strict"
import fs from "node:fs"
import vm from "node:vm"
import {fileURLToPath} from "node:url"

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

function test(name, body) {
	try {
		body()
		checks++
	} catch (error) {
		failures++
		console.error(`FAIL ${name}\n  ${error.message.split("\n").join("\n  ")}`)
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
			K.rowsOf(layout, layer).forEach((row, index) => {
				assert.ok(Math.abs(width(row) - 10) < 1e-9, `${layout} ${layer} row ${index}: ${width(row)}`)
			})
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

console.log(`${checks} passed, ${failures} failed`)
process.exit(failures ? 1 : 0)
