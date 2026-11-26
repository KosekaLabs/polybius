// Headless checks of the notes' editor's Markdown, in and out (public/notes/editor.js): a note's text read as lines and
// written back as it was, and what the editor's lines write. node crates/web/tests/prompt/note-editor.test.mjs
import assert from "node:assert/strict"
import {parseText, writeText, parseInline, writeInline, readLooks} from "../../public/notes/editor.js"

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

const round = (text) => writeText(parseText(text))

test("a plain note comes back as it was, line by line", () => {
	for (const text of ["Ligne 1\nLigne 2\n\nLigne 4", "", "Une seule ligne", "a\n\n\nb"]) assert.equal(round(text), text)
})

test("headings, lists, tasks and places come back as they were", () => {
	const text = "# Titre\n## {align=center} Sous-titre\ntexte\n\n- un\n  - deux\n1. a\n2. b\n- [ ] faire\n- [x] fait\n\n{indent=2} loin"
	assert.equal(round(text), text)
	const blocks = parseText(text)
	assert.deepEqual(blocks.map((b) => b.kind), ["h1", "h2", "p", "ul", "ul", "ol", "ol", "check", "check", "p"])
	assert.equal(blocks[1].align, "center")
	assert.equal(blocks[4].level, 1)
	assert.equal(blocks[8].checked, true)
	assert.equal(blocks[9].level, 2)
})

test("bold, italic and strikethrough as Markdown's own where they stand clear, in braces where they cannot", () => {
	const runs = parseInline("a **gras** et *penché* et ~~barré~~ fin")
	assert.deepEqual(runs.map((r) => [r.text, r.b, r.i, r.s]), [
		["a ", false, false, false],
		["gras", true, false, false],
		[" et ", false, false, false],
		["penché", false, true, false],
		[" et ", false, false, false],
		["barré", false, false, true],
		[" fin", false, false, false],
	])
	assert.equal(writeInline(runs), "a **gras** et *penché* et ~~barré~~ fin")
	// Inside a word, or right beside other looks: braces.
	const inside = [{text: "mot"}, {text: "ié", b: true}]
	assert.equal(writeInline(inside), "mot[ié]{b}")
	assert.deepEqual(parseInline("mot[ié]{b}").map((r) => [r.text, r.b]), [["mot", false], ["ié", true]])
	const beside = [{text: "gras", b: true}, {text: "penché", i: true}]
	assert.equal(writeInline(beside), "[gras]{b}[penché]{i}")
})

test("underline, colours, highlights and sizes in braces, read back the same", () => {
	const runs = [{text: "Rouge souligné", u: true, color: "red"}, {text: " et "}, {text: "grand", size: 24, mark: "yellow", b: true}]
	const written = writeInline(runs)
	assert.equal(written, "[Rouge souligné]{u color=red} et **[grand]{mark=yellow size=24}**")
	const back = parseInline(written)
	assert.deepEqual(back.map((r) => [r.text, r.u, r.color, r.b, r.mark, r.size]), [
		["Rouge souligné", true, "red", false, "", 0],
		[" et ", false, "", false, "", 0],
		["grand", false, "", true, "yellow", 24],
	])
	assert.equal(readLooks("u colour=red"), null)
})

test("what Markdown would read is escaped, and reads back as typed", () => {
	for (const words of ["2 * 3 = 6", "a_b_c", "[pas un lien]{x}", "# pas un titre", "- pas une liste", "1. non", "{align=center} non", "`code`"]) {
		const text = writeText(parseText("x").map(() => ({kind: "p", level: 0, align: "", checked: false, runs: [{text: words}]})))
		const back = parseText(text)[0]
		assert.equal(back.kind, "p", text)
		assert.equal(back.runs.map((r) => r.text).join(""), words, text)
	}
	// A lone star stays a star.
	assert.deepEqual(parseInline("2 * 3").map((r) => r.text), ["2 * 3"])
})

test("a list and text are kept apart by an empty line, which reads back as nothing", () => {
	const blocks = [
		{kind: "p", level: 0, runs: [{text: "Courses"}]},
		{kind: "ul", level: 0, runs: [{text: "pain"}]},
		{kind: "p", level: 0, runs: [{text: "fin"}]},
	]
	const text = writeText(blocks)
	assert.equal(text, "Courses\n\n- pain\n\nfin")
	assert.deepEqual(parseText(text).map((b) => b.kind), ["p", "ul", "p"])
	// Numbers count within a list and start again after it.
	const numbered = writeText([
		{kind: "ol", level: 0, runs: [{text: "a"}]},
		{kind: "ol", level: 0, runs: [{text: "b"}]},
		{kind: "p", level: 0, runs: [{text: "x"}]},
		{kind: "ol", level: 0, runs: [{text: "c"}]},
	])
	assert.equal(numbered, "1. a\n2. b\n\nx\n\n1. c")
})

console.log(`note editor: ${checks} passed, ${failures} failed`)
process.exit(failures ? 1 : 0)
