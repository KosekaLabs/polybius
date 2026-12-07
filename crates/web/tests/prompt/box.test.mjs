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

// A file's identifier, as the server gives it: the file once numbered `n`, as a test names one.
const fileId = (n) => `file${String(n).padStart(8, "0")}`

const voiceOf = (n, ms = 76000) => ({key: `v${n}`, id: fileId(n), name: "voice.webm", mime: "audio/webm", size: 9, kind: "file", voice_ms: ms, transcript: "hello there"})

function mount(P, text, given = null) {
	const O = P.OBJECT
	text = text.replaceAll("@F", O)
	const files = given ?? [...text].filter((c) => c === O).map((_, i) => fileOf(i))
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

await test("Backspace and Delete beside a chip do nothing, the caret staying on its side; picked, it goes, and undo brings it back", () => {
	const b = mount(linux, "ab@Fcd")
	b.place(3)
	b.remove("deleteContentBackward")
	assert.equal(b.content(), "ab@Fcd")
	assert.equal(b.at(), 3, "the caret never jumps over it")
	b.remove("deleteContentBackward")
	assert.equal(b.content(), "ab@Fcd", "nor does the text before it go")
	assert.equal(b.at(), 3)
	const c = mount(linux, "ab@Fcd")
	c.place(2)
	c.remove("deleteContentForward")
	assert.equal(c.content(), "ab@Fcd")
	assert.equal(c.at(), 2)
	// Clicked, it is picked (its outline shows); Backspace then takes it.
	const chip = c.editor.querySelector(".pbx-chip")
	c.editor.dispatch("click", {target: chip, ctrlKey: false, metaKey: false})
	assert.deepEqual(c.caret(), {anchor: 2, focus: 3})
	assert.ok(chip.hasAttribute("data-sel"))
	c.remove("deleteContentBackward")
	assert.equal(c.content(), "abcd")
	c.key("z", {ctrlKey: true})
	assert.equal(c.content(), "ab@Fcd")
})

await test("Backspace before a chip starting a line joins the lines; Delete there does nothing", () => {
	const b = mount(linux, "x\n@Fy")
	b.place(2)
	b.remove("deleteContentBackward")
	assert.equal(b.content(), "x@Fy")
	assert.equal(b.at(), 1)
	const c = mount(linux, "x\n@Fy")
	c.place(2)
	c.remove("deleteContentForward")
	assert.equal(c.content(), "x\n@Fy")
	assert.equal(c.at(), 2)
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
	assert.equal(b.content(), "@F")
	assert.equal(b.at(), 1, "the caret stays after it")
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
	const list = b.editor.closest(".pbx").querySelector(".pbx-mentions")
	assert.equal(list.hidden, false)
	b.key("Enter")
	assert.equal(b.content(), "@F@claude ")
})

await test("a chip has no ×; a tap picks it and shows its preview, and a second hides it", () => {
	const b = mount(linux, "ab@Fcd")
	b.place(1)
	const chip = b.editor.querySelector(".pbx-chip")
	assert.equal(chip.querySelector(".pbx-chip-x"), null)
	const preview = b.editor.closest(".pbx").querySelector(".pbx-preview")
	const tap = () => {
		b.editor.dispatch("touchstart", {target: chip, touches: [{clientX: 5, clientY: 5}]})
		return b.editor.dispatch("touchend", {target: chip, touches: []})
	}
	assert.ok(tap().defaultPrevented, "its lift does nothing else: no keyboard raised")
	assert.equal(preview.hidden, false)
	assert.ok(chip.hasAttribute("data-previewed"))
	assert.deepEqual(b.caret(), {anchor: 2, focus: 3}, "it is picked: selected alone, so Delete takes it")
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

await test("a voice message picked is never typed over: every keyboard types after it, and only Delete or Backspace takes it", async () => {
	let hooks = null
	const voice = () => [voiceOf(0)]
	const tapped = (b) => {
		const chip = b.editor.querySelector(".pbx-chip")
		b.editor.dispatch("touchstart", {target: chip, touches: [{clientX: 5, clientY: 5}]})
		b.editor.dispatch("touchend", {target: chip, touches: []})
		b.flush()
		assert.deepEqual(b.caret(), {anchor: 2, focus: 3}, "picked")
	}
	// A computer's key, the phone's own keyboard (no keys, only what it types), a paste, a line broken.
	for (const [how, act, made] of [
		["a key", (b) => (b.key("k"), b.type("k")), "ab@F kcd"],
		["the phone's keyboard", (b) => b.type("k"), "ab@F kcd"],
		["a paste", (b) => b.editor.dispatch("paste", {clipboardData: {files: [], types: ["text/plain"], getData: () => "k"}}), "ab@F kcd"],
		["a line broken", (b) => b.editor.dispatch("beforeinput", {inputType: "insertParagraph", data: null, isComposing: false, getTargetRanges: () => []}), "ab@F \ncd"],
		// (An input method: its key first, then a composition, which nothing stops, typed where the selection is.)
		["a composition", (b) => {
			b.editor.dispatch("keydown", {key: "Unidentified", keyCode: 229, isComposing: false, shiftKey: false, ctrlKey: false, metaKey: false, altKey: false})
			b.editor.dispatch("compositionstart", {})
			b.editor.dispatch("beforeinput", {inputType: "insertCompositionText", data: "k", isComposing: true, getTargetRanges: () => []})
			const node = selection.focusNode
			const offset = selection.focusOffset
			assert.equal(node.nodeType, 3, "composed in the text after it")
			node.data = node.data.slice(0, offset) + "k" + node.data.slice(offset)
			selection.collapse(node, offset + 1)
			b.editor.dispatch("input", {isComposing: true})
			b.editor.dispatch("compositionend", {})
		}, "ab@F kcd"],
		// (A phone's keyboard's Backspace: its key is an input method's too, then the deletion takes the voice message.)
		["a phone's Backspace", (b) => {
			b.editor.dispatch("keydown", {key: "Unidentified", keyCode: 229, isComposing: false, shiftKey: false, ctrlKey: false, metaKey: false, altKey: false})
			b.remove("deleteContentBackward")
		}, "ab cd"],
		// (Dropped text, carried in its transfer.)
		["a drop", (b) => b.editor.dispatch("beforeinput", {inputType: "insertFromDrop", data: null, dataTransfer: {getData: () => "k"}, isComposing: false, getTargetRanges: () => []}), "ab@F kcd"],
	]) {
		const b = mount(linux, "ab@F cd", voice())
		tapped(b)
		act(b)
		await new Promise((done) => setTimeout(done))
		b.flush()
		assert.equal(b.content(), made, `the voice message kept, typed over by ${how}`)
		b.box.destroy()
	}
	// Polybius's own keyboard: a letter, a word corrected, a tab, Enter; each after the file.
	linux.window.polybiusKeyboard = {wanted: () => true, show: (given) => (hooks = given), hide() {}}
	try {
		for (const [how, act, made] of [
			["a letter", () => hooks.insert("k"), "ab@F kcd"],
			["a word replaced", () => hooks.replace(0, 0, "ok"), "ab@F okcd"],
			["a tab", () => hooks.tab(), "ab@F \tcd"],
			["Enter", () => hooks.enter(), "ab@F \ncd"],
		]) {
			hooks = null
			const b = mount(linux, "ab@F cd", voice())
			if (!hooks) b.editor.dispatch("focus", {})
			tapped(b)
			assert.deepEqual({...hooks.text()}, {before: "ab" + linux.OBJECT + " ", after: "cd", code: false}, "the keyboard told the caret after it")
			act()
			b.flush()
			assert.equal(b.content(), made, `the voice message kept, typed over by Polybius's keyboard (${how})`)
			b.box.destroy()
		}
		// Its arrows leave it on the side they move to, as a computer's do.
		for (const [steps, at] of [[1, 3], [-1, 2], [2, 4]]) {
			hooks = null
			const b = mount(linux, "ab@F cd", voice())
			if (!hooks) b.editor.dispatch("focus", {})
			tapped(b)
			assert.ok(hooks.move(steps))
			assert.equal(b.at(), at, `moved by ${steps}`)
			b.box.destroy()
		}
		// Backspace takes it, as Delete does.
		hooks = null
		const b = mount(linux, "ab@F cd", voice())
		if (!hooks) b.editor.dispatch("focus", {})
		tapped(b)
		hooks.backspace(false)
		b.flush()
		assert.equal(b.content(), "ab cd")
		b.box.destroy()
		// From beside a chip (not picked), Polybius's keyboard's Backspace (char or word) stops at the chip, as on a computer.
		hooks = null
		const beside = mount(linux, "ab@Fword", voice())
		if (!hooks) beside.editor.dispatch("focus", {})
		beside.place(7)
		hooks.backspace(true)
		beside.flush()
		assert.equal(beside.content(), "ab@F", "word backspace stops at chip")
		hooks.backspace(false)
		beside.flush()
		assert.equal(beside.content(), "ab@F", "char backspace beside chip leaves it")
		hooks.backspace(true)
		beside.flush()
		assert.equal(beside.content(), "ab@F", "word backspace beside chip leaves it")
		beside.box.destroy()
		// Polybius's keyboard's replace() never eats a chip before or after the caret (including at offset 0).
		hooks = null
		const rep = mount(linux, "@F cd", voice())
		if (!hooks) rep.editor.dispatch("focus", {})
		rep.place(0)
		hooks.replace(2, 2, "hi")
		rep.flush()
		assert.equal(rep.content(), "hi@F cd", "replace at offset 0 clamps both sides at chip")
		tapped(rep)
		hooks.replace(5, 0, "ok")
		rep.flush()
		assert.equal(rep.content(), "hi@Fokcd", "replace while voice picked never reaches back into chip")
		rep.box.destroy()
	} finally {
		delete linux.window.polybiusKeyboard
	}
	// Dead and Process keys (Firefox/macOS accents & IME) step past a picked voice message; a Dead key never deletes it,
	// and a stale steppedPast cleared by pointerdown/blur/compositionstart/caret move never deletes it later.
	{
		const dead = mount(linux, "ab@F cd", voice())
		tapped(dead)
		dead.editor.dispatch("keydown", {key: "Dead", keyCode: 0, isComposing: false, shiftKey: false, ctrlKey: false, metaKey: false, altKey: false})
		assert.equal(dead.at(), 4, "Dead key stepped past picked voice message")
		dead.remove("deleteContentBackward")
		assert.equal(dead.content(), "ab@Fcd", "Dead key does not arm steppedPast deletion of voice")
		dead.box.destroy()

		const proc = mount(linux, "ab@F cd", voice())
		tapped(proc)
		proc.editor.dispatch("keydown", {key: "Process", keyCode: 0, isComposing: false, shiftKey: false, ctrlKey: false, metaKey: false, altKey: false})
		assert.equal(proc.at(), 4, "Process key stepped past picked voice message")
		proc.editor.dispatch("pointerdown", {target: proc.editor, pointerType: "mouse", isPrimary: true, button: 0, clientX: 0, clientY: 0})
		proc.remove("deleteContentBackward")
		assert.equal(proc.content(), "ab@Fcd", "pointerdown clears stale steppedPast before delete")
		proc.box.destroy()
	}
	const b = mount(linux, "ab@F cd", voice())
	tapped(b)
	b.key("Delete")
	b.remove("deleteContentForward")
	assert.equal(b.content(), "ab cd")
	b.box.destroy()
	// Another file picked is a selection as any: typing replaces it.
	const picture = mount(linux, "ab@F cd")
	tapped(picture)
	picture.type("k")
	assert.equal(picture.content(), "abk cd")
	picture.box.destroy()
})

await test("a finger on a file: Safari's own hold is kept from it, and a finger that moves first scrolls the text", () => {
	const b = mount(linux, "ab@Fcd")
	const chip = b.editor.querySelector(".pbx-chip")
	const down = (y) => {
		b.editor.dispatch("pointerdown", {target: chip, pointerId: 7, pointerType: "touch", isPrimary: true, button: 0, clientX: 5, clientY: y})
		return b.editor.dispatch("touchstart", {target: chip, touches: [{clientX: 5, clientY: y}], cancelable: true})
	}
	// (Held, Safari would select the file and take the touch back, ending the move before it began.)
	assert.ok(down(50).defaultPrevented, "the browser does nothing of its own with a finger on a file")
	b.editor.scrollTop = 100
	const moved = b.editor.dispatch("touchmove", {target: chip, touches: [{clientX: 5, clientY: 20}], cancelable: true})
	assert.equal(b.editor.scrollTop, 130, "the text scrolls under the finger")
	b.editor.dispatch("touchmove", {target: chip, touches: [{clientX: 5, clientY: 0}], cancelable: true})
	assert.equal(b.editor.scrollTop, 150)
	assert.ok(moved.defaultPrevented)
	b.editor.dispatch("touchend", {target: chip, touches: []})
	assert.equal(b.content(), "ab@Fcd", "a scroll moves no file")
	// A finger elsewhere in the text is the browser's, as always.
	const text = b.editor.firstChild
	assert.equal(b.editor.dispatch("touchstart", {target: text, touches: [{clientX: 5, clientY: 5}], cancelable: true}).defaultPrevented, false)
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

await test("in a conversation, the record button is always there: it stops a recording, and carries a paused one on", async () => {
	const host = new FakeElement("div")
	const heard = []
	const box = linux.window.polybiusPrompt.mount(host, {
		look: "bubble",
		labels: {record: "Record", resume: "Resume"},
		onRecord: () => heard.push("record"),
	})
	const record = host.querySelector(".pbx-record")
	box.setRecording({state: "recording", label: "0:03"})
	assert.equal(record.hidden, false, "it stays while it records")
	assert.equal(record.getAttribute("aria-label"), "Put it in the message")
	record.dispatch("click")
	assert.deepEqual(heard, ["record"])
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

await test("the record button says the record key, as the device has it, and only while it starts or stops", async () => {
	const host = new FakeElement("div")
	const box = linux.window.polybiusPrompt.mount(host, {
		look: "bubble",
		labels: {record: "Record", resume: "Resume", recordKey: "Double-tap AltGr", stopKey: "Tap AltGr"},
	})
	const record = host.querySelector(".pbx-record")
	assert.equal(record.title, "Record (Double-tap AltGr)")
	box.setRecording({state: "recording", label: "0:01"})
	assert.equal(record.title, "Put it in the message (Tap AltGr)")
	box.setRecording({state: "paused", label: "0:02"})
	assert.equal(record.title, "Resume")
	box.setRecording({state: "idle", label: ""})
	assert.equal(record.getAttribute("aria-label"), "Record (Double-tap AltGr)")
	box.destroy()
	// A phone has no key to say.
	const other = new FakeElement("div")
	const phone = linux.window.polybiusPrompt.mount(other, {look: "bubble", labels: {record: "Record", recordKey: null}})
	assert.equal(other.querySelector(".pbx-record").title, "Record")
	phone.destroy()
})

// ---- A voice message in the box, and one being recorded --------------------------------------------------------

// (Objects from the box's own realm, compared as plain data.)
const plain = (value) => JSON.parse(JSON.stringify(value))

// A box in a conversation's look, its callbacks heard: `heard` lists [name, ...arguments] as they come.
function mountVoice(P, text, files, extra = {}) {
	const host = new FakeElement("div")
	const heard = []
	const hear = (name) => (...args) => heard.push([name, ...args])
	const options = {look: "bubble", initial: {text: text.replaceAll("@F", P.OBJECT), files}, ...extra}
	for (const name of ["onChange", "onSubmit", "onPlay", "onSpeed", "onSeek", "onRecord", "onDiscard"]) options[name] = hear(name)
	Object.assign(options, extra)
	const box = P.window.polybiusPrompt.mount(host, options)
	const editor = host.querySelector(".pbx-editor")
	box.focus()
	const flush = () => {
		for (const frame of P.frames.splice(0)) frame()
	}
	const place = (offset) => {
		const point = P.pointIn(editor, P.scanEditor(editor), offset)
		selection.collapse(point.node, point.offset)
		document.dispatch("selectionchange")
		flush()
	}
	const named = (name) => heard.filter(([n]) => n === name)
	const parts = (chip) => chip.querySelectorAll("[data-part]").map((node) => node.dataset.part)
	const part = (chip, name) => chip.querySelector(`[data-part="${name}"]`)
	const click = (target, extra = {}) => editor.dispatch("click", {target, ctrlKey: false, metaKey: false, ...extra})
	const tap = (target, point = {clientX: 5, clientY: 5}) => {
		editor.dispatch("pointerdown", {target, pointerType: "touch", button: 0, pointerId: 7, isPrimary: true, clientX: point.clientX, clientY: point.clientY})
		editor.dispatch("touchstart", {target, touches: [{clientX: point.clientX, clientY: point.clientY}]})
		return editor.dispatch("touchend", {target, touches: []})
	}
	const shown = () => box.getContent().text.replaceAll(P.OBJECT, "@F")
	return {box, host, editor, heard, named, parts, part, click, tap, place, flush, shown}
}

await test("a voice message in the box is the element its message shows: play with the time left, bars, speed, transcript", () => {
	const b = mountVoice(linux, "hi @F", [voiceOf(5)])
	const chip = b.editor.querySelector(".pbx-chip")
	assert.ok(chip.classList.contains("pbx-voice"))
	assert.equal(chip.getAttribute("data-voice") ?? chip.dataset.voice, fileId(5))
	assert.deepEqual(b.parts(chip), ["play", "left", "bars", "speed", "text"])
	// (No total beside it: what is left, its length before it plays, says how long it is, in play.)
	assert.equal(b.part(chip, "left").textContent, "1:16")
	assert.ok(b.part(chip, "play").contains(b.part(chip, "left")))
	assert.equal(b.part(chip, "length"), null)
	assert.equal(b.part(chip, "speed").textContent, "1×")
	// Its bars: all 28 of them, as its message draws them, in two lines (faint, and full as it plays).
	const lines = b.part(chip, "bars").querySelectorAll(".pbx-voice-line")
	assert.equal(lines.length, 2)
	for (const line of lines) assert.equal(line.children.length, 28)
	// Still one character of the text, a file of the content.
	assert.equal(b.shown(), "hi @F")
	assert.equal(b.box.getContent().files[0].id, fileId(5))
	b.box.destroy()
})

await test("a voice message's parts act in the box: play, speed, its transcript as a menu, its bars dragged", async () => {
	const b = mountVoice(linux, "hi @F", [voiceOf(5)])
	const chip = b.editor.querySelector(".pbx-chip")
	const preview = b.host.querySelector(".pbx-preview")
	b.click(b.part(chip, "play"))
	assert.deepEqual(b.named("onPlay").map(([, file]) => file.id), [fileId(5)])
	b.click(b.part(chip, "speed"))
	assert.deepEqual(b.named("onSpeed").map(([, file]) => file.id), [fileId(5)])
	assert.equal(b.named("onPlay").length, 1, "the speed plays nothing")
	// The transcript's button opens its menu, and closes it.
	b.click(b.part(chip, "text"))
	assert.equal(preview.hidden, false)
	assert.equal(b.part(chip, "text").getAttribute("aria-expanded"), "true")
	assert.ok(preview.textContent.includes("hello there"), preview.textContent)
	b.click(b.part(chip, "text"))
	assert.equal(preview.hidden, true)
	assert.equal(b.part(chip, "text").getAttribute("aria-expanded"), null)
	// A finger on it: the same.
	assert.ok(b.tap(b.part(chip, "text")).defaultPrevented)
	assert.equal(preview.hidden, false)
	b.tap(b.part(chip, "text"))
	assert.equal(preview.hidden, true)
	b.tap(chip)
	assert.equal(b.named("onPlay").length, 2, "a tap elsewhere on it plays")
	// A mouse resting on it shows nothing: its transcript is its button's.
	b.editor.dispatch("pointerover", {target: chip, pointerType: "mouse", buttons: 0})
	await new Promise((done) => setTimeout(done, 350))
	assert.equal(preview.hidden, true)
	// Its bars: press alone does nothing yet (so dragging moves the chip); releasing without moving seeks, and plays nothing.
	const bars = b.part(chip, "bars")
	bars.getBoundingClientRect = () => ({left: 100, top: 0, right: 300, bottom: 30, width: 200, height: 30})
	const down = b.editor.dispatch("pointerdown", {target: bars, pointerType: "mouse", button: 0, pointerId: 3, isPrimary: true, clientX: 150, clientY: 10})
	assert.ok(down.defaultPrevented, "no caret moved")
	assert.equal(b.named("onSeek").length, 0, "press alone does not seek yet")
	document.dispatch("pointerup", {pointerId: 3, clientX: 150, clientY: 10})
	b.click(bars, {clientX: 150, clientY: 10})
	b.tap(bars, {clientX: 350, clientY: 10})
	assert.deepEqual(b.named("onSeek").map(([, file, fraction]) => [file.id, fraction]), [[fileId(5), 0.25], [fileId(5), 1]])
	assert.equal(b.named("onPlay").length, 2, "the bars' click or tap plays nothing")
	// Not uploaded yet: nothing to play, speed up or move in.
	b.box.updateFile("v5", {id: null, pending: true})
	b.click(b.part(chip, "play"))
	b.click(b.part(chip, "speed"))
	assert.equal(b.named("onPlay").length, 2)
	assert.equal(b.named("onSpeed").length, 1)
	b.box.destroy()
})

await test("in the box, before it is sent, a voice message's transcript is corrected right in its menu", () => {
	const b = mountVoice(linux, "hi @F", [voiceOf(5)], {})
	const corrections = []
	const box2 = mountVoice(linux, "hi @F", [voiceOf(6)], {onCorrect: (file) => corrections.push(file)})
	// Without a host that corrects, it is only read.
	b.click(b.part(b.editor.querySelector(".pbx-chip"), "text"))
	const plainPreview = b.host.querySelector(".pbx-preview")
	assert.equal(plainPreview.querySelector("[data-editable]"), null)
	// The menu is pressed into (its transcript scrolls), under its header, a pill of glass: no blur gradient inside.
	assert.ok(plainPreview.hasAttribute("data-menu"))
	const said = plainPreview.querySelector(".voice-said")
	assert.equal(said.querySelector("[data-blur]"), null)
	assert.equal(said.querySelector(".voice-said-head").textContent, "Voice message1:16")
	assert.equal(said.querySelector(".voice-said-text").textContent, "hello there")
	b.box.destroy()
	const chip = box2.editor.querySelector(".pbx-chip")
	const preview = box2.host.querySelector(".pbx-preview")
	box2.click(box2.part(chip, "text"))
	// No button: the transcript itself is typed into.
	assert.equal(preview.querySelector("button"), null)
	let text = preview.querySelector(".voice-said-text")
	assert.ok(text.hasAttribute("data-editable"))
	assert.notEqual(text.contentEditable, "inherit")
	assert.equal(text.getAttribute("role"), "textbox")
	// A press in the menu keeps it (to scroll it, or to type in it).
	document.dispatch("pointerdown", {target: text, pointerType: "mouse", button: 0})
	assert.equal(preview.hidden, false)
	// Shift+Enter starts a new line (a transcript has paragraphs), as in the box: nothing kept yet.
	text.focus()
	const newLine = preview.dispatch("keydown", {target: text, key: "Enter", shiftKey: true, stopPropagation() {}})
	assert.ok(!newLine.defaultPrevented, "Shift+Enter adds a line")
	assert.equal(corrections.length, 0)
	assert.equal(preview.hidden, false)
	// Typed, then Enter: kept, handed to the host, and the menu closes, back to the box.
	text.textContent = "hello, there"
	const keep = preview.dispatch("keydown", {target: text, key: "Enter", stopPropagation() {}})
	assert.ok(keep.defaultPrevented, "Enter adds no line")
	assert.deepEqual(corrections.map((file) => [file.id, file.transcript]), [[fileId(6), "hello, there"]])
	assert.equal(preview.hidden, true, "Enter closes the menu")
	// Saved by the host: the menu, shown again, shows the new one.
	box2.box.updateFile("v6", {transcript: "hello, there"})
	box2.click(box2.part(box2.editor.querySelector(".pbx-chip"), "text"))
	text = preview.querySelector(".voice-said-text")
	assert.equal(text.textContent, "hello, there")
	// Unchanged, or emptied: nothing handed over (emptied, it says what it said).
	text.focus()
	text.blur()
	text.focus()
	text.textContent = "  "
	text.blur()
	assert.equal(corrections.length, 1)
	assert.equal(text.textContent, "hello, there")
	// Escape puts back what it said, and hands nothing over.
	text.focus()
	text.textContent = "something else"
	preview.dispatch("keydown", {target: text, key: "Escape", stopPropagation() {}})
	assert.equal(text.textContent, "hello, there")
	assert.equal(corrections.length, 1)
	// Still uploading, or with no transcript yet: nothing to correct.
	box2.box.updateFile("v6", {pending: true})
	box2.click(box2.part(box2.editor.querySelector(".pbx-chip"), "text"))
	box2.click(box2.part(box2.editor.querySelector(".pbx-chip"), "text"))
	assert.equal(preview.querySelector("[data-editable]"), null)
	box2.click(box2.part(box2.editor.querySelector(".pbx-chip"), "text"))
	box2.box.updateFile("v6", {pending: false, transcript: ""})
	box2.click(box2.part(box2.editor.querySelector(".pbx-chip"), "text"))
	text = preview.querySelector(".voice-said-text")
	assert.equal(text.hasAttribute("data-editable"), false)
	assert.ok(text.classList.contains("faint"))
	box2.box.destroy()
})

await test("a recording shows in the text where the caret was, the box staying to write beside it", () => {
	const b = mountVoice(linux, "hello world", [])
	b.place(5)
	b.box.setRecording({state: "recording", label: "0:00"})
	const chip = b.editor.querySelector(".pbx-rec-chip")
	assert.ok(chip, "its chip is in the text")
	// The same element as the voice message it will be: its time where play will be, its bars, the speed's room
	// (unseen) and its transcript's button; no stop and no × of its own (the record button stops it, Delete throws it
	// away).
	assert.deepEqual(b.parts(chip), ["time", "text"])
	assert.equal(chip.querySelector(".pbx-voice-line").children.length, 28, "its 28 bars")
	assert.ok(chip.querySelector(".pbx-rec-speed"), "the speed's room")
	// Its time on its left, in a pill where play will be once it is a voice message, before its bars.
	const clock = chip.firstElementChild.firstElementChild
	assert.ok(clock.classList.contains("pbx-rec-clock"))
	assert.ok(clock.contains(b.part(chip, "time")))
	assert.ok(clock.compareDocumentPosition(chip.querySelector(".pbx-rec-bars")) & 4, "the bars after it")
	assert.equal(b.host.querySelector(".pbx-rec").hidden, true, "no pill of its own among the buttons")
	assert.ok(b.host.querySelector(".pbx").hasAttribute("data-ready"), "something to send")
	// What is written is unchanged; where it records is said.
	// (No space of its own around it: its margin keeps it apart.)
	assert.deepEqual(plain(b.box.getContent()), {text: "hello world", files: [], voiceAt: 5})
	// Its time runs.
	b.box.setRecording({state: "recording", label: "0:05"})
	assert.equal(chip.querySelector(".pbx-rec-time").textContent, "0:05")
	assert.equal(chip.getAttribute("aria-label"), "Recording 0:05")
	// No draft ever holds it.
	for (const [, content] of b.named("onChange")) assert.ok(content.files.every((file) => !file.recording), JSON.stringify(content))
	// A second start while it records adds no other.
	b.box.setRecording({state: "recording", label: "0:06"})
	assert.equal(b.editor.querySelectorAll(".pbx-rec-chip").length, 1)
	b.box.destroy()
})

await test("a recording on another device shows here, its time running, with nothing changed nor the microphone red", () => {
	const b = mountVoice(linux, "", [])
	const changes = b.named("onChange").length
	b.box.setRecording({state: "elsewhere", label: "0:07"})
	const chip = b.editor.querySelector(".pbx-rec-chip")
	assert.ok(chip, "its chip is in the text")
	assert.equal(chip.querySelector(".pbx-rec-time").textContent, "0:07")
	assert.equal(b.host.querySelector(".pbx").hasAttribute("data-rec"), false, "the microphone is not red here")
	assert.equal(b.host.querySelector(".pbx").hasAttribute("data-ready"), false, "nothing to send for it here")
	assert.deepEqual(plain(b.box.getContent()), {text: "", files: []})
	b.box.setRecording({state: "elsewhere", label: "0:08"})
	assert.equal(chip.querySelector(".pbx-rec-time").textContent, "0:08")
	assert.equal(b.editor.querySelectorAll(".pbx-rec-chip").length, 1)
	// What is heard of it shows in its menu.
	b.box.setRecordingTranscript("Bonjour")
	// Stopped there: it goes, and still nothing was changed here (nor thrown away).
	b.box.setRecording({state: "idle", label: ""})
	assert.equal(b.editor.querySelectorAll(".pbx-rec-chip").length, 0)
	assert.equal(b.named("onChange").length, changes)
	assert.equal(b.named("onDiscard").length, 0)
	// Recording here meanwhile takes its place.
	b.box.setRecording({state: "elsewhere", label: "0:01"})
	b.box.setRecording({state: "recording", label: "0:00"})
	assert.equal(b.editor.querySelectorAll(".pbx-rec-chip").length, 1)
	assert.ok(b.host.querySelector(".pbx").hasAttribute("data-rec"))
	b.box.destroy()
})

await test("said stopped and recording again in the same moment, the recording stays, its time running", async () => {
	// (The recorder said "not busy" for an instant as the microphone came: the chip waited for a voice message that
	// never came, its time frozen, and went 8 s later, while it still recorded.)
	const b = mountVoice(linux, "hello", [])
	b.place(5)
	b.box.setRecording({state: "recording", label: "0:00"})
	b.box.setRecording({state: "idle", label: ""})
	b.box.setRecording({state: "recording", label: "0:00"})
	const chip = b.editor.querySelector(".pbx-rec-chip")
	assert.ok(chip, "its chip is in the text")
	assert.equal(chip.hasAttribute("data-finishing"), false, "it is not waiting for a voice message")
	assert.equal(b.editor.querySelectorAll(".pbx-rec-chip").length, 1)
	b.box.setRecording({state: "recording", label: "0:04"})
	assert.equal(chip.querySelector(".pbx-rec-time").textContent, "0:04", "its time runs")
	// Long after the 8 s a stopped recording waits, it is still there, recording.
	await new Promise((done) => setTimeout(done, 8200))
	assert.ok(b.editor.querySelector(".pbx-rec-chip"), "it went while recording")
	assert.equal(b.box.getContent().voiceAt, 5)
	b.box.setRecording({state: "recording", label: "0:12"})
	assert.equal(b.editor.querySelector(".pbx-rec-time").textContent, "0:12")
	b.box.destroy()
})

await test("a recording whose chip is deleted is thrown away: it stops, and undo never brings it back", () => {
	const b = mountVoice(linux, "hello", [])
	b.place(5)
	b.box.setRecording({state: "recording", label: "0:02"})
	assert.ok(b.editor.querySelector(".pbx-rec-chip"))
	// Picked, Backspace takes it, as any chip.
	b.click(b.editor.querySelector(".pbx-rec-chip"))
	b.editor.dispatch("beforeinput", {inputType: "deleteContentBackward", isComposing: false, getTargetRanges: () => []})
	b.flush()
	assert.equal(b.editor.querySelector(".pbx-rec-chip"), null)
	assert.equal(b.named("onDiscard").length, 1, "the recording is thrown away")
	// Undone, the text comes back without it.
	b.editor.dispatch("keydown", {key: "z", ctrlKey: true, shiftKey: false, metaKey: false, altKey: false, isComposing: false, keyCode: 0})
	b.flush()
	assert.equal(b.editor.querySelector(".pbx-rec-chip"), null)
	assert.equal(b.named("onDiscard").length, 1)
	b.box.setRecording({state: "idle", label: ""})
	b.box.destroy()
})

await test("stopped for real, then recording again later: the new recording is another one", async () => {
	const b = mountVoice(linux, "hello", [])
	b.place(5)
	b.box.setRecording({state: "recording", label: "0:02"})
	b.box.setRecording({state: "idle", label: ""})
	const first = b.editor.querySelector(".pbx-rec-chip")
	assert.ok(first.hasAttribute("data-finishing"))
	// (A moment later: not a flicker.)
	await new Promise((done) => setTimeout(done, 5))
	b.box.setRecording({state: "recording", label: "0:00"})
	assert.ok(first.hasAttribute("data-finishing"), "the stopped one still waits for its voice message")
	b.box.destroy()
})

await test("a voice message just recorded adds no space character around it (its margin keeps it apart)", () => {
	const b = mountVoice(linux, "hello", [])
	b.place(5)
	b.box.setRecording({state: "recording", label: "0:03"})
	b.box.setRecording({state: "idle", label: ""})
	b.box.insertFile({key: "u1", name: "voice.webm", mime: "audio/webm", size: 9, kind: "file", voice_ms: 3000, pending: true})
	assert.equal(b.shown(), "hello@F")
	b.box.destroy()
	// Between two words: the text around it as it was.
	const c = mountVoice(linux, "hello world", [])
	c.place(5)
	c.box.setRecording({state: "recording", label: "0:03"})
	c.box.setRecording({state: "idle", label: ""})
	c.box.insertFile({key: "u2", name: "voice.webm", mime: "audio/webm", size: 9, kind: "file", voice_ms: 3000, pending: true})
	assert.equal(c.shown(), "hello@F world")
	c.box.destroy()
})

await test("stopped, a recording becomes its voice message in its place; undo never brings the recording back", () => {
	const b = mountVoice(linux, "hello world", [])
	b.place(5)
	b.box.setRecording({state: "recording", label: "0:03"})
	const chip = b.editor.querySelector(".pbx-rec-chip")
	// (The record button stopped it.)
	b.box.setRecording({state: "idle", label: ""})
	assert.ok(chip.hasAttribute("data-finishing"), "it waits for its voice message")
	b.click(chip)
	assert.equal(b.named("onDiscard").length, 0, "waiting, a click throws nothing away")
	// Its voice message comes (uploading), and takes its place.
	b.box.insertFile({key: "u1", name: "voice.webm", mime: "audio/webm", size: 9, kind: "file", voice_ms: 3000, pending: true})
	assert.equal(b.editor.querySelector(".pbx-rec-chip"), null)
	assert.equal(b.editor.querySelectorAll(".pbx-voice").length, 1)
	assert.equal(b.shown(), "hello@F world")
	assert.equal(b.box.getContent().files[0].key, "u1")
	assert.equal(b.box.getContent().voiceAt, undefined)
	// Uploaded: the same chip, now playable.
	b.box.updateFile("u1", {id: fileId(12), pending: false})
	b.click(b.part(b.editor.querySelector(".pbx-voice"), "play"))
	assert.deepEqual(b.named("onPlay").map(([, file]) => file.id), [fileId(12)])
	// Undone and redone: the voice message, never the recording.
	const undo = () => b.editor.dispatch("keydown", {key: "z", ctrlKey: true, shiftKey: false, metaKey: false, altKey: false, isComposing: false, keyCode: 0})
	const redo = () => b.editor.dispatch("keydown", {key: "z", ctrlKey: true, shiftKey: true, metaKey: false, altKey: false, isComposing: false, keyCode: 0})
	undo()
	assert.equal(b.shown(), "hello world")
	redo()
	assert.equal(b.shown(), "hello@F world")
	assert.equal(b.editor.querySelector(".pbx-rec-chip"), null)
	assert.equal(b.box.getContent().files[0].id, fileId(12))
	// Another voice message after it goes where the caret is, as files do.
	b.box.insertFile(voiceOf(13, 2000))
	assert.equal(b.editor.querySelectorAll(".pbx-voice").length, 2)
	b.box.destroy()
})

await test("what is heard of a recording shows in its transcript's menu as it grows, and stays until its transcript is made", () => {
	const b = mountVoice(linux, "hello", [])
	b.place(5)
	b.box.setRecording({state: "recording", label: "0:20"})
	const chip = b.editor.querySelector(".pbx-rec-chip")
	b.click(b.part(chip, "text"))
	const preview = b.host.querySelector(".pbx-preview")
	assert.equal(preview.hidden, false, "its menu shows")
	assert.equal(preview.querySelector(".voice-said-text").textContent, "No transcript yet.")
	b.box.setRecordingTranscript("First words")
	assert.equal(preview.querySelector(".voice-said-text").textContent, "First words", "in the menu as it shows")
	b.box.setRecordingTranscript("First words and more")
	assert.equal(preview.querySelector(".voice-said-text").textContent, "First words and more")
	// Stopped, its voice message takes its place, what was heard still shown until its transcript comes.
	b.box.setRecording({state: "idle", label: ""})
	b.box.insertFile({key: "u1", name: "voice.webm", mime: "audio/webm", size: 9, kind: "file", voice_ms: 20000, pending: true})
	b.box.updateFile("u1", {id: fileId(21), pending: false})
	// (Its menu stays open, on the same element.)
	assert.equal(preview.querySelector(".voice-said-text").textContent, "First words and more")
	b.box.updateFile("u1", {transcript: "First words, and more."})
	assert.equal(preview.querySelector(".voice-said-text").textContent, "First words, and more.", "the transcript, once made, as it shows")
	b.box.destroy()
})

await test("a recording stopped in a box without focus gives it focus, the caret after it", () => {
	const b = mountVoice(linux, "hello", [])
	b.place(5)
	b.box.setRecording({state: "recording", label: "0:02"})
	// (No space character around it, as around any file.)
	assert.equal(b.shown(), "hello", "no space as it records")
	b.editor.blur()
	b.box.setRecording({state: "idle", label: ""})
	b.box.insertFile({key: "u1", name: "voice.webm", mime: "audio/webm", size: 9, kind: "file", voice_ms: 2000, pending: true})
	assert.equal(b.shown(), "hello@F", "no space after it")
	assert.equal(document.activeElement, b.editor, "the box has focus")
	b.box.destroy()
})

await test("a recording thrown away goes with its chip, for good", () => {
	const b = mountVoice(linux, "hello world", [])
	b.place(11)
	b.box.setRecording({state: "recording", label: "0:02"})
	// (No space character around it: deleting it leaves the text as it was.)
	assert.equal(b.shown(), "hello world")
	b.click(b.editor.querySelector(".pbx-rec-chip"))
	b.editor.dispatch("beforeinput", {inputType: "deleteContentBackward", isComposing: false, getTargetRanges: () => []})
	b.flush()
	assert.equal(b.named("onDiscard").length, 1)
	assert.equal(b.editor.querySelector(".pbx-rec-chip"), null)
	b.box.setRecording({state: "idle", label: ""})
	b.editor.dispatch("keydown", {key: "z", ctrlKey: true, shiftKey: false, metaKey: false, altKey: false, isComposing: false, keyCode: 0})
	assert.equal(b.editor.querySelector(".pbx-rec-chip"), null, "undo brings back no recording")
	// A voice message coming later (it was not thrown away elsewhere) goes where the caret is.
	b.box.insertFile(voiceOf(14, 2000))
	assert.equal(b.editor.querySelectorAll(".pbx-voice").length, 1)
	b.box.destroy()
})

await test("sent while it records: the content says where it was, counted in the text sent", async () => {
	const b = mountVoice(linux, "  hi there", [])
	b.place(4)
	b.box.setRecording({state: "recording", label: "0:01"})
	assert.equal(b.shown(), "  hi there")
	b.editor.dispatch("keydown", {key: "Enter", ctrlKey: false, shiftKey: false, metaKey: false, altKey: false, isComposing: false, keyCode: 0})
	const sent = b.named("onSubmit").map(([, content]) => content)
	assert.deepEqual(plain(sent), [{text: "hi there", files: [], voiceAt: 2}])
	// Sent, the box empties, its recording with it; nothing comes back once it stops.
	b.box.clear()
	b.box.setRecording({state: "idle", label: ""})
	// (Once the text sent has lifted away.)
	await new Promise((done) => setTimeout(done, 220))
	assert.equal(b.editor.querySelector(".pbx-rec-chip"), null)
	assert.equal(b.box.getContent().voiceAt, undefined)
	// Only a recording in the box: sent alone, at the start.
	const alone = mountVoice(linux, "", [])
	alone.box.setRecording({state: "recording", label: "0:01"})
	alone.editor.dispatch("keydown", {key: "Enter", ctrlKey: false, shiftKey: false, metaKey: false, altKey: false, isComposing: false, keyCode: 0})
	assert.deepEqual(plain(alone.named("onSubmit").map(([, content]) => content)), [{text: "", files: [], voiceAt: 0}])
	b.box.destroy()
	alone.box.destroy()
})

await test("put back while it records (a draft restored), the recording stays", () => {
	const b = mountVoice(linux, "", [])
	b.box.setRecording({state: "recording", label: "0:01"})
	b.box.setContent({text: "restored", files: []})
	assert.equal(b.editor.querySelectorAll(".pbx-rec-chip").length, 1)
	assert.deepEqual(plain(b.box.getContent()), {text: "restored", files: [], voiceAt: 8})
	b.box.destroy()
})

await test("a message edited (no tools) never takes a recording", () => {
	const host = new FakeElement("div")
	const box = linux.window.polybiusPrompt.mount(host, {tools: false, initial: {text: "x", files: []}})
	box.setRecording({state: "recording", label: "0:01"})
	assert.equal(host.querySelector(".pbx-rec-chip"), null)
	box.destroy()
})

// ---- Sending in a conversation: no send button; Enter on a computer, a bar on a touch screen -------------------

await test("in a conversation, no send button: Enter sends on a computer, Shift+Enter breaks the line", () => {
	const b = mountVoice(linux, "hello", [])
	const send = b.host.querySelector(".pbx-send")
	assert.ok(send, "(its element is there, unseen: prompt.css hides it in a conversation)")
	b.place(5)
	b.editor.dispatch("keydown", {key: "Enter", ctrlKey: false, shiftKey: true, metaKey: false, altKey: false, isComposing: false, keyCode: 0})
	assert.equal(b.named("onSubmit").length, 0)
	assert.equal(b.shown(), "hello\n")
	b.editor.dispatch("keydown", {key: "Enter", ctrlKey: false, shiftKey: false, metaKey: false, altKey: false, isComposing: false, keyCode: 0})
	assert.deepEqual(plain(b.named("onSubmit").map(([, content]) => content)), [{text: "hello", files: []}])
	b.box.destroy()
})

await test("Enter sends wherever the caret is, a code block too, and with the focus outside the box", () => {
	const b = mountVoice(linux, "```\ncode", [])
	b.place(6)
	b.editor.dispatch("keydown", {key: "Enter", ctrlKey: false, shiftKey: false, metaKey: false, altKey: false, isComposing: false, keyCode: 0})
	assert.equal(b.named("onSubmit").length, 1, "Enter in a code block sends")
	assert.equal(b.shown(), "```\ncode", "and breaks no line")
	b.box.destroy()

	// (Other tests' boxes are still there: this one is the one used last.)
	const away = mountVoice(linux, "hello", [])
	away.editor.dispatch("focus")
	away.editor.blur()
	const pressed = linux.window.dispatch("keydown", {key: "Enter", shiftKey: false, ctrlKey: false, metaKey: false, altKey: false, isComposing: false})
	assert.ok(pressed.defaultPrevented, "Enter with the focus elsewhere is the box's")
	assert.deepEqual(plain(away.named("onSubmit").map(([, content]) => content)), [{text: "hello", files: []}])
	// With Shift, or in a field of its own, it is left alone.
	linux.window.dispatch("keydown", {key: "Enter", shiftKey: true, ctrlKey: false, metaKey: false, altKey: false, isComposing: false})
	const field = new FakeElement("input")
	field.focus()
	const typed = linux.window.dispatch("keydown", {key: "Enter", shiftKey: false, ctrlKey: false, metaKey: false, altKey: false, isComposing: false})
	assert.ok(!typed.defaultPrevented, "a field keeps its Enter")
	field.blur()
	assert.equal(away.named("onSubmit").length, 1)
	away.box.destroy()
})

await test("the send bar: a swipe up far enough, or two quick taps, send; anything less does not", async () => {
	const b = mountVoice(linux, "hello", [])
	const bar = b.host.querySelector(".pbx-sendbar")
	assert.ok(bar, "a conversation's box has its send bar")
	assert.equal(bar.getAttribute("aria-label"), "Send")
	const sent = () => b.named("onSubmit").length
	let pointer = 20
	const down = (y) => {
		pointer++
		return bar.dispatch("pointerdown", {pointerId: pointer, clientY: y, pointerType: "touch"})
	}
	const move = (y) => bar.dispatch("pointermove", {pointerId: pointer, clientY: y})
	const up = (y) => bar.dispatch("pointerup", {pointerId: pointer, clientY: y})
	// A finger on it takes no focus from the text.
	assert.ok(down(500).defaultPrevented)
	move(490)
	assert.ok(!bar.hasAttribute("data-armed"), "not far enough yet")
	move(470)
	assert.ok(bar.hasAttribute("data-armed"), "far enough: it shows it will send")
	move(490)
	assert.ok(!bar.hasAttribute("data-armed"), "back down: it will not")
	up(490)
	assert.equal(sent(), 0)
	// Up past the distance, let go: it goes, even reported in one move at the lift (a flick).
	down(500)
	up(470)
	assert.equal(sent(), 1)
	// One tap does nothing; a second soon after sends.
	down(500)
	up(501)
	assert.equal(sent(), 1)
	down(500)
	up(500)
	assert.equal(sent(), 2)
	// Two taps far apart in time: nothing.
	down(500)
	up(500)
	await new Promise((done) => setTimeout(done, 450))
	down(500)
	up(500)
	assert.equal(sent(), 2)
	// A gesture the browser takes (cancelled): nothing, even far up.
	down(500)
	move(400)
	bar.dispatch("pointercancel", {pointerId: pointer, clientY: 400})
	assert.equal(sent(), 2)
	assert.ok(!bar.hasAttribute("data-armed"))
	// A screen reader's activation sends; a finger's click (after its own lift) does not again.
	bar.dispatch("click", {detail: 0})
	assert.equal(sent(), 3)
	bar.dispatch("click", {detail: 1})
	assert.equal(sent(), 3)
	b.box.destroy()
})

await test("the send bar sends nothing while there is nothing to send, and a recording is something to send", () => {
	const b = mountVoice(linux, "", [])
	const bar = b.host.querySelector(".pbx-sendbar")
	bar.dispatch("pointerdown", {pointerId: 1, clientY: 500})
	bar.dispatch("pointerup", {pointerId: 1, clientY: 400})
	assert.equal(b.named("onSubmit").length, 0)
	b.box.setRecording({state: "recording", label: "0:01"})
	bar.dispatch("pointerdown", {pointerId: 2, clientY: 500})
	bar.dispatch("pointerup", {pointerId: 2, clientY: 400})
	assert.deepEqual(plain(b.named("onSubmit").map(([, content]) => content)), [{text: "", files: [], voiceAt: 0}])
	b.box.destroy()
})

await test("a message edited keeps its own button and has no send bar", () => {
	const host = new FakeElement("div")
	const box = linux.window.polybiusPrompt.mount(host, {look: "bubble", tools: false, initial: {text: "x", files: []}})
	assert.equal(host.querySelector(".pbx-sendbar"), null)
	assert.ok(host.querySelector(".pbx-send"))
	box.destroy()
})

// ---- Files moved in the text, as pictures in a document ----------------------------------------------------------

// The screen, for the moves: a point at x is over the offset x / 10 of the text (as `caretRangeFromPoint` says).
function screenOf(P, editor) {
	document.caretRangeFromPoint = (x) => {
		const point = P.pointIn(editor, P.scanEditor(editor), Math.floor(x / 10))
		return {startContainer: point.node, startOffset: point.offset}
	}
	return () => delete document.caretRangeFromPoint
}

const imageOf = (n) => ({key: `i${n}`, name: `p${n}.png`, mime: "image/png", size: 10, kind: "image", url: `blob:p${n}`})
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms))
const keyOf = (key, mods = {}) => ({key, shiftKey: false, ctrlKey: false, metaKey: false, altKey: false, isComposing: false, keyCode: 0, ...mods})

await test("a picture or a video stands as a miniature, sound as its player, any other file as a square of its kind", () => {
	const files = [
		imageOf(1),
		{key: "d", name: "site.zip", mime: "application/octet-stream", size: 9, kind: "file"},
		{key: "v", id: fileId(5), name: "clip.mp4", mime: "video/mp4", size: 9, kind: "file", url: `/api/files/${fileId(5)}`},
		{key: "s", id: fileId(6), name: "song.mp3", mime: "audio/mpeg", size: 9, kind: "file", url: `/api/files/${fileId(6)}`, audio_ms: 3_725_000},
	]
	const b = mountVoice(linux, "a @F b @F c @F d @F", files)
	const [picture, archive, video, sound] = b.editor.querySelectorAll(".pbx-chip")
	assert.ok(picture.classList.contains("pbx-shot"))
	assert.equal(picture.querySelector("img").src, "blob:p1")
	assert.ok(archive.classList.contains("pbx-tile") && !archive.classList.contains("pbx-shot"))
	assert.equal(archive.querySelector(".pbx-tile-type").textContent, "ZIP")
	assert.ok(video.classList.contains("pbx-shot") && video.classList.contains("pbx-video"))
	assert.equal(video.querySelector("video").src, `/api/files/${fileId(5)}#t=0.1`)
	assert.ok(sound.classList.contains("pbx-audio") && !sound.classList.contains("pbx-voice"))
	assert.equal(sound.dataset.audio, `/api/files/${fileId(6)}`)
	assert.equal(sound.querySelector('[data-part="total"]').textContent, "1:02:05", "no limit to its length")
	assert.ok(sound.querySelector('[data-part="track"]') && sound.querySelector('[data-part="speed"]'))
	assert.ok(!sound.querySelector('[data-part="text"]'), "no transcript")
	b.box.destroy()
})

await test("a Markdown document or a PDF, once uploaded, stands as a small page", async () => {
	const fetched = []
	const kept = globalThis.fetch
	globalThis.fetch = async (url) => {
		fetched.push(url)
		return {ok: true, text: async () => "# Plan\nFirst steps"}
	}
	try {
		const pdf = {key: "a1", id: fileId(1), name: "deck.pdf", mime: "application/pdf", size: 9, kind: "file", page: `/api/files/${fileId(1)}/page`}
		const md = {key: "a2", id: fileId(2), name: "Plan.md", mime: "text/markdown", size: 9, kind: "file", page: `/api/files/${fileId(2)}/page`}
		const uploading = {key: "u3", name: "Draft.md", mime: "text/markdown", size: 9, kind: "file", pending: true}
		const b = mountVoice(linux, "a @F b @F c @F", [pdf, md, uploading])
		const [first, second, third] = b.editor.querySelectorAll(".pbx-chip")
		assert.ok(first.classList.contains("pbx-shot") && first.classList.contains("pbx-page"))
		assert.ok(first.querySelector(".pbx-page-pdf"))
		assert.equal(first.querySelector("img").src, `/api/files/${fileId(1)}/page`)
		assert.ok(first.querySelector(".pbx-icon"), "its icon under it, in case it cannot be drawn")
		assert.ok(second.classList.contains("pbx-page"))
		await sleep(0)
		assert.equal(second.querySelector(".pbx-page-text").textContent, "# Plan\nFirst steps")
		assert.deepEqual(fetched, [`/api/files/${fileId(2)}/page`])
		assert.ok(third.classList.contains("pbx-tile") && !third.classList.contains("pbx-page"), "a square while it uploads")
		b.box.destroy()
	} finally {
		globalThis.fetch = kept
	}
})

await test("a mouse moves a file in the text: pressed, dragged, the text flowing around it live, let go there", () => {
	const b = mountVoice(linux, "ab @F cd ef", [imageOf(1)])
	const forget = screenOf(linux, b.editor)
	try {
		const chip = b.editor.querySelector(".pbx-chip")
		const down = b.editor.dispatch("pointerdown", {target: chip, pointerType: "mouse", button: 0, pointerId: 3, isPrimary: true, clientX: 35, clientY: 0})
		assert.ok(down.defaultPrevented, "no text selected, nothing dragged by the browser")
		// Within the slop: a press, nothing moves.
		document.dispatch("pointermove", {pointerId: 3, clientX: 39, clientY: 0})
		assert.equal(b.shown(), "ab @F cd ef")
		assert.ok(!chip.hasAttribute("data-moving"))
		// Dragged: lifted; once a frame, it goes where it would land, the text flowing around it (the same node).
		const changes = b.named("onChange").length
		document.dispatch("pointermove", {pointerId: 3, clientX: 85, clientY: 0})
		assert.ok(chip.hasAttribute("data-moving"))
		assert.equal(b.shown(), "ab @F cd ef", "laid out once a frame, not at every move")
		b.flush()
		assert.equal(b.shown(), "ab  cd @Fef", "the text flows around it where it would land")
		assert.equal(b.editor.querySelector(".pbx-chip"), chip)
		assert.ok(chip.hasAttribute("data-moving"))
		// A pointer still (within the slop) leaves it there, whatever the text under it now.
		document.dispatch("pointermove", {pointerId: 3, clientX: 88, clientY: 0})
		b.flush()
		assert.equal(b.shown(), "ab  cd @Fef")
		document.dispatch("pointermove", {pointerId: 3, clientX: 15, clientY: 0})
		b.flush()
		assert.equal(b.shown(), "a@Fb  cd ef")
		assert.equal(b.named("onChange").length, changes, "said once it is let go, not at every step")
		// Let go: it stays there, the same node (a picture is not drawn again, a voice message keeps playing).
		document.dispatch("pointerup", {pointerId: 3, clientX: 15, clientY: 0})
		assert.equal(b.editor.querySelector(".pbx-chip"), chip)
		assert.ok(!chip.hasAttribute("data-moving"))
		assert.equal(b.shown(), "a@Fb  cd ef")
		const [, content] = b.named("onChange").at(-1)
		assert.equal(content.text.replaceAll(linux.OBJECT, "@F"), "a@Fb  cd ef")
		assert.equal(content.files[0].key, "i1")
		// One step to undo.
		b.editor.dispatch("keydown", keyOf("z", {ctrlKey: true}))
		assert.equal(b.shown(), "ab @F cd ef")
	} finally {
		forget()
		b.box.destroy()
	}
})

await test("files keep their order among themselves as one moves past another", () => {
	const b = mountVoice(linux, "@F x @F", [imageOf(1), imageOf(2)])
	const forget = screenOf(linux, b.editor)
	try {
		const first = b.editor.querySelectorAll(".pbx-chip")[0]
		b.editor.dispatch("pointerdown", {target: first, pointerType: "mouse", button: 0, pointerId: 1, isPrimary: true, clientX: 5, clientY: 0})
		document.dispatch("pointermove", {pointerId: 1, clientX: 55, clientY: 0})
		document.dispatch("pointerup", {pointerId: 1, clientX: 55, clientY: 0})
		assert.equal(b.shown(), " x @F@F")
		assert.deepEqual(plain(b.box.getContent().files.map((file) => file.key)), ["i2", "i1"])
	} finally {
		forget()
		b.box.destroy()
	}
})

await test("Escape puts a file being moved back where it was, and nothing is said", () => {
	const b = mountVoice(linux, "ab @F cd", [imageOf(1)])
	const forget = screenOf(linux, b.editor)
	try {
		const chip = b.editor.querySelector(".pbx-chip")
		const changes = b.named("onChange").length
		b.editor.dispatch("pointerdown", {target: chip, pointerType: "mouse", button: 0, pointerId: 2, isPrimary: true, clientX: 35, clientY: 0})
		document.dispatch("pointermove", {pointerId: 2, clientX: 5, clientY: 0})
		b.flush()
		assert.equal(b.shown(), "@Fab  cd", "where it would land, live")
		const escape = b.editor.dispatch("keydown", keyOf("Escape"))
		assert.ok(escape.defaultPrevented)
		assert.equal(b.shown(), "ab @F cd")
		assert.equal(b.editor.querySelector(".pbx-chip"), chip)
		document.dispatch("pointerup", {pointerId: 2, clientX: 5, clientY: 0})
		assert.equal(b.shown(), "ab @F cd")
		assert.equal(b.named("onChange").length, changes)
		// A pointer the browser takes back does the same.
		b.editor.dispatch("pointerdown", {target: chip, pointerType: "mouse", button: 0, pointerId: 4, isPrimary: true, clientX: 35, clientY: 0})
		document.dispatch("pointermove", {pointerId: 4, clientX: 85, clientY: 0})
		document.dispatch("pointercancel", {pointerId: 4})
		assert.equal(b.shown(), "ab @F cd")
	} finally {
		forget()
		b.box.destroy()
	}
})

await test("a voice message moves from any part (play, bars, speed, transcript) without firing its action", async () => {
	const b = mountVoice(linux, "hi @F there", [voiceOf(5)])
	const forget = screenOf(linux, b.editor)
	try {
		const chip = b.editor.querySelector(".pbx-chip")
		const play = b.part(chip, "play")
		const bars = b.part(chip, "bars")
		bars.getBoundingClientRect = () => ({left: 100, top: 0, right: 300, bottom: 30, width: 200, height: 30})
		// Dragging from play moves the chip and suppresses its trailing click (no play).
		b.editor.dispatch("pointerdown", {target: play, pointerType: "mouse", button: 0, pointerId: 1, isPrimary: true, clientX: 35, clientY: 0})
		document.dispatch("pointermove", {pointerId: 1, clientX: 115, clientY: 0})
		document.dispatch("pointerup", {pointerId: 1, clientX: 115, clientY: 0})
		assert.equal(b.shown(), "hi  there@F")
		b.click(play)
		assert.equal(b.named("onPlay").length, 0, "the click its lift brings plays nothing")
		// Dragging from its bars moves the chip too and neither seeks nor plays.
		b.editor.dispatch("pointerdown", {target: bars, pointerType: "mouse", button: 0, pointerId: 2, isPrimary: true, clientX: 95, clientY: 0})
		document.dispatch("pointermove", {pointerId: 2, clientX: 5, clientY: 0})
		document.dispatch("pointerup", {pointerId: 2, clientX: 5, clientY: 0})
		assert.equal(b.shown(), "@Fhi  there")
		b.click(bars, {clientX: 150, clientY: 10})
		assert.equal(b.named("onSeek").length, 0, "dragging bars never seeks")
		assert.equal(b.named("onPlay").length, 0, "dragging bars never plays")
		// A fresh press and release right after (without waiting) still triggers its action.
		b.editor.dispatch("pointerdown", {target: bars, pointerType: "mouse", button: 0, pointerId: 3, isPrimary: true, clientX: 150, clientY: 10})
		document.dispatch("pointerup", {pointerId: 3, clientX: 150, clientY: 10})
		b.click(bars, {clientX: 150, clientY: 10})
		assert.equal(b.named("onSeek").length, 1, "releasing without moving on bars seeks")
		// Touch: moving before hold pans (scrolls) without playing; holding lifts and moves from bars without playing/seeking.
		b.editor.scrollTop = 50
		b.editor.dispatch("pointerdown", {target: play, pointerType: "touch", button: 0, pointerId: 4, isPrimary: true, clientX: 5, clientY: 0})
		b.editor.dispatch("touchstart", {target: play, touches: [{clientX: 5, clientY: 0}]})
		b.editor.dispatch("touchmove", {target: play, touches: [{clientX: 5, clientY: 40}]})
		const panEnd = b.editor.dispatch("touchend", {target: play, touches: []})
		assert.ok(panEnd.defaultPrevented, "a touch pan prevents any synthetic click")
		b.click(play)
		assert.equal(b.named("onPlay").length, 0, "panning a voice chip never plays")
		b.editor.dispatch("pointerdown", {target: bars, pointerType: "touch", button: 0, pointerId: 5, isPrimary: true, clientX: 5, clientY: 0})
		b.editor.dispatch("touchstart", {target: bars, touches: [{clientX: 5, clientY: 0}]})
		await sleep(400)
		assert.ok(chip.hasAttribute("data-moving"), "holding bars lifts the voice chip")
		b.editor.dispatch("touchmove", {target: bars, touches: [{clientX: 115, clientY: 0}]})
		b.editor.dispatch("touchend", {target: bars, touches: []})
		assert.equal(b.shown(), "hi  there@F")
		b.click(bars, {clientX: 200, clientY: 10})
		assert.equal(b.named("onSeek").length, 1, "touch drag on bars never seeks")
		assert.equal(b.named("onPlay").length, 0, "touch drag on bars never plays")
		// Keyboard activation (`detail: 0`) is never swallowed by a preceding drag even when no trailing pointer click arrived.
		b.editor.dispatch("pointerdown", {target: play, pointerType: "mouse", button: 0, pointerId: 6, isPrimary: true, clientX: 95, clientY: 0})
		document.dispatch("pointermove", {pointerId: 6, clientX: 5, clientY: 0})
		document.dispatch("pointerup", {pointerId: 6, clientX: 5, clientY: 0})
		b.click(play, {detail: 0})
		assert.equal(b.named("onPlay").length, 1, "keyboard click works right after a drag")
		// If a browser fires no trailing click at all after a drag, the guard expires on the next turn (and a click outside a chip clears it).
		b.editor.dispatch("pointerdown", {target: play, pointerType: "mouse", button: 0, pointerId: 7, isPrimary: true, clientX: 5, clientY: 0})
		document.dispatch("pointermove", {pointerId: 7, clientX: 115, clientY: 0})
		document.dispatch("pointerup", {pointerId: 7, clientX: 115, clientY: 0})
		b.click(b.editor)
		b.click(play)
		assert.equal(b.named("onPlay").length, 2, "clicking outside a chip clears the drag guard")
		b.editor.dispatch("pointerdown", {target: play, pointerType: "mouse", button: 0, pointerId: 8, isPrimary: true, clientX: 95, clientY: 0})
		document.dispatch("pointermove", {pointerId: 8, clientX: 5, clientY: 0})
		document.dispatch("pointerup", {pointerId: 8, clientX: 5, clientY: 0})
		await sleep(5)
		b.click(play)
		assert.equal(b.named("onPlay").length, 3, "the drag guard clears itself after the turn when no trailing click fires")
	} finally {
		forget()
		b.box.destroy()
	}
})

await test("an audio file chip moves from play or track without playing or seeking, and acts on click without moving", () => {
	const actions = []
	const prev = linux.window.polybiusAudioFiles
	linux.window.polybiusAudioFiles = {
		show() {},
		measure: () => Promise.resolve(0),
		toggle(el) { actions.push(["toggle", el.dataset.audio]) },
		nextSpeed(el) { actions.push(["speed", el.dataset.audio]) },
		seekTo(el, _track, x) { actions.push(["seek", el.dataset.audio, x]) },
	}
	const audioFile = {key: "a1", id: fileId(9), name: "clip.mp3", url: "/api/attachments/a1", content_type: "audio/mpeg", audio_ms: 12000}
	const b = mountVoice(linux, "hi @F there", [audioFile])
	const forget = screenOf(linux, b.editor)
	try {
		const chip = b.editor.querySelector(".pbx-chip.pbx-audio")
		const play = b.part(chip, "play")
		const track = b.part(chip, "track")
		const speed = b.part(chip, "speed")
		// Dragging by play moves the chip and triggers no action.
		b.editor.dispatch("pointerdown", {target: play, pointerType: "mouse", button: 0, pointerId: 1, isPrimary: true, clientX: 35, clientY: 0})
		document.dispatch("pointermove", {pointerId: 1, clientX: 115, clientY: 0})
		document.dispatch("pointerup", {pointerId: 1, clientX: 115, clientY: 0})
		assert.equal(b.shown(), "hi  there@F")
		b.click(play)
		assert.deepEqual(actions, [], "dragging audio play triggers nothing")
		// Dragging by track moves it back and triggers no seek.
		b.editor.dispatch("pointerdown", {target: track, pointerType: "mouse", button: 0, pointerId: 2, isPrimary: true, clientX: 95, clientY: 0})
		document.dispatch("pointermove", {pointerId: 2, clientX: 5, clientY: 0})
		document.dispatch("pointerup", {pointerId: 2, clientX: 5, clientY: 0})
		assert.equal(b.shown(), "@Fhi  there")
		b.click(track, {clientX: 140, clientY: 5})
		assert.deepEqual(actions, [], "dragging audio track triggers no seek")
		// Clicking without moving triggers play, speed, and track seek.
		b.editor.dispatch("pointerdown", {target: play, pointerType: "mouse", button: 0, pointerId: 3, isPrimary: true, clientX: 5, clientY: 0})
		document.dispatch("pointerup", {pointerId: 3, clientX: 5, clientY: 0})
		b.click(play)
		b.editor.dispatch("pointerdown", {target: speed, pointerType: "mouse", button: 0, pointerId: 4, isPrimary: true, clientX: 5, clientY: 0})
		document.dispatch("pointerup", {pointerId: 4, clientX: 5, clientY: 0})
		b.click(speed)
		b.editor.dispatch("pointerdown", {target: track, pointerType: "mouse", button: 0, pointerId: 5, isPrimary: true, clientX: 140, clientY: 5})
		document.dispatch("pointerup", {pointerId: 5, clientX: 140, clientY: 5})
		b.click(track, {clientX: 140, clientY: 5})
		assert.deepEqual(actions, [["toggle", "/api/attachments/a1"], ["speed", "/api/attachments/a1"], ["seek", "/api/attachments/a1", 140]])
	} finally {
		linux.window.polybiusAudioFiles = prev
		forget()
		b.box.destroy()
	}
})

await test("a mouse pressed on a voice message's play and let go without moving plays it", () => {
	const b = mountVoice(linux, "hi @F", [voiceOf(5)])
	try {
		const chip = b.editor.querySelector(".pbx-chip")
		const play = b.part(chip, "play")
		// (The last move's click guard has long passed: a fresh box.)
		b.editor.dispatch("pointerdown", {target: play, pointerType: "mouse", button: 0, pointerId: 1, isPrimary: true, clientX: 35, clientY: 0})
		document.dispatch("pointerup", {pointerId: 1, clientX: 35, clientY: 0})
		b.click(play)
		assert.equal(b.named("onPlay").length, 1)
		assert.equal(b.shown(), "hi @F")
	} finally {
		b.box.destroy()
	}
})

await test("a finger held on a file lifts it, then moves it; a finger that moves first scrolls, and a tap stays a tap", async () => {
	const b = mountVoice(linux, "ab @F cd ef", [imageOf(1)])
	const forget = screenOf(linux, b.editor)
	try {
		const chip = b.editor.querySelector(".pbx-chip")
		const down = (id, x) => {
			b.editor.dispatch("pointerdown", {target: chip, pointerType: "touch", button: 0, pointerId: id, isPrimary: true, clientX: x * 10 + 5, clientY: 0})
			b.editor.dispatch("touchstart", {target: chip, touches: [{clientX: x * 10 + 5, clientY: 0}]})
		}
		// Moved at once: a scroll, the box's own (the browser's was kept from the finger); nothing moves.
		down(1, 3)
		b.editor.scrollTop = 50
		b.editor.dispatch("touchmove", {target: chip, touches: [{clientX: 35, clientY: 40}]})
		assert.equal(b.editor.scrollTop, 10, "the text follows the finger")
		await sleep(400)
		assert.ok(!chip.hasAttribute("data-moving"))
		b.editor.dispatch("touchend", {target: chip, touches: []})
		assert.equal(b.shown(), "ab @F cd ef")
		// Held: lifted; then it follows the finger, the text kept from scrolling.
		down(2, 3)
		await sleep(400)
		assert.ok(chip.hasAttribute("data-moving"))
		const moved = b.editor.dispatch("touchmove", {target: chip, touches: [{clientX: 105, clientY: 0}]})
		assert.ok(moved.defaultPrevented)
		assert.equal(b.shown(), "ab @F cd ef", "it goes once let go")
		const lift = b.editor.dispatch("touchend", {target: chip, touches: []})
		assert.ok(lift.defaultPrevented, "its lift brings no click")
		assert.ok(!chip.hasAttribute("data-moving"))
		assert.equal(b.shown(), "ab  cd ef@F")
		assert.equal(b.host.querySelector(".pbx-preview[data-shown]"), null, "no preview from its lift")
		// A short tap: its preview, and nothing moves.
		await sleep(450)
		down(3, 3)
		b.editor.dispatch("touchend", {target: chip, touches: []})
		assert.equal(b.shown(), "ab  cd ef@F")
	} finally {
		forget()
		b.box.destroy()
	}
})

await test("a recording stays where it records", () => {
	const b = mountVoice(linux, "hello world", [])
	const forget = screenOf(linux, b.editor)
	try {
		b.place(5)
		b.box.setRecording({state: "recording", label: "0:01"})
		const chip = b.editor.querySelector(".pbx-rec-chip")
		b.editor.dispatch("pointerdown", {target: chip, pointerType: "mouse", button: 0, pointerId: 1, isPrimary: true, clientX: 55, clientY: 0})
		document.dispatch("pointermove", {pointerId: 1, clientX: 5, clientY: 0})
		document.dispatch("pointerup", {pointerId: 1, clientX: 5, clientY: 0})
		assert.ok(!chip.hasAttribute("data-moving"))
		assert.equal(plain(b.box.getContent()).voiceAt, 5)
	} finally {
		forget()
		b.box.destroy()
	}
})

await test("suggested words are asked in a pause, shown as pills above the box, followed as typed and taken", async () => {
	const host = new FakeElement("div")
	const asked = []
	const box = linux.window.polybiusPrompt.mount(host, {initial: {text: "", files: []}, onSuggest: (text) => asked.push(text)})
	const editor = host.querySelector(".pbx-editor")
	const row = host.querySelector(".pbx-suggest")
	// (The pills' words, left to right, as they show; null: none.)
	const shown = () => (row.hidden ? null : row.querySelectorAll(".pbx-suggest-pill").map((p) => p.textContent))
	const likeliest = () => row.querySelector(".pbx-suggest-pill[data-likeliest]")?.textContent ?? null
	const words = (...pairs) => pairs.map(([word, rest]) => ({word, rest}))
	try {
		// (Nothing of them is in the text's layer: the text is never laid out again for them.)
		assert.ok(!host.querySelector(".pbx-layer").contains(row))
		const key = (name, keyCode) => editor.dispatch("keydown", {key: name, shiftKey: false, ctrlKey: false, metaKey: false, altKey: false, isComposing: false, keyCode})
		// An empty box without the focus: nothing asked, nothing shown.
		box.setSuggesting(true)
		await new Promise((done) => setTimeout(done, 520))
		assert.deepEqual(asked, [])
		assert.equal(shown(), null)
		// Focused but empty, still nothing asked: Tab and → are left alone (Tab moves the focus on).
		box.focus()
		editor.dispatch("focus")
		await new Promise((done) => setTimeout(done, 520))
		assert.deepEqual(asked, [])
		assert.ok(!key("Tab", 9).defaultPrevented)
		assert.ok(!key("ArrowRight", 39).defaultPrevented)
		assert.equal(box.getContent().text, "")
		// Holding words, the caret at their end: asked after the pause, and shown, the likeliest in the middle.
		box.setContent({text: "Hi ", files: []})
		selection.collapse(editor.firstChild ?? editor, (editor.firstChild ?? editor).data?.length ?? 0)
		document.dispatch("selectionchange")
		await new Promise((done) => setTimeout(done, 520))
		assert.deepEqual(asked, ["Hi "])
		box.offerSuggestion("Hi ", words(["Shall", "Shall"], ["Can", "Can"], ["We", "We"]))
		assert.deepEqual(shown(), ["Can", "Shall", "We"])
		assert.equal(likeliest(), "Shall")
		// (A screen reader is told the words, the likeliest first, and how to take them.)
		const said = () => host.querySelector(".pbx-said")
		assert.equal(said().getAttribute("aria-live"), "polite")
		assert.equal(said().textContent, "Suggested: Shall, Can, We. Tab takes Shall, Escape puts them away.")
		// (Blurred, they go; focused again, they are asked again.)
		const tick = () => new Promise((done) => setTimeout(done))
		editor.blur()
		editor.dispatch("blur")
		await tick()
		assert.equal(shown(), null)
		box.focus()
		editor.dispatch("focus")
		box.offerSuggestion("Hi ", words(["Shall", "Shall"], ["Can", "Can"]))
		// (Blurred by a press elsewhere, they stay until it is released and its click has landed: what stands above
		// them, the way back to the latest, would come down from under the pointer and lose the click.)
		document.dispatch("pointerdown", {pointerType: "mouse", button: 0})
		editor.blur()
		editor.dispatch("blur")
		await tick()
		assert.deepEqual(shown(), ["Shall", "Can"], "the words gone under a press")
		// (Nor by the change of the selection that follows the blur in some engines.)
		document.dispatch("selectionchange")
		await tick()
		assert.deepEqual(shown(), ["Shall", "Can"], "the words gone under a press, the selection changed")
		// (An element's blur passing through the window releases nothing: only the window's own.)
		linux.window.dispatch("blur", {target: editor})
		await tick()
		assert.deepEqual(shown(), ["Shall", "Can"], "the words gone at the box's blur through the window")
		document.dispatch("pointerup", {pointerType: "mouse"})
		assert.deepEqual(shown(), ["Shall", "Can"], "the words gone before the press's click")
		await tick()
		assert.equal(shown(), null)
		// Each other way a press ends lets them go too: cancelled, the window's own blur, the button found up as the
		// pointer moves; and the focus back in the box before it ends keeps them.
		const pressedAway = async () => {
			box.focus()
			editor.dispatch("focus")
			box.offerSuggestion("Hi ", words(["Shall", "Shall"], ["Can", "Can"]))
			document.dispatch("pointerdown", {pointerType: "mouse", button: 0})
			editor.blur()
			editor.dispatch("blur")
			await tick()
			assert.deepEqual(shown(), ["Shall", "Can"], "the words gone under a press")
		}
		for (const [end, how] of [
			[() => document.dispatch("pointercancel", {pointerType: "mouse"}), "cancelled"],
			[() => linux.window.dispatch("blur"), "the window's blur"],
			[() => document.dispatch("pointermove", {pointerType: "mouse", buttons: 0}), "the button found up"],
		]) {
			await pressedAway()
			end()
			await tick()
			assert.equal(shown(), null, `the words kept once the press ended (${how})`)
		}
		await pressedAway()
		document.dispatch("pointermove", {pointerType: "mouse", buttons: 1})
		box.focus()
		editor.dispatch("focus")
		document.dispatch("pointerup", {pointerType: "mouse"})
		await tick()
		assert.deepEqual(shown(), ["Shall", "Can"], "the words gone, the focus back in the box")
		// (Another button's press, or a finger's, holds nothing: they go a moment after the blur.)
		for (const press of [{pointerType: "mouse", button: 2}, {pointerType: "touch", button: 0}]) {
			document.dispatch("pointerdown", press)
			editor.blur()
			editor.dispatch("blur")
			await tick()
			assert.equal(shown(), null, `the words kept under a press of ${JSON.stringify(press)}`)
			document.dispatch("pointerup", press)
			box.focus()
			editor.dispatch("focus")
			box.offerSuggestion("Hi ", words(["Shall", "Shall"], ["Can", "Can"]))
		}
		editor.blur()
		editor.dispatch("blur")
		await tick()
		box.focus()
		editor.dispatch("focus")
		box.offerSuggestion("Hi ", words(["Shall", "Shall"], ["Sure", "Sure"]))
		assert.deepEqual(shown(), ["Shall", "Sure"], "of two, the likeliest first")
		// Typed as they say: those that still fit stay; Tab takes the likeliest, a space after it.
		// (`past`: the browser types it in itself, with no `beforeinput` first.)
		const typedIn = (data, past = false) => {
			const event = past ? null : editor.dispatch("beforeinput", {inputType: "insertText", data, isComposing: false, getTargetRanges: () => []})
			if (!event?.defaultPrevented) {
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
		}
		typedIn("Sh")
		assert.deepEqual(shown(), ["Shall"])
		assert.ok(key("Tab", 9).defaultPrevented)
		assert.equal(box.getContent().text, "Hi Shall ")
		assert.equal(shown(), null)
		// (A comma typed right after takes its space's place.)
		typedIn(",")
		assert.equal(box.getContent().text, "Hi Shall, ")
		typedIn("!")
		assert.equal(box.getContent().text, "Hi Shall, !", "only right after the word taken")
		// (The browser typing the comma in itself, past `beforeinput`: in the space's place all the same.)
		box.setContent({text: "Shall ", files: []})
		selection.collapse(editor.firstChild ?? editor, (editor.firstChild ?? editor).data?.length ?? 0)
		document.dispatch("selectionchange")
		box.offerSuggestion("Shall ", words(["we", "we"]))
		assert.ok(key("Tab", 9).defaultPrevented)
		assert.equal(box.getContent().text, "Shall we ")
		typedIn(",", true)
		assert.equal(box.getContent().text, "Shall we, ")
		typedIn(".", true)
		assert.equal(box.getContent().text, "Shall we, .", "only right after the word taken")
		// (Back to "Shall ", the caret at its end.)
		box.setContent({text: "Shall ", files: []})
		selection.collapse(editor.firstChild ?? editor, (editor.firstChild ?? editor).data?.length ?? 0)
		document.dispatch("selectionchange")
		// A tap on a pill takes its word once the press ends (the press takes no focus); a full stop typed right after
		// takes the space's place, a question mark never (French writes a space before it).
		box.offerSuggestion("Shall ", words(["we", "we"], ["I", "I"], ["you", "you"]))
		assert.deepEqual(shown(), ["I", "we", "you"])
		const pill = row.querySelectorAll(".pbx-suggest-pill").find((p) => p.textContent === "you")
		assert.ok(row.dispatch("pointerdown", {target: pill, pointerType: "touch", button: 0}).defaultPrevented)
		assert.equal(box.getContent().text, "Shall ", "nothing taken on the press alone")
		assert.ok(row.dispatch("click", {target: pill, detail: 1}).defaultPrevented)
		assert.equal(box.getContent().text, "Shall you ")
		typedIn("?")
		assert.equal(box.getContent().text, "Shall you ?")
		// Something else typed: the words go, and are asked again after the pause.
		box.offerSuggestion("Shall you ?", words([" At", " At"]))
		assert.deepEqual(shown(), ["At"])
		typedIn("!")
		assert.equal(shown(), null)
		await new Promise((done) => setTimeout(done, 520))
		assert.equal(asked.at(-1), "Shall you ?!")
		// A late answer for an older text that no longer fits is dropped; Escape puts the words away.
		box.offerSuggestion("Shall", words([" go", " go"]))
		assert.equal(shown(), null)
		box.offerSuggestion("Shall you ?!", words(["Tomorrow", " Tomorrow"]))
		assert.deepEqual(shown(), ["Tomorrow"])
		assert.ok(key("Escape", 27).defaultPrevented)
		assert.equal(shown(), null)
		// With no words shown, Escape is left alone.
		assert.ok(!key("Escape", 27).defaultPrevented)
		// After some text, the screen reader is told Tab takes the likeliest, once since the box was focused (told so
		// already, the words alone now); focused again, it is told again. Shift+Tab moves the focus back as ever.
		box.offerSuggestion("Shall you ?!", words(["Tomorrow", " Tomorrow"]))
		assert.equal(said().textContent, "Suggested: Tomorrow.")
		assert.ok(key("Escape", 27).defaultPrevented)
		editor.dispatch("focus")
		box.offerSuggestion("Shall you ?!", words(["Tomorrow", " Tomorrow"]))
		assert.equal(said().textContent, "Suggested: Tomorrow. Tab takes Tomorrow, Escape puts them away.")
		assert.ok(!editor.dispatch("keydown", {key: "Tab", shiftKey: true, ctrlKey: false, metaKey: false, altKey: false, isComposing: false, keyCode: 9}).defaultPrevented)
		assert.deepEqual(shown(), ["Tomorrow"])
		// While a voice message records, none show.
		box.setRecording({state: "recording", label: "0:01"})
		assert.equal(shown(), null)
		assert.equal(said().textContent, "")
		box.setRecording({state: "idle", label: ""})
		// Full stops typed one after another after a word taken make an ellipsis in the space's place; so does the
		// ellipsis character, and a full stop typed through `beforeinput` as through the browser itself.
		for (const [marks, past, made] of [[["."], false, "Shall we. "], [[".", ".", "."], false, "Shall we... "], [["…"], false, "Shall we… "], [[".", "."], true, "Shall we.. "]]) {
			box.setContent({text: "Shall ", files: []})
			selection.collapse(editor.firstChild ?? editor, (editor.firstChild ?? editor).data?.length ?? 0)
			document.dispatch("selectionchange")
			box.offerSuggestion("Shall ", words(["we", "we"]))
			assert.ok(key("Tab", 9).defaultPrevented)
			for (const mark of marks) typedIn(mark, past)
			assert.equal(box.getContent().text, made, `${marks.join("")}${past ? ", typed in by the browser" : ""}`)
		}
		box.setContent({text: "Shall you ?!", files: []})
		selection.collapse(editor.firstChild ?? editor, (editor.firstChild ?? editor).data?.length ?? 0)
		document.dispatch("selectionchange")
		// Disabled: they go, and a click takes nothing.
		box.offerSuggestion("Shall you ?!", words(["Tomorrow", " Tomorrow"]))
		const offered = row.querySelector(".pbx-suggest-pill")
		box.setDisabled(true)
		assert.equal(shown(), null)
		row.dispatch("click", {target: offered, detail: 1})
		assert.equal(box.getContent().text, "Shall you ?!")
		box.setDisabled(false)
		box.setSuggesting(false)
		box.offerSuggestion("Shall you ?!", words(["Tomorrow", " Tomorrow"]))
		assert.equal(shown(), null)
	} finally {
		box.destroy()
	}
})

await test("Polybius's keyboard's Tab takes the likeliest suggested word, as Tab does", () => {
	let hooks = null
	linux.window.polybiusKeyboard = {wanted: () => true, show: (given) => (hooks = given), hide() {}}
	const host = new FakeElement("div")
	const box = linux.window.polybiusPrompt.mount(host, {initial: {text: "Shall ", files: []}, onSuggest: () => {}})
	const editor = host.querySelector(".pbx-editor")
	try {
		box.setSuggesting(true)
		box.focus()
		editor.dispatch("focus")
		selection.collapse(editor.firstChild, editor.firstChild.data.length)
		document.dispatch("selectionchange")
		box.offerSuggestion("Shall ", [{word: "we", rest: "we"}])
		assert.equal(host.querySelector(".pbx-suggest").hidden, false)
		hooks.tab()
		assert.equal(box.getContent().text, "Shall we ")
		// (No words showing: a tab, typed.)
		hooks.tab()
		assert.equal(box.getContent().text, "Shall we \t")
	} finally {
		box.destroy()
		delete linux.window.polybiusKeyboard
	}
})

await test("an empty box, or one holding only spaces, zero-width anchors or a file, is never asked for suggested words", async () => {
	for (const initial of [
		{text: "", files: []},
		{text: " ", files: []},
		{text: "   \t\n\u00a0", files: []},
		{text: "\u200b", files: []},
		{text: "\u200b   ", files: []},
		{text: `${linux.OBJECT} `, files: [voiceOf(0)]},
	]) {
		const host = new FakeElement("div")
		const asked = []
		const box = linux.window.polybiusPrompt.mount(host, {initial, onSuggest: (text) => asked.push(text)})
		const row = host.querySelector(".pbx-suggest")
		try {
			box.setSuggesting(true)
			box.focus()
			host.querySelector(".pbx-editor").dispatch("focus")
			await new Promise((done) => setTimeout(done, 520))
			assert.deepEqual(asked, [], `asked for ${JSON.stringify(initial.text)}`)
			// (Words offered all the same, the host answering late: none shows.)
			box.offerSuggestion(initial.text, [{word: "Good", rest: "Good"}])
			assert.equal(row.hidden, true, `shown for ${JSON.stringify(initial.text)}`)
		} finally {
			box.destroy()
		}
	}
	// Sending / clearing hides pills immediately (even while lifting), never leaving them over an empty box.
	const host = new FakeElement("div")
	const pills = []
	const box = linux.window.polybiusPrompt.mount(host, {
		initial: {text: "Shall ", files: []},
		onPills: (shown) => pills.push(shown),
	})
	const row = host.querySelector(".pbx-suggest")
	try {
		box.setSuggesting(true)
		box.focus({end: true})
		host.querySelector(".pbx-editor").dispatch("focus")
		box.offerSuggestion("Shall ", [{word: "we", rest: "we"}])
		assert.equal(row.hidden, false, "pills shown for real words")
		box.clear()
		assert.equal(row.hidden, true, "clear() hides pills immediately")
		assert.equal(pills.at(-1), false, "onPills(false) notified immediately")
	} finally {
		box.destroy()
	}
})

await test("pasting images and files works from files or items, keeps copied web images, skips spreadsheets, and inserts at the live caret", () => {
	const host = new FakeElement("div")
	const pasted = []
	const box = linux.window.polybiusPrompt.mount(host, {
		initial: {text: "hello world", files: []},
		onFiles: (files) => {
			pasted.push(files)
			for (const file of files) {
				box.insertFile({key: `p-${file.name}`, name: file.name, mime: file.type || "image/png", size: 42, kind: "image"})
			}
		},
	})
	const editor = host.querySelector(".pbx-editor")
	try {
		box.focus()
		// 1. Pasting a screenshot exposed only via clipboardData.items (Safari/Chrome behavior) at mid-text caret (offset 5).
		const node = editor.firstChild
		selection.collapse(node, 5)
		const shot = {name: "shot.png", type: "image/png"}
		editor.dispatch("paste", {
			clipboardData: {
				files: [],
				items: [{kind: "file", getAsFile: () => shot}],
				types: ["Files"],
				getData: () => "",
			},
		})
		assert.equal(pasted.length, 1, "items-only screenshot pasted")
		assert.equal(box.getContent().text, `hello${linux.OBJECT} world`, "inserted at live caret offset 5")
		assert.equal(box.getContent().files[0].name, "shot.png")

		// 2. Copied web image carrying <img>-only HTML plus URL text attaches the image (not the URL string).
		const webImg = {name: "cat.png", type: "image/png"}
		editor.dispatch("paste", {
			clipboardData: {
				files: [webImg],
				types: ["text/plain", "text/html", "Files"],
				getData: (type) => (type === "text/plain" ? "https://example.com/cat.png" : '<meta charset="utf-8"><img src="https://example.com/cat.png" alt="cat">'),
			},
		})
		assert.equal(pasted.length, 2, "copied web image with <img> HTML + URL attached as file")
		assert.equal(box.getContent().files.map((f) => f.name).join(","), "shot.png,cat.png")

		// 3. Spreadsheet cells (<table> HTML + plain text + preview bitmap) paste as plain text, not an image.
		const sheetImg = {name: "cells.png", type: "image/png"}
		editor.dispatch("paste", {
			clipboardData: {
				files: [sheetImg],
				types: ["text/plain", "text/html", "Files"],
				getData: (type) => (type === "text/plain" ? "1\t2" : "<table><tr><td>1</td><td>2</td></tr></table>"),
			},
		})
		assert.equal(pasted.length, 2, "spreadsheet cells pasted as text, not image")
		assert.ok(box.getContent().text.includes("1\t2"), "spreadsheet text inserted")

		// 4. Pasting a file over selected text replaces the selection cleanly at its start.
		box.setContent({text: "before BAD after", files: []})
		box.focus()
		const textNode = editor.firstChild
		selection.setBaseAndExtent(textNode, 7, textNode, 10)
		const doc = {name: "spec.pdf", type: "application/pdf"}
		editor.dispatch("paste", {
			clipboardData: {
				files: [doc],
				types: ["text/plain", "text/html", "Files"],
				getData: (type) => (type === "text/plain" ? "spec.pdf" : "<p>spec.pdf</p>"),
			},
		})
		assert.equal(pasted.length, 3, "non-image PDF attached even with HTML wrapper")
		assert.equal(box.getContent().text, `before ${linux.OBJECT} after`, "pasted file replaced selected text at caret")

		// 5. Pasting a file while a voice message is picked never overwrites the voice message (inserts after it).
		box.setContent({text: `${linux.OBJECT}`, files: [voiceOf(7, 3000)]})
		box.focus()
		const s = linux.scanEditor(editor)
		const a = linux.pointIn(editor, s, 0)
		const b = linux.pointIn(editor, s, 1)
		selection.setBaseAndExtent(a.node, a.offset, b.node, b.offset)
		const pic = {name: "note.png", type: "image/png"}
		editor.dispatch("paste", {
			clipboardData: {
				files: [pic],
				types: ["Files"],
				getData: () => "",
			},
		})
		assert.equal(box.getContent().files.length, 2, "voice message preserved alongside pasted image")
		assert.equal(box.getContent().files[0].voice_ms, 3000, "voice message stays first")
		assert.equal(box.getContent().files[1].name, "note.png", "pasted image goes after picked voice message")
	} finally {
		box.destroy()
	}
})

await test("retracted send bar tracks live --pbx-pull, recovers on document touchend, and voice preview updates in place without closing", () => {
	const b = mountVoice(linux, "hello", [voiceOf(8, 5000)])
	const bar = b.host.querySelector(".pbx-sendbar")
	const preview = b.host.querySelector(".pbx-preview")
	const boxEl = b.host.querySelector(".pbx")
	try {
		// 1. Retracted send bar uses unified 56x4 line markup + blur.js pbx-blur bands (no legacy .pbx-echo/.pbx-band).
		assert.ok(bar.querySelector(".pbx-sendbar-line"), "sendbar has unified line child")
		assert.equal(boxEl.querySelectorAll(".pbx-blur.fog-band").length, 2, "two sibling blur.js bands")
		assert.equal(boxEl.querySelectorAll(".pbx-echo, .pbx-band").length, 0, "no legacy echo copies")
		// 2. Pulling up updates --pbx-pull live and recovers cleanly via document-level pointerup/touchend.
		bar.dispatch("pointerdown", {pointerId: 301, clientY: 500, pointerType: "touch"})
		bar.dispatch("pointermove", {pointerId: 301, clientY: 486, pointerType: "touch"})
		assert.ok(Number(bar.style.getPropertyValue("--pbx-pull")) > 0, "live --pbx-pull updates as finger pulls up")
		document.dispatch("pointerup", {pointerId: 301, clientY: 486, pointerType: "touch"})
		assert.equal(bar.hasAttribute("data-active"), false, "document pointerup clears bar active state")
		assert.equal(bar.style.getPropertyValue("--pbx-pull"), "", "document pointerup clears --pbx-pull")
		// 3. Open voice transcript preview updates in place across updateFile() (live -> final timestamps) preserving scroll.
		const chip = b.editor.querySelector(".pbx-chip")
		b.click(b.part(chip, "text"))
		assert.equal(preview.hidden, false, "transcript preview opened")
		const scrollEl = preview.querySelector(".voice-said-scroll")
		const textEl = preview.querySelector(".voice-said-text")
		scrollEl.scrollTop = 42
		scrollEl.clientHeight = 100
		scrollEl.scrollHeight = 400
		b.box.updateFile("v8", {transcript: "[0:00–0:05] final timestamped transcript"})
		assert.equal(preview.hidden, false, "transcript preview stayed open across final update")
		assert.equal(preview.querySelector(".voice-said-text"), textEl, "transcript node updated in place")
		assert.ok(textEl.textContent.includes("final timestamped transcript"), "final transcript rendered")
		assert.equal(scrollEl.scrollTop, 42, "scroll position preserved during in-place update")
		// 4. Touch tap on a chip that redraws between touchstart and touchend still opens/closes cleanly.
		b.editor.dispatch("touchstart", {target: b.part(chip, "text"), touches: [{clientX: 10, clientY: 10}]})
		b.box.updateFile("v8", {ms: 5200})
		b.editor.dispatch("touchend", {target: b.editor, touches: []})
		assert.equal(preview.hidden, true, "touchend rebound to live chip and toggled preview closed")
	} finally {
		b.box.destroy()
	}
})

console.log(`${checks} passed, ${failures} failed`)
process.exit(failures ? 1 : 0)
