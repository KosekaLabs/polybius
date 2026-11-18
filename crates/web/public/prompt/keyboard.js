// Polybius's own keyboard, for the message box (prompt.js) on a phone, when its person turned it on (Settings,
// Keyboard; kept on this device as `polybius-keyboard`, keyboard.rs). The box then asks the browser for no keyboard of
// its own (`inputmode="none"`), and this one shows instead while the box has the focus: a pane of glass at the
// screen's bottom, in the theme, the same on every phone, with no bar of the system's above it. The app stands above
// it as it does above the system's keyboard (index.html leaves it the room: `polybiusOwnKeyboard`), so the message box
// sits right on it.
//
// One layout per language (QWERTY for English, AZERTY for French: the interface's language, unless the settings choose
// one), a layer of digits and punctuation and one of symbols, and a few common emoji. A key shows what it types above
// the finger; held, a letter offers its accents. Shift, twice quickly for capitals; the delete key repeats while held,
// then by words; two spaces end a sentence; held and slid, the space bar moves the caret. A sentence starts with a
// capital. The return key breaks the line (or chooses in the list of parties an @ opened), as Enter does on a touch
// screen; the send key beside it sends.
//
// Above the keys, three suggestions: words of this conversation and of its person's own messages that start with what
// is being typed, or that tend to follow the word before (worked out here, from what the box's host gives:
// `corpus`), and, with the "smart" suggestions, the server's too (`suggest`), asked for once typing pauses, and kept.
//
// The box hands it what it needs while it has the focus (`show(hooks)`, `hide(hooks)`):
//
//   {root, editor, text() → {before, after, code}, insert(text), backspace(byWord), enter(),
//    replace(before, after, text), move(steps) → moved, corpus(known) → null | {version, items: [{text, mine}]},
//    suggest(before) → Promise<string[]> | null, blur(), send(), sendLabel, sendIcon, ready() → something to send}
//
// With `send`, the bottom row has a send key, which sends what the box holds (or saves a message edited): the box shows
// no send button of its own then; the return key still breaks the line. The box says when it may send (`changed`).
//
// Login and password fields never see it: only the message box asks for it. Its stylesheet (keyboard.css) sits beside
// it and loads the first time it shows.

const STYLESHEET = new URL("keyboard.css", import.meta.url).href
const ICONS = new URL("../icons/solar/linear/", import.meta.url).href

// Where this device keeps its choices (keyboard.rs writes them), and the event that says they changed.
const KEY = "polybius-keyboard"
const CHANGED = "polybius-keyboard"

const tr = (words) => window.polybiusStrings?.[words] ?? words

// ====================================================================================================================
// The choices, as this device keeps them.
// ====================================================================================================================

const DEFAULTS = {on: false, layout: "auto", suggestions: "local", haptics: true}
const LAYOUT_CHOICES = ["auto", "qwerty", "azerty"]
const SUGGESTION_CHOICES = ["off", "local", "smart"]

// The choices kept as `text` (JSON), each one that is missing or unknown at its default.
function readPrefs(text) {
	let given = null
	try {
		given = JSON.parse(text)
	} catch {}
	const prefs = {...DEFAULTS}
	if (!given || typeof given !== "object") return prefs
	if (typeof given.on === "boolean") prefs.on = given.on
	if (LAYOUT_CHOICES.includes(given.layout)) prefs.layout = given.layout
	if (SUGGESTION_CHOICES.includes(given.suggestions)) prefs.suggestions = given.suggestions
	if (typeof given.haptics === "boolean") prefs.haptics = given.haptics
	return prefs
}

function prefs() {
	let text = null
	try {
		text = localStorage.getItem(KEY)
	} catch {}
	return readPrefs(text)
}

// A phone: a finger for a pointer, that cannot hover, on a screen whose shorter side is a phone's (a tablet keeps the
// system's keyboard).
const fingers = matchMedia("(pointer: coarse) and (hover: none)")
const onPhone = () => fingers.matches && Math.min(screen.width || 0, screen.height || 0) < 600

// Whether the message box should ask for this keyboard rather than the system's.
const wanted = () => onPhone() && prefs().on

// ====================================================================================================================
// The layouts. Each row is ten units wide; a key is a unit unless it says otherwise (`w`), and may leave part of its
// width empty before its face (`lead`) or after it (`trail`), still its own to a finger.
// ====================================================================================================================

const LETTERS = {
	qwerty: ["qwertyuiop", "asdfghjkl", "zxcvbnm"],
	azerty: ["azertyuiop", "qsdfghjklm", "wxcvbn’"],
}

const DIGITS = {
	qwerty: [[..."1234567890"], ["-", "/", ":", ";", "(", ")", "$", "&", "@", '"'], [".", ",", "?", "!", "'"]],
	azerty: [[..."1234567890"], ["-", "/", ":", ";", "(", ")", "€", "&", "@", '"'], [".", ",", "?", "!", "’"]],
}

// (The backtick shows, for code: it is under no key of a phone's keyboard.)
const SYMBOLS = {
	qwerty: [
		["[", "]", "{", "}", "#", "%", "^", "*", "+", "="],
		["_", "\\", "|", "~", "<", ">", "€", "£", "¥", "`"],
		[".", ",", "?", "!", "'"],
	],
	azerty: [
		["[", "]", "{", "}", "#", "%", "^", "*", "+", "="],
		["_", "\\", "|", "~", "<", ">", "$", "£", "¥", "`"],
		[".", ",", "?", "!", "’"],
	],
}

// A few common emoji, three rows of eight.
const EMOJI = [
	["😀", "😂", "🙂", "😉", "😍", "😘", "😎", "🤔"],
	["😅", "😭", "😢", "😡", "👍", "👎", "👏", "🙏"],
	["💪", "👀", "🎉", "🔥", "❤️", "✅", "💡", "🚀"],
]

// What a key held offers, by layout: a letter's accents (in capitals while Shift is on), then punctuation's kin.
const ACCENTS = {
	azerty: {e: "éèêë", a: "àâæ", c: "ç", u: "ùûü", o: "ôœö", i: "îï", y: "ÿ"},
	qwerty: {e: "éèêë", a: "áàâäãå", c: "ç", u: "úùûü", o: "óòôöõ", i: "íìîï", n: "ñ", s: "ß", y: "ý"},
}
const KIN = {
	".": "…",
	"-": "–—",
	"'": "’‘",
	"’": "'‘",
	'"': "«»“”",
	"?": "¿",
	"!": "¡",
	$: "€£¥",
	"€": "$£¥",
	"0": "°",
	"/": "\\",
}

// The layout to show: the one chosen, else the interface's language's (AZERTY in French).
function layoutFor(choice, language) {
	if (choice === "qwerty" || choice === "azerty") return choice
	return String(language || "").toLowerCase().startsWith("fr") ? "azerty" : "qwerty"
}

const char = (value, extra) => ({kind: "char", char: value, w: 1, ...extra})

// The rows of a layer ("letters", "digits", "symbols" or "emoji") of a layout, as keys: {kind, w, lead, trail} and,
// for a character, `char`; for a layer's key, `to` and `label`.
// With `send`, the bottom row ends with a send key (the box's send: it has no button of its own then), beside a narrower
// return key, which still breaks the line.
function rowsOf(layout, layer, send = false) {
	const qwerty = layout !== "azerty"
	const bottom = (back) => [
		{kind: "layer", to: back ? "letters" : "digits", label: back ? "ABC" : "123", w: 1.25},
		layer === "emoji" ? {kind: "backspace", w: 1.25} : {kind: "layer", to: "emoji", w: 1.25},
		...(send ? [{kind: "space", w: 4}, {kind: "return", w: 1.75}, {kind: "send", w: 1.75}] : [{kind: "space", w: 5}, {kind: "return", w: 2.5}]),
	]
	if (layer === "emoji") {
		const rows = EMOJI.map((row) => row.map((value) => char(value, {w: 10 / row.length})))
		return [...rows, bottom(true)]
	}
	if (layer === "digits" || layer === "symbols") {
		const [first, second, third] = (layer === "digits" ? DIGITS : SYMBOLS)[qwerty ? "qwerty" : "azerty"]
		const other = layer === "digits" ? {to: "symbols", label: "#+="} : {to: "digits", label: "123"}
		return [
			first.map((value) => char(value)),
			second.map((value) => char(value)),
			[{kind: "layer", ...other, w: 1.5}, ...third.map((value) => char(value, {w: 7 / third.length})), {kind: "backspace", w: 1.5}],
			bottom(true),
		]
	}
	const [first, second, third] = LETTERS[qwerty ? "qwerty" : "azerty"].map((row) => [...row])
	const middle = second.map((value) => char(value))
	// (Nine keys in the middle row: half a key's room at each end, still the end keys' own.)
	if (middle.length === 9) {
		middle[0] = char(second[0], {w: 1.5, lead: 0.5})
		middle[8] = char(second[8], {w: 1.5, trail: 0.5})
	}
	return [
		first.map((value) => char(value)),
		middle,
		[{kind: "shift", w: 1.5}, ...third.map((value) => char(value)), {kind: "backspace", w: 1.5}],
		bottom(false),
	]
}

// What holding the key `value` offers in a layout, in capitals while Shift is on (only what stays one character).
function alternativesFor(layout, value, shifted) {
	const lower = value.toLowerCase()
	const accents = ACCENTS[layout === "azerty" ? "azerty" : "qwerty"][lower]
	const found = accents ?? KIN[value] ?? ""
	const shown = [...found].map((c) => (shifted && accents ? c.toUpperCase() : c))
	return shown.filter((c) => [...c].length === 1)
}

// ====================================================================================================================
// Writing: what a sentence starts with, two spaces, the word being typed.
// ====================================================================================================================

// Whether what comes next starts a sentence (the text's start, a new line, or after its end and a space): Shift is on
// by itself then.
function startsSentence(before) {
	if (!before.trim()) return true
	return /\n[ \t]*$/.test(before) || /[.!?…]["»”)]*[ \t]+$/.test(before)
}

// Whether a second space right after a word ends its sentence (". "): a letter, a digit or a closing mark, then the
// first space.
function endsSentence(before) {
	return /[\p{L}\p{N})"”»'’] $/u.test(before) && !/[.!?…,;:] $/.test(before)
}

// Whether the caret is in code written inline (an odd number of backticks before it on its line).
function inInlineCode(before) {
	const line = before.slice(before.lastIndexOf("\n") + 1)
	return (line.match(/`/g) || []).length % 2 === 1
}

// The characters of a word: letters (with their accents), digits, and the apostrophes and hyphens inside one.
const WORD_CHAR = /[\p{L}\p{N}\p{M}'’-]/u
const WORD_START = /[\p{L}\p{N}]/u
const WORDS = /[\p{L}\p{N}][\p{L}\p{N}\p{M}'’-]*/gu

// A word as it is compared: in lower case, without its accents, one apostrophe.
const fold = (word) =>
	word
		.normalize("NFD")
		.replace(/\p{M}/gu, "")
		.toLowerCase()
		.replace(/’/g, "'")

// What is typed before the caret: the word under way (`partial`, "" after a space), its start, and the words before
// it in the sentence, in lower case (at most two, the nearest last).
function contextOf(before) {
	let start = before.length
	while (start > 0 && WORD_CHAR.test(before[start - 1])) start--
	// (A word starts with a letter or a digit, not an apostrophe or a hyphen.)
	while (start < before.length && !WORD_START.test(before[start])) start++
	const partial = before.slice(start)
	const prior = before.slice(0, start)
	const sentence = prior.slice(Math.max(prior.lastIndexOf("\n"), ...[".", "!", "?", "…"].map((mark) => prior.lastIndexOf(mark))) + 1)
	const words = (sentence.match(WORDS) || []).slice(-2).map((word) => word.toLowerCase().replace(/’/g, "'"))
	return {partial, start, words}
}

// How a suggestion is written in: the word under way taken out (and the rest of it after the caret), the suggestion
// put in its place with a space after it, unless one follows already. {before, after, text}: characters to take out
// on each side of the caret, and what to write.
function completion(before, after, suggestion) {
	const {partial} = contextOf(before)
	let tail = 0
	while (tail < after.length && WORD_CHAR.test(after[tail])) tail++
	const rest = after.slice(tail)
	const spaced = /^[\s.,;:!?…)\]}»”]/.test(rest)
	const lead = !partial && before && !/[\s(\["«“'’/-]$/.test(before) ? " " : ""
	return {before: partial.length, after: tail, text: `${lead}${suggestion}${spaced ? "" : " "}`}
}

// A suggestion in the case of what is typed: in capitals after two typed capitals, starting with one after a typed
// capital (or at a sentence's start), else as it is usually written.
function matchCase(suggestion, partial, sentenceStart) {
	const letters = partial.replace(/[^\p{L}]/gu, "")
	if (letters.length >= 2 && letters === letters.toUpperCase() && letters !== letters.toLowerCase()) return suggestion.toUpperCase()
	const first = partial ? partial[0] : ""
	const capital = first ? first !== first.toLowerCase() : sentenceStart
	if (!capital) return suggestion
	return suggestion.charAt(0).toUpperCase() + suggestion.slice(1)
}

// ====================================================================================================================
// Suggestions: the words a conversation uses, how often, and which follow which.
// ====================================================================================================================

// The words of a text, sentence by sentence, without its code, its addresses and its mentions.
function sentencesOf(text) {
	const plain = String(text || "")
		.replace(/```[\s\S]*?(```|$)/g, "\n")
		.replace(/`[^`\n]*`/g, " ")
		.replace(/\b(?:https?:\/\/|www\.)\S+/gi, " ")
		.replace(/@[\p{L}\p{N}_.-]+/gu, " ")
		.replace(/￼/g, " ")
	return plain
		.split(/[.!?…\n]+/)
		.map((sentence) => sentence.match(WORDS) || [])
		.filter((words) => words.length)
}

// A vocabulary: every word (by its lower case) with how often it is used and how it is usually written, and how often
// each follows another. `items` are [{text, mine}]: one's own words count twice.
function buildVocabulary(items) {
	const words = new Map()
	const pairs = new Map()
	for (const item of Array.isArray(items) ? items : []) {
		const weight = item && item.mine ? 2 : 1
		for (const sentence of sentencesOf(item && item.text)) {
			let previous = null
			sentence.forEach((surface, index) => {
				if (surface.length > 40) {
					previous = null
					return
				}
				const key = surface.toLowerCase().replace(/’/g, "'")
				let entry = words.get(key)
				if (!entry) {
					entry = {count: 0, folded: fold(key), forms: new Map()}
					words.set(key, entry)
				}
				entry.count += weight
				// (How a word is written at a sentence's start says little: a capital is due there.)
				if (index > 0) entry.forms.set(surface, (entry.forms.get(surface) || 0) + weight)
				if (previous) {
					let next = pairs.get(previous)
					if (!next) pairs.set(previous, (next = new Map()))
					next.set(key, (next.get(key) || 0) + weight)
				}
				previous = key
			})
		}
	}
	return {words, pairs}
}

// How a word of the vocabulary is usually written.
function formOf(vocabulary, key) {
	const entry = vocabulary.words.get(key)
	let best = null
	let most = 0
	for (const [form, count] of entry?.forms ?? []) {
		if (count > most || (count === most && form < best)) {
			best = form
			most = count
		}
	}
	return best ?? key
}

// The best suggestions from a vocabulary for what is typed (`contextOf`): words starting with the word under way,
// accents and case aside, the ones that follow the word before first, then the most used; with no word under way,
// the words that most often follow the one before. `extra` counts words of the message being written. At most
// `limit`, each as it is usually written.
function rankLocal(vocabulary, context, limit = 3, extra = new Map()) {
	const previous = context.words[context.words.length - 1]
	const after = (previous && vocabulary.pairs.get(previous)) || new Map()
	const scored = []
	if (context.partial) {
		const prefix = fold(context.partial)
		const typed = context.partial.toLowerCase().replace(/’/g, "'")
		const seen = new Set()
		const consider = (key, count, folded) => {
			if (seen.has(key) || key.length < 2 || !folded.startsWith(prefix)) return
			seen.add(key)
			const form = vocabulary.words.has(key) ? formOf(vocabulary, key) : key
			// (The word itself as typed is no suggestion; written otherwise, with its accents say, it is.)
			if (key === typed && form.toLowerCase() === context.partial.toLowerCase()) return
			scored.push({key, form, score: 4 * (after.get(key) || 0) + count})
		}
		for (const [key, entry] of vocabulary.words) consider(key, entry.count + (extra.get(key) || 0), entry.folded)
		for (const [key, count] of extra) consider(key, count, fold(key))
	} else if (previous) {
		for (const [key, count] of after) scored.push({key, form: formOf(vocabulary, key), score: count})
	}
	scored.sort((a, b) => b.score - a.score || a.key.length - b.key.length || (a.key < b.key ? -1 : 1))
	return scored.slice(0, limit).map((candidate) => candidate.form)
}

// The words of the message being written, by their lower case, the word under way left out.
function draftWords(before, after, partial) {
	const counts = new Map()
	const text = `${before.slice(0, before.length - partial.length)} ${after}`
	for (const word of text.match(WORDS) || []) {
		const key = word.toLowerCase().replace(/’/g, "'")
		counts.set(key, (counts.get(key) || 0) + 1)
	}
	return counts
}

// This device's suggestions and the server's, by turns, each once (accents and case aside), at most `limit`.
function mergeSuggestions(local, remote, limit = 3) {
	const out = []
	const seen = new Set()
	const longest = Math.max(local.length, remote.length)
	for (let index = 0; index < longest && out.length < limit; index++) {
		for (const list of [local, remote]) {
			const word = list[index]
			if (typeof word !== "string" || !word.trim() || out.length >= limit) continue
			const key = fold(word.trim())
			if (seen.has(key)) continue
			seen.add(key)
			out.push(word.trim())
		}
	}
	return out
}

// ====================================================================================================================
// The keyboard on screen.
// ====================================================================================================================

// How long a key is held before its accents show, and the delete key before it repeats (milliseconds).
const HOLD_MS = 380
const REPEAT_DELAY_MS = 420
const REPEAT_MS = 70
const WORD_REPEAT_MS = 180
// Past this many characters deleted by holding, it deletes words.
const REPEAT_WORDS_AFTER = 14
// Two taps on Shift within this time lock capitals; two on space within it end the sentence.
const DOUBLE_TAP_MS = 320
const DOUBLE_SPACE_MS = 450
// How far a finger slides on the space bar before it moves the caret, and how far for each character (pixels).
const SLIDE_START = 12
const SLIDE_STEP = 9
// How long the keyboard takes to come and go (milliseconds), and the server's suggestions wait for typing to pause.
const SLIDE_MS = 220
const ASK_AFTER_MS = 280
const MAX_ASKED = 120

let sheet = null
let panel = null
let parts = null
let shown = null // the box's hooks, while the keyboard types into it
let state = {layout: "qwerty", layer: "letters", shift: "off", autoShift: false, send: false, sendLabel: "", sendIcon: ""}
let settings = {...DEFAULTS}
let lastShift = 0
let lastSpace = 0
const presses = new Map() // pointer id → {key, button, ...}
let repeatTimer = 0
let slide = {frame: 0, progress: 0, target: 0, inset: 0}
let tap = null // a finger down outside the keyboard and the box: {x, y, time, target}
let vocabulary = {words: new Map(), pairs: new Map()}
let vocabularyVersion = null
let vocabularyChecked = 0
const asked = new Map() // what the server suggested, by what was typed
let askTimer = 0
let askTurn = 0
let refreshFrame = 0

function whenStyled(callback) {
	if (!sheet) {
		sheet = {done: false, waiting: []}
		const link = document.createElement("link")
		link.rel = "stylesheet"
		link.href = STYLESHEET
		const finish = () => {
			if (sheet.done) return
			sheet.done = true
			for (const waiting of sheet.waiting.splice(0)) waiting()
		}
		link.addEventListener("load", finish)
		link.addEventListener("error", finish)
		document.head.append(link)
	}
	if (sheet.done) callback()
	else sheet.waiting.push(callback)
}

function element(tag, cls) {
	const node = document.createElement(tag)
	if (cls) node.className = cls
	return node
}

function icon(name, cls = "") {
	const node = element("span", `pkb-icon ${cls}`.trim())
	node.style.setProperty("--pkb-i", `url("${ICONS}${name}.svg")`)
	node.setAttribute("aria-hidden", "true")
	return node
}

const reducedMotion = matchMedia("(prefers-reduced-motion: reduce)")

function buzz() {
	if (settings.haptics && typeof navigator.vibrate === "function") {
		try {
			navigator.vibrate(6)
		} catch {}
	}
}

// The keyboard's parts, made once: the bar of suggestions, the keys, the preview of a key pressed, and the accents of
// a key held.
function build() {
	panel = element("div", "pkb")
	panel.setAttribute("role", "group")
	panel.hidden = true
	const bar = element("div", "pkb-bar")
	const slots = [0, 1, 2].map((index) => {
		const slot = element("button", "pkb-suggestion")
		slot.type = "button"
		slot.tabIndex = -1
		slot.dataset.slot = String(index)
		slot.disabled = true
		bar.append(slot)
		return slot
	})
	const hide = element("button", "pkb-hide")
	hide.type = "button"
	hide.tabIndex = -1
	hide.append(icon("alt-arrow-down"))
	bar.append(hide)
	const keys = element("div", "pkb-keys")
	const preview = element("div", "pkb-preview")
	preview.setAttribute("aria-hidden", "true")
	preview.hidden = true
	const alternatives = element("div", "pkb-alternatives")
	alternatives.setAttribute("aria-hidden", "true")
	alternatives.hidden = true
	panel.append(bar, keys, preview, alternatives)
	parts = {bar, slots, hide, keys, preview, alternatives, suggested: []}

	// Nothing here ever takes the focus from the message box.
	for (const type of ["pointerdown", "mousedown", "touchstart"]) {
		panel.addEventListener(type, (event) => event.cancelable && event.preventDefault(), {passive: false})
	}
	keys.addEventListener("pointerdown", onKeyDown)
	keys.addEventListener("pointermove", onKeyMove)
	keys.addEventListener("pointerup", onKeyUp)
	keys.addEventListener("pointercancel", onKeyCancel)
	keys.addEventListener("lostpointercapture", onKeyCancel)
	// A key pressed without a finger (a screen reader's double tap, a switch): its click.
	keys.addEventListener("click", onKeyClick)
	// (A finger brings no click here, its touch being held back: the bar answers its lift, and a click without one.)
	let barPress = null
	bar.addEventListener("pointerdown", (event) => {
		barPress = event.target.closest?.("button") ?? null
		barPress?.setAttribute("data-pressed", "")
		if (barPress && !barPress.disabled) buzz()
	})
	bar.addEventListener("pointerup", (event) => {
		const pressed = barPress
		barPress = null
		pressed?.removeAttribute("data-pressed")
		if (pressed && pressed === event.target.closest?.("button")) {
			lastPressed = {button: pressed, time: Date.now()}
			pressBar(pressed)
		}
	})
	bar.addEventListener("pointercancel", () => {
		barPress?.removeAttribute("data-pressed")
		barPress = null
	})
	bar.addEventListener("click", (event) => {
		const button = event.target.closest?.("button")
		if (!button || (lastPressed && lastPressed.button === button && Date.now() - lastPressed.time < 800)) return
		pressBar(button)
	})
	panel.addEventListener("contextmenu", (event) => event.preventDefault())
	document.body.append(panel)
}

// The keyboard lies in the app's own layer (`.app-root`, the box's), among its panes, so that the sidebar sliding in, its
// veil and the dialogs come over it as they come over the message box (keyboard.css); the body only without one.
function home(hooks) {
	const root = hooks?.root?.closest?.(".app-root") ?? document.body
	if (panel.parentNode !== root) root.append(panel)
}

// A suggestion chosen, or the keyboard put away.
function pressBar(button) {
	if (button.classList.contains("pkb-hide")) shown?.blur()
	else if (!button.disabled) choose(Number(button.dataset.slot))
}

// Draws the keys of the layer shown.
function drawKeys() {
	const rows = rowsOf(state.layout, state.layer, state.send)
	parts.keys.replaceChildren(
		...rows.map((row) => {
			const line = element("div", "pkb-row")
			for (const key of row) line.append(keyButton(key))
			return line
		})
	)
	parts.keys.dataset.layer = state.layer
	remeasure()
	drawShift()
}

function keyButton(key) {
	const button = element("button", "pkb-key")
	button.type = "button"
	button.tabIndex = -1
	button.dataset.kind = key.kind
	button.style.flexGrow = String(key.w)
	const face = element("span", "pkb-face")
	if (key.lead) face.style.left = `calc(${((key.lead / key.w) * 100).toFixed(3)}% + var(--pkb-gap-x))`
	if (key.trail) face.style.right = `calc(${((key.trail / key.w) * 100).toFixed(3)}% + var(--pkb-gap-x))`
	button.append(face)
	button.key = key
	switch (key.kind) {
		case "char":
			face.textContent = key.char
			button.setAttribute("aria-label", key.char)
			if (state.layer === "emoji") button.dataset.emoji = ""
			break
		case "shift":
			face.append(icon("arrow-up", "pkb-shift-once"), icon("arrow-up-from-line", "pkb-shift-lock"))
			button.setAttribute("aria-label", tr("Shift"))
			break
		case "backspace":
			face.append(icon("backspace"))
			button.setAttribute("aria-label", tr("Delete"))
			break
		case "space":
			button.setAttribute("aria-label", tr("Space"))
			break
		case "return":
			face.append(icon("arrow-to-down-left", "pkb-return"))
			button.setAttribute("aria-label", tr("New line"))
			break
		case "send":
			face.append(icon(state.sendIcon || "arrow-up"))
			button.setAttribute("aria-label", state.sendLabel || tr("Send"))
			break
		case "layer":
			if (key.to === "emoji") {
				face.append(icon("smile-circle"))
				button.setAttribute("aria-label", tr("Emoji"))
			} else {
				face.textContent = key.label
				const names = {letters: tr("Letters"), digits: tr("Digits and punctuation"), symbols: tr("Symbols")}
				button.setAttribute("aria-label", names[key.to])
			}
			break
	}
	return button
}

// Letters in capitals while Shift is on, and the Shift key in its state.
function drawShift() {
	const upper = state.layer === "letters" && state.shift !== "off"
	parts.keys.toggleAttribute("data-upper", upper)
	for (const button of parts.keys.querySelectorAll('.pkb-key[data-kind="char"]')) {
		const value = button.key.char
		const shownChar = upper ? value.toUpperCase() : value
		const face = button.firstChild
		if (face.textContent !== shownChar) face.textContent = shownChar
		button.setAttribute("aria-label", shownChar)
	}
	const shift = parts.keys.querySelector('.pkb-key[data-kind="shift"]')
	if (shift) {
		shift.dataset.state = state.shift
		shift.setAttribute("aria-pressed", String(state.shift !== "off"))
		shift.setAttribute("aria-label", state.shift === "lock" ? tr("Capitals on") : tr("Shift"))
	}
}

function setLayer(layer) {
	if (state.layer === layer) return
	state.layer = layer
	drawKeys()
}

// ---- Keys pressed --------------------------------------------------------------------------------------------------

// Where the keys are, measured once for the layer shown and the keyboard's place (`null` until needed again: a
// layer drawn, the keyboard moved or resized), so that a key pressed or a finger sliding asks for no layout of the
// page: each such read came right after the box's text changed, and made the browser lay the page out again, once or
// twice a key.
let geometry = null
function measured() {
	if (geometry) return geometry
	const frame = panel.getBoundingClientRect()
	const keys = []
	for (const button of parts.keys.querySelectorAll(".pkb-key")) {
		const box = button.getBoundingClientRect()
		const face = button.firstChild.getBoundingClientRect()
		keys.push({button, box, face: {left: face.left - frame.left, top: face.top - frame.top, width: face.width, height: face.height}})
	}
	geometry = {keys, width: panel.clientWidth, previewHeight: 0}
	return geometry
}
const remeasure = () => {
	geometry = null
}

// The key under a finger at (x, y), by the measured places (a finger on the gap between two faces is on its key).
function keyAt(x, y) {
	for (const {button, box} of measured().keys) if (x >= box.left && x < box.right && y >= box.top && y < box.bottom) return button
	return null
}

function onKeyDown(event) {
	if (!shown) return
	const button = event.target.closest?.(".pkb-key")
	if (!button || !parts.keys.contains(button)) return
	try {
		parts.keys.setPointerCapture(event.pointerId)
	} catch {}
	// A second finger down commits what the first was typing (a character, a space), as a fast typist's fingers roll.
	for (const [id, press] of presses) {
		if (!press.done && !press.alternatives && !press.sliding && (press.key.kind === "char" || press.key.kind === "space")) {
			press.done = true
			clearTimeout(press.timer)
			if (press.key.kind === "char") commit(press, press.key.char)
			else pressSpace()
		}
		if (id === event.pointerId) presses.delete(id)
	}
	const press = {id: event.pointerId, button, key: button.key, x: event.clientX, y: event.clientY, time: Date.now()}
	presses.set(event.pointerId, press)
	button.setAttribute("data-pressed", "")
	buzz()
	switch (press.key.kind) {
		case "char":
			showPreview(button)
			if (alternativesFor(state.layout, press.key.char, isUpper()).length) {
				press.timer = setTimeout(() => showAlternatives(press), HOLD_MS)
			}
			break
		case "backspace":
			shown.backspace(false)
			press.done = true
			press.deleted = 1
			startRepeat(press)
			break
		case "shift":
			pressShift()
			press.done = true
			break
	}
}

function onKeyMove(event) {
	const press = presses.get(event.pointerId)
	if (!press || press.done) return
	if (press.alternatives) {
		pickAlternative(press, event.clientX)
		return
	}
	if (press.key.kind === "space") {
		const dx = event.clientX - press.x
		if (!press.sliding && Math.abs(dx) > SLIDE_START) {
			press.sliding = true
			press.moved = 0
			press.button.setAttribute("data-sliding", "")
		}
		if (press.sliding) {
			const steps = Math.trunc((dx - Math.sign(dx) * SLIDE_START) / SLIDE_STEP) - press.moved
			if (steps && shown?.move(steps)) {
				press.moved += steps
				buzz()
			} else if (steps) press.moved += steps
		}
		return
	}
	// A finger slid to another character types that one.
	if (press.key.kind === "char") {
		const under = keyAt(event.clientX, event.clientY)
		if (under && under !== press.button && under.key?.kind === "char" && parts.keys.contains(under)) {
			clearTimeout(press.timer)
			press.button.removeAttribute("data-pressed")
			press.button = under
			press.key = under.key
			under.setAttribute("data-pressed", "")
			showPreview(under)
			if (alternativesFor(state.layout, press.key.char, isUpper()).length) {
				press.timer = setTimeout(() => showAlternatives(press), HOLD_MS)
			}
		}
	}
}

function onKeyUp(event) {
	const press = presses.get(event.pointerId)
	if (!press) return
	presses.delete(event.pointerId)
	release(press)
	lastPressed = {button: press.button, time: Date.now()}
	if (press.done || !shown) return
	press.done = true
	if (press.alternatives) {
		const choice = press.alternatives[press.chosen]
		if (choice) commit(press, choice)
		return
	}
	switch (press.key.kind) {
		case "char":
			commit(press, press.key.char)
			break
		case "space":
			if (!press.sliding) pressSpace()
			break
		case "return":
			shown.enter()
			afterEdit()
			break
		case "send":
			shown.send?.()
			afterEdit()
			break
		case "layer":
			setLayer(press.key.to)
			break
	}
}

function onKeyCancel(event) {
	const press = presses.get(event.pointerId)
	if (!press) return
	presses.delete(event.pointerId)
	release(press)
}

// The last key a finger typed, so that the click the browser may add to its lift types nothing more.
let lastPressed = null

function onKeyClick(event) {
	const button = event.target.closest?.(".pkb-key")
	if (!button || !shown) return
	if (lastPressed && lastPressed.button === button && Date.now() - lastPressed.time < 800) return
	if (presses.size) return
	// (No finger: a screen reader or a switch pressed it.)
	const key = button.key
	switch (key.kind) {
		case "char":
			commit(null, key.char)
			break
		case "backspace":
			shown.backspace(false)
			afterEdit()
			break
		case "shift":
			pressShift()
			break
		case "space":
			pressSpace()
			break
		case "return":
			shown.enter()
			afterEdit()
			break
		case "send":
			shown.send?.()
			afterEdit()
			break
		case "layer":
			setLayer(key.to)
			break
	}
}

function release(press) {
	clearTimeout(press.timer)
	if (press.repeat) stopRepeat()
	press.button.removeAttribute("data-pressed")
	press.button.removeAttribute("data-sliding")
	hidePreview()
	hideAlternatives()
}

const isUpper = () => state.layer === "letters" && state.shift !== "off"

// Types a character (in capitals while Shift is on), Shift then off unless locked.
function commit(press, value) {
	if (!shown) return
	const upper = isUpper() && value === value.toLowerCase()
	shown.insert(upper ? value.toUpperCase() : value)
	if (state.shift === "once") {
		state.shift = "off"
		state.autoShift = false
		drawShift()
	}
	// (An apostrophe typed among digits goes back to the letters, as on other phones.)
	if (state.layer !== "letters" && state.layer !== "emoji" && /^['’]$/.test(value)) setLayer("letters")
	lastSpace = 0
	afterEdit()
}

function pressShift() {
	const now = Date.now()
	if (state.shift === "lock") state.shift = "off"
	else if (now - lastShift < DOUBLE_TAP_MS) state.shift = "lock"
	else state.shift = state.shift === "once" ? "off" : "once"
	lastShift = now
	state.autoShift = false
	drawShift()
}

// A space, or, right after another one following a word, the end of a sentence; among digits or symbols, back to the
// letters.
function pressSpace() {
	const now = Date.now()
	const {before, code} = shown.text()
	if (!code && now - lastSpace < DOUBLE_SPACE_MS && endsSentence(before)) {
		shown.replace(1, 0, ". ")
		lastSpace = 0
	} else {
		shown.insert(" ")
		lastSpace = now
	}
	if (state.layer === "digits" || state.layer === "symbols") setLayer("letters")
	afterEdit()
}

function startRepeat(press) {
	press.repeat = true
	repeatTimer = setTimeout(function again() {
		if (!shown || press.done !== true || !presses.has(press.id)) return
		const byWord = press.deleted >= REPEAT_WORDS_AFTER
		shown.backspace(byWord)
		press.deleted++
		buzz()
		afterEdit()
		repeatTimer = setTimeout(again, byWord ? WORD_REPEAT_MS : REPEAT_MS)
	}, REPEAT_DELAY_MS)
	afterEdit()
}

function stopRepeat() {
	clearTimeout(repeatTimer)
	repeatTimer = 0
}

// ---- The preview of a key, and the accents of one held ------------------------------------------------------------

// A key's face, as measured, in the keyboard's own frame.
function faceBox(button) {
	const known = measured().keys.find((key) => key.button === button)
	if (known) return known.face
	const face = button.firstChild.getBoundingClientRect()
	const frame = panel.getBoundingClientRect()
	return {left: face.left - frame.left, top: face.top - frame.top, width: face.width, height: face.height}
}

function showPreview(button) {
	const box = faceBox(button)
	const preview = parts.preview
	preview.textContent = button.firstChild.textContent
	preview.hidden = false
	const width = Math.max(box.width + 16, 44)
	const room = measured()
	// (Its height is the same for every key: read once.)
	if (!room.previewHeight) room.previewHeight = preview.offsetHeight
	preview.style.width = `${Math.round(width)}px`
	preview.style.left = `${Math.round(clampTo(box.left + box.width / 2 - width / 2, 2, room.width - width - 2))}px`
	preview.style.top = `${Math.round(box.top - room.previewHeight - 6)}px`
}

function hidePreview() {
	parts.preview.hidden = true
}

const clampTo = (value, low, high) => Math.min(Math.max(value, low), Math.max(low, high))

function showAlternatives(press) {
	if (press.done || !presses.has(press.id)) return
	const list = alternativesFor(state.layout, press.key.char, isUpper())
	if (!list.length) return
	hidePreview()
	press.alternatives = list
	press.chosen = 0
	const strip = parts.alternatives
	strip.replaceChildren(
		...list.map((value, index) => {
			const cell = element("span", "pkb-alternative")
			cell.textContent = value
			cell.dataset.index = String(index)
			return cell
		})
	)
	strip.hidden = false
	const box = faceBox(press.button)
	const width = strip.offsetWidth
	strip.style.left = `${Math.round(clampTo(box.left + box.width / 2 - 22, 2, measured().width - width - 2))}px`
	strip.style.top = `${Math.round(box.top - strip.offsetHeight - 6)}px`
	markAlternative(press)
	buzz()
}

function pickAlternative(press, x) {
	const cells = parts.alternatives.children
	if (!cells.length) return
	const first = cells[0].getBoundingClientRect()
	const width = first.width || 40
	const index = clampTo(Math.floor((x - first.left) / width), 0, cells.length - 1)
	if (index !== press.chosen) {
		press.chosen = index
		markAlternative(press)
		buzz()
	}
}

function markAlternative(press) {
	for (const cell of parts.alternatives.children) cell.toggleAttribute("data-chosen", Number(cell.dataset.index) === press.chosen)
}

function hideAlternatives() {
	parts.alternatives.hidden = true
	parts.alternatives.replaceChildren()
}

// ---- After every change: Shift at a sentence's start, the suggestions -------------------------------------------

function afterEdit() {
	if (refreshFrame) return
	refreshFrame = requestAnimationFrame(() => {
		refreshFrame = 0
		refresh()
	})
}

function refresh() {
	if (!shown) return
	drawReady()
	const {before, after, code} = shown.text()
	// A capital to start a sentence (never in code), unless Shift was set by hand.
	if (state.shift !== "lock") {
		const due = !code && !inInlineCode(before) && startsSentence(before)
		if (due && state.shift === "off") {
			state.shift = "once"
			state.autoShift = true
			drawShift()
		} else if (!due && state.shift === "once" && state.autoShift) {
			state.shift = "off"
			state.autoShift = false
			drawShift()
		}
	}
	suggest(before, after, code)
}

// The send key, lit while the box has something to send.
function drawReady() {
	const key = parts.keys.querySelector('.pkb-key[data-kind="send"]')
	if (!key) return
	const ready = typeof shown?.ready === "function" ? !!shown.ready() : true
	key.toggleAttribute("data-ready", ready)
	key.setAttribute("aria-disabled", String(!ready))
}

// Draws the suggestions: the best in the middle, the next ones on each side, each in the case of what is typed.
// `context` is what `contextOf` found, with the text before the word under way (`prior`).
function drawSuggestions(list, context) {
	const order = [1, 0, 2]
	const sentenceStart = startsSentence(context?.prior ?? "")
	parts.suggested = [null, null, null]
	list.slice(0, 3).forEach((word, rank) => {
		parts.suggested[order[rank]] = matchCase(word, context?.partial ?? "", sentenceStart)
	})
	parts.slots.forEach((slot, index) => {
		const word = parts.suggested[index]
		slot.disabled = !word
		slot.textContent = word ?? ""
		slot.toggleAttribute("data-best", index === 1 && !!word)
		if (word) slot.setAttribute("aria-label", tr("Suggestion: {word}").replace("{word}", word))
		else slot.removeAttribute("aria-label")
	})
}

function suggest(before, after, code) {
	if (settings.suggestions === "off" || code || inInlineCode(before)) {
		drawSuggestions([], null)
		return
	}
	checkVocabulary()
	const context = contextOf(before)
	context.prior = before.slice(0, context.start)
	const local = rankLocal(vocabulary, context, 3, draftWords(before, after, context.partial))
	if (settings.suggestions !== "smart" || (!context.partial && !context.words.length)) {
		drawSuggestions(local, context)
		return
	}
	const key = `${context.words.join(" ")}|${fold(context.partial)}`
	const known = asked.get(key)
	drawSuggestions(known ? mergeSuggestions(local, known) : local, context)
	if (known) return
	clearTimeout(askTimer)
	const turn = ++askTurn
	askTimer = setTimeout(() => {
		const hooks = shown
		const promise = hooks?.suggest?.(before.slice(-160))
		if (!promise || typeof promise.then !== "function") return
		promise.then(
			(words) => {
				const list = Array.isArray(words) ? words.filter((w) => typeof w === "string").slice(0, 3) : []
				asked.set(key, list)
				if (asked.size > MAX_ASKED) asked.delete(asked.keys().next().value)
				// (Still what is typed: shown with this device's own.)
				if (turn === askTurn && shown === hooks) drawSuggestions(mergeSuggestions(local, list), context)
			},
			() => {}
		)
	}, ASK_AFTER_MS)
}

// The conversation's words, fetched again from the box's host when they changed (at most every few seconds).
function checkVocabulary(force = false) {
	if (!shown || typeof shown.corpus !== "function") return
	const now = Date.now()
	if (!force && now - vocabularyChecked < 3000) return
	vocabularyChecked = now
	let fresh = null
	try {
		fresh = shown.corpus(vocabularyVersion)
	} catch {}
	if (fresh && typeof fresh === "object" && Array.isArray(fresh.items)) {
		vocabulary = buildVocabulary(fresh.items)
		vocabularyVersion = fresh.version ?? null
	}
}

function choose(slot) {
	const word = parts.suggested[slot]
	if (!word || !shown) return
	buzz()
	const {before, after} = shown.text()
	const change = completion(before, after, word)
	shown.replace(change.before, change.after, change.text)
	lastSpace = 0
	if (state.shift === "once" && !state.autoShift) {
		state.shift = "off"
		drawShift()
	}
	afterEdit()
}

// ---- Showing and hiding --------------------------------------------------------------------------------------------

// Where the keyboard's top stands above the window's bottom, once it is all in (pixels).
function measure() {
	const transform = panel.style.transform
	panel.style.transform = "none"
	const top = panel.getBoundingClientRect().top
	panel.style.transform = transform
	return Math.max(0, Math.round(window.innerHeight - top))
}

// Leaves the app `px` of room above the window's bottom (index.html).
function setInset(px) {
	window.polybiusOwnKeyboard = px
	if (typeof window.polybiusFit === "function") window.polybiusFit()
}

// Paints the keyboard where its slide is (0 out of sight, 1 all in), and leaves the app the room it takes.
function paint() {
	const progress = slide.progress
	panel.style.transform = progress >= 1 ? "" : `translateY(${((1 - progress) * (slide.inset + 12)).toFixed(1)}px)`
	setInset(Math.round(progress * slide.inset))
}

// Slides the keyboard in (`up`) or out, the app's room following it frame by frame, so the message box rides on it.
function move(up) {
	cancelAnimationFrame(slide.frame)
	remeasure()
	if (up) slide.inset = measure()
	const from = slide.progress
	const to = up ? 1 : 0
	slide.target = to
	const start = performance.now()
	const duration = reducedMotion.matches ? 0 : SLIDE_MS * Math.abs(to - from)
	const ease = (t) => 1 - (1 - t) ** 3
	const step = (now) => {
		const t = duration ? Math.min(1, (now - start) / duration) : 1
		slide.progress = from + (to - from) * ease(t)
		paint()
		if (t < 1) {
			slide.frame = requestAnimationFrame(step)
			return
		}
		slide.frame = 0
		// (Measured again once still: the keys were moving.)
		remeasure()
		if (!up) {
			panel.hidden = true
			panel.removeAttribute("data-shown")
		}
	}
	slide.frame = requestAnimationFrame(step)
}

// The keyboard types into this box, from now on.
function show(hooks) {
	if (!hooks || !wanted()) return
	const fresh = shown !== hooks
	shown = hooks
	settings = prefs()
	whenStyled(() => {
		if (shown !== hooks) return
		if (!panel) build()
		home(hooks)
		const layout = layoutFor(settings.layout, window.polybiusLanguage || document.documentElement.lang)
		panel.setAttribute("aria-label", tr("Keyboard"))
		parts.hide.setAttribute("aria-label", tr("Hide the keyboard"))
		parts.hide.title = tr("Hide the keyboard")
		panel.toggleAttribute("data-quiet", settings.suggestions === "off")
		const send = typeof hooks.send === "function"
		const sendLabel = hooks.sendLabel || tr("Send")
		const sendIcon = hooks.sendIcon || "arrow-up"
		const sendChanged = send !== state.send || sendLabel !== state.sendLabel || sendIcon !== state.sendIcon
		state.send = send
		state.sendLabel = sendLabel
		state.sendIcon = sendIcon
		if (layout !== state.layout || !parts.keys.firstChild || fresh || sendChanged) {
			state.layout = layout
			state.layer = "letters"
			drawKeys()
		}
		if (fresh) {
			vocabularyVersion = null
			checkVocabulary(true)
		}
		watchOutside(true)
		const coming = slide.target === 0
		if (panel.hidden) {
			// (Out of sight until its slide starts.)
			slide.progress = 0
			panel.style.transform = "translateY(120%)"
			panel.hidden = false
		}
		panel.setAttribute("data-shown", "")
		refresh()
		if (coming) move(true)
		else if (!slide.frame) {
			slide.inset = measure()
			paint()
		}
	})
}

// The box lost the focus: the keyboard goes, unless the focus came back to a box meanwhile.
function hide(hooks, now = false) {
	if (shown !== hooks) return
	const go = () => {
		if (shown !== hooks || (!now && document.activeElement === hooks.editor)) return
		shown = null
		for (const press of presses.values()) release(press)
		presses.clear()
		stopRepeat()
		clearTimeout(askTimer)
		watchOutside(false)
		if (panel && !panel.hidden) move(false)
		else {
			slide.target = 0
			setInset(0)
		}
	}
	if (now) go()
	else requestAnimationFrame(go)
}

// A tap outside the keyboard and the box, on what takes no focus of its own (a message's text, the background), puts
// the keyboard away, as the system's goes; a finger that scrolls, or holds, leaves it.
function onOutsideDown(event) {
	// (The sidebar's veil, over the keyboard while the sidebar is in, only closes the sidebar: the keyboard is there again.)
	if (!shown || panel.contains(event.target) || shown.root.contains(event.target) || event.target.closest?.(".sidebar-veil")) {
		tap = null
		return
	}
	tap = {x: event.clientX, y: event.clientY, time: Date.now(), target: event.target}
}

function onOutsideUp(event) {
	const was = tap
	tap = null
	if (!was || !shown || event.target !== was.target) return
	if (Math.hypot(event.clientX - was.x, event.clientY - was.y) > 10 || Date.now() - was.time > 350) return
	if (was.target.closest?.('input, textarea, select, button, a, label, [contenteditable], [tabindex], [role="button"]')) return
	shown.blur()
}

let watching = false
function watchOutside(on) {
	if (on === watching) return
	watching = on
	const method = on ? "addEventListener" : "removeEventListener"
	document[method]("pointerdown", onOutsideDown, true)
	document[method]("pointerup", onOutsideUp, true)
	document[method]("selectionchange", afterEdit)
	window[method]("resize", onResize)
}

function onResize() {
	remeasure()
	if (!shown || !panel || panel.hidden || slide.frame) return
	slide.inset = measure()
	paint()
}

// The settings changed (keyboard.rs): the boxes ask for this keyboard or the system's again, and it shows anew.
window.addEventListener(CHANGED, () => {
	settings = prefs()
	asked.clear()
	if (shown && !wanted()) hide(shown, true)
	else if (shown) {
		const hooks = shown
		shown = null
		show(hooks)
	}
})

// The box's state changed on its own (something to send now, or no more): the keys follow, at the next frame.
function changed(hooks) {
	if (shown === hooks) afterEdit()
}

window.polybiusKeyboard = {wanted, show, hide, changed}
// (Boxes mounted before this script ran take it up now.)
window.dispatchEvent(new CustomEvent(CHANGED))
