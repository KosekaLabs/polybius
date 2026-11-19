// A mounted message box driven by synthetic events in the fake DOM: node crates/web/tests/prompt/box.test.mjs [path to prompt.js]
import assert from "node:assert/strict"
import {fileURLToPath} from "node:url"
import {load} from "./load.mjs"
import {FakeElement, FakeText, document, selection} from "./fakedom.mjs"

const file = process.argv[2] || fileURLToPath(new URL("../../public/prompt/prompt.js", import.meta.url))
let checks = 0
let failures = 0

async function test(name, body) {
	try {
		await body()
		checks++
	} catch (error) {
		failures++
		console.error(`FAIL ${name}\n  ${(error.stack || error.message).split("\n").slice(0, 6).join("\n  ")}`)
	}
}

const fileOf = (n) => ({key: `k${n}`, name: `f${n}.png`, mime: "image/png", size: 10, kind: "image", url: ""})

function mount(P, text) {
	const O = P.OBJECT
	text = text.replaceAll("@F", O)
	const files = [...text].filter((c) => c === O).map((_, i) => fileOf(i))
	const host = new FakeElement("div")
	const changes = []
	const box = P.window.polybiusPrompt.mount(host, {initial: {text, files}, onChange: (content) => changes.push(content)})
	const editor = host.querySelector(".pbx-editor")
	box.focus()
	const flush = () => {
		for (const frame of P.frames.splice(0)) frame()
	}
	const state = () => P.scanEditor(editor)
	const caret = () => {
		const s = state()
		return {
			anchor: P.offsetIn(editor, s, selection.anchorNode, selection.anchorOffset),
			focus: P.offsetIn(editor, s, selection.focusNode, selection.focusOffset),
		}
	}
	const at = () => caret().focus
	const place = (offset) => {
		const point = P.pointIn(editor, state(), offset)
		selection.collapse(point.node, point.offset)
		document.dispatch("selectionchange")
		flush()
	}
	const key = (name, mods = {}) => {
		const event = editor.dispatch("keydown", {
			key: name,
			shiftKey: false,
			ctrlKey: false,
			metaKey: false,
			altKey: false,
			isComposing: false,
			keyCode: 0,
			...mods,
		})
		document.dispatch("selectionchange")
		flush()
		return event.defaultPrevented
	}
	// What a browser does with typing it is left to do: into the text node the caret is in, else a new one there.
	const type = (data) => {
		const event = editor.dispatch("beforeinput", {inputType: "insertText", data, isComposing: false, getTargetRanges: () => []})
		if (!event.defaultPrevented) {
			let node = selection.focusNode
			let offset = selection.focusOffset
			if (node.nodeType !== 3) {
				const fresh = new FakeText("")
				node.insertBefore(fresh, node.childNodes[offset] ?? null)
				node = fresh
				offset = 0
			}
			node.data = node.data.slice(0, offset) + data + node.data.slice(offset)
			selection.collapse(node, offset + data.length)
			editor.dispatch("input", {isComposing: false})
		}
		document.dispatch("selectionchange")
		flush()
		return event.defaultPrevented
	}
	// A deletion left to the browser: one character of the text node the caret is in.
	const remove = (inputType) => {
		const event = editor.dispatch("beforeinput", {inputType, isComposing: false, getTargetRanges: () => []})
		if (!event.defaultPrevented) {
			const node = selection.focusNode
			const offset = selection.focusOffset
			assert.equal(node.nodeType, 3, `a ${inputType} left to the browser happens in text`)
			if (inputType === "deleteContentBackward") {
				assert.ok(offset > 0, "the browser deletes within the text node")
				node.data = node.data.slice(0, offset - 1) + node.data.slice(offset)
				selection.collapse(node, offset - 1)
			} else {
				assert.ok(offset < node.data.length, "the browser deletes within the text node")
				node.data = node.data.slice(0, offset) + node.data.slice(offset + 1)
			}
			editor.dispatch("input", {isComposing: false})
		}
		document.dispatch("selectionchange")
		flush()
		return event.defaultPrevented
	}
	const content = () => box.getContent().text.replaceAll(O, "@F")
	const inText = () => P.inOwnText(selection.focusNode)
	return {box, editor, at, caret, place, key, type, remove, content, inText, flush, changes}
}

const linux = load(file, "Linux x86_64")
const mac = load(file, "MacIntel")

await test("arrows cross a chip at the very start, the caret stopping on each side, and typing lands there", () => {
	const b = mount(linux, "@Fabc")
	assert.equal(b.at(), 4)
	const stops = []
	for (let i = 0; i < 5; i++) {
		b.key("ArrowLeft")
		stops.push(b.at())
	}
	assert.deepEqual(stops, [3, 2, 1, 0, 0])
	assert.ok(b.inText(), "the very start is a place in text")
	b.type("x")
	assert.equal(b.content(), "x@Fabc")
	assert.equal(b.at(), 1)
	b.key("ArrowRight")
	assert.equal(b.at(), 2)
	b.type("y")
	assert.equal(b.content(), "x@Fyabc")
})

await test("between two chips: a stop of its own, typed into", () => {
	const b = mount(linux, "ab@F@Fcd")
	const stops = []
	for (let i = 0; i < 7; i++) {
		b.key("ArrowLeft")
		stops.push(b.at())
	}
	assert.deepEqual(stops, [5, 4, 3, 2, 1, 0, 0])
	b.place(3)
	assert.ok(b.inText())
	b.type("y")
	assert.equal(b.content(), "ab@Fy@Fcd")
	const forward = []
	b.place(0)
	for (let i = 0; i < 8; i++) {
		b.key("ArrowRight")
		forward.push(b.at())
	}
	assert.deepEqual(forward, [1, 2, 3, 4, 5, 6, 7, 7])
})

await test("a chip ending the text, and lines starting with one", () => {
	const b = mount(linux, "one\n@F\n@F")
	b.place(b.box.getContent().text.length)
	assert.ok(b.inText(), "after the last chip: text")
	b.type("!")
	assert.equal(b.content(), "one\n@F\n@F!")
	b.place(4)
	assert.ok(b.inText(), "a line's start before a chip: text")
	b.type("-")
	assert.equal(b.content(), "one\n-@F\n@F!")
})

await test("arrows on a line without a chip are the browser's", () => {
	const b = mount(linux, "plain text\nmore")
	assert.equal(b.key("ArrowLeft"), false)
	assert.equal(b.key("Home"), false)
})

await test("Backspace and Delete take a chip as one character, and undo brings it back", () => {
	const b = mount(linux, "ab@Fcd")
	b.place(3)
	b.remove("deleteContentBackward")
	assert.equal(b.content(), "abcd")
	assert.equal(b.at(), 2)
	b.key("z", {ctrlKey: true})
	assert.equal(b.content(), "ab@Fcd")
	b.place(2)
	b.remove("deleteContentForward")
	assert.equal(b.content(), "abcd")
})

await test("Backspace before a chip starting a line joins the lines; Delete there takes the chip", () => {
	const b = mount(linux, "x\n@Fy")
	b.place(2)
	b.remove("deleteContentBackward")
	assert.equal(b.content(), "x@Fy")
	assert.equal(b.at(), 1)
	const c = mount(linux, "x\n@Fy")
	c.place(2)
	c.remove("deleteContentForward")
	assert.equal(c.content(), "x\ny")
})

await test("deleting at the very start or end next to a chip", () => {
	const b = mount(linux, "@F")
	b.place(0)
	b.remove("deleteContentBackward")
	assert.equal(b.content(), "@F")
	b.place(1)
	b.remove("deleteContentForward")
	assert.equal(b.content(), "@F")
	b.remove("deleteContentBackward")
	assert.equal(b.content(), "")
})

await test("Shift and the arrows select across a chip; typing replaces the selection", () => {
	const b = mount(linux, "a@Fb")
	b.place(3)
	b.key("ArrowLeft", {shiftKey: true})
	b.key("ArrowLeft", {shiftKey: true})
	assert.deepEqual(b.caret(), {anchor: 3, focus: 1})
	b.key("ArrowRight", {shiftKey: true})
	assert.deepEqual(b.caret(), {anchor: 3, focus: 2})
	b.key("ArrowLeft", {shiftKey: true})
	b.type("z")
	assert.equal(b.content(), "az")
	const c = mount(linux, "a@Fb")
	c.place(0)
	c.key("ArrowRight", {shiftKey: true})
	c.key("ArrowRight", {shiftKey: true})
	c.key("ArrowRight")
	assert.deepEqual(c.caret(), {anchor: 2, focus: 2}, "an arrow without Shift collapses to the selection's end")
})

await test("Home and End on a line with a chip (a line of the text, no layout here)", () => {
	const b = mount(linux, "ab\n@Fcd\nef")
	b.place(5)
	b.key("Home")
	assert.equal(b.at(), 3)
	b.key("End")
	assert.equal(b.at(), 6)
	b.key("Home", {shiftKey: true})
	assert.deepEqual(b.caret(), {anchor: 6, focus: 3})
	b.key("End", {ctrlKey: true})
	assert.equal(b.at(), 9)
	b.key("Home", {ctrlKey: true})
	assert.equal(b.at(), 0)
})

await test("words: a chip is one", () => {
	const b = mount(linux, "hello @F world")
	b.key("ArrowLeft", {ctrlKey: true})
	assert.equal(b.at(), 8)
	b.key("ArrowLeft", {ctrlKey: true})
	assert.equal(b.at(), 6)
	b.key("ArrowLeft", {ctrlKey: true})
	assert.equal(b.at(), 0)
	b.key("ArrowRight", {ctrlKey: true})
	assert.equal(b.at(), 6)
	assert.equal(b.key("ArrowLeft", {altKey: true}), false, "Alt and an arrow is the browser's elsewhere than on a Mac")
})

await test("on a Mac: Option moves by word, Command to the line's and the text's ends", () => {
	const b = mount(mac, "hello @F world\nnext")
	b.place(6)
	b.key("ArrowRight", {altKey: true})
	assert.equal(b.at(), 7)
	b.key("ArrowRight", {altKey: true})
	assert.equal(b.at(), 13)
	b.key("ArrowLeft", {metaKey: true})
	assert.equal(b.at(), 0)
	b.key("ArrowRight", {metaKey: true})
	assert.equal(b.at(), 13)
	b.key("ArrowDown", {metaKey: true})
	assert.equal(b.at(), 18)
	b.key("ArrowUp", {metaKey: true})
	assert.equal(b.at(), 0)
})

await test("a caret left between elements goes into the text", () => {
	const b = mount(linux, "@Fa")
	selection.collapse(b.editor, 0)
	document.dispatch("selectionchange")
	assert.ok(b.inText())
	assert.equal(b.at(), 0)
	selection.collapse(b.editor, 2)
	document.dispatch("selectionchange")
	assert.ok(b.inText())
	assert.equal(b.at(), 1)
})

await test("typing from a place between elements, beside a chip, is done by the box", () => {
	const b = mount(linux, "ab@F")
	// (Held, so the caret is not put back into the text first.)
	b.editor.dispatch("pointerdown", {pointerType: "mouse", isPrimary: true, clientX: 0, clientY: 0})
	const chip = b.editor.querySelector(".pbx-chip")
	const index = b.editor.childNodes.indexOf(chip)
	selection.collapse(b.editor, index)
	assert.equal(b.type("q"), true)
	assert.equal(b.content(), "abq@F")
	assert.equal(b.at(), 3)
})

await test("typing into an anchor draws it again, without the anchor", () => {
	const b = mount(linux, "@F")
	b.place(0)
	b.type("hi")
	assert.equal(b.content(), "hi@F")
	assert.equal(b.editor.querySelectorAll(".pbx-anchor").length, 1, "only the anchor after the chip is left")
})

await test("Enter and paste beside a chip", () => {
	const b = mount(linux, "@F")
	b.place(0)
	b.key("Enter", {shiftKey: true})
	assert.equal(b.content(), "\n@F")
	assert.equal(b.at(), 1)
})

await test("an input method composing at the very start, before a chip", async () => {
	const b = mount(linux, "@F")
	b.place(0)
	b.editor.dispatch("compositionstart")
	const node = selection.focusNode
	assert.ok(b.inText())
	node.data = "か" + node.data
	selection.collapse(node, 1)
	b.editor.dispatch("input", {isComposing: true})
	b.editor.dispatch("compositionend")
	await new Promise((resolve) => setTimeout(resolve, 5))
	b.flush()
	assert.equal(b.content(), "か@F")
	assert.equal(b.at(), 1)
})

await test("an @ typed beside a chip lists the parties", () => {
	const b = mount(linux, "@F")
	b.box.setParties([{username: "claude", name: "Claude", agent: true}])
	b.place(1)
	b.type("@")
	b.type("c")
	const list = b.editor.parentNode.querySelector(".pbx-mentions")
	assert.equal(list.hidden, false)
	b.key("Enter")
	assert.equal(b.content(), "@F@claude ")
})

await test("a chip has no ×; a tap shows its preview and a second hides it, neither moving the caret", () => {
	const b = mount(linux, "ab@Fcd")
	b.place(1)
	const chip = b.editor.querySelector(".pbx-chip")
	assert.equal(chip.querySelector(".pbx-chip-x"), null)
	const preview = b.editor.parentNode.querySelector(".pbx-preview")
	const tap = () => {
		b.editor.dispatch("touchstart", {target: chip, touches: [{clientX: 5, clientY: 5}]})
		return b.editor.dispatch("touchend", {target: chip, touches: []})
	}
	assert.ok(tap().defaultPrevented, "its lift does nothing else: no caret moved, no keyboard raised")
	assert.equal(preview.hidden, false)
	assert.ok(chip.hasAttribute("data-previewed"))
	assert.equal(b.at(), 1)
	tap()
	assert.equal(preview.hidden, true)
	assert.ok(!chip.hasAttribute("data-previewed"))
	// A finger that moves is a scroll.
	b.editor.dispatch("touchstart", {target: chip, touches: [{clientX: 5, clientY: 5}]})
	b.editor.dispatch("touchmove", {target: chip, touches: [{clientX: 5, clientY: 40}]})
	assert.equal(b.editor.dispatch("touchend", {target: chip, touches: []}).defaultPrevented, false)
	assert.equal(preview.hidden, true)
	assert.equal(b.content(), "ab@Fcd")
})

await test("without tools (a message edited): no files taken, Escape heard", () => {
	const host = new FakeElement("div")
	let escaped = 0
	const taken = []
	const box = linux.window.polybiusPrompt.mount(host, {
		tools: false,
		initial: {text: "hi", files: []},
		onEscape: () => escaped++,
		onFiles: (files) => taken.push(...files),
	})
	const editor = host.querySelector(".pbx-editor")
	box.focus()
	assert.equal(host.querySelector(".pbx").getAttribute("data-tools"), "none")
	const keys = {shiftKey: false, ctrlKey: false, metaKey: false, altKey: false, isComposing: false, keyCode: 0}
	assert.ok(editor.dispatch("keydown", {key: "Escape", ...keys}).defaultPrevented)
	assert.equal(escaped, 1)
	editor.dispatch("paste", {clipboardData: {files: [{name: "a.png"}], types: ["Files"], getData: () => ""}})
	assert.equal(taken.length, 0)
	box.destroy()
})

await test("Polybius's own keyboard types in place: the same text node, the caret right after it, a mark drawn anew", () => {
	let hooks = null
	linux.window.polybiusKeyboard = {wanted: () => true, show: (given) => (hooks = given), hide() {}}
	try {
		const b = mount(linux, "hello")
		if (!hooks) b.editor.dispatch("focus", {})
		assert.ok(hooks, "the box hands the keyboard its hooks")
		assert.ok(b.editor.parentNode.closest(".pbx").hasAttribute("data-own-keyboard"), "the box draws its caret")
		const node = b.editor.childNodes[0]
		hooks.insert(" world")
		b.flush()
		assert.equal(b.content(), "hello world")
		assert.equal(b.editor.childNodes[0], node, "typed into the text node that was there")
		assert.equal(b.at(), 11)
		hooks.backspace(false)
		b.flush()
		assert.equal(b.content(), "hello worl")
		assert.equal(b.editor.childNodes[0], node, "deleted in it too")
		assert.equal(b.at(), 10)
		// A mark changes how the text is drawn: drawn anew, the text and the caret right.
		hooks.insert(" **x**")
		b.flush()
		assert.equal(b.content(), "hello worl **x**")
		assert.equal(b.at(), 16)
		assert.ok(b.editor.childNodes.length > 1, "the bold drawn")
		hooks.enter()
		b.flush()
		assert.equal(b.content(), "hello worl **x**\n")
		assert.equal(b.at(), 17)
		assert.equal(b.changes.at(-1).text, "hello worl **x**\n", "every change is told")
		b.box.destroy()
	} finally {
		delete linux.window.polybiusKeyboard
	}
})

await test("in a conversation, a recording paused keeps the record button, which carries it on", async () => {
	const host = new FakeElement("div")
	const box = linux.window.polybiusPrompt.mount(host, {look: "bubble", labels: {record: "Record", resume: "Resume"}})
	const record = host.querySelector(".pbx-record")
	box.setRecording({state: "recording", label: "0:03"})
	assert.equal(record.hidden, true, "hidden while it records: its controls take the box's place")
	box.setRecording({state: "paused", label: "0:04"})
	assert.equal(record.hidden, false)
	assert.equal(record.getAttribute("aria-label"), "Resume")
	box.setRecording({state: "idle", label: ""})
	assert.equal(record.hidden, false)
	assert.equal(record.getAttribute("aria-label"), "Record")
	box.destroy()
	// Elsewhere (no bubble), the recording's own pill resumes it.
	const other = new FakeElement("div")
	const plain = linux.window.polybiusPrompt.mount(other, {labels: {record: "Record", resume: "Resume"}})
	plain.setRecording({state: "paused", label: "0:04"})
	assert.equal(other.querySelector(".pbx-record").hidden, true)
	plain.destroy()
})

console.log(`${checks} passed, ${failures} failed`)
process.exit(failures ? 1 : 0)
