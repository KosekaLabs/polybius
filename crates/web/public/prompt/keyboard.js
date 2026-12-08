// Polybius's own keyboard, for the message box (prompt.js) on a touch screen (a phone, a tablet): the only one there, its
// layout and haptics as this device's person chose (Settings, Keyboard; kept on this device as `polybius-keyboard`,
// keyboard.rs). The box asks the browser for no keyboard of
// its own (`inputmode="none"`), and this one shows instead while the box has the focus: a pane of glass at the
// screen's bottom, in the theme, the same on every phone and tablet (no wider than a phone's turned on its side, on a
// tablet: keyboard.css), with no bar of the system's above it.
//
// It lies over the app, which goes on behind it and shows through its glass, blurred: nothing is cut at its edge. As it
// comes, it tells the page once how much of the window's bottom it covers (`--own-keyboard` and the classes
// `own-keyboard`, `own-keyboard-up` and, while it slides, `own-keyboard-moving` on the page's root; `polybiusOwnKeyboard`
// for index.html), and once as it goes: the message box rises onto it and the conversation glides up with it, all on
// the compositor (styles.css, chat.rs), with no layout at each frame.
//
// One layout per language (QWERTY for English, AZERTY for French: the interface's language, unless the settings choose
// one), under a row of digits that is always there. Three sections, the letters, the symbols and the emoji, share the
// bottom row, whose five keys never move: the key to the symbols in the bottom-left corner, tab, the space bar in the
// middle, new line, and the key to the emoji in the bottom-right corner; each leads back where it came from at a second
// tap. Right above the symbols' key, Shift; right above the emoji's, delete. Every character's key is the same size.
//
// In the symbols and the emoji, the two rows under the digits are a strip that a finger slides sideways, both rows
// together, in a loop with no end: every character a phone's letters lack (accented letters among them, beside those a
// letter held offers), or every emoji, in
// Unicode's order (emoji.js, loaded ahead; each device draws them in its own style). It follows the finger, coasts on
// after a flick and stops on a whole column; its ends fade as keys pass them. The strip is grouped in categories (the
// emoji's are Unicode's groups: smileys, people, animals, food…; the characters': punctuation, maths, arrows,
// currencies, accented letters, signs), and the row between Shift and delete holds the section's categories, each an
// icon: a tap brings the strip to where that category begins, and the one the strip stands in is lit.
//
// A key shows what it types above the finger; held, a letter offers its accents, a symbol its kin, an emoji its skin
// tones. Shift, twice quickly for capitals; the delete key repeats while held, then by words; two spaces end a
// sentence; held and slid, the space bar moves the caret. A sentence starts with a capital. New line breaks the line
// and tab writes a tab (either chooses in the list of parties an @ opened, as Enter and Tab do; tab takes the likeliest of
// the box's suggested words while they show). It suggests nothing itself.
// A finger on its keys never moves it, however it slides: only the bar takes it down (a tap elsewhere never does, and a
// control tapped takes no focus from the box). It has no send key: a thin bar lies right above it, across its width, as a phone's home indicator does.
// Swiped down from the bar, the keyboard follows the finger and goes past a distance, else springs back; swiped up, a
// tint and a blur rise over everything behind the keyboard, stronger as the finger goes, and let go past a distance the
// message is sent (the box's `send()`; with nothing to send, the tint stays faint and nothing goes). A flick counts
// where the finger is let go, however few moves the browser reported. Two quick taps on the bar send too (one alone
// does nothing), and so does a screen reader's tap.
//
// The box hands it what it needs while it has the focus (`show(hooks)`, `hide(hooks)`):
//
//   {root, editor, text() → {before, after, code}, insert(text), backspace(byWord), enter(), tab(),
//    replace(before, after, text), move(steps) → moved, blur(), ready() → something to send, send()}
//
// and says when its text changed by itself (`changed(hooks)`: a message sent, a draft put back), so Shift follows.
//
// Besides the message box, the fields that ask for it (`data-own-keyboard`: the sign-up and sign-in pages') type with
// it too (see "Fields" below). Its stylesheet (keyboard.css) sits beside it, and loads as soon as this device asks for
// the keyboard, so the first tap brings it up at once.

const STYLESHEET = new URL("keyboard.css", import.meta.url).href
const ICONS = new URL("../icons/solar/linear/", import.meta.url).href
const EMOJI_DATA = new URL("emoji.js", import.meta.url).href

// Where this device keeps its choices (keyboard.rs writes them), and the event that says they changed.
const KEY = "polybius-keyboard"
// What an older version kept of the symbols and emoji typed most, on this device: no longer used, removed as the page
// loads (nothing, once it is gone). Its removal can go once every device has loaded a version without it (2027).
const USED_BEFORE = "polybius-keyboard-used"
const CHANGED = "polybius-keyboard"

const tr = (words) => window.polybiusStrings?.[words] ?? words
// A sentence said later, in the language shown then (with `tr`): marked so, the translations' check finds it.
const toSay = (words) => words

// ====================================================================================================================
// The choices, as this device keeps them.
// ====================================================================================================================

const DEFAULTS = {layout: "auto", haptics: true}
const LAYOUT_CHOICES = ["auto", "qwerty", "azerty"]

// The choices kept as `text` (JSON), each one that is missing or unknown at its default.
function readPrefs(text) {
	let given = null
	try {
		given = JSON.parse(text)
	} catch {}
	const prefs = {...DEFAULTS}
	if (!given || typeof given !== "object") return prefs
	if (LAYOUT_CHOICES.includes(given.layout)) prefs.layout = given.layout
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

// A touch screen: a finger for a pointer, that cannot hover (a phone, a tablet).
const fingers = matchMedia("(pointer: coarse) and (hover: none)")
const onTouchScreen = () => fingers.matches

// A keyboard plugged in (an iPad's, a Bluetooth one on a phone): while its keys type, a touch screen works as a
// computer does. A page is never told a keyboard is plugged in, so the keys tell it: one pressed while no keyboard shows
// on screen (this one types without keys, and the system's takes a good part of the screen: `system-keyboard`,
// index.html) comes from a keyboard plugged in. From then on the page's root has `hard-keys`: the message boxes send
// with Enter and show no send bar (prompt.js), and the fields have the system's keyboard rather than this one (the
// system's stays down while a keyboard is plugged in). Unplugged, the system's keyboard comes up at the next tap in a
// field: the touch screen's ways come back with it, and this keyboard takes its place. The device remembers it
// (`polybius-hard-keys`), so that an iPad whose keyboard stays plugged in starts as a computer, this keyboard never
// showing for a moment at its first tap.
const HARD_KEYS = "polybius-hard-keys"
const page = document.documentElement
const hardKeys = () => Boolean(page?.classList?.contains("hard-keys"))
const coarse = matchMedia("(pointer: coarse)")

function setHardKeys(on) {
	if (hardKeys() === on) return
	page.classList.toggle("hard-keys", on)
	try {
		if (on) localStorage.setItem(HARD_KEYS, "1")
		else localStorage.removeItem(HARD_KEYS)
	} catch {}
	window.dispatchEvent(new CustomEvent(CHANGED))
}

try {
	if (coarse.matches && localStorage.getItem(HARD_KEYS) === "1") page?.classList?.add("hard-keys")
} catch {}

try {
	localStorage.removeItem(USED_BEFORE)
} catch {}

// A key from a keyboard plugged in: a real key (not one a word being composed sends), with no keyboard on screen.
function keyPressed(event) {
	if (!event.isTrusted || hardKeys() || !coarse.matches || event.isComposing || event.keyCode === 229) return
	if (!event.key || ["Unidentified", "Process", "Dead"].includes(event.key)) return
	// (This keyboard sends no keys: one pressed while it shows comes from a keyboard plugged in too.)
	if (page.classList.contains("system-keyboard")) return
	setHardKeys(true)
}

if (typeof document.addEventListener === "function" && typeof MutationObserver === "function" && page) {
	document.addEventListener("keydown", keyPressed, true)
	// The system's keyboard came up (the one plugged in is gone, a field was tapped): the touch screen's ways again.
	new MutationObserver(() => {
		if (hardKeys() && page.classList.contains("system-keyboard")) setHardKeys(false)
	}).observe(page, {attributes: true, attributeFilter: ["class"]})
	// (Nor is a page told a keyboard is plugged in for good: a mouse for a pointer, it is a computer anyway.)
	coarse.addEventListener?.("change", () => {
		if (!coarse.matches) setHardKeys(false)
	})
}

// Whether the message box asks for this keyboard rather than the system's: on a touch screen, unless a keyboard plugged
// in types.
const wanted = () => onTouchScreen() && !hardKeys()

// ====================================================================================================================
// The layouts. Each row is ten units wide; a key is a unit unless it says otherwise (`w`), and may leave part of its
// width empty before its face (`lead`) or after it (`trail`), still its own to a finger. Every character's face is one
// unit wide: every letter, digit, symbol and emoji key is the same size.
// ====================================================================================================================

const DIGITS = "1234567890"

const LETTERS = {
	qwerty: ["qwertyuiop", "asdfghjkl", "zxcvbnm"],
	azerty: ["azertyuiop", "qsdfghjklm", "wxcvbn’"],
}

// The characters' strip, by category, each in pages of two rows (which the strip lays out column by column), each
// category its icon on the row between Shift and delete: what chat, Markdown and code need most first, then the rest.
// On AZERTY, the euro and the typographic apostrophe take the dollar's and the straight apostrophe's places, and theirs
// go where those were.
const SYMBOL_GROUPS = [
	{
		name: toSay("Punctuation"),
		icon: "?!",
		pages: [
			[".,?!'\"-/:;", "()@&$#%*_`"],
			["[]{}<>~^\\|", "+=¿¡…·•°§¶"],
			["«»“”‘’‹›„‚", "–—©®™№†‡※¦"],
		],
	},
	{
		name: toSay("Maths"),
		icon: "±",
		pages: [
			["±×÷≠≈≤≥√∞‰", "¹²³½¼¾′″¬∑"],
			["∫∂∆∏π∈∉∩∪⊂", "⊃∀∃∅∇∝∧∨⊕⊗"],
		],
	},
	{name: toSay("Arrows"), icon: "→", pages: [["←→↑↓↔↕⇐⇒⇑⇓", "↖↗↘↙⇔↩↪⤴⤵⟶"]]},
	{name: toSay("Currencies"), icon: "€", pages: [["€£¥¢₹₩₽₺₿¤", "₫₪₴₦₱₲₵₡₸₼"]]},
	{
		name: toSay("Accented letters"),
		icon: "é",
		pages: [
			["àáâäãåæçèé", "êëìíîïñòóô"],
			["õöøœùúûüýÿ", "ßðþłśźżčšž"],
		],
	},
	{name: toSay("Signs"), icon: "★", pages: [["★☆✓✗♪♭♯♥♦♣", "♠●○■□▲△◆◇◊"]]},
]
const AZERTY_SWAPS = {$: "€", "€": "$", "'": "’", "’": "'"}

// Each of Unicode's groups of emoji, as its key between Shift and delete shows it.
const EMOJI_ICONS = new Map([
	[toSay("Smileys & Emotion"), "😀"],
	[toSay("People & Body"), "👋"],
	[toSay("Animals & Nature"), "🐻"],
	[toSay("Food & Drink"), "🍔"],
	[toSay("Travel & Places"), "🚗"],
	[toSay("Activities"), "⚽"],
	[toSay("Objects"), "💡"],
	[toSay("Symbols"), "🔣"],
	[toSay("Flags"), "🏁"],
])

// The emoji until the whole set (emoji.js) has come: the most common ones.
const FEW_EMOJI = "😀 😂 🙂 😉 😊 😍 😘 😎 🤔 😅 😭 😢 😡 👍 👎 👏 🙏 💪 👋 👀 🎉 🔥 ❤️ ✅ 💡 🚀 🙌 🤣 🥰 😴"
let emojiSet = {list: FEW_EMOJI.split(" "), tonable: new Set(), groups: [["Smileys & Emotion", 0]]}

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
	"/": "\\|",
	"[": "{",
	"]": "}",
	"~": "^",
}
const TONES = ["\u{1F3FB}", "\u{1F3FC}", "\u{1F3FD}", "\u{1F3FE}", "\u{1F3FF}"]

// The layout to show: the one chosen, else the interface's language's (AZERTY in French).
function layoutFor(choice, language) {
	if (choice === "qwerty" || choice === "azerty") return choice
	return String(language || "").toLowerCase().startsWith("fr") ? "azerty" : "qwerty"
}

const char = (value, extra) => ({kind: "char", char: value, w: 1, ...extra})

// The room between Shift and delete, in keys: up to this many categories share it out evenly; more than this many
// slide sideways in a circle, showing `CATEGORY_ROOM` at a time.
const CATEGORY_ROOM = 7
const CATEGORY_POOL = CATEGORY_ROOM + 3

// The strip of a section ("symbols" or "emoji") in a layout, with its categories: its columns, each [top, bottom]
// (`null`: an empty key, at the end of a category's odd count), in the order a finger sliding left brings them; and each
// category's {name, icon, at} (`at`: the column it begins at). Each category begins a column of its own.
function stripOf(layout, layer) {
	const columns = []
	const categories = []
	if (layer === "emoji") {
		const {list, groups} = emojiSet
		groups.forEach(([name, from], index) => {
			const to = groups[index + 1]?.[1] ?? list.length
			if (to <= from) return
			categories.push({name, icon: EMOJI_ICONS.get(name) ?? list[from], at: columns.length})
			for (let at = from; at < to; at += 2) columns.push([list[at], at + 1 < to ? list[at + 1] : null])
		})
	} else {
		const swap = (value) => (layout === "azerty" ? (AZERTY_SWAPS[value] ?? value) : value)
		for (const {name, icon, pages} of SYMBOL_GROUPS) {
			categories.push({name, icon, at: columns.length})
			for (const [top, bottom] of pages) {
				const lower = [...bottom]
				for (const [at, value] of [...top].entries()) columns.push([swap(value), swap(lower[at])])
			}
		}
	}
	columns.categories = categories
	return columns
}

// The category of a strip that column `pos` stands in (its index in `categories`, column 0 first): the last one begun
// at or before it, the strip looping.
function categoryAt(columns, pos) {
	const categories = columns.categories ?? []
	const at = modulo(Math.round(pos), columns.length)
	let found = 0
	categories.forEach((category, index) => {
		if (category.at <= at) found = index
	})
	return found
}

// Where the strip at `pos` goes to show the category beginning at column `at`: the nearest place that column stands at,
// the strip looping, so it never runs the long way round.
function columnToward(columns, pos, at) {
	const length = columns.length
	const base = Math.round(pos) - modulo(Math.round(pos), length) + at
	return [base - length, base, base + length].reduce((best, k) => (Math.abs(k - pos) < Math.abs(best - pos) ? k : best))
}

// Where a looping window of `visible` slots (over `count` items) at `pos` moves to bring `index` into view
// (the nearest way round), or `null` if it already stands wholly inside it.
function categoryWindowTarget(count, visible, pos, index) {
	if (count <= visible) return null
	const center = pos + (visible - 1) / 2
	const base = Math.round(center) - modulo(Math.round(center), count) + index
	const nearest = [base - count, base, base + count].reduce((best, k) => (Math.abs(k - center) < Math.abs(best - center) ? k : best))
	if (nearest >= Math.ceil(pos) && nearest <= Math.floor(pos) + visible - 1) return null
	return nearest < pos ? nearest : nearest - visible + 1
}

// The ten columns of a strip shown from column `from` on (whole, wrapping around its end), as two rows of characters.
function stripRows(columns, from = 0) {
	const rows = [[], []]
	for (let at = 0; at < 10; at++) {
		const [top, bottom] = columns[modulo(from + at, columns.length)]
		rows[0].push(top)
		rows[1].push(bottom)
	}
	return rows
}

const modulo = (value, count) => ((value % count) + count) % count

// The rows of a section ("letters", "symbols" or "emoji") of a layout, as keys: {kind, w, lead, trail} and, for a
// character, `char`; for a section's key, `to`. The digits on top, the keys at the third row's ends (Shift right above
// the symbols' key, delete right above the emoji's) and the bottom row are the same in every section: Shift, delete
// and the sections' keys a key and a half, tab and new line one, around a space bar of five in the middle. In the
// symbols and the emoji, the two rows under the digits are the strip (as it stands at its start; `strip` on each), and
// the room between Shift and delete (seven keys') holds its categories, shared out evenly.
function rowsOf(layout, layer) {
	const qwerty = layout !== "azerty"
	const chars = (row) => [...row].map((value) => char(value))
	let first, middle, third
	if (layer === "letters") {
		const [top, second, bottom] = LETTERS[qwerty ? "qwerty" : "azerty"]
		first = chars(top)
		middle = chars(second)
		third = chars(bottom)
		// (Nine keys in the middle row: half a key's room at each end, still the end keys' own.)
		if (middle.length === 9) {
			middle[0] = char(middle[0].char, {w: 1.5, lead: 0.5})
			middle[8] = char(middle[8].char, {w: 1.5, trail: 0.5})
		}
	} else {
		const columns = stripOf(layout, layer)
		const [top, bottom] = stripRows(columns)
		first = top.map((value) => (value === null ? {kind: "blank", w: 1} : char(value)))
		middle = bottom.map((value) => (value === null ? {kind: "blank", w: 1} : char(value)))
		first.strip = middle.strip = true
		const {categories} = columns
		if (categories.length > CATEGORY_ROOM) {
			third = [{kind: "category-strip", categories, w: CATEGORY_ROOM}]
		} else {
			third = categories.map(({name, icon, at}, index) => ({
				kind: "category",
				name,
				icon,
				at,
				index,
				w: CATEGORY_ROOM / categories.length,
			}))
		}
	}
	return [
		chars(DIGITS),
		first,
		middle,
		[{kind: "shift", w: 1.5}, ...third, {kind: "backspace", w: 1.5}],
		[
			{kind: "layer", to: "symbols", w: 1.5},
			{kind: "tab", w: 1},
			{kind: "space", w: 5},
			{kind: "return", w: 1},
			{kind: "layer", to: "emoji", w: 1.5},
		],
	]
}

// The section a section's key leads to from `layer` (`back`: where the emoji were opened from): the symbols, or back
// to the letters from them; the emoji, or back from them.
function nextLayer(to, layer, back = "letters") {
	if (to === "symbols") return layer === "symbols" ? "letters" : "symbols"
	return layer === "emoji" ? back : "emoji"
}

// An emoji in each skin tone, after itself as it is: the tone right after its first character (a presentation selector
// there gives way to it), as Unicode writes them (tools/emoji.mjs keeps only those it fits).
function tonesOf(emoji) {
	const [first, ...rest] = [...emoji]
	if (rest[0] === "\u{FE0F}") rest.shift()
	return [emoji, ...TONES.map((tone) => first + tone + rest.join(""))]
}

// What holding the key `value` offers in a layout, in capitals while Shift is on (only what stays one character); an
// emoji that has them, its skin tones.
function alternativesFor(layout, value, shifted) {
	if (emojiSet.tonable.has(value)) return tonesOf(value)
	const lower = value.toLowerCase()
	const accents = ACCENTS[layout === "azerty" ? "azerty" : "qwerty"][lower]
	const found = accents ?? KIN[value] ?? ""
	const shown = [...found].map((c) => (shifted && accents ? c.toUpperCase() : c))
	return shown.filter((c) => [...c].length === 1)
}

// The whole set of emoji (emoji.js), asked for once, as soon as this device asks for the keyboard; until it comes, a
// few common ones. (`then`: the strip shown again with them.)
let emojiAsked = false
function loadEmoji(then) {
	if (emojiAsked) return
	emojiAsked = true
	let loading = null
	try {
		loading = import(EMOJI_DATA)
	} catch {}
	Promise.resolve(loading)
		.then((data) => {
			if (!data?.EMOJI) return
			const words = (text) => String(text || "").split(" ").filter(Boolean)
			const list = words(data.EMOJI)
			const groups = Array.isArray(data.GROUPS) && data.GROUPS.length ? data.GROUPS : [["Smileys & Emotion", 0]]
			emojiSet = {list, tonable: new Set(words(data.TONABLE)), groups}
			then?.()
		})
		.catch(() => {
			emojiAsked = false
		})
}

// ====================================================================================================================
// Writing: what a sentence starts with, two spaces.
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

// ---- Invisible touch accuracy: dynamic hitboxes for letters and symbols --------------------------------------------
//
// Visually every key keeps its own pill and grid, while ambiguous seam taps subtly favour the keys the text before the
// caret makes likeliest (both letters in English and French, and symbols/punctuation/digits) and keep Space and
// characters from losing edge taps to adjacent action keys (Shift, Delete, Tab, Return). Direct taps inside any key's
// core always hit that key.

// Thumbs naturally touch a few pixels below their visual target on glass.
const THUMB_BIAS_Y = 3.5
// Each key's inner core inset (pixels, clamped to 35% of the key's width/height): seam bonuses shift only the outer
// boundary by half the bonus difference and never steal a key's center.
const CORE_INSET = 10
// Only keys within this raw distance of the touch point receive a positive dynamic boost, so an expected key far across
// the board never steals a margin/edge tap from the actual nearest key.
const BOOST_REACH_PX = 14
// Quick-tap lock and slide-to-neighbor hysteresis: small thumb-lift drift never flips a tap to a neighboring key, while
// an intentional slide still switches cleanly once past the distance threshold and well inside the target key.
const SLIDE_SWITCH_MS = 140
const SLIDE_QUICK_PX = 24
const SLIDE_SWITCH_PX = 14
const SLIDE_HYSTERESIS_PX = 6
// How far outside the glass pane edge taps still forward to the nearest outer key (covers phone screen margins and
// safe area without catching unrelated taps on wide tablets).
const EDGE_REACH_PX = 28
// A primary touch arriving within this window after another finger's uncommitted character/space press commits that
// first press as a rollover instead of dropping it (handles WebKit's primary-pointer handoff timing).
const ROLLOVER_MAX_MS = 800

// Bilingual (English + French) next-letter frequencies: [primary (+7 px), secondary (+3.5 px)] per preceding letter.
const LETTER_NEXT = {
	a: ["nrstlicu", "vmdpb"],
	b: ["eoaulr", "iys"],
	c: ["ehoaulr", "itk"],
	d: ["eioaur", "sly"],
	e: ["rnstldcm", "aspuiv"],
	f: ["eoaulir", "ft"],
	g: ["eoaurlh", "in"],
	h: ["eaio", "tur"],
	i: ["nstlerc", "omadg"],
	j: ["eoau", "i"],
	k: ["eioan", "sy"],
	l: ["eiaolsu", "ytd"],
	m: ["eaoiu", "pby"],
	n: ["tegdsoia", "cufl"],
	o: ["unrsmtl", "icpvd"],
	p: ["eoaurl", "ihst"],
	q: ["u", ""],
	r: ["eioastn", "udcm"],
	s: ["teioauh", "pcrnl"],
	t: ["heioar", "sulyn"],
	u: ["rnstlce", "ipmg"],
	v: ["eoaieui", "r"],
	w: ["haeio", "nr"],
	x: ["petic", "oa"],
	y: ["eoai", "st"],
	z: ["eoai", ""],
}

// High-signal English + French two-letter pairs adding an extra nudge (+2.5 px) to the expected third letter.
const TRIGRAM_NEXT = {
	th: "eaio",
	ch: "eaiou",
	qu: "eiao",
	ou: "rstvi",
	in: "gtse",
	en: "tdcs",
	an: "dtsg",
	es: "tsp",
	er: "esnt",
	on: "tsen",
	le: "str",
	de: "svp",
	re: "stnm",
	co: "mnur",
	pr: "oei",
	st: "aeior",
	nt: "esio",
	ai: "srnt",
	au: "xtr",
	eu: "rxst",
	wh: "aeio",
	sh: "eaoiu",
	tr: "aeoiu",
	pl: "aeoiu",
}

const WORD_START_PRIMARY = "tasiocdpmln"
const WORD_START_SECONDARY = "ewbfhrjquvg"

// Common symbol-to-symbol transitions (URLs, code operators, Markdown, punctuation, paired quotes/brackets).
const SYMBOL_NEXT = {
	":": "/-=:)",
	"/": "/*",
	"-": ">-=",
	"=": ">=",
	"!": "=!?",
	"?": "?!",
	"<": "=-<>",
	">": "=>",
	".": "./",
	"#": "#",
	"&": "&",
	"|": "|",
	"+": "+=",
	"*": "*=",
	_: "_",
	"`": "`",
	"(": ")\"'",
	"[": "]\"",
	"{": "}\"",
	"\\": "\"'\\",
}

const MATCHING_CLOSE = [
	["(", ")"],
	["[", "]"],
	["{", "}"],
	["«", "»"],
]

// Folds an accented Latin letter (é, à, ç…) to its ASCII base letter for bigram lookup.
function foldLetter(char) {
	if (!char) return ""
	const base = char.normalize("NFD").replace(/[\u0300-\u036f]/g, "").toLowerCase()
	return base.length === 1 && base >= "a" && base <= "z" ? base : ""
}

// Contextual per-character and per-space hit bonuses (in pixels) for the text `before` the caret in `layer`.
function expectedBoosts(before, layer) {
	const chars = new Map()
	const bump = (value, weight) => {
		if (!value) return
		const prev = chars.get(value) || 0
		if (weight > prev) chars.set(value, weight)
	}
	const text = typeof before === "string" ? before : ""
	const tail = [...text.slice(-48)]
	const last = tail.at(-1) || ""
	const prev = tail.at(-2) || ""
	const lastBase = foldLetter(last)
	const prevBase = foldLetter(prev)

	if (layer === "letters") {
		if (lastBase) {
			const entry = LETTER_NEXT[lastBase]
			if (entry) {
				for (const c of entry[0]) bump(c, 7)
				for (const c of entry[1]) bump(c, 3.5)
			}
			if (prevBase) {
				const tri = TRIGRAM_NEXT[prevBase + lastBase]
				if (tri) for (const c of tri) bump(c, (chars.get(c) || 0) + 2.5)
			}
			// (q is almost universally followed by u in English and French.)
			if (lastBase === "q") bump("u", 10)
		} else if (!last || /[\s([{'"«‘“\n-]/.test(last)) {
			for (const c of WORD_START_PRIMARY) bump(c, 5.5)
			for (const c of WORD_START_SECONDARY) bump(c, 2.5)
		}
	}

	// Digits and symbols benefit in every layer that shows them (digits row is always on top; symbols strip in symbols).
	if (/[0-9]/.test(last)) {
		for (const c of "0123456789.,:/-%+*=€$£¥)") bump(c, 7)
	} else if (layer === "symbols") {
		if (lastBase) {
			for (const c of ".,?!:;'’\"-)]}") bump(c, 6.5)
		} else if (!last || /\s/.test(last)) {
			for (const c of "([{\"'«-#@$€*`/!?:;") bump(c, 5.5)
		}
		const follow = SYMBOL_NEXT[last]
		if (follow) for (const c of follow) bump(c, 8)
		// Unclosed paired delimiter in the recent text boosts its closing partner.
		for (const [open, close] of MATCHING_CLOSE) {
			let depth = 0
			for (const c of tail) {
				if (c === open) depth++
				else if (c === close && depth > 0) depth--
			}
			if (depth > 0) bump(close, 7)
		}
		for (const quote of ['"', "`"]) {
			let count = 0
			for (const c of tail) if (c === quote) count++
			if (count % 2 === 1) bump(quote, 7)
		}
	}

	// After a word (at least two letters/digits or a closing mark), Space gets an extra nudge on its seams.
	const afterWord = Boolean(
		(lastBase && prevBase) ||
		(/[0-9]/.test(last) && /[0-9]/.test(prev)) ||
		/[.,?!:;)\]}"'’»]/.test(last)
	)
	return {chars, spaceBonus: afterWord ? 9 : 5}
}

// Common emojis that get a gentle invisible seam tie-breaker on exact borders, plus a bounded session recency map so
// recently tapped emojis are easier to hit cleanly without altering the visible layout.
const POPULAR_EMOJI = new Set(["😂", "❤️", "👍", "🔥", "✨", "🙏", "😊", "🎉", "😭", "😍", "🤔", "👀", "💯", "🙌", "😅", "👌", "😁", "🤣", "💪", "👏"])
const recentEmoji = new Map()
const RECENT_EMOJI_MAX = 24

function rememberEmoji(char) {
	if (!char) return
	recentEmoji.delete(char)
	recentEmoji.set(char, Date.now())
	while (recentEmoji.size > RECENT_EMOJI_MAX) {
		const oldest = recentEmoji.keys().next().value
		if (oldest === undefined) break
		recentEmoji.delete(oldest)
	}
}

// Per-key invisible hitbox bias (pixels): positive expands seam ownership slightly, negative yields seam edges to
// neighboring characters, emojis, or Space so accuracy works uniformly across every layer.
function keyBonus(key, isEmoji, boosts) {
	if (!key) return 0
	if (isEmoji) {
		if (recentEmoji.has(key.char)) return 4
		return POPULAR_EMOJI.has(key.char) ? 2.5 : 1.5
	}
	switch (key.kind) {
		case "space":
			return boosts.spaceBonus
		case "char":
			return boosts.chars.get(key.char.toLowerCase()) || boosts.chars.get(key.char) || 0
		case "category":
			return 1.5
		case "return":
		case "tab":
			return -4
		case "shift":
		case "backspace":
			return -3
		case "layer":
			return -2
		default:
			return 0
	}
}

// Scores a candidate key box against touch point (x, y) using distance to its shrunken core minus its bounded bonus.
function hitScore(box, x, y, bonus) {
	const ix = Math.min(CORE_INSET, box.width * 0.35)
	const iy = Math.min(CORE_INSET, box.height * 0.35)
	const dx = Math.max(box.left + ix - x, 0, x - (box.right - ix))
	const dy = Math.max(box.top + iy - y, 0, y - (box.bottom - iy))
	const rawDx = Math.max(box.left - x, 0, x - box.right)
	const rawDy = Math.max(box.top - y, 0, y - box.bottom)
	const effectiveBonus = Math.hypot(rawDx, rawDy) <= BOOST_REACH_PX ? bonus : 0
	return Math.hypot(dx, dy) - effectiveBonus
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
// The keyboard taken down by its bar: let go past this far (or past a quarter of its height), or flicked down this fast
// (pixels a millisecond), it goes.
// (A flick takes it away only past this much: a quick tap that rolls down a little is no flick.)
const SWIPE_FLICK_MIN = 32
const SWIPE_AWAY = 64
const SWIPE_FLICK = 0.45
// How long the keyboard takes to come and go, unless the page says (`--keyboard-slide`, themes.css).
const SLIDE_MS = 340
// The bar above the keyboard: how far a finger goes before its way counts (pixels), how far up sends, and how strong
// the tint grows when there is nothing to send.
const GRIP_START = 6
const SEND_PULL = 110
const EMPTY_PULL = 0.3
// A flick up the bar sends too, short of `SEND_PULL`: at least this far (pixels), at this speed (pixels a millisecond) over
// its last moments (milliseconds; a finger that rested first flicks from where it rested).
const SEND_FLICK_MIN = 40
const SEND_FLICK = 0.45
const SEND_FLICK_MS = 120
// A tap on the bar: a finger down and up within `GRIP_TAP_MS`, moving no more than `GRIP_TAP_SLOP` (a thumb rolls a little
// as it taps; the keyboard follows a finger going down only past that); two within `GRIP_DOUBLE_MS` of each other send.
const GRIP_TAP_MS = 350
const GRIP_TAP_SLOP = 10
const GRIP_DOUBLE_MS = 400
// The strip of the symbols and the emoji: how far a finger goes sideways before it slides it (pixels); how far a flick
// carries it on (its speed times this, in milliseconds), how long it may take to settle; how many columns it keeps (the
// ten shown, the two a slide shows in part, and one ahead).
const STRIP_START = 8
const STRIP_COAST_MS = 325
const STRIP_SPEED_MAX = 8
const STRIP_SETTLE_MS = 220
const STRIP_GLIDE_MAX_MS = 1100
const STRIP_POOL = 13

let sheet = null
let panel = null
let parts = null
let shown = null // the box's hooks, while the keyboard types into it
let state = {layout: "qwerty", layer: "letters", back: "letters", shift: "off", autoShift: false}
let settings = {...DEFAULTS}
let drawnWith = null // the interface's words the keys were named in
let lastShift = 0
let lastSpace = 0
const presses = new Map() // pointer id → {key, button, ...}
let repeatTimer = 0
let drag = null // a finger taking the keyboard down: {id, from, offset, trail}
let grip = null // a finger on the bar above it: {id, y, way ("up", or none yet), armed}
let gripLifted = 0 // when a finger last left the bar (its click sends nothing more)
let gripTapped = 0 // when a finger last tapped the bar (a second tap soon after sends)
let gripTouched = 0 // when a finger last came down on the bar, whatever it then did (a tap on it never sends)
let lastDown = null // the pointer that last came down on the keyboard (its finger's `touchstart` follows its `pointerdown`)
let pullFadeTimer = 0
let pullHideTimer = 0
let dragSlide = null // {hooks, ms}: set by endDrag when dismissing smoothly from a dragged offset
let slide = {up: false, timer: 0, room: 0}
let refreshFrame = 0
let strip = null // the strip shown: {layer, columns, items, visible, rows, measureKey, el, room, track, pool, pos, glide, save, fill, onPlace}
let catStrip = null // the looping categories' strip shown when a section has more than CATEGORY_ROOM categories
const stripAt = {symbols: 0, emoji: 0} // where each section's strip stood
const catStripAt = {symbols: 0, emoji: 0} // where each section's categories' strip stood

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

// The keyboard's parts, made once: the keys, the preview of a key pressed, and the accents of a key held.
function build() {
	panel = element("div", "pkb")
	panel.setAttribute("role", "group")
	panel.hidden = true
	const keys = element("div", "pkb-keys")
	const preview = element("div", "pkb-preview")
	preview.setAttribute("aria-hidden", "true")
	preview.hidden = true
	const alternatives = element("div", "pkb-alternatives")
	alternatives.setAttribute("aria-hidden", "true")
	alternatives.hidden = true
	// The bar right above the keys, and the tint it raises over everything behind the keyboard (beside the pane: a fixed
	// element inside it would move with it).
	const bar = element("div", "pkb-grip")
	bar.setAttribute("role", "button")
	bar.append(element("span", "pkb-grip-line"))
	const pull = element("div", "pkb-pull")
	pull.setAttribute("aria-hidden", "true")
	pull.hidden = true
	panel.append(bar, keys, preview, alternatives)
	parts = {keys, preview, alternatives, bar, pull}

	// Nothing here ever takes the focus from the message box.
	for (const type of ["pointerdown", "mousedown", "touchstart"]) {
		panel.addEventListener(
			type,
			(event) => {
				// A fresh single-finger touch while a previous drag/grip lost its lift clears stale state immediately so
				// neither the bar nor the keys can ever freeze on iOS. (Only another finger's: the one just down has
				// started its own already, its `pointerdown` coming before its `touchstart`.)
				if (type === "touchstart" && event.touches?.length === 1 && (grip || drag)) {
					if (grip && grip.id !== lastDown) endGrip(false)
					if (drag && drag.id !== lastDown) {
						drag = null
						settleBack()
					}
				}
				if (event.cancelable) event.preventDefault()
			},
			{passive: false}
		)
	}
	// (On the whole pane: a finger in its margin presses the key nearest to it.)
	panel.addEventListener("pointerdown", onKeyDown)
	panel.addEventListener("pointermove", onKeyMove)
	panel.addEventListener("pointerup", onKeyUp)
	panel.addEventListener("pointercancel", onKeyCancel)
	panel.addEventListener("lostpointercapture", onCaptureLost)
	// A key pressed without a finger (a screen reader's double tap, a switch): its click.
	panel.addEventListener("click", onKeyClick)
	panel.addEventListener("contextmenu", (event) => event.preventDefault())
	document.body.append(pull, panel)
}

// The keyboard lies in the app's own layer (`.app-root`, the box's), above its panes, the sidebar and its veil (whose
// sidebar stops above it), under the dialogs (keyboard.css); the body only without one. Typing into a field of a
// dialog, it lies over the dialogs (`data-raised`), which rise above it.
const DIALOGS = '.dialog-frame, [role="dialog"]'
function home(hooks) {
	const root = hooks?.root?.closest?.(".app-root") ?? document.body
	if (panel.parentNode !== root) root.append(parts.pull, panel)
	const raised = Boolean(hooks?.field && hooks.editor.closest?.(DIALOGS))
	panel.toggleAttribute("data-raised", raised)
	parts.pull.toggleAttribute("data-raised", raised)
}

// Made ahead, as soon as this device asks for the keyboard: its stylesheet and its pane, so the first tap in the box
// brings it up at once.
function prepare() {
	if (!wanted()) return
	loadEmoji(emojiCame)
	whenStyled(() => {
		if (!panel) build()
		// (Its keys drawn ahead, for the layout it will most likely show: the first tap only slides it in.)
		const layout = layoutFor(prefs().layout, window.polybiusLanguage || document.documentElement.lang)
		if (!parts.keys.firstChild || layout !== state.layout) {
			state.layout = layout
			state.layer = "letters"
			drawKeys()
		}
	})
}

// Draws the keys of the section shown.
function drawKeys() {
	stopGlide(strip)
	stopGlide(catStrip)
	const rows = rowsOf(state.layout, state.layer)
	drawnWith = window.polybiusStrings ?? null
	strip = null
	catStrip = null
	const lines = []
	for (const row of rows) {
		if (row.strip) {
			// (Its two rows are one strip.)
			if (!strip) lines.push(buildStrip())
			continue
		}
		const line = element("div", "pkb-row")
		for (const key of row) {
			if (key.kind === "category-strip") line.append(buildCategoryStrip(key.categories))
			else line.append(keyButton(key))
		}
		lines.push(line)
	}
	parts.keys.replaceChildren(...lines)
	parts.keys.dataset.layer = state.layer
	// (Its categories lit only now that they are in: the strip was placed before.)
	if (strip) {
		strip.lit = null
		lightCategory(false)
	}
	for (const button of parts.keys.querySelectorAll('.pkb-key[data-kind="layer"]')) {
		const on = button.key.to === state.layer
		button.toggleAttribute("data-on", on)
		button.setAttribute("aria-pressed", String(on))
	}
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
			if (state.layer === "emoji" && !DIGITS.includes(key.char)) button.dataset.emoji = ""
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
		case "tab":
			face.append(icon("arrow-right-to-line"))
			button.setAttribute("aria-label", tr("Tab"))
			break
		case "return":
			face.append(icon("arrow-to-down-left", "pkb-return"))
			button.setAttribute("aria-label", tr("New line"))
			break
		case "category":
			face.textContent = key.icon
			button.dataset.at = String(key.at)
			button.setAttribute("aria-label", tr(key.name))
			if (state.layer === "emoji") button.dataset.emoji = ""
			break
		case "layer":
			button.dataset.to = key.to
			if (key.to === "emoji") {
				face.append(icon("smile-circle"))
				button.setAttribute("aria-label", tr("Emoji"))
			} else {
				face.textContent = "#+="
				button.setAttribute("aria-label", tr("Symbols"))
			}
			break
	}
	return button
}

// ---- The strip of the symbols and the emoji ------------------------------------------------------------------------
//
// Two rows of keys laid out column by column on a track that slides sideways: the track moves on the compositor (one
// transform), and its few columns (`STRIP_POOL`) are taken from the end it leaves to the end it comes to, each column
// at its place (`k`, counted from the strip's start, past its end and before it: a loop) showing the strip's column
// `k` (modulo its length). A slide only changes the track's transform and, as a column passes, one column's place and
// two keys' characters.

function buildStrip() {
	const el = element("div", "pkb-strip")
	const room = element("div", "pkb-strip-room")
	const track = element("div", "pkb-strip-track")
	room.append(track)
	el.append(room)
	const columns = stripOf(state.layout, state.layer)
	// (Where it stood when last shown, a whole column, within the strip's length.)
	const pos = modulo(Math.round(stripAt[state.layer] || 0), columns.length)
	const layer = state.layer
	const pool = []
	strip = {
		layer,
		columns,
		items: columns,
		visible: 10,
		rows: 2,
		measureKey: "strip",
		el,
		room,
		track,
		pool,
		pos,
		glide: 0,
		save: (value) => {
			stripAt[layer] = value
		},
		fill: (column, pair) => {
			fillKey(column.keys[0], pair[0])
			fillKey(column.keys[1], pair[1])
		},
		onPlace: () => lightCategory(true),
	}
	for (let at = 0; at < STRIP_POOL; at++) {
		const column = element("div", "pkb-strip-column")
		const keys = [stripKey(strip), stripKey(strip)]
		column.append(...keys)
		track.append(column)
		pool.push({el: column, k: null, keys})
	}
	placeStrip(strip, pos)
	return el
}

function buildCategoryStrip(categories) {
	const el = element("div", "pkb-cat-strip")
	const room = element("div", "pkb-strip-room")
	const track = element("div", "pkb-strip-track")
	room.append(track)
	el.append(room)
	const layer = state.layer
	const pos = modulo(Math.round(catStripAt[layer] || 0), categories.length)
	const pool = []
	catStrip = {
		layer,
		items: categories,
		visible: CATEGORY_ROOM,
		rows: 1,
		measureKey: "catStrip",
		el,
		room,
		track,
		pool,
		pos,
		glide: 0,
		save: (value) => {
			catStripAt[layer] = value
		},
		fill: (column, category, index) => {
			fillCategoryKey(column.keys[0], category, index)
		},
		onPlace: null,
	}
	for (let at = 0; at < CATEGORY_POOL; at++) {
		const column = element("div", "pkb-strip-column")
		const button = stripKey(catStrip)
		column.append(button)
		track.append(column)
		pool.push({el: column, k: null, keys: [button]})
	}
	placeStrip(catStrip, pos)
	return el
}

function stripKey(owner) {
	const button = keyButton({kind: "blank", w: 1})
	button.inStrip = owner
	return button
}

// A key of the strip shows `value` (`null`: none, an empty place).
function fillKey(button, value) {
	button.key = value === null ? {kind: "blank", w: 1} : char(value)
	button.dataset.kind = button.key.kind
	button.firstChild.textContent = value ?? ""
	if (value === null) button.removeAttribute("aria-label")
	else button.setAttribute("aria-label", value)
	if (value !== null && strip?.layer === "emoji") button.dataset.emoji = ""
	else delete button.dataset.emoji
}

// A key of the categories' strip shows `category` (at `index` in its section's categories).
function fillCategoryKey(button, category, index) {
	button.key = {kind: "category", name: category.name, icon: category.icon, at: category.at, index, w: 1}
	button.dataset.kind = "category"
	button.dataset.at = String(category.at)
	button.dataset.index = String(index)
	button.firstChild.textContent = category.icon
	button.setAttribute("aria-label", tr(category.name))
	if (state.layer === "emoji") button.dataset.emoji = ""
	else delete button.dataset.emoji
	const on = strip?.lit === index
	button.toggleAttribute("data-on", on)
	button.setAttribute("aria-pressed", String(on))
}

// A strip `target` at `pos` (in columns from its start, a fraction while it slides): its track moved, and the slots
// that came into view filled.
function placeStrip(target, pos) {
	if (!target) return
	target.pos = pos
	target.save(pos)
	if (target.onPlace) target.onPlace()
	target.track.style.transform = `translateX(${((-pos * (100 / target.visible)) || 0).toFixed(4)}%)`
	const first = Math.floor(pos) - 1
	for (let k = first; k < first + target.pool.length; k++) {
		const column = target.pool[modulo(k, target.pool.length)]
		if (column.k === k) continue
		column.k = k
		column.el.style.transform = `translateX(${k * 100}%)`
		const index = modulo(k, target.items.length)
		target.fill(column, target.items[index], index)
	}
}

// A column's width (pixels), as measured, for `target`.
function stripColumn(target = strip) {
	if (!target) return 36
	const room = measured()[target.measureKey]
	return room && room.width > 0 ? room.width / target.visible : 36
}

// The key of `target` under (x, y), from where it stands (its keys move: their measured places would not do).
function stripKeyAt(target, x, y) {
	if (!target) return null
	const room = measured()[target.measureKey]
	if (!room) return null
	const k = Math.floor(target.pos + (x - room.left) / stripColumn(target))
	const row = target.rows === 1 ? 0 : y - room.top < room.height / 2 ? 0 : 1
	return target.pool.find((column) => column.k === k)?.keys[row] ?? null
}

// Slides `target` to the whole column `to`, easing out over `ms` (at once with less motion asked for).
function glideTo(target, to, ms = STRIP_SETTLE_MS) {
	if (!target) return
	stopGlide(target)
	const from = target.pos
	if (from === to || reducedMotion.matches || !(ms > 0)) {
		placeStrip(target, to)
		settled(target)
		return
	}
	const start = clockNow()
	const step = () => {
		if (target !== strip && target !== catStrip) return
		const t = Math.min(1, (clockNow() - start) / ms)
		placeStrip(target, from + (to - from) * (1 - (1 - t) ** 3))
		if (t < 1) target.glide = requestAnimationFrame(step)
		else {
			target.glide = 0
			settled(target)
		}
	}
	target.glide = requestAnimationFrame(step)
}

function stopGlide(target = strip) {
	if (!target?.glide) return
	cancelAnimationFrame(target.glide)
	target.glide = 0
}

// A strip came to rest: its ends fade back.
function settled(target = strip) {
	target?.el.removeAttribute("data-moving")
}

// The strip brought to where the category beginning at column `at` does (the nearest way round).
function showCategory(at) {
	if (!strip) return
	glideTo(strip, columnToward(strip.columns, strip.pos, at))
}

// The category the strip stands in lit, between Shift and delete (only when it changes: it is looked at each frame).
// When the categories themselves sit in a looping strip (`catStrip`), brings the lit one into view (`animate` false
// jumps at once, as when the section first draws).
function lightCategory(animate = true) {
	const index = categoryAt(strip.columns, strip.pos)
	if (strip.lit === index) return
	strip.lit = index
	if (catStrip) {
		for (const column of catStrip.pool) {
			const button = column.keys[0]
			const on = button.key?.index === index
			button.toggleAttribute("data-on", on)
			button.setAttribute("aria-pressed", String(on))
		}
		const swiping = [...presses.values()].some((p) => p.swipe?.strip === catStrip)
		if (!swiping) {
			const to = categoryWindowTarget(catStrip.items.length, catStrip.visible, catStrip.pos, index)
			if (to !== null) {
				if (animate) {
					catStrip.el.setAttribute("data-moving", "")
					glideTo(catStrip, to)
				} else {
					placeStrip(catStrip, to)
					settled(catStrip)
				}
			}
		}
		return
	}
	const keys = parts.keys.querySelectorAll('.pkb-key[data-kind="category"]')
	keys.forEach((button, at) => {
		button.toggleAttribute("data-on", at === index)
		button.setAttribute("aria-pressed", String(at === index))
	})
}

const clockNow = () => (typeof performance !== "undefined" && performance.now ? performance.now() : Date.now())

// A finger slides `target`, from where it is now (it does not jump to it).
function startSwipe(target, press, event) {
	clearTimeout(press.timer)
	press.done = true
	press.button.removeAttribute("data-pressed")
	hidePreview()
	stopGlide(target)
	press.swipe = {strip: target, from: event.clientX, pos: target.pos, trail: [{x: event.clientX, time: Date.now()}]}
	target.el.setAttribute("data-moving", "")
	buzz()
}

function moveSwipe(press, event) {
	const now = Date.now()
	const {swipe} = press
	swipe.trail.push({x: event.clientX, time: now})
	while (swipe.trail.length > 2 && now - swipe.trail[0].time > 100) swipe.trail.shift()
	placeStrip(swipe.strip, swipe.pos - (event.clientX - swipe.from) / stripColumn(swipe.strip))
}

// The finger let go (`event`, where; none: taken away): flicked, the strip coasts on as far as its speed carries it,
// slowing down; then, or else, it settles on the nearest whole column.
function endSwipe(press, event = null) {
	const target = press.swipe?.strip
	if (!target) return
	if (event) moveSwipe(press, event)
	const last = press.swipe.trail.at(-1)
	// (Its speed over the last tenth of a second before it let go: none if it stood still meanwhile; over a frame at
	// least, and no faster than a finger goes, should the browser report moves in a burst.)
	const trail = press.swipe.trail.filter((point) => last.time - point.time <= 100)
	press.swipe = null
	const first = trail[0]
	const raw = event && trail.length > 1 ? (last.x - first.x) / Math.max(16, last.time - first.time) : 0
	const speed = clampTo(raw, -STRIP_SPEED_MAX, STRIP_SPEED_MAX)
	const width = stripColumn(target)
	const to = Math.round(target.pos - (speed * STRIP_COAST_MS) / width)
	// (Leaving as fast as the finger went: an ease out starts at three times its mean speed.)
	const distance = Math.abs(to - target.pos) * width
	const ms = Math.abs(speed) > 0.05 ? clampTo((3 * distance) / Math.abs(speed), STRIP_SETTLE_MS, STRIP_GLIDE_MAX_MS) : STRIP_SETTLE_MS
	glideTo(target, to, ms)
}

// The whole set of emoji came: the emoji shown again with them, unless a finger is on the keys.
function emojiCame() {
	if (parts?.keys.firstChild && state.layer === "emoji" && !presses.size) drawKeys()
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
	if (layer === "emoji") state.back = state.layer
	state.layer = layer
	drawKeys()
}

// A section's key pressed: to its section, or back.
function pressLayer(to) {
	setLayer(nextLayer(to, state.layer, state.back))
}

// ---- Keys pressed --------------------------------------------------------------------------------------------------

// Where the keys are, measured once for the section shown and the keyboard's place (`null` until needed again: a
// section drawn, the keyboard moved or resized), so that a key pressed or a finger sliding asks for no layout of the
// page: each such read came right after the box's text changed, and made the browser lay the page out again, once or
// twice a key.
let geometry = null
function measured() {
	if (geometry) return geometry
	const frame = panel.getBoundingClientRect()
	const keys = []
	// (A face's inset in its key, the same for every character's key.)
	let inset = null
	for (const button of parts.keys.querySelectorAll(".pkb-key")) {
		// (The strip's keys move: the strip itself is measured, and they are found from where it stands.)
		if (button.inStrip) continue
		const box = button.getBoundingClientRect()
		const face = button.firstChild.getBoundingClientRect()
		keys.push({button, box, face: {left: face.left - frame.left, top: face.top - frame.top, width: face.width, height: face.height}})
		if (!inset && button.key?.kind === "char") inset = {x: face.left - box.left, y: face.top - box.top}
	}
	let room = null
	if (strip) {
		const rect = strip.room.getBoundingClientRect()
		room = {left: rect.left, top: rect.top, right: rect.right, bottom: rect.bottom, width: rect.width, height: rect.height}
	}
	let catRoom = null
	if (catStrip) {
		const rect = catStrip.room.getBoundingClientRect()
		catRoom = {left: rect.left, top: rect.top, right: rect.right, bottom: rect.bottom, width: rect.width, height: rect.height}
	}
	geometry = {
		keys,
		width: panel.clientWidth,
		previewHeight: 0,
		frame: {left: frame.left, top: frame.top},
		inset: inset ?? {x: 3, y: 5},
		strip: room,
		catStrip: catRoom,
	}
	return geometry
}
const remeasure = () => {
	geometry = null
}

// Every non-blank key currently visible on the keyboard with its bounding box (regular keys plus the moving columns of
// the symbols/emoji and category strips), computed from the cached `measured()` rects without triggering layout.
// Returns an empty list when the keyboard's keys have no laid-out geometry (e.g. headless DOM tests with 0×0 buttons).
function keyCandidates() {
	const {keys, strip: room, catStrip: catRoom} = measured()
	const list = []
	for (const {button, box} of keys) {
		if (!box.width || !box.height || button.key?.kind === "blank") continue
		list.push({button, box})
	}
	if (!list.length) return list
	const addStrip = (target, area) => {
		if (!target || !area || !area.width || !area.height) return
		const colW = area.width / target.visible
		const rowH = area.height / target.rows
		const from = Math.floor(target.pos) - 1
		const to = Math.ceil(target.pos + target.visible)
		for (let k = from; k <= to; k++) {
			const column = target.pool.find((each) => each.k === k)
			if (!column) continue
			const rawLeft = area.left + (k - target.pos) * colW
			const left = Math.max(area.left, rawLeft)
			const right = Math.min(area.right, rawLeft + colW)
			if (right - left < 2) continue
			for (let row = 0; row < target.rows; row++) {
				const button = column.keys[row]
				if (!button || button.key?.kind === "blank") continue
				const top = area.top + row * rowH
				list.push({button, box: {left, top, right, bottom: top + rowH, width: right - left, height: rowH}})
			}
		}
	}
	addStrip(strip, room)
	addStrip(catStrip, catRoom)
	return list
}

// The key under a finger at (x, y), by the measured places (a finger on the gap between two faces is on its key).
// With `margin > 0`, the point must lie at least that many pixels inside the key's box (for slide-to-neighbor hysteresis).
function keyAt(x, y, margin = 0) {
	if (margin <= 0) {
		const {keys, strip: room, catStrip: catRoom} = measured()
		if (room && x >= room.left && x < room.right && y >= room.top && y < room.bottom) return stripKeyAt(strip, x, y)
		if (catRoom && x >= catRoom.left && x < catRoom.right && y >= catRoom.top && y < catRoom.bottom) return stripKeyAt(catStrip, x, y)
		for (const {button, box} of keys) if (x >= box.left && x < box.right && y >= box.top && y < box.bottom) return button
		return null
	}
	for (const {button, box} of keyCandidates()) {
		const mx = Math.min(margin, box.width * 0.25)
		const my = Math.min(margin, box.height * 0.25)
		if (x >= box.left + mx && x < box.right - mx && y >= box.top + my && y < box.bottom - my) return button
	}
	return null
}

// The best key for a pointer landing at (x, y), combining upward thumb-parallax bias (on touch), screen-edge/margin
// nearest-key resolution, Space/character priority over adjacent action edges, and invisible dynamic hitboxes for both
// letters and symbols. Returns `null` when keys have no measured geometry (e.g. headless DOM tests).
function hitKey(x, y, {touch = false, before = ""} = {}) {
	const candidates = keyCandidates()
	if (!candidates.length) return null
	const ty = touch ? y - THUMB_BIAS_Y : y
	const boosts = expectedBoosts(before, state.layer)
	let best = null
	let bestScore = Infinity
	for (const {button, box} of candidates) {
		const bonus = keyBonus(button.key, button.dataset.emoji !== undefined, boosts)
		const score = hitScore(box, x, ty, bonus)
		if (score < bestScore) {
			bestScore = score
			best = button
		}
	}
	return best
}

// Text before the caret including any uncommitted rolled character/space presses still held on screen, so fast
// two-thumb rollover gets accurate dynamic hitbox predictions for the incoming second thumb.
function contextBefore(excludePointerId) {
	let before = shown?.text?.()?.before || ""
	const now = Date.now()
	for (const [id, press] of presses) {
		if (id === excludePointerId || press.done || press.alternatives || press.sliding || press.swipe) continue
		if (now - press.time >= ROLLOVER_MAX_MS) continue
		if (press.key.kind === "char") before += press.key.char
		else if (press.key.kind === "space") before += " "
	}
	return before
}

function keyFor(event, before = "") {
	const smart = hitKey(event.clientX, event.clientY, {touch: event.pointerType === "touch", before})
	if (smart) return smart
	const button = event.target?.closest?.(".pkb-key")
	if (button && parts.keys.contains(button)) return button
	return null
}

// Commits a still-uncommitted character or space press when a second finger lands (two-thumb rollover).
function rollPress(press) {
	if (press.done || press.alternatives || press.sliding || press.swipe) return
	if (press.key.kind !== "char" && press.key.kind !== "space") return
	press.done = true
	press.rolled = true
	clearTimeout(press.timer)
	if (press.key.kind === "char") commit(press, press.key.char)
	else pressSpace()
}

function onKeyDown(event) {
	lastDown = event.pointerId
	const onGrip = Boolean(event.target?.closest?.(".pkb-grip"))
	if (onGrip) gripTouched = Date.now()
	if (!shown) return
	if (onGrip) {
		if (drag || grip || presses.size) unstick(null)
		startGrip(event)
		return
	}
	// A first finger down while drag/grip was stuck (lost lift): clear them so typing never gets blocked.
	if (event.isPrimary) {
		if (grip) endGrip(false)
		if (drag) {
			drag = null
			settleBack()
		}
	}
	if (drag || grip) return
	const before = contextBefore(event.pointerId)
	const button = keyFor(event, before)
	if (!button) return
	try {
		panel.setPointerCapture(event.pointerId)
	} catch {}
	// A second finger down commits what the first was typing (a character or space), as fast thumbs roll — even when
	// WebKit hands `isPrimary` to the incoming thumb before the first thumb's lift arrives.
	const now = Date.now()
	for (const [id, press] of [...presses]) {
		if (id !== event.pointerId && now - press.time < ROLLOVER_MAX_MS) rollPress(press)
		if (event.isPrimary || id === event.pointerId) {
			presses.delete(id)
			release(press)
		}
	}
	const stillInDom = parts.keys.contains(button)
	const press = {
		id: event.pointerId,
		button,
		key: button.key,
		x: event.clientX,
		y: event.clientY,
		keyX: event.clientX,
		keyY: event.clientY,
		time: now,
		strip: stillInDom ? button.inStrip ?? null : null,
	}
	presses.set(event.pointerId, press)
	// A finger on a strip while it coasts stops it there, and types nothing (as a scroller caught); it may slide it on.
	if (press.strip?.glide) {
		stopGlide(press.strip)
		press.caught = true
		press.done = true
		return
	}
	if (stillInDom) button.setAttribute("data-pressed", "")
	buzz()
	switch (press.key.kind) {
		case "char":
			if (stillInDom) showPreview(button)
			if (stillInDom && alternativesFor(state.layout, press.key.char, isUpper()).length) {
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
	if (grip) {
		if (grip.id === event.pointerId) moveGrip(event)
		return
	}
	if (drag) {
		if (drag.id === event.pointerId) follow(event)
		return
	}
	const press = presses.get(event.pointerId)
	if (!press) return
	if (press.swipe) {
		moveSwipe(press, event)
		return
	}
	if (press.alternatives) {
		if (!press.done) pickAlternative(press, event.clientX)
		return
	}
	const dx = event.clientX - press.x
	const dy = event.clientY - press.y
	// Sideways on a strip: it slides with the finger, and nothing is typed or picked.
	if (press.strip && !press.rolled && Math.abs(dx) > STRIP_START && Math.abs(dx) > Math.abs(dy)) {
		startSwipe(press.strip, press, event)
		moveSwipe(press, event)
		return
	}
	if (press.done) return
	if (press.key.kind === "space") {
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
	// A deliberate slide onto another character switches to it; quick thumb-lift drift across a seam never flips keys.
	if (press.key.kind === "char") {
		const elapsed = Date.now() - press.time
		const moved = Math.hypot(event.clientX - press.keyX, event.clientY - press.keyY)
		const need = elapsed < SLIDE_SWITCH_MS ? SLIDE_QUICK_PX : SLIDE_SWITCH_PX
		if (moved >= need) {
			const ty = event.pointerType === "touch" ? event.clientY - THUMB_BIAS_Y : event.clientY
			const under = keyAt(event.clientX, ty, SLIDE_HYSTERESIS_PX)
			if (under && under !== press.button && under.key?.kind === "char" && parts.keys.contains(under)) {
				clearTimeout(press.timer)
				press.button.removeAttribute("data-pressed")
				press.button = under
				press.key = under.key
				press.keyX = event.clientX
				press.keyY = event.clientY
				under.setAttribute("data-pressed", "")
				showPreview(under)
				if (alternativesFor(state.layout, press.key.char, isUpper()).length) {
					press.timer = setTimeout(() => showAlternatives(press), HOLD_MS)
				}
			}
		}
	}
}

// Finishes a lifted key press (shared by `onKeyUp` and `onTouchEnd` so a lost `pointerup` on iOS still commits).
function finishPress(press, event = null) {
	// A strip let go of: it coasts on, or settles; a finger that caught it lets it settle.
	if (press.swipe) endSwipe(press, event)
	else if (press.caught && press.strip) glideTo(press.strip, Math.round(press.strip.pos))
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
		case "tab":
			pressTab()
			break
		case "layer":
			pressLayer(press.key.to)
			break
		case "category":
			showCategory(press.key.at)
			break
	}
}

function onKeyUp(event) {
	if (grip && grip.id === event.pointerId) {
		endGrip(true, event.clientY)
		return
	}
	if (drag && drag.id === event.pointerId) {
		presses.delete(event.pointerId)
		endDrag(event)
		return
	}
	const press = presses.get(event.pointerId)
	if (!press) return
	presses.delete(event.pointerId)
	finishPress(press, event)
}

// Lets go of every gesture held but the finger `except`'s: a bar pulled (its tint fades), a keyboard dragged (it
// settles back), keys pressed (they type nothing more).
function unstick(except) {
	if (grip && grip.id !== except) endGrip(false)
	if (drag && drag.id !== except) {
		drag = null
		settleBack()
	}
	for (const [id, press] of presses) {
		if (id === except) continue
		presses.delete(id)
		release(press)
	}
}

// A finger lifted or taken anywhere on the page: if it held a gesture of the keyboard's whose lift the keyboard did not
// get (it went to another element), the gesture ends as if the keyboard had.
function onPageUp(event) {
	if (!panel || panel.contains(event.target)) return
	const id = event.pointerId
	if (!(grip?.id === id || drag?.id === id || presses.has(id))) return
	if (event.type === "pointerup") onKeyUp(event)
	else onKeyCancel(event)
}

// The last finger left the screen: on `touchend`, finish any press whose `pointerup` was lost or arrives after; on
// `touchcancel`, release without typing.
function onTouchEnd(event) {
	if (event.touches && event.touches.length === 0 && (drag || grip || presses.size)) {
		const lifted = event.changedTouches?.[0]
		if (event.type === "touchcancel") {
			unstick(null)
			return
		}
		if (grip && lifted) {
			// (The bar's own lift, should its pointer's have been lost: it ends as a lift, so a pull far enough sends.)
			endGrip(true, lifted.clientY)
		}
		// (So does the keyboard taken down: far enough, it goes.)
		if (drag && lifted) endDrag(lifted)
		for (const [id, press] of [...presses]) {
			presses.delete(id)
			finishPress(press, lifted)
		}
		unstick(null)
	}
}

// The panel no longer holds a finger. An iPhone can fire `lostpointercapture` before `pointerup` (or when a second
// thumb lands), so it never cancels active gestures or key presses: `pointerup`/`pointercancel`/`touchend` end them.
function onCaptureLost() {}

function onKeyCancel(event) {
	if (grip && grip.id === event.pointerId) {
		endGrip(false)
		return
	}
	if (drag && drag.id === event.pointerId) {
		presses.delete(event.pointerId)
		drag = null
		settleBack()
		return
	}
	const press = presses.get(event.pointerId)
	if (!press) return
	presses.delete(event.pointerId)
	release(press)
}

// The last key a finger typed, so that the click the browser may add to its lift types nothing more.
let lastPressed = null

function onKeyClick(event) {
	// (The bar, activated by a screen reader, with no finger on it: it sends. A finger's taps send through their own
	// pointers (two quick ones), never through this click.)
	if (event.target.closest?.(".pkb-grip")) {
		const fingered = Date.now() - Math.max(gripLifted, gripTouched) < 1000
		if (!grip && !drag && !presses.size && !fingered && shown?.ready?.()) shown.send()
		return
	}
	const button = event.target.closest?.(".pkb-key")
	if (!button || !shown || !parts.keys.contains(button)) return
	if (lastPressed && lastPressed.button === button && Date.now() - lastPressed.time < 800) return
	if (presses.size || drag) return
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
		case "tab":
			pressTab()
			break
		case "layer":
			pressLayer(key.to)
			break
		case "category":
			showCategory(key.at)
			break
	}
}

function release(press) {
	clearTimeout(press.timer)
	// (The strip taken from the finger: it settles where it is.)
	if (press.swipe) endSwipe(press)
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
	if (press?.button?.dataset?.emoji !== undefined) rememberEmoji(value)
	const upper = isUpper() && value === value.toLowerCase()
	shown.insert(upper ? value.toUpperCase() : value)
	if (state.shift === "once") {
		state.shift = "off"
		state.autoShift = false
		drawShift()
	}
	// (An apostrophe typed among the symbols goes back to the letters, as on other phones.)
	if (state.layer === "symbols" && /^['’]$/.test(value)) setLayer("letters")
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

// A space, or, right after another one following a word, the end of a sentence; among the symbols, back to the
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
	if (state.layer === "symbols") setLayer("letters")
	afterEdit()
}

// A tab, through the box (which chooses in the list of parties instead, while it shows).
function pressTab() {
	if (typeof shown.tab === "function") shown.tab()
	else shown.insert("\t")
	lastSpace = 0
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
	const room = measured()
	if (button.inStrip === strip && strip && room.strip) {
		// (A key of the strip: from where the strip stands.)
		const column = strip.pool.find((each) => each.keys.includes(button))
		const width = stripColumn(strip)
		const height = room.strip.height / 2
		const {x, y} = room.inset
		return {
			left: room.strip.left - room.frame.left + ((column?.k ?? 0) - strip.pos) * width + x,
			top: room.strip.top - room.frame.top + (column?.keys[1] === button ? height : 0) + y,
			width: Math.max(0, width - 2 * x),
			height: Math.max(0, height - 2 * y),
		}
	}
	const known = room.keys.find((key) => key.button === button)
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

// ---- Taken down by its bar: the keyboard follows the finger, and goes or comes back ------------------------------

function follow(event) {
	const now = Date.now()
	drag.offset = Math.max(0, event.clientY - drag.from)
	drag.trail.push({y: event.clientY, time: now})
	while (drag.trail.length > 2 && now - drag.trail[0].time > 100) drag.trail.shift()
	panel.style.transform = `translateY(${drag.offset.toFixed(1)}px)`
}

// Proportional settle duration for releasing a dragged keyboard (immediate ease-out, zero flat start).
function dragSettleMs(left, speed, total) {
	if (reducedMotion.matches) return 0
	const share = Math.min(Math.max(left / Math.max(total, 1), 0), 1)
	let ms = 120 + 170 * share
	if (speed > 0.05 && left > 0) ms = Math.min(ms, Math.max(100, (2.2 * left) / speed))
	return Math.round(ms)
}

function clearPullTimers() {
	clearTimeout(pullFadeTimer)
	clearTimeout(pullHideTimer)
	pullFadeTimer = 0
	pullHideTimer = 0
}

// Let go: far enough, or flicked down, it glides straight out from where the finger left it (no rAF pause, no snap
// back to 0); else it glides smoothly back up from that exact offset.
function endDrag(event) {
	follow(event)
	const {offset, trail} = drag
	drag = null
	const first = trail[0]
	const last = trail[trail.length - 1]
	const speed = last.time > first.time ? (last.y - first.y) / (last.time - first.time) : 0
	const total = Math.max((panel.offsetHeight || 240) + 26, 200)
	const away = offset >= Math.max(SWIPE_AWAY, panel.offsetHeight / 4) || (offset >= SWIPE_FLICK_MIN && speed >= SWIPE_FLICK)
	const hooks = shown
	const ms = dragSettleMs(away ? Math.max(0, total - offset) : offset, away ? speed : -speed, total)
	panel.style.setProperty("--keyboard-drag-ms", `${ms}ms`)
	panel.style.setProperty("--keyboard-drag-curve", "cubic-bezier(0.22, 0.85, 0.36, 1)")
	if (!away || !hooks) {
		// Re-enable transitions while keeping the dragged transform, flush so WebKit starts from `offset`, then glide to 0.
		panel.removeAttribute("data-dragging")
		void panel.offsetHeight
		panel.style.transform = ""
		setTimeout(() => {
			if (!drag) {
				panel?.style.removeProperty("--keyboard-drag-ms")
				panel?.style.removeProperty("--keyboard-drag-curve")
			}
			remeasure()
		}, ms + 40)
		return
	}
	// Dismissing: lock `offset` as the transition's start frame BEFORE clearing inline transform or toggling `data-shown`.
	panel.removeAttribute("data-dragging")
	void panel.offsetHeight
	dragSlide = {hooks, ms}
	hooks.blur()
	// (If `hooks.blur()` didn't immediately trigger `hide(hooks)` — e.g. a synthetic stub or kept focus — clean up.)
	requestAnimationFrame(() => {
		if (dragSlide && dragSlide.hooks === hooks) dragSlide = null
		if (shown === hooks) settleBack()
	})
}

// ---- The bar above the keyboard: down puts the keyboard away, up sends ---------------------------------------------

function startGrip(event) {
	try {
		panel.setPointerCapture(event.pointerId)
	} catch {}
	const at = Date.now()
	grip = {id: event.pointerId, y: event.clientY, start: event.clientY, at, way: null, armed: false, trail: [{y: event.clientY, time: at}]}
	parts.bar.setAttribute("data-active", "")
}

function moveGrip(event) {
	const {trail} = grip
	trail.push({y: event.clientY, time: Date.now()})
	if (trail.length > 12) trail.shift()
	pullTo(event.clientY, event)
}

// Whether the finger, let go at `y` now, was flicking up the bar.
function flickedUp(y, now) {
	if (typeof y !== "number" || !Number.isFinite(y)) return false
	const from = grip.trail.find((point) => now - point.time <= SEND_FLICK_MS)
	if (!from) return false
	const way = from.y - y
	// (Over less than a frame, the clock says nothing of its speed.)
	const took = now - from.time
	return took >= 8 && way >= SEND_FLICK_MIN && way / took >= SEND_FLICK
}

// The finger on the bar at `y`: down past `GRIP_TAP_SLOP`, the keyboard follows it (`event`, a move; at a lift, never);
// up past `GRIP_START`, the smooth glow follows.
function pullTo(y, event = null) {
	const dy = y - grip.y
	if (!grip.way) {
		if (dy > GRIP_TAP_SLOP) {
			if (!event) return
			// Down: the keyboard follows the finger (from where the finger is now).
			const id = grip.id
			grip = null
			parts.bar.removeAttribute("data-active")
			drag = {id, from: event.clientY, offset: 0, trail: []}
			panel.setAttribute("data-dragging", "")
			follow(event)
			return
		}
		if (dy > -GRIP_START) return
		grip.way = "up"
		// (From the start's threshold, wherever the browser first reported the finger past it: a flick reported in one
		// long move, or only at its lift, counts all the way.)
		grip.y = grip.start - GRIP_START
		clearPullTimers()
		const pull = parts.pull
		pull.removeAttribute("data-settling")
		pull.removeAttribute("data-sent")
		pull.hidden = false
		document.documentElement.classList.add("own-keyboard-pulling")
	}
	// Up: the glow rises smoothly on the compositor, full at `SEND_PULL` (faint with nothing to send), and a tap says
	// when it is far enough to send.
	const amount = Math.min(Math.max(-(y - grip.y) / SEND_PULL, 0), 1)
	const ready = Boolean(shown?.ready?.())
	parts.pull.style.opacity = String(ready ? amount : amount * EMPTY_PULL)
	parts.pull.style.transform = `translateY(${((1 - amount) * 16).toFixed(1)}px)`
	parts.bar.style.setProperty("--pkb-pull", amount.toFixed(3))
	const armed = ready && amount >= 1
	if (armed !== grip.armed) {
		grip.armed = armed
		if (armed) buzz()
	}
}

// The finger left the bar (`lifted`, at `y` if known; else the browser took it): far enough up, the message goes, the
// glow flaring then fading smoothly; else it fades back. A tap after another one soon before sends too.
function endGrip(lifted, y = null) {
	if (lifted && typeof y === "number" && Number.isFinite(y)) pullTo(y)
	const {way, armed, at, start} = grip
	const flicked = lifted && flickedUp(y, Date.now())
	const still = typeof y !== "number" || Math.abs(y - start) <= GRIP_TAP_SLOP
	grip = null
	const now = Date.now()
	gripLifted = now
	const {bar, pull} = parts
	bar.removeAttribute("data-active")
	bar.style.removeProperty("--pkb-pull")
	let sends = false
	// A tap (the finger lifted about where it came down, soon, even if it rolled up a little): the second of two quick
	// ones sends.
	if (lifted && still && now - at <= GRIP_TAP_MS) {
		if (now - gripTapped > GRIP_DOUBLE_MS) gripTapped = now
		else {
			gripTapped = 0
			sends = Boolean(shown?.ready?.())
		}
	}
	if (way !== "up" && !sends) return
	clearPullTimers()
	if (sends) {
		buzz()
		pull.removeAttribute("data-settling")
		pull.hidden = false
		pull.style.transform = "translateY(0px)"
		document.documentElement.classList.add("own-keyboard-pulling")
	}
	pull.setAttribute("data-settling", "")
	sends ||= lifted && (armed || flicked) && shown?.ready?.()
	if (sends) {
		pull.style.opacity = "1"
		pull.style.transform = "translateY(0px)"
		pull.setAttribute("data-sent", "")
		shown.send()
	}
	pullFadeTimer = setTimeout(
		() => {
			pullFadeTimer = 0
			pull.style.opacity = "0"
			pull.style.transform = "translateY(16px)"
			pullHideTimer = setTimeout(() => {
				pullHideTimer = 0
				// (Unless a finger is pulling it up again; one only tapping leaves it to go.)
				if (grip?.way === "up") return
				pull.hidden = true
				pull.removeAttribute("data-settling")
				pull.removeAttribute("data-sent")
				pull.style.removeProperty("transform")
				document.documentElement.classList.remove("own-keyboard-pulling")
			}, 300)
		},
		sends ? 110 : 0
	)
}

function settleBack() {
	if (!panel) return
	panel.removeAttribute("data-dragging")
	panel.style.removeProperty("--keyboard-drag-ms")
	panel.style.removeProperty("--keyboard-drag-curve")
	panel.style.transform = ""
	remeasure()
}

// ---- After every change: Shift at a sentence's start ---------------------------------------------------------------

function afterEdit() {
	if (refreshFrame) return
	refreshFrame = requestAnimationFrame(() => {
		refreshFrame = 0
		refresh()
	})
}

function refresh() {
	if (!shown || !parts) return
	const {before, code} = shown.text()
	// A capital to start a sentence (never in code), unless Shift was set by hand.
	if (state.shift === "lock") return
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

// ---- Showing and hiding --------------------------------------------------------------------------------------------

// How much of the window's bottom the keyboard covers once all in: its height and its gap from the bottom (pixels),
// read from its layout, whatever its slide.
function measure() {
	const style = typeof getComputedStyle === "function" ? getComputedStyle(panel) : null
	const below = parseFloat(style?.bottom) || 0
	return Math.max(0, Math.round(panel.offsetHeight + below))
}

// How long a slide takes (milliseconds): the page's `--keyboard-slide`, nothing with less motion asked for.
function slideMs() {
	if (reducedMotion.matches) return 0
	const style = typeof getComputedStyle === "function" ? getComputedStyle(document.documentElement) : null
	const value = String(style?.getPropertyValue?.("--keyboard-slide") ?? "").trim()
	const number = parseFloat(value)
	if (!Number.isFinite(number)) return SLIDE_MS
	return value.endsWith("ms") ? number : number * 1000
}

// Tells index.html how much of the window's bottom the keyboard covers (0: none), for the page's root.
function setInset(px) {
	window.polybiusOwnKeyboard = px
	if (typeof window.polybiusFit === "function") window.polybiusFit()
}

// Slides the keyboard in (`up`) or out: one change of the page's root at its start, then the compositor's transitions
// (keyboard.css, styles.css), and one more once it is out. `durationMs` overrides the slide timer when continuing a
// manual drag smoothly from its release offset.
function slideTo(up, durationMs = null) {
	const root = document.documentElement
	clearTimeout(slide.timer)
	slide.up = up
	const ms = typeof durationMs === "number" ? durationMs : slideMs()
	root.classList.add("own-keyboard-moving")
	if (up) {
		panel.style.removeProperty("--keyboard-drag-ms")
		panel.style.removeProperty("--keyboard-drag-curve")
		slide.room = measure()
		root.style.setProperty("--own-keyboard", `${slide.room}px`)
		root.classList.add("own-keyboard")
		setInset(slide.room)
		// What changes the page's layout (the lists' room) in this frame, the slides from the next: they then start from
		// a page already laid out, each frame moving things on the compositor alone.
		const start = () => {
			if (!slide.up) return
			root.classList.add("own-keyboard-up")
			panel.setAttribute("data-shown", "")
		}
		if (ms) requestAnimationFrame(start)
		else start()
	} else {
		root.classList.remove("own-keyboard-up")
		panel.removeAttribute("data-shown")
		// Clear inline dragged transform right as `data-shown` is removed (after `endDrag` committed the start frame),
		// so the compositor transitions directly from `translateY(offset)` to off-screen without snapping back to 0.
		panel.style.transform = ""
		setInset(0)
	}
	const waitMs = up ? ms : Math.max(ms, slideMs())
	slide.timer = setTimeout(() => {
		slide.timer = 0
		root.classList.remove("own-keyboard-moving")
		panel.style.removeProperty("--keyboard-drag-ms")
		panel.style.removeProperty("--keyboard-drag-curve")
		remeasure()
		if (up) return
		panel.hidden = true
		makeRoom(null)
		root.classList.remove("own-keyboard")
		root.style.removeProperty("--own-keyboard")
	}, waitMs + 40)
}

// The keyboard types into this box, from now on.
function show(hooks) {
	if (!hooks || !wanted()) return
	const fresh = shown !== hooks
	shown = hooks
	settings = prefs()
	loadEmoji(emojiCame)
	whenStyled(() => {
		if (shown !== hooks) return
		if (!panel) build()
		home(hooks)
		if (!hooks.field) makeRoom(null)
		panel.setAttribute("aria-label", tr("Keyboard"))
		parts.bar.setAttribute("aria-label", tr("Send"))
		const layout = layoutFor(settings.layout, window.polybiusLanguage || document.documentElement.lang)
		if (layout !== state.layout || !parts.keys.firstChild || drawnWith !== (window.polybiusStrings ?? null)) {
			state.layout = layout
			state.layer = "letters"
			drawKeys()
		} else if (fresh) setLayer("letters")
		else if (panel.hidden && state.layer !== "letters") drawKeys() // (the emoji as they stand now: they may have come while a key was held)
		watchOutside(true)
		if (drag) drag = null
		settleBack()
		refresh()
		if (panel.hidden) {
			// (Shown out of sight first, so that its slide in starts from there: `measure` lays it out.)
			panel.hidden = false
			slideTo(true)
		} else if (!slide.up) slideTo(true)
	})
}

// The box lost the focus: the keyboard goes, unless the focus came back to a box meanwhile.
function hide(hooks, now = false) {
	if (shown !== hooks) return
	const dragged = dragSlide && dragSlide.hooks === hooks ? dragSlide : null
	if (dragged) dragSlide = null
	const go = () => {
		if (shown !== hooks || (!now && !dragged && document.activeElement === hooks.editor)) return
		shown = null
		for (const press of presses.values()) release(press)
		presses.clear()
		if (grip) endGrip(false)
		stopRepeat()
		for (const target of [strip, catStrip]) {
			if (!target) continue
			stopGlide(target)
			placeStrip(target, Math.round(target.pos))
			settled(target)
		}
		watchOutside(false)
		drag = null
		if (panel && !panel.hidden) {
			if (!dragged) settleBack()
			slideTo(false, dragged ? dragged.ms : null)
		} else setInset(0)
	}
	if (now || dragged) go()
	else requestAnimationFrame(go)
}

// Whether a point is in the keyboard's band: from its top to the screen's bottom, edge to edge, its margins beside and
// under it included (a finger that misses a key by a little lands there). Only where the keyboard shows: what lies
// over it (the sidebar, which comes in over it at its whole height, a dialog, a menu) takes its own taps, so that its
// controls (the settings' button at the sidebar's foot) always answer.
function inBand(x, y) {
	if (!shown || !panel || panel.hidden) return false
	const rect = panel.getBoundingClientRect()
	if (y < rect.top) return false
	return !covered(x, y, rect)
}

// Whether something lies over the keyboard where a finger came down beside or on it: what is on top at the keyboard's
// nearest point is not the keyboard.
function covered(x, y, rect = panel.getBoundingClientRect()) {
	if (typeof document.elementFromPoint !== "function") return false
	const nearX = Math.min(Math.max(x, rect.left + 1), Math.max(rect.left + 1, rect.right - 1))
	const nearY = Math.min(Math.max(y, rect.top + 1), Math.max(rect.top + 1, rect.bottom - 1))
	const top = document.elementFromPoint(nearX, nearY)
	return Boolean(top) && !panel.contains(top) && !parts.pull?.contains(top)
}

// A finger down in the keyboard's band, outside its glass pane: takes no focus from the box, and when it lands in the
// close outer margin around the keys (a thumb near the phone's left, right or bottom edge) forwards straight to the
// nearest outer key so edge taps never die silently.
function onBandDown(event) {
	if (!event.cancelable || panel?.contains(event.target)) return
	const point = event.touches?.[0] ?? event
	if (!inBand(point.clientX, point.clientY)) return
	event.preventDefault()
	if (event.type === "pointerdown" && typeof event.pointerId === "number") {
		const rect = panel.getBoundingClientRect()
		if (
			rect.width > 0 &&
			rect.height > 0 &&
			event.clientX >= rect.left - EDGE_REACH_PX &&
			event.clientX <= rect.right + EDGE_REACH_PX &&
			event.clientY >= rect.top &&
			event.clientY <= rect.bottom + EDGE_REACH_PX
		) {
			onKeyDown(event)
		}
	}
}

// The keyboard goes only when its person puts it away (its bar), never for a tap elsewhere: a control tapped outside it
// and the box (a voice message's transcript button, a link, a menu's entry) does what it does, and takes no focus from
// what the keyboard types into, which a browser gives it as its press begins (its `mousedown`); what is typed into
// takes the focus, and the keyboard types there. (Put away under a control as it was pressed, the page moved as the
// keyboard went, and the control's own doing was undone: a transcript's menu shown, then closed by that move.)
// A press anywhere else (a control, a message, the page's background) takes no focus from it either: only another
// field of text takes the focus, and the keyboard types there.
function onOutsideMouseDown(event) {
	if (!shown || !event.cancelable || panel?.contains(event.target) || shown.root.contains(event.target)) return
	const target = event.target
	// (Another field, another message box (it takes the keyboard over), a terminal, a label, a choice or something
	// dragged keeps its press: only what would take the focus away for nothing loses it.)
	if (target?.closest?.(FIELDS) || target?.closest?.('.pbx-editor, .xterm, label, select, [draggable="true"]')) return
	event.preventDefault()
}

let watching = false
function watchOutside(on) {
	if (on === watching) return
	watching = on
	const method = on ? "addEventListener" : "removeEventListener"
	document[method]("mousedown", onOutsideMouseDown, true)
	for (const type of ["pointerdown", "mousedown", "touchstart"]) document[method](type, onBandDown, {capture: true, passive: false})
	document[method]("pointerup", onPageUp, true)
	document[method]("pointercancel", onPageUp, true)
	document[method]("touchend", onTouchEnd, true)
	document[method]("touchcancel", onTouchEnd, true)
	document[method]("selectionchange", afterEdit)
	window[method]("resize", onResize)
}

// The window changed (a phone turned): the keyboard's room is told again, once it stands still.
function onResize() {
	remeasure()
	if (!shown || !panel || panel.hidden || !slide.up || slide.timer) return
	const room = measure()
	if (room === slide.room) return
	slide.room = room
	document.documentElement.style.setProperty("--own-keyboard", `${room}px`)
	setInset(room)
}

// ---- Fields: every field of text in the app ------------------------------------------------------------------------
//
// Besides the message box, every field of text of the page (an input of text, a search, an address, a number, a
// password, a text area, a text one edits in place such as a voice message's transcript, or a terminal) types with this
// keyboard on a touch screen, never with the system's (unless a keyboard plugged in types): it asks the browser for none
// (`inputmode="none"`, set as it comes into the page, so that the system's never shows even for a moment), and the
// keyboard comes as it takes the focus and goes as it loses it (or leaves the page). Only a field marked
// `data-system-keyboard` keeps the system's. A terminal gets what each key sends (`polybiusType`, set by terminal.rs). It
// types into the field as a person would (the browser's `input` event follows each change, so the page sees it); new line presses
// Enter (the field's form is sent, unless the page took the key), tab goes to the next field, and the bar above the
// keyboard sends the field's form. A field whose words start no sentence (`autocapitalize="off"`, an input unless it
// says otherwise, an address, a password) gets no capital by itself and no ". " from two spaces.
//
// The page makes room for the keyboard: a dialog rises above it (keyboard.css), the keyboard then lying over the
// dialog's veil (`data-raised`); elsewhere the field's scroller leaves room under its content (`data-keyboard-room`, on
// the sign-up page for good, else while the keyboard serves the field), and the field stays in view above it.

const FIELDS = [
	"input:not([type])",
	'input[type="text"]',
	'input[type="search"]',
	'input[type="email"]',
	'input[type="url"]',
	'input[type="tel"]',
	'input[type="password"]',
	'input[type="number"]',
	"textarea",
	// (The message box's own text goes through the box: `show(hooks)`.)
	'[contenteditable]:not([contenteditable="false"]):not(.pbx-editor)',
].join(", ")
const KEPT = "[data-system-keyboard]"
const SET_MODE = "data-pkb-inputmode" // (the field's own `inputmode`, while the keyboard's stands in its place)
const fieldHooks = new WeakMap()
let fieldWatch = null

// Whether `node` is a field this keyboard types into now.
const ownField = (node) => askable(node) && !node.readOnly && !node.disabled && wanted()

// Whether `node` is a field of text that asks for this keyboard (whether or not it can be typed into now).
const askable = (node) => Boolean(node?.matches?.(FIELDS)) && !node.closest?.(KEPT)

// Every field that asks for it asks the browser for no keyboard of its own while this device asks for this one (and
// those that come later, as they come); else they have the system's again.
function applyFields() {
	if (typeof document.querySelectorAll !== "function") return
	const on = wanted()
	const mark = (field) => {
		if (!askable(field)) return
		if (!field.hasAttribute(SET_MODE)) field.setAttribute(SET_MODE, field.getAttribute("inputmode") ?? "")
		field.setAttribute("inputmode", "none")
	}
	if (on) {
		for (const field of document.querySelectorAll(FIELDS)) mark(field)
		if (!fieldWatch && typeof MutationObserver === "function" && document.body) {
			fieldWatch = new MutationObserver((records) => {
				// (The field typed into left the page, its dialog closed: the keyboard goes with it.)
				if (shown?.field && !shown.editor.isConnected) hide(shown, true)
				for (const record of records) {
					for (const node of record.addedNodes) {
						if (node.nodeType !== 1) continue
						if (node.matches(FIELDS)) mark(node)
						for (const field of node.querySelectorAll(FIELDS)) mark(field)
					}
				}
			})
			fieldWatch.observe(document.body, {childList: true, subtree: true})
		}
	} else {
		fieldWatch?.disconnect()
		fieldWatch = null
		for (const field of document.querySelectorAll(`[${SET_MODE}]`)) {
			const own = field.getAttribute(SET_MODE)
			if (own) field.setAttribute("inputmode", own)
			else field.removeAttribute("inputmode")
			field.removeAttribute(SET_MODE)
		}
	}
}

// The characters before `at` that one delete takes: the last character as a person sees it (an emoji of several code
// points, a letter and its accent), or (`byWord`) the last word and the spaces after it.
function deleteFrom(text, at, byWord) {
	if (at <= 0) return 0
	const before = text.slice(0, at)
	if (byWord) return before.replace(/[^\s]*\s*$/u, "").length
	if (typeof Intl !== "undefined" && typeof Intl.Segmenter === "function") {
		let last = 0
		for (const {index} of new Intl.Segmenter(undefined, {granularity: "grapheme"}).segment(before)) last = index
		return last
	}
	const code = before.codePointAt(at - 2)
	return at - (at >= 2 && code > 0xffff ? 2 : 1)
}

// Whether a field's words start sentences (a capital by itself, ". " from two spaces): as it says, a text area's by
// default; never an address's or a password's.
function capitalizes(field) {
	if (["email", "url", "password"].includes(field.type)) return false
	const given = (field.getAttribute("autocapitalize") ?? (field.tagName === "TEXTAREA" ? "sentences" : "off")).toLowerCase()
	return !["off", "none"].includes(given)
}

// What the keyboard needs of a field (the same as of the message box: see the top of this file).
function hooksOf(field) {
	let hooks = fieldHooks.get(field)
	if (hooks) return hooks
	if (field.closest?.(".xterm") || field.isContentEditable) {
		hooks = field.closest?.(".xterm") ? terminalHooks(field) : editableHooks(field)
		fieldHooks.set(field, hooks)
		return hooks
	}
	const span = () => {
		const end = field.value.length
		try {
			const start = field.selectionStart ?? end
			return [start, field.selectionEnd ?? start]
		} catch {
			return [end, end]
		}
	}
	// `text` in place of the field's characters from `start` to `end`, the caret after it; then the page told.
	const put = (start, end, text) => {
		const multiline = field.tagName === "TEXTAREA"
		let words = multiline ? text : text.replace(/[\r\n]+/g, " ")
		const room = field.maxLength > 0 ? field.maxLength - (field.value.length - (end - start)) : Infinity
		if ([...words].length > room) words = [...words].slice(0, Math.max(0, room)).join("")
		if (!words && start === end) return
		try {
			field.setRangeText(words, start, end, "end")
		} catch {
			// (A field that keeps no caret, an address's: its characters written anew, the caret at its end.)
			field.value = field.value.slice(0, start) + words + field.value.slice(end)
		}
		const init = {bubbles: true, inputType: words ? "insertText" : "deleteContentBackward", data: words || null}
		if (typeof InputEvent === "function") field.dispatchEvent(new InputEvent("input", init))
		else if (typeof Event === "function") field.dispatchEvent(new Event("input", {bubbles: true}))
	}
	hooks = {
		root: field,
		editor: field,
		field: true,
		text() {
			const [start, end] = span()
			return {before: field.value.slice(0, start), after: field.value.slice(end), code: !capitalizes(field)}
		},
		insert(text) {
			const [start, end] = span()
			put(start, end, text)
		},
		backspace(byWord) {
			const [start, end] = span()
			if (start !== end) put(start, end, "")
			else if (start > 0) put(deleteFrom(field.value, start, byWord), start, "")
		},
		enter() {
			const init = {key: "Enter", code: "Enter", bubbles: true, cancelable: true}
			const pressed = typeof KeyboardEvent !== "function" || field.dispatchEvent(new KeyboardEvent("keydown", init))
			if (!pressed) return
			if (field.tagName === "TEXTAREA") hooks.insert("\n")
			else if (field.form) field.form.requestSubmit()
		},
		tab() {
			const all = [...document.querySelectorAll(FIELDS)].filter((each) => !each.disabled && !each.readOnly && each.offsetParent !== null)
			const next = all[all.indexOf(field) + 1]
			if (next) next.focus()
			else field.blur()
		},
		replace(before, after, text) {
			const [start, end] = span()
			put(Math.max(0, start - before), Math.min(field.value.length, end + after), text)
		},
		move(steps) {
			const [start] = span()
			const to = clampTo(start + steps, 0, field.value.length)
			if (to === start) return false
			try {
				field.setSelectionRange(to, to)
				return true
			} catch {
				return false
			}
		},
		blur() {
			field.blur()
		},
		ready: () => Boolean(field.form),
		send() {
			field.form?.requestSubmit()
		},
	}
	fieldHooks.set(field, hooks)
	return hooks
}

// What the keyboard needs of a terminal: each key is what a terminal's keyboard sends (`polybiusType`, terminal.rs),
// and the shell keeps the text. Its words start no sentence.
function terminalHooks(field) {
	const type = (data) => field.polybiusType?.(data)
	return {
		root: field,
		editor: field,
		field: true,
		text: () => ({before: "", after: "", code: true}),
		insert: (text) => type(text.replace(/\r?\n/g, "\r")),
		backspace: (byWord) => type(byWord ? "\x17" : "\x7f"),
		enter: () => type("\r"),
		tab: () => type("\t"),
		replace: (before, _after, text) => type("\x7f".repeat(before) + text),
		move(steps) {
			if (!steps) return false
			type((steps > 0 ? "\x1b[C" : "\x1b[D").repeat(Math.abs(steps)))
			return true
		},
		blur: () => field.blur(),
		ready: () => false,
		send() {},
	}
}

// What the keyboard needs of a text edited in place (a voice message's transcript): its plain text, as one piece.
function editableHooks(field) {
	const words = () => field.textContent
	const offset = (node, at) => {
		const before = document.createRange()
		before.selectNodeContents(field)
		before.setEnd(node, at)
		return before.toString().length
	}
	const span = () => {
		const end = words().length
		const selection = getSelection()
		if (!selection?.rangeCount || !field.contains(selection.anchorNode)) return [end, end]
		const range = selection.getRangeAt(0)
		return [offset(range.startContainer, range.startOffset), offset(range.endContainer, range.endOffset)]
	}
	// The caret at `at`, kept in sight in what scrolls the text (clear of a header over its top).
	const place = (at) => {
		const node = field.firstChild
		const selection = getSelection()
		if (node?.nodeType === 3) selection?.collapse(node, Math.min(at, node.length))
		else selection?.collapse(field, 0)
		const scroller = field.parentElement
		if (!scroller) return
		if (at >= words().length) {
			scroller.scrollTop = scroller.scrollHeight
			return
		}
		const caret = selection?.rangeCount ? selection.getRangeAt(0).getBoundingClientRect() : null
		if (!caret?.height) return
		const box = scroller.getBoundingClientRect()
		const margin = 40
		if (caret.bottom > box.bottom - margin) scroller.scrollTop += caret.bottom - box.bottom + margin
		else if (caret.top < box.top + margin) scroller.scrollTop -= box.top + margin - caret.top
	}
	const put = (start, end, text) => {
		if (!text && start === end) return
		const now = words()
		const next = now.slice(0, start) + text + now.slice(end)
		field.textContent = next
		// (A last new line shows as a line only with something after it.)
		if (next.endsWith("\n")) field.append(document.createElement("br"))
		place(start + text.length)
		const init = {bubbles: true, inputType: text ? "insertText" : "deleteContentBackward", data: text || null}
		field.dispatchEvent(new InputEvent("input", init))
	}
	const hooks = {
		root: field,
		editor: field,
		field: true,
		text() {
			const [start, end] = span()
			const now = words()
			return {before: now.slice(0, start), after: now.slice(end), code: false}
		},
		insert(text) {
			const [start, end] = span()
			put(start, end, text)
		},
		backspace(byWord) {
			const [start, end] = span()
			if (start !== end) put(start, end, "")
			else if (start > 0) put(deleteFrom(words(), start, byWord), start, "")
		},
		enter() {
			const init = {key: "Enter", code: "Enter", bubbles: true, cancelable: true}
			if (field.dispatchEvent(new KeyboardEvent("keydown", init))) hooks.insert("\n")
		},
		tab() {
			hooks.insert("\t")
		},
		replace(before, after, text) {
			const [start, end] = span()
			put(Math.max(0, start - before), Math.min(words().length, end + after), text)
		},
		move(steps) {
			field.normalize()
			const [start] = span()
			const to = clampTo(start + steps, 0, words().length)
			if (to === start) return false
			place(to)
			return true
		},
		blur() {
			field.blur()
		},
		ready: () => false,
		send() {},
	}
	return hooks
}

// A field took the focus: the keyboard types into it, and the field stays in view above it once it is up.
function onFieldFocus(event) {
	const field = event.target
	if (!ownField(field)) return
	// (Marked now if it came in some other way.)
	if (field.getAttribute("inputmode") !== "none") {
		field.setAttribute(SET_MODE, field.getAttribute("inputmode") ?? "")
		field.setAttribute("inputmode", "none")
	}
	show(hooksOf(field))
	// (A terminal is fitted above the keyboard instead: keyboard.css.)
	if (field.closest?.(".xterm")) {
		makeRoom(null)
		return
	}
	// (A field over the message box, a voice message's transcript in its menu, rises onto the keyboard with the box:
	// no room under it, which left a keyboard's height of nothing under the transcript, and nothing to scroll.)
	if (field.closest?.(".pbx")) {
		makeRoom(null)
		return
	}
	makeRoom(field)
	setTimeout(() => {
		if (shown?.editor === field && typeof field.scrollIntoView === "function") field.scrollIntoView({block: "nearest", behavior: "smooth"})
	}, slideMs() + 60)
}

// The scroller the keyboard gave room under its content, while it serves a field there.
let roomed = null

// Room under the scroller holding `field` (`null`: none any more), unless a dialog holds it (the dialog rises instead)
// or the page keeps room there for good.
function makeRoom(field) {
	let scroller = null
	if (field && !field.closest?.(DIALOGS) && typeof getComputedStyle === "function") {
		for (let node = field.parentElement; node && node !== document.body; node = node.parentElement) {
			if (/(auto|scroll)/.test(getComputedStyle(node).overflowY)) {
				scroller = node
				break
			}
		}
	}
	if (scroller?.hasAttribute("data-keyboard-room") && scroller.getAttribute("data-keyboard-room") !== "auto") scroller = null
	if (scroller === roomed) return
	if (roomed) roomed.removeAttribute("data-keyboard-room")
	roomed = scroller
	if (roomed) roomed.setAttribute("data-keyboard-room", "auto")
}

function onFieldBlur(event) {
	const hooks = fieldHooks.get(event.target)
	if (hooks) hide(hooks)
}

if (typeof document.addEventListener === "function") {
	document.addEventListener("focusin", onFieldFocus, true)
	document.addEventListener("focusout", onFieldBlur, true)
}

// The settings changed (keyboard.rs): the boxes and the fields ask for this keyboard or the system's again, and it shows anew.
window.addEventListener(CHANGED, () => {
	settings = prefs()
	prepare()
	applyFields()
	if (shown && !wanted()) hide(shown, true)
	else if (shown) {
		const hooks = shown
		shown = null
		show(hooks)
	}
})

// The box's text changed by itself (a message sent, a draft put back): Shift follows, at the next frame.
function changed(hooks) {
	if (shown === hooks) afterEdit()
}

window.polybiusKeyboard = {wanted, show, hide, changed}
// (Boxes mounted before this script ran take it up now; the keyboard is made ahead if this device asks for it.)
window.dispatchEvent(new CustomEvent(CHANGED))
