// Where the drawn caret shows on empty lines, with a fake layout: monospaced (10 px a character, 24 px a line, no wrap),
// measuring like Chromium does around a line feed: a place right after one gives two boxes (the end of the line before,
// the start of its own line), a line feed's own box comes after a zero-width box at the end of the character before.
// A second layout measures like a browser that gives line feeds no box at all.
// node crates/web/tests/prompt/caret.test.mjs [path to prompt.js]
import assert from "node:assert/strict"
import {fileURLToPath} from "node:url"
import {load} from "./load.mjs"
import {FakeElement, document, selection} from "./fakedom.mjs"

const file = process.argv[2] || fileURLToPath(new URL("../../public/prompt/prompt.js", import.meta.url))
const P = load(file)
const O = P.OBJECT
let checks = 0
let failures = 0

function test(name, body) {
	try {
		body()
		checks++
	} catch (error) {
		failures++
		console.error(`FAIL ${name}\n  ${(error.stack || error.message).split("\n").slice(0, 5).join("\n  ")}`)
	}
}

const W = 10
const LINE = 24
const rect = (line, col, width = 0, height = 16) => {
	const top = line * LINE + (LINE - height) / 2
	const left = col * W
	return {left, right: left + width, top, bottom: top + height, width, height, x: left, y: top}
}

let editor = null
let measuresLineFeeds = true

// Each text character and element of the editor, in order, with its line and column.
function layout() {
	const where = new Map() // text node -> [{line, col}] per character; element -> {line, col}
	let line = 0
	let col = 0
	const walk = (parent) => {
		for (const node of parent.childNodes) {
			if (node.nodeType === 3) {
				const places = []
				for (const char of node.data) {
					places.push({line, col, char})
					if (char === "\n") {
						line++
						col = 0
					} else if (char !== "​") col++
				}
				places.push({line, col, end: true})
				where.set(node, places)
			} else if (node.classList.contains("pbx-chip") && node.classList.contains("pbx-voice")) {
				// (A voice message stands on a line of its own.)
				if (col > 0) line++
				where.set(node, {line, col: 0})
				line++
				col = 0
			} else if (node.classList.contains("pbx-chip")) {
				where.set(node, {line, col})
				col += 3
			} else if (node.tagName === "BR") {
				where.set(node, {line, col})
				line++
				col = 0
			} else walk(node)
		}
	}
	walk(editor)
	return where
}

document.createRange = () => {
	const range = {
		start: null,
		end: null,
		setStart(node, offset) {
			this.start = {node, offset}
		},
		setEnd(node, offset) {
			this.end = {node, offset}
		},
		collapse() {
			this.end = {...this.start}
		},
		getClientRects() {
			const where = layout()
			const {node, offset} = this.start
			if (node.nodeType !== 3) return []
			const places = where.get(node)
			if (!places) return []
			const collapsed = this.end.node === node && this.end.offset === offset
			if (collapsed) {
				const here = places[offset]
				const previous = places[offset - 1]
				if (previous && previous.char === "\n") {
					if (!measuresLineFeeds) return []
					return [rect(previous.line, previous.col), rect(here.line, here.col)]
				}
				return [rect(here.line, here.col)]
			}
			const char = places[offset]
			const out = []
			if (char.char === "\n" && !measuresLineFeeds) return []
			const previous = places[offset - 1]
			if (previous && measuresLineFeeds) out.push(rect(previous.line, previous.char === "\n" ? previous.col : previous.col + 1))
			out.push(rect(char.line, char.col, char.char === "\n" || char.char === "​" ? 0 : W))
			return out
		},
	}
	return range
}

const plainBox = FakeElement.prototype.getBoundingClientRect
FakeElement.prototype.getBoundingClientRect = function () {
	if (this === editor) return {left: 0, top: 0, right: 600, bottom: 600, width: 600, height: 600}
	if (editor && editor.contains(this) && (this.classList.contains("pbx-chip") || this.tagName === "BR")) {
		const place = layout().get(this)
		if (place) return this.tagName === "BR" ? rect(place.line, place.col) : rect(place.line, place.col, 3 * W - 4, 20)
	}
	return plainBox.call(this)
}

function caretAt(text, offset) {
	text = text.replaceAll("@F", O)
	const voice = text.includes("@V")
	text = text.replaceAll("@V", O)
	const files = [...text]
		.filter((c) => c === O)
		.map((_, i) => (voice ? {key: `k${i}`, name: "voice.m4a", mime: "audio/mp4", voice_ms: 30_000} : {key: `k${i}`, name: "a.png", mime: "image/png"}))
	const host = new FakeElement("div")
	P.window.polybiusPrompt.mount(host, {initial: {text, files}})
	editor = host.querySelector(".pbx-editor")
	const caret = host.querySelector(".pbx-caret")
	editor.focus()
	const point = P.pointIn(editor, P.scanEditor(editor), offset)
	selection.collapse(point.node, point.offset)
	for (const frame of P.frames.splice(0)) frame()
	document.dispatch("selectionchange")
	for (const frame of P.frames.splice(0)) frame()
	const transform = caret.style.getPropertyValue("transform") || caret.style.transform
	const [, x, y] = /translate\(([-\d.]+)px, ([-\d.]+)px\)/.exec(transform) || []
	assert.ok(caret.hasAttribute("data-shown"), "the caret shows")
	const height = parseFloat(caret.style.height)
	return {x: Number(x) + 1, line: Math.floor((Number(y) + height / 2) / LINE)}
}

for (const lineFeeds of [true, false]) {
	measuresLineFeeds = lineFeeds
	const how = lineFeeds ? "(boxes on both sides of a line feed)" : "(no box for a line feed)"

	test(`clicking the empty line between two paragraphs ${how}`, () => {
		assert.deepEqual(caretAt("para one\n\npara two", 9), {x: 0, line: 1})
	})

	test(`two empty lines ${how}`, () => {
		assert.deepEqual(caretAt("a\n\n\nb", 2), {x: 0, line: 1})
		assert.deepEqual(caretAt("a\n\n\nb", 3), {x: 0, line: 2})
	})

	test(`an empty first line ${how}`, () => {
		assert.deepEqual(caretAt("\nb", 0), {x: 0, line: 0})
	})

	test(`the empty last line ${how}`, () => {
		assert.deepEqual(caretAt("a\n", 2), {x: 0, line: 1})
		assert.deepEqual(caretAt("a\n\n", 3), {x: 0, line: 2})
	})

	test(`an empty line after a line ending with a chip ${how}`, () => {
		assert.deepEqual(caretAt("x@F\n\ny", 3), {x: 0, line: 1})
		assert.deepEqual(caretAt("x@F\n\ny", 4), {x: 0, line: 2})
	})

	test(`the ends of words keep their place ${how}`, () => {
		assert.deepEqual(caretAt("ab\n\ncd", 2), {x: 20, line: 0})
		assert.deepEqual(caretAt("ab\n\ncd", 4), {x: 0, line: 2})
	})

	// (2026-12-04, on a phone: typing at the end of a line with voice messages below it, the caret stood on
	// the first of them, a line too low.)
	test(`at the end of a line, voice messages on the lines below ${how}`, () => {
		assert.deepEqual(caretAt("Fix it now@V@V", 10), {x: 100, line: 0})
	})

	// (And the other way round: right after a voice message, its text's first word on the line below, the caret
	// stands before that word, where the typing goes, not at the message's right.)
	test(`right after a voice message, words on the line below ${how}`, () => {
		assert.deepEqual(caretAt("@Vabc", 1), {x: 0, line: 1})
	})

	// (A chip on the caret's own line keeps the caret just before it, as before that fix.)
	test(`before a chip on the same line ${how}`, () => {
		const spot = caretAt("ab@F", 2)
		assert.equal(spot.line, 0)
		assert.ok(spot.x >= 18 && spot.x <= 24, `just before the chip (${spot.x})`)
	})

	test(`beside a chip starting the text ${how}`, () => {
		const spot = caretAt("@Fab", 0)
		assert.equal(spot.line, 0)
		assert.ok(spot.x <= 0 && spot.x > -3, `at the chip's left (${spot.x})`)
	})
}

// The caret's own reads of the layout (where it is, the text scrolled to it, the drawn caret placed) are done once a
// frame, whatever asks for them in it: the selection moved again and again, then the box grown to the line a key added.
test("the caret reads the layout once a frame", () => {
	measuresLineFeeds = true
	caretAt("hello there", 5)
	const observer = P.observers.at(-1)
	const root = editor.closest(".pbx")
	// (As an observer does once it begins to watch: the box laid out at its first sizes.)
	observer.callback([])
	let reads = 0
	const counted = FakeElement.prototype.getBoundingClientRect
	FakeElement.prototype.getBoundingClientRect = function () {
		if (this === editor) reads++
		return counted.call(this)
	}
	try {
		const point = P.pointIn(editor, P.scanEditor(editor), 3)
		selection.collapse(point.node, point.offset)
		for (let i = 0; i < 3; i++) document.dispatch("selectionchange")
		for (const frame of P.frames.splice(0)) frame()
		assert.equal(reads, 1, "placed once for three moves of the selection in a frame")
		// The box (and its text) at the sizes the caret was just placed against: nothing to place again.
		const size = (target, box) => ({target, borderBoxSize: [{inlineSize: box.width, blockSize: box.height}]})
		const sized = (target) => size(target, counted.call(target))
		observer.callback([sized(root), sized(editor)])
		assert.equal(reads, 1, "not placed again for the sizes it was placed against")
		// The text grown since: placed again.
		observer.callback([size(editor, {width: 600, height: 624})])
		assert.equal(reads, 2, "placed again once the text's size changed")
	} finally {
		FakeElement.prototype.getBoundingClientRect = counted
	}
})

console.log(`${checks} passed, ${failures} failed`)
process.exit(failures ? 1 : 0)
