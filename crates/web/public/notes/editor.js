// A note's editor: its text written as it will look (bold is bold, a list a list), kept as Markdown. The open note
// (self_notes.rs) mounts it into an empty element and drives it from its bar of formatting.
//
//   const editor = window.polybiusNoteEditor.mount(host, {text, placeholder, onChange, onState})
//   editor.command(name, value)  editor.setText(text)  editor.focus()  editor.destroy()
//
// `onChange(text)` hears the note's Markdown after each change; `onState(state)` what the bar shows lit where the caret
// is ({bold, italic, underline, strike, kind, align, color, mark, size, undo, redo}). Commands: bold, italic,
// underline, strike (on the words chosen, or what is typed next), color and mark (a colour's name, "" for none), size
// (pixels, 16 the text's own), kind (p, h1, h2, h3, ul, ol, check: the lines the caret is on; a list's kind again ends
// it), align (left, center, right), indent, outdent, undo, redo.
//
// The text is a column of lines (`div.nb`), each with its kind, its level, its place and, for a task, whether it is
// done; lists are drawn by the styles (their numbers set here). Within a line the browser's own editing makes the
// words' looks (bold, italic, underline and strikethrough as its tags; colours, highlights and sizes as spans this file
// marks with `data-color`, `data-mark`, `data-size`). Undo and redo are this editor's own, for every change alike.
//
// Markdown in and out (as `rich.rs` reads it): one line of the note per line of the text; headings `#` to `###`; lists
// `- `, `1. ` and tasks `- [ ] ` / `- [x] `, two spaces per level; a line's place `{align=center indent=1} ` at its
// words' start; bold `**`, italic `*`, strikethrough `~~` where they can stand, else and for the rest a span
// `[words]{b i u s color=red mark=yellow size=20}`; what else Markdown would read is escaped. A list and a line that is
// none are kept apart by an empty line, which reads back as nothing.
//
// On a phone with Polybius's own keyboard (keyboard.js), the editor is one of its fields (`data-rich-field`): it hands
// the keyboard what it needs (`element.polybiusHooks`), and has its suggestions (`data-suggest`).

const tr = (words) => globalThis.polybiusStrings?.[words] ?? words

export const COLORS = ["red", "orange", "yellow", "green", "blue", "purple", "pink", "grey"]
export const SIZES = [12, 14, 16, 18, 20, 24, 28, 32]
const KINDS = ["p", "h1", "h2", "h3", "ul", "ol", "check"]
const LISTS = ["ul", "ol", "check"]
const MAX_LEVEL = 8

// ====================================================================================================================
// Markdown → lines (pure).
// ====================================================================================================================

// A line of the note: {kind, level, checked, align, runs: [{text, b, i, u, s, color, mark, size}]}.
export function parseLine(line) {
	const block = {kind: "p", level: 0, checked: false, align: "", runs: []}
	let rest = line
	const spaces = rest.length - rest.trimStart().length
	let match
	if ((match = /^ {0,3}(#{1,3}) (.*)$/.exec(rest))) {
		block.kind = `h${match[1].length}`
		rest = match[2]
	} else if ((match = /^( *)[-*+] \[([ xX])\] (.*)$/.exec(rest))) {
		block.kind = "check"
		block.checked = match[2] !== " "
		block.level = Math.min(MAX_LEVEL, Math.floor(match[1].length / 2))
		rest = match[3]
	} else if ((match = /^( *)[-*+] (.*)$/.exec(rest))) {
		block.kind = "ul"
		block.level = Math.min(MAX_LEVEL, Math.floor(match[1].length / 2))
		rest = match[2]
	} else if ((match = /^( *)\d{1,9}[.)] (.*)$/.exec(rest))) {
		block.kind = "ol"
		block.level = Math.min(MAX_LEVEL, Math.floor(match[1].length / 2))
		rest = match[2]
	} else if (spaces > 0 && spaces < 4) {
		rest = rest.trimStart()
	}
	if ((match = /^\{([^}\n]*)\} ?/.exec(rest))) {
		const place = readPlace(match[1])
		if (place) {
			if (place.align) block.align = place.align
			if (place.indent) block.level = Math.min(MAX_LEVEL, place.indent)
			rest = rest.slice(match[0].length)
		}
	}
	block.runs = parseInline(rest)
	return block
}

function readPlace(words) {
	const place = {align: "", indent: 0}
	const parts = words.trim().split(/\s+/).filter(Boolean)
	if (!parts.length) return null
	for (const part of parts) {
		const [name, value] = part.split("=")
		if (name === "align" && ["left", "center", "right"].includes(value)) place.align = value
		else if (name === "indent" && /^[1-8]$/.test(value ?? "")) place.indent = Number(value)
		else return null
	}
	return place
}

// The looks a span's braces give (`b i u s color=red mark=yellow size=20`), or null if any word is no look.
export function readLooks(words) {
	const looks = {}
	const parts = words.trim().split(/\s+/).filter(Boolean)
	if (!parts.length) return null
	for (const part of parts) {
		if (["b", "i", "u", "s"].includes(part)) looks[part] = true
		else {
			const [name, value] = part.split("=")
			if ((name === "color" || name === "mark") && COLORS.includes(value)) looks[name] = value
			else if (name === "size" && SIZES.map(String).includes(value)) looks.size = Number(value)
			else return null
		}
	}
	return looks
}

const PLAIN = {b: false, i: false, u: false, s: false, color: "", mark: "", size: 0}

// A line's words and their looks.
export function parseInline(text, base = PLAIN) {
	const runs = []
	const looks = {...base}
	let words = ""
	const flush = () => {
		if (words) runs.push({...looks, text: words})
		words = ""
	}
	// Whether an unescaped `mark` stands later in `text` from `from`, where it can close (after a character that is
	// not a space).
	const closes = (mark, from) => {
		for (let at = from; at < text.length; at++) {
			if (text[at] === "\\") {
				at++
				continue
			}
			if (text.startsWith(mark, at) && at > from && !/\s/.test(text[at - 1])) return true
		}
		return false
	}
	for (let at = 0; at < text.length; at++) {
		const char = text[at]
		if (char === "\\" && at + 1 < text.length && /[\\`*_{}[\]()#+\-.!~<>|]/.test(text[at + 1])) {
			words += text[++at]
			continue
		}
		if (char === "[") {
			const span = spanAt(text, at)
			if (span) {
				flush()
				runs.push(...parseInline(span.words, {...looks, ...span.looks}))
				at = span.end - 1
				continue
			}
		}
		const mark = text.startsWith("**", at) ? "**" : text.startsWith("~~", at) ? "~~" : char === "*" || char === "_" ? char : null
		if (mark) {
			const look = mark === "**" ? "b" : mark === "~~" ? "s" : "i"
			const next = text[at + mark.length] ?? ""
			const before = text[at - 1] ?? ""
			// (An underscore inside a word is a letter.)
			const wordy = mark === "_" && /[\p{L}\p{N}]/u.test(before) && /[\p{L}\p{N}]/u.test(next)
			if (!wordy && looks[look] && !/\s/.test(before) && looks[`${look}Mark`] === mark) {
				flush()
				looks[look] = base[look]
				delete looks[`${look}Mark`]
				at += mark.length - 1
				continue
			}
			if (!wordy && !looks[look] && next && !/\s/.test(next) && closes(mark, at + mark.length)) {
				flush()
				looks[look] = true
				looks[`${look}Mark`] = mark
				at += mark.length - 1
				continue
			}
		}
		words += char
	}
	flush()
	return runs.map(({bMark, iMark, sMark, ...run}) => run)
}

// A span at `at` (its `[`): its words, its looks and where it ends; null if it is none.
function spanAt(text, at) {
	let end = at + 1
	while (end < text.length && text[end] !== "]") {
		if (text[end] === "[" || text[end] === "\n") return null
		end += text[end] === "\\" ? 2 : 1
	}
	if (end >= text.length || end === at + 1 || text[end + 1] !== "{") return null
	const close = text.indexOf("}", end + 2)
	if (close < 0) return null
	const looks = readLooks(text.slice(end + 2, close))
	if (!looks) return null
	return {words: text.slice(at + 1, end), looks, end: close + 1}
}

// A note's text as lines. A list and a line that is none are kept apart by an empty line, which reads as nothing.
export function parseText(text) {
	const lines = String(text ?? "").replace(/\r\n?/g, "\n").split("\n")
	const blocks = []
	for (let at = 0; at < lines.length; at++) {
		const line = lines[at]
		if (line === "" && blocks.length && at + 1 < lines.length) {
			const before = blocks[blocks.length - 1]
			const after = parseLine(lines[at + 1])
			if (lines[at + 1] !== "" && LISTS.includes(before.kind) !== LISTS.includes(after.kind)) continue
		}
		blocks.push(parseLine(line))
	}
	if (!blocks.length) blocks.push(parseLine(""))
	return blocks
}

// ====================================================================================================================
// Lines → Markdown (pure).
// ====================================================================================================================

const same = (a, b) => ["b", "i", "u", "s", "color", "mark", "size"].every((look) => (a[look] || "") === (b[look] || ""))

// Markdown's own characters, escaped where they would be read; a line's first ones where they would start a block.
function escape(words) {
	return words.replace(/[\\`*_{}[\]<]|~~/g, (found) => (found === "~~" ? "\\~\\~" : `\\${found}`))
}

function escapeStart(line) {
	if (/^\d{1,9}[.)] /.test(line)) return line.replace(/^(\d+)([.)])/, "$1\\$2")
	return line.replace(/^(#{1,6} |[-+*] |>|\{)/, (found) => `\\${found}`)
}

export function writeInline(runs) {
	// Neighbours with the same looks are one.
	const merged = []
	for (const run of runs) {
		if (!run.text) continue
		const last = merged[merged.length - 1]
		if (last && same(last, run)) last.text += run.text
		else merged.push({...run})
	}
	let out = ""
	merged.forEach((run, index) => {
		// Spaces at a run's ends stand outside its marks.
		const [, lead, core, trail] = /^(\s*)([\s\S]*?)(\s*)$/.exec(run.text)
		out += lead
		if (!core) {
			out += trail
			return
		}
		const next = merged[index + 1]?.text?.[0] ?? ""
		const prev = out[out.length - 1] ?? ""
		// Markdown's own marks where they stand clear of what is around them (a space, a line's end, a stop after),
		// else in the span's braces.
		const clear = (prev === "" || /\s/.test(prev)) && (trail || next === "" || /[\s.,;:!?)]/.test(next))
		const looks = []
		let open = ""
		let close = ""
		for (const [look, mark] of [["b", "**"], ["i", "*"], ["s", "~~"]]) {
			if (!run[look]) continue
			if (clear) {
				open += mark
				close = mark + close
			} else looks.push(look)
		}
		if (run.u) looks.push("u")
		if (run.color) looks.push(`color=${run.color}`)
		if (run.mark) looks.push(`mark=${run.mark}`)
		if (run.size && run.size !== 16) looks.push(`size=${run.size}`)
		const words = escape(core)
		out += open + (looks.length ? `[${words}]{${looks.join(" ")}}` : words) + close + trail
	})
	return out
}

export function writeLine(block, number = 1) {
	const words = writeInline(block.runs)
	const list = LISTS.includes(block.kind)
	const place = []
	if (block.align && block.align !== "left") place.push(`align=${block.align}`)
	if (!list && block.level > 0) place.push(`indent=${block.level}`)
	const placed = place.length ? `{${place.join(" ")}} ` : ""
	const indent = list ? "  ".repeat(block.level) : ""
	switch (block.kind) {
		case "h1":
		case "h2":
		case "h3":
			return `${"#".repeat(Number(block.kind[1]))} ${placed}${words}`
		case "ul":
			return `${indent}- ${placed}${words}`
		case "ol":
			return `${indent}${number}. ${placed}${words}`
		case "check":
			return `${indent}- [${block.checked ? "x" : " "}] ${placed}${words}`
		default:
			return placed ? `${placed}${words}` : escapeStart(words)
	}
}

// Each numbered line's number: counted within its level, from where its list starts.
export function numbers(blocks) {
	const counts = []
	return blocks.map((block) => {
		if (block.kind !== "ol") {
			if (!LISTS.includes(block.kind)) counts.length = 0
			else counts.length = Math.min(counts.length, block.level + 1)
			if (LISTS.includes(block.kind)) counts[block.level] = 0
			return 0
		}
		counts.length = Math.min(counts.length, block.level + 1)
		counts[block.level] = (counts[block.level] || 0) + 1
		return counts[block.level]
	})
}

export function writeText(blocks) {
	const numbered = numbers(blocks)
	let out = ""
	blocks.forEach((block, index) => {
		if (index > 0) {
			out += "\n"
			const before = blocks[index - 1]
			if (block.runs.some((run) => run.text) || LISTS.includes(block.kind)) {
				if (LISTS.includes(before.kind) !== LISTS.includes(block.kind)) out += "\n"
			} else if (LISTS.includes(before.kind)) out += "\n"
		}
		out += writeLine(block, numbered[index])
	})
	return out.replace(/\n+$/, "")
}

// ====================================================================================================================
// Lines ↔ the page.
// ====================================================================================================================

function lineElement(block) {
	const line = document.createElement("div")
	line.className = "nb"
	setKind(line, block.kind)
	line.dataset.level = String(block.level || 0)
	if (block.kind === "check" && block.checked) line.dataset.checked = ""
	if (block.align) line.dataset.align = block.align
	for (const run of block.runs) line.append(runNode(run))
	if (!line.firstChild) line.append(document.createElement("br"))
	return line
}

function runNode(run) {
	let node = document.createTextNode(run.text)
	const wrap = (tag) => {
		const outer = document.createElement(tag)
		outer.append(node)
		node = outer
	}
	if (run.s) wrap("s")
	if (run.u) wrap("u")
	if (run.i) wrap("i")
	if (run.b) wrap("b")
	for (const look of ["size", "mark", "color"]) {
		if (!run[look]) continue
		wrap("span")
		node.dataset[look] = String(run[look])
	}
	return node
}

// A line's words and looks, as the page shows them.
function readLine(line) {
	const block = {
		kind: line.dataset.kind || "p",
		level: Number(line.dataset.level) || 0,
		checked: line.hasAttribute("data-checked"),
		align: line.dataset.align || "",
		runs: [],
	}
	const walk = (node, looks) => {
		if (node.nodeType === 3) {
			const text = node.data.replace(/​/g, "").replace(/\n/g, " ")
			if (text) block.runs.push({...looks, text})
			return
		}
		if (node.nodeType !== 1) return
		const element = node
		const tag = element.tagName
		const next = {...looks}
		if (tag === "B" || tag === "STRONG") next.b = true
		if (tag === "I" || tag === "EM") next.i = true
		if (tag === "U") next.u = true
		if (tag === "S" || tag === "STRIKE" || tag === "DEL") next.s = true
		const style = element.style
		if (style) {
			if (/^(bold|[6-9]00)$/.test(style.fontWeight)) next.b = true
			if (/^(normal|[1-4]00)$/.test(style.fontWeight)) next.b = false
			if (style.fontStyle === "italic") next.i = true
			if (/underline/.test(style.textDecorationLine || style.textDecoration || "")) next.u = true
			if (/line-through/.test(style.textDecorationLine || style.textDecoration || "")) next.s = true
		}
		if (element.dataset) {
			if ("color" in element.dataset) next.color = COLORS.includes(element.dataset.color) ? element.dataset.color : ""
			if ("mark" in element.dataset) next.mark = COLORS.includes(element.dataset.mark) ? element.dataset.mark : ""
			if ("size" in element.dataset) next.size = Number(element.dataset.size) || 0
		}
		if (tag === "BR") return
		for (const child of element.childNodes) walk(child, next)
	}
	for (const child of line.childNodes) walk(child, {...PLAIN})
	return block
}

function setKind(line, kind) {
	line.dataset.kind = KINDS.includes(kind) ? kind : "p"
	const heading = /^h[123]$/.test(line.dataset.kind)
	if (heading) line.setAttribute("role", "heading")
	else line.removeAttribute("role")
	if (heading) line.setAttribute("aria-level", line.dataset.kind[1])
	else line.removeAttribute("aria-level")
}

// ====================================================================================================================
// The editor.
// ====================================================================================================================

// The sentinel colours the browser's own commands paint with, turned into this editor's marks right after.
const PAINT = (index) => `#0102${(16 + index).toString(16).padStart(2, "0")}`
const PAINTED = (index) => `rgb(1, 2, ${16 + index})`

export function mount(host, {text = "", placeholder = "", onChange = () => {}, onState = () => {}} = {}) {
	const root = document.createElement("div")
	root.className = "note-editor"
	root.contentEditable = "true"
	root.spellcheck = true
	root.setAttribute("role", "textbox")
	root.setAttribute("aria-multiline", "true")
	root.setAttribute("aria-label", placeholder || tr("Note"))
	root.setAttribute("autocapitalize", "sentences")
	root.setAttribute("data-rich-field", "")
	root.setAttribute("data-suggest", "")
	root.dataset.placeholder = placeholder
	host.append(root)

	let lastText = null
	const history = {back: [], ahead: [], typing: 0}

	const lines = () => [...root.children].filter((child) => child.classList.contains("nb"))

	function draw(blocks) {
		root.replaceChildren(...blocks.map(lineElement))
		settle()
	}

	// After every change: stray nodes into lines, numbers, the empty mark; then the note's Markdown, if it changed.
	function settle() {
		for (const node of [...root.childNodes]) {
			if (node.nodeType === 1 && node.classList.contains("nb")) continue
			if (node.nodeType === 1 && node.tagName === "DIV") {
				node.className = "nb"
				setKind(node, node.dataset.kind || "p")
				node.dataset.level = node.dataset.level || "0"
				continue
			}
			if (node.nodeType === 3 && !node.data.trim() && !node.previousSibling) {
				node.remove()
				continue
			}
			// (Words typed straight into the editor, as a browser does into an empty one.)
			const line = lineElement({kind: "p", level: 0, runs: []})
			line.replaceChildren()
			node.replaceWith(line)
			line.append(node)
		}
		if (!root.firstChild) root.append(lineElement(parseLine("")))
		// (The browser's own marks turned into this editor's: the caret kept where it was, in the same words.)
		const was = root.querySelector("font, [style]") ? caret() : null
		let converted = false
		for (const font of root.querySelectorAll("font")) {
			const span = document.createElement("span")
			const color = font.getAttribute("color")
			const index = COLORS.findIndex((_, at) => PAINT(at) === (color || "").toLowerCase())
			if (color && index >= 0) span.dataset.color = COLORS[index]
			else if (color && (color.toLowerCase() === PAINT(COLORS.length))) span.dataset.color = ""
			const size = Number(font.getAttribute("size"))
			if (size) span.dataset.size = String(pendingSize || 16)
			span.append(...font.childNodes)
			font.replaceWith(span)
			converted = true
		}
		for (const painted of root.querySelectorAll("[style]")) {
			const background = painted.style.backgroundColor
			if (background) {
				const index = [...COLORS, ""].findIndex((_, at) => PAINTED(at) === background)
				if (index >= 0) painted.dataset.mark = COLORS[index] ?? ""
				painted.style.backgroundColor = ""
				converted = true
			}
			const color = painted.style.color
			if (color) {
				const index = [...COLORS, ""].findIndex((_, at) => PAINTED(at) === color)
				if (index >= 0) painted.dataset.color = COLORS[index] ?? ""
				painted.style.color = ""
				converted = true
			}
			if (!painted.getAttribute("style")) painted.removeAttribute("style")
		}
		if (converted && was && document.activeElement === root) setCaret(was.start, was.end)
		const all = lines()
		const numbered = numbers(all.map((line) => ({kind: line.dataset.kind, level: Number(line.dataset.level) || 0})))
		all.forEach((line, index) => {
			if (numbered[index]) line.dataset.n = `${numbered[index]}.`
			else delete line.dataset.n
			// (An empty line keeps a place for the caret.)
			if (!line.textContent && !line.querySelector("br")) line.append(document.createElement("br"))
		})
		root.toggleAttribute("data-empty", all.length === 1 && !all[0].textContent && all[0].dataset.kind === "p")
		const now = writeText(all.map(readLine))
		if (now !== lastText) {
			const first = lastText === null
			lastText = now
			if (!first) onChange(now)
		}
		tell()
	}

	// ---- The caret, as characters --------------------------------------------------------------------------------

	const lineOf = (node) => {
		while (node && node !== root) {
			if (node.nodeType === 1 && node.classList?.contains("nb") && node.parentNode === root) return node
			node = node.parentNode
		}
		return null
	}

	// How many characters of `line` stand before (`node`, `offset`).
	function offsetIn(line, node, offset) {
		const range = document.createRange()
		range.selectNodeContents(line)
		try {
			range.setEnd(node, offset)
		} catch {
			return 0
		}
		return range.toString().replace(/​/g, "").length
	}

	// The place `chars` characters into `line`.
	function pointIn(line, chars) {
		const walker = document.createTreeWalker(line, NodeFilter.SHOW_TEXT)
		let left = chars
		let last = null
		for (let node = walker.nextNode(); node; node = walker.nextNode()) {
			const length = node.data.length
			if (left <= length) return [node, left]
			left -= length
			last = node
		}
		return last ? [last, last.data.length] : [line, 0]
	}

	function caret() {
		const selection = document.getSelection()
		if (!selection?.rangeCount) return null
		const range = selection.getRangeAt(0)
		const start = lineOf(range.startContainer)
		const end = lineOf(range.endContainer)
		if (!start || !end) return null
		const all = lines()
		return {
			start: [all.indexOf(start), offsetIn(start, range.startContainer, range.startOffset)],
			end: [all.indexOf(end), offsetIn(end, range.endContainer, range.endOffset)],
			collapsed: range.collapsed,
		}
	}

	function setCaret(start, end = start) {
		const all = lines()
		const at = ([line, chars]) => pointIn(all[Math.max(0, Math.min(all.length - 1, line))], chars)
		const range = document.createRange()
		range.setStart(...at(start))
		range.setEnd(...at(end))
		const selection = document.getSelection()
		selection.removeAllRanges()
		selection.addRange(range)
	}

	// ---- Undo and redo -------------------------------------------------------------------------------------------

	const snapshot = () => ({html: root.innerHTML, caret: caret()})

	// Keeps how the note stands before a change (typing keeps one per pause).
	function remember(typing = false) {
		const now = Date.now()
		if (typing && now - history.typing < 1200) {
			history.typing = now
			return
		}
		history.typing = typing ? now : 0
		history.back.push(snapshot())
		if (history.back.length > 200) history.back.shift()
		history.ahead.length = 0
	}

	function restore(from, to) {
		const state = from.pop()
		if (!state) return
		to.push(snapshot())
		root.innerHTML = state.html
		history.typing = 0
		if (state.caret) setCaret(state.caret.start, state.caret.end)
		settle()
	}

	// ---- Commands ------------------------------------------------------------------------------------------------

	let pendingSize = 0

	// The lines the caret or the words chosen are on.
	function chosenLines() {
		const at = caret()
		const all = lines()
		if (!at) return []
		return all.slice(Math.min(at.start[0], at.end[0]), Math.max(at.start[0], at.end[0]) + 1)
	}

	function exec(name, value = null) {
		try {
			document.execCommand("styleWithCSS", false, name === "hiliteColor")
		} catch {}
		document.execCommand(name, false, value)
	}

	function command(name, value) {
		if (document.activeElement !== root) root.focus()
		const at = caret()
		if (name === "undo") return restore(history.back, history.ahead)
		if (name === "redo") return restore(history.ahead, history.back)
		remember()
		switch (name) {
			case "bold":
			case "italic":
			case "underline":
				exec(name)
				break
			case "strike":
				exec("strikeThrough")
				break
			case "color": {
				const index = COLORS.indexOf(value)
				exec("foreColor", PAINT(index >= 0 ? index : COLORS.length))
				break
			}
			case "mark": {
				const index = COLORS.indexOf(value)
				exec("hiliteColor", PAINTED(index >= 0 ? index : COLORS.length))
				break
			}
			case "size":
				pendingSize = SIZES.includes(Number(value)) ? Number(value) : 16
				exec("fontSize", "7")
				break
			case "kind": {
				const chosen = chosenLines()
				// A list's kind again ends the list.
				const all = chosen.every((line) => line.dataset.kind === value)
				for (const line of chosen) {
					setKind(line, all && LISTS.includes(value) ? "p" : value)
					if (!LISTS.includes(line.dataset.kind) && !all) line.dataset.level = line.dataset.level || "0"
					if (line.dataset.kind !== "check") delete line.dataset.checked
				}
				break
			}
			case "align":
				for (const line of chosenLines()) {
					if (value && value !== "left") line.dataset.align = value
					else delete line.dataset.align
				}
				break
			case "indent":
			case "outdent":
				for (const line of chosenLines()) {
					const level = (Number(line.dataset.level) || 0) + (name === "indent" ? 1 : -1)
					line.dataset.level = String(Math.max(0, Math.min(MAX_LEVEL, level)))
				}
				break
			case "check": {
				const line = lines()[value]
				if (line) line.toggleAttribute("data-checked")
				break
			}
		}
		settle()
		if (at && ["kind", "align", "indent", "outdent"].includes(name)) setCaret(at.start, at.end)
		tell()
	}

	// ---- Typing --------------------------------------------------------------------------------------------------

	// Breaks the line at the caret: the next line of a list goes on with it (a task not done), after a heading comes
	// text; an empty line of a list ends it.
	function breakLine() {
		remember()
		const selection = document.getSelection()
		if (selection.rangeCount && !selection.getRangeAt(0).collapsed) exec("delete")
		const at = caret()
		if (!at) return
		const line = lines()[at.start[0]]
		if (LISTS.includes(line.dataset.kind) && !line.textContent.replace(/​/g, "")) {
			const level = Number(line.dataset.level) || 0
			if (level > 0) line.dataset.level = String(level - 1)
			else setKind(line, "p")
			settle()
			setCaret(at.start)
			return
		}
		const range = document.createRange()
		range.setStart(...pointIn(line, at.start[1]))
		range.setEnd(line, line.childNodes.length)
		const tail = range.extractContents()
		const next = line.cloneNode(false)
		next.append(tail)
		delete next.dataset.checked
		if (/^h[123]$/.test(line.dataset.kind)) setKind(next, "p")
		line.after(next)
		// (Empty tags left at either end are dropped.)
		for (const each of [line, next]) {
			for (const empty of each.querySelectorAll("b, i, u, s, span")) if (!empty.textContent) empty.remove()
		}
		settle()
		setCaret([at.start[0] + 1, 0])
	}

	// Delete at a line's start: a list's line becomes text, a line in comes out, else it joins the line before.
	function joinBack() {
		const at = caret()
		if (!at || !at.collapsed || at.start[1] > 0) return false
		const all = lines()
		const line = all[at.start[0]]
		remember()
		if (line.dataset.kind !== "p") {
			setKind(line, "p")
			delete line.dataset.checked
		} else if (Number(line.dataset.level) > 0) {
			line.dataset.level = String(Number(line.dataset.level) - 1)
		} else if (at.start[0] > 0) {
			const before = all[at.start[0] - 1]
			const length = before.textContent.replace(/​/g, "").length
			for (const br of before.querySelectorAll(":scope > br:last-child")) br.remove()
			for (const br of line.querySelectorAll(":scope > br:only-child")) br.remove()
			before.append(...line.childNodes)
			line.remove()
			settle()
			setCaret([at.start[0] - 1, length])
			return true
		} else return true
		settle()
		setCaret(at.start)
		return true
	}

	function insertText(words) {
		const parts = String(words).replace(/\r\n?/g, "\n").split("\n")
		parts.forEach((part, index) => {
			if (index > 0) breakLine()
			if (part) exec("insertText", part)
		})
	}

	root.addEventListener("beforeinput", (event) => {
		switch (event.inputType) {
			case "insertParagraph":
			case "insertLineBreak":
				event.preventDefault()
				breakLine()
				break
			case "deleteContentBackward":
				if (joinBack()) event.preventDefault()
				else remember(true)
				break
			case "historyUndo":
				event.preventDefault()
				command("undo")
				break
			case "historyRedo":
				event.preventDefault()
				command("redo")
				break
			case "insertFromPaste":
			case "insertFromDrop":
				break
			default:
				if (event.inputType.startsWith("insert") || event.inputType.startsWith("delete")) remember(true)
		}
	})
	root.addEventListener("input", () => settle())
	root.addEventListener("paste", (event) => {
		event.preventDefault()
		remember()
		insertText(event.clipboardData?.getData("text/plain") ?? "")
		settle()
	})
	root.addEventListener("keydown", (event) => {
		const mod = event.ctrlKey || event.metaKey
		if (mod && event.key.toLowerCase() === "z") {
			event.preventDefault()
			command(event.shiftKey ? "redo" : "undo")
		} else if (mod && event.key.toLowerCase() === "y") {
			event.preventDefault()
			command("redo")
		} else if (mod && ["b", "i", "u"].includes(event.key.toLowerCase())) {
			event.preventDefault()
			command({b: "bold", i: "italic", u: "underline"}[event.key.toLowerCase()])
		} else if (event.key === "Tab") {
			event.preventDefault()
			command(event.shiftKey ? "outdent" : "indent")
		}
	})
	// A task's box, tapped, is done or not.
	root.addEventListener("click", (event) => {
		const line = lineOf(event.target)
		if (!line || line.dataset.kind !== "check") return
		const box = line.getBoundingClientRect()
		const room = parseFloat(getComputedStyle(line).paddingInlineStart) || 28
		if (event.clientX - box.left > room) return
		event.preventDefault()
		command("check", lines().indexOf(line))
	})

	// ---- What the bar shows --------------------------------------------------------------------------------------

	let told = ""
	function tell() {
		const at = caret()
		if (!at) return
		const line = lines()[at.start[0]]
		const selection = document.getSelection()
		let node = selection.rangeCount ? selection.getRangeAt(0).startContainer : null
		if (node?.nodeType === 3) node = node.parentNode
		const looks = {color: "", mark: "", size: 16}
		for (let each = node; each && each !== root && each.nodeType === 1; each = each.parentNode) {
			for (const look of ["color", "mark", "size"]) {
				if (looks[`${look}Set`] || !(look in each.dataset)) continue
				looks[look] = look === "size" ? Number(each.dataset.size) || 16 : each.dataset[look]
				looks[`${look}Set`] = true
			}
		}
		const state = {
			bold: document.queryCommandState("bold"),
			italic: document.queryCommandState("italic"),
			underline: document.queryCommandState("underline"),
			strike: document.queryCommandState("strikeThrough"),
			kind: line?.dataset.kind || "p",
			align: line?.dataset.align || "left",
			color: looks.color,
			mark: looks.mark,
			size: looks.size,
			undo: history.back.length > 0,
			redo: history.ahead.length > 0,
		}
		const said = JSON.stringify(state)
		if (said === told) return
		told = said
		onState(state)
	}
	const onSelection = () => {
		if (root.contains(document.getSelection()?.anchorNode)) tell()
	}
	document.addEventListener("selectionchange", onSelection)

	// ---- For Polybius's own keyboard -------------------------------------------------------------------------------

	root.polybiusHooks = {
		text() {
			const at = caret()
			if (!at) return {before: "", after: "", code: false}
			const line = lines()[at.start[0]]
			const words = line.textContent.replace(/​/g, "")
			return {before: words.slice(0, at.start[1]), after: words.slice(at.end[1]), code: false}
		},
		insert(words) {
			insertText(words)
			settle()
		},
		backspace(byWord) {
			const selection = document.getSelection()
			if (selection.rangeCount && selection.getRangeAt(0).collapsed) {
				if (joinBack()) return
				if (byWord) selection.modify("extend", "backward", "word")
			}
			remember(true)
			exec("delete")
			settle()
		},
		enter() {
			breakLine()
		},
		tab() {
			command("indent")
		},
		replace(before, after, words) {
			const at = caret()
			if (!at) return
			setCaret([at.start[0], Math.max(0, at.start[1] - before)], [at.end[0], at.end[1] + after])
			remember(true)
			exec("insertText", words)
			settle()
		},
		move(steps) {
			const selection = document.getSelection()
			const before = caret()
			for (let n = 0; n < Math.abs(steps); n++) selection.modify("move", steps > 0 ? "forward" : "backward", "character")
			const after = caret()
			return JSON.stringify(before) !== JSON.stringify(after)
		},
	}

	lastText = null
	draw(parseText(text))

	return {
		element: root,
		command,
		focus() {
			root.focus()
		},
		setText(next) {
			if (next === lastText) return
			lastText = null
			draw(parseText(next))
		},
		destroy() {
			document.removeEventListener("selectionchange", onSelection)
			root.remove()
		},
	}
}

if (typeof window !== "undefined") window.polybiusNoteEditor = {mount, parseText, writeText, COLORS, SIZES}
