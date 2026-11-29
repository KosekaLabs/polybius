// Headless checks of the message box's text logic: node crates/web/tests/prompt/prompt.test.mjs [path to prompt.js]
import assert from "node:assert/strict"
import {fileURLToPath} from "node:url"
import {load} from "./load.mjs"
import {FakeElement} from "./fakedom.mjs"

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
		console.error(`FAIL ${name}\n  ${error.message.split("\n").join("\n  ")}`)
	}
}

const fileOf = (n) => ({key: `k${n}`, name: `f${n}.png`, mime: "image/png", size: 10, kind: "image", url: ""})

// An editor showing `text` with a file for each OBJECT character.
function show(text) {
	const files = [...text].filter((c) => c === O).map((_, i) => fileOf(i))
	const model = P.normalise({text, files})
	const editor = new FakeElement("div")
	editor.className = "pbx-editor"
	const tree = P.layoutOf(model.text, model.files)
	editor.replaceChildren()
	const fragment = new FakeElement("div")
	P.buildTree(tree, fragment, new Map(), new Map())
	editor.append(...fragment.childNodes.slice())
	return {editor, model, tree}
}

const show1 = (text) => JSON.stringify(text.replaceAll(O, "[F]"))

const SAMPLES = [
	"",
	"hello",
	"para one\n\npara two",
	"a\n\n\nb",
	"\nstarts empty",
	"ends empty\n",
	"ends two empty\n\n",
	`${O}`,
	`${O}after`,
	`${O}${O}`,
	`${O}${O}${O} three`,
	`before${O}`,
	`a${O}b${O}c`,
	`line\n${O}`,
	`line\n${O}\nnext`,
	`line\n${O}${O}\n\n${O}`,
	`**bold**${O}`,
	`${O}**bold**`,
	`*${O}*`,
	`> quote ${O}\n> ${O}`,
	"- item\n- item two",
	"```\ncode\n\nmore\n```\n\nafter",
	`\`\`\`\n${O}\n\`\`\`\n${O}`,
	`@claude ${O} hi`,
	`emoji 👍🏽 ${O} é`,
	`${O}\n\n${O}`,
	"\n\n",
]

for (const text of SAMPLES) {
	test(`round trip ${show1(text)}`, () => {
		const {editor, model, tree} = show(text)
		const state = P.scanEditor(editor)
		assert.equal(state.text, model.text)
		assert.equal(state.files.length, model.files.length)
		state.files.forEach((f, i) => assert.equal(f, model.files[i]))
		assert.equal(P.domPrint(editor), P.treePrint(tree), "the screen matches its layout (no endless redraw)")
	})

	test(`anchors ${show1(text)}`, () => {
		const {editor, model} = show(text)
		const state = P.scanEditor(editor)
		const anchors = state.items.filter((item) => item.kind === "text" && item.anchor)
		let expected = 0
		const t = model.text
		for (let i = 0; i < t.length; i++) {
			if (t[i] !== O) continue
			if (i === 0 || t[i - 1] === "\n" || t[i - 1] === O) expected++
			if (i === t.length - 1) expected++
		}
		assert.equal(anchors.length, expected)
		for (const anchor of anchors) assert.equal(anchor.len, 0)
	})

	test(`offsets and places agree ${show1(text)}`, () => {
		const {editor, model} = show(text)
		const state = P.scanEditor(editor)
		for (let offset = 0; offset <= model.text.length; offset++) {
			const point = P.pointIn(editor, state, offset)
			assert.equal(P.offsetIn(editor, state, point.node, point.offset), offset, `offset ${offset}`)
			const besideChip = model.text[offset] === O || model.text[offset - 1] === O
			if (besideChip) assert.ok(P.inOwnText(point.node), `offset ${offset} beside a chip is in text`)
		}
	})

	test(`typing lands where the caret is ${show1(text)}`, () => {
		const length = show(text).model.text.length
		for (let offset = 0; offset <= length; offset++) {
			const {editor, model} = show(text)
			const state = P.scanEditor(editor)
			const point = P.pointIn(editor, state, offset)
			if (point.node.nodeType !== 3) {
				// Only an empty editor (or the empty last line) has no text to type into: the browser makes it.
				assert.ok(model.text === "" || model.text[offset - 1] === "\n", `offset ${offset} has text to type into`)
				continue
			}
			point.node.data = point.node.data.slice(0, point.offset) + "x" + point.node.data.slice(point.offset)
			const typed = P.scanEditor(editor)
			assert.equal(typed.text, model.text.slice(0, offset) + "x" + model.text.slice(offset), `typed at ${offset}`)
			// What was typed into an anchor is drawn again without it.
			const redrawn = P.layoutOf(typed.text, typed.files)
			if (point.node.parentElement?.classList.contains("pbx-anchor"))
				assert.notEqual(P.domPrint(editor), P.treePrint(redrawn), "an anchor typed into is drawn again")
		}
	})
}

test("places inside an anchor and between elements read as the chip's side", () => {
	const {editor} = show(`${O}${O}`)
	const state = P.scanEditor(editor)
	const [first, chip1, middle, chip2, last] = editor.childNodes
	assert.equal(first.className, "pbx-anchor")
	assert.ok(chip1.classList.contains("pbx-chip"))
	assert.equal(middle.className, "pbx-anchor")
	assert.ok(chip2.classList.contains("pbx-chip"))
	assert.equal(last.className, "pbx-anchor")
	assert.equal(P.offsetIn(editor, state, first.firstChild, 0), 0)
	assert.equal(P.offsetIn(editor, state, first.firstChild, 1), 0)
	assert.equal(P.offsetIn(editor, state, editor, 0), 0)
	assert.equal(P.offsetIn(editor, state, editor, 1), 0)
	assert.equal(P.offsetIn(editor, state, editor, 2), 1)
	assert.equal(P.offsetIn(editor, state, middle.firstChild, 1), 1)
	assert.equal(P.offsetIn(editor, state, editor, 4), 2)
	assert.equal(P.offsetIn(editor, state, last.firstChild, 1), 2)
	assert.equal(P.offsetIn(editor, state, editor, 5), 2)
})

test("an anchor the browser emptied reads the same", () => {
	const {editor, model} = show(`${O}x`)
	editor.firstChild.firstChild.data = ""
	assert.equal(P.scanEditor(editor).text, model.text)
})

test("a stray zero-width space outside an anchor is kept", () => {
	const {editor} = show("a​b")
	assert.equal(P.scanEditor(editor).text, "a​b")
})

test("one character at a time", () => {
	const t = `a${O}👍🏽é\n${O}`
	const stops = [0]
	for (let at = 0; at < t.length;) stops.push((at = P.nextStop(t, at)))
	assert.deepEqual(stops, [0, 1, 2, 2 + "👍🏽".length, 3 + "👍🏽".length, 4 + "👍🏽".length, 5 + "👍🏽".length])
	const back = [t.length]
	for (let at = t.length; at > 0;) back.push((at = P.previousStop(t, at)))
	assert.deepEqual(back, stops.slice().reverse())
	// An accent right after a chip: the chip stays one stop of its own.
	const accent = `${O}́a`
	assert.equal(P.previousStop(accent, 2), 1)
	assert.equal(P.previousStop(accent, 1), 0)
})

test("one word at a time", () => {
	const t = `hello, ${O}${O} wide world\nnext`
	assert.equal(P.wordBefore(t, t.length), t.length - 4)
	assert.equal(P.wordBefore(t, t.indexOf("next")), t.indexOf("world"))
	assert.equal(P.wordBefore(t, t.indexOf(" wide")), t.indexOf(O) + 1)
	assert.equal(P.wordBefore(t, t.indexOf(O) + 1), t.indexOf(O))
	assert.equal(P.wordBefore(t, t.indexOf(O)), t.indexOf(","))
	assert.equal(P.wordAfter(t, 0, true), 5)
	assert.equal(P.wordAfter(t, 5, true), 6)
	assert.equal(P.wordAfter(t, 6, true), t.indexOf(O) + 1)
	assert.equal(P.wordAfter(t, 0, false), 5)
	assert.equal(P.wordAfter(t, 6, false), t.indexOf(O))
	assert.equal(P.wordAfter(t, t.indexOf(O) + 1, false), t.indexOf(O) + 2 + 1)
	assert.equal(P.wordAfter(t, t.indexOf("world"), false), t.indexOf("next"))
})

test("the word a double tap selects in a transcript: that word only, never what follows it", () => {
	const t = "Bonjour, c'est l'été ici."
	const word = (at) => t.slice(...P.wordAround(t, at))
	assert.equal(word(0), "Bonjour")
	assert.equal(word(3), "Bonjour")
	assert.equal(word(7), "Bonjour")
	assert.equal(word(t.indexOf("ici") + 1), "ici")
	assert.equal(word(t.indexOf("été") + 1).endsWith("été"), true)
	assert.deepEqual([...P.wordAround("a  b", 2)], [2, 2])
	assert.deepEqual([...P.wordAround("", 0)], [0, 0])
})

test("lines of the text", () => {
	const t = "\nab\n\ncd"
	assert.equal(P.lineStartOf(t, 0), 0)
	assert.equal(P.lineStartOf(t, 1), 1)
	assert.equal(P.lineStartOf(t, 3), 1)
	assert.equal(P.lineStartOf(t, 4), 4)
	assert.equal(P.lineEndOf(t, 1), 3)
	assert.equal(P.lineEndOf(t, 5), t.length)
})

test("Apple's systems are told apart", () => {
	assert.equal(load(file, "MacIntel").APPLE, true)
	assert.equal(P.APPLE, false)
})

console.log(`${checks} passed, ${failures} failed`)
process.exit(failures ? 1 : 0)
