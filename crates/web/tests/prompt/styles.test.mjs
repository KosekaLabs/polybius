// What the message box's stylesheet must keep, where a fake layout cannot tell: node crates/web/tests/prompt/styles.test.mjs [path to prompt.css]
import assert from "node:assert/strict"
import fs from "node:fs"
import {fileURLToPath} from "node:url"

const file = process.argv[2] || fileURLToPath(new URL("../../public/prompt/prompt.css", import.meta.url))
const css = fs.readFileSync(file, "utf8").replace(/\/\*[\s\S]*?\*\//g, "")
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

// The declarations of a rule, by its exact selector.
function rule(selector) {
	const at = css.indexOf(`${selector} {`)
	assert.ok(at >= 0, `no rule ${selector}`)
	const open = css.indexOf("{", at)
	return css.slice(open + 1, css.indexOf("}", open))
}

test("the text draws each character as itself: no ligature, no contextual alternate", () => {
	// (WebKit measures characters as if none were made: past "->", drawn as one arrow, the drawn caret stood short.)
	const editor = rule(".pbx .pbx-editor")
	assert.match(editor, /font-variant-ligatures:\s*none/)
	for (const feature of ["liga", "calt", "clig"]) assert.match(editor, new RegExp(`"${feature}"\\s+0`), feature)
})

test("the suggested words stand above the box, out of its flow: they never make it taller", () => {
	const row = rule(".pbx-suggest")
	assert.match(row, /position:\s*absolute/)
	assert.match(row, /bottom:\s*calc\(100%/)
	assert.ok(!/\.pbx-layer[^{]*\.pbx-suggest/.test(css), "no rule places the pills in the text's layer")
	assert.ok(!/min-height:[^;]*suggest/.test(css), "no height reserved for them")
})

test("in a conversation, no send button but for a message edited; the record button never steps aside", () => {
	assert.match(rule('.pbx[data-look="bubble"] .pbx-record[hidden],\n.pbx[data-look="bubble"]:not([data-tools="none"]) .pbx-send,\n.pbx[data-look="bubble"][data-tools="none"]:not([data-ready]) .pbx-send'), /display:\s*none/)
	assert.ok(!/\[data-ready\][^{,]*\.pbx-record\s*[,{]/.test(css), "no rule hides the record button once there is something to send")
})

test("the send bar shows on a touch screen, with something to send, unless Polybius's keyboard is up", () => {
	const shown = '.pbx[data-look="bubble"][data-touch][data-ready]:not([data-tools="none"]):not([data-own-keyboard][data-focus])'
	assert.match(rule(".pbx-sendbar"), /display:\s*none/)
	assert.match(rule(`${shown} .pbx-sendbar`), /display:\s*block/)
	assert.match(rule(`${shown} .pbx-round`), /bottom:\s*calc\(var\(--pbx-inset\) \+ var\(--pbx-bar\)\)/)
})

// (2026-11-24: the bar was a full-width band holding the strip, which cut the text above it at a line.)
test("the send bar is the strip alone, see-through and blurring the text that scrolls behind it", () => {
	const shown = '.pbx[data-look="bubble"][data-touch][data-ready]:not([data-tools="none"]):not([data-own-keyboard][data-focus])'
	const bar = rule(`${shown} .pbx-sendbar`)
	assert.match(bar, /width:\s*34%/)
	assert.match(bar, /max-width:\s*140px/)
	assert.match(bar, /height:\s*6px/)
	assert.match(bar, /(^|\s)backdrop-filter:\s*blur\(/)
	assert.ok(!/background/.test(bar), "nothing painted around the strip")
	assert.match(rule(".pbx-sendbar-line"), /opacity:\s*0\.\d+/)
	// The box keeps no room of its own for it: the text goes on to the box's bottom, and its room is inside the text.
	assert.ok(!/padding-bottom/.test(rule(shown)), "no band under the text")
	assert.match(rule('.pbx[data-look="bubble"] .pbx-editor'), /calc\(var\(--pbx-pad\) \+ var\(--pbx-bar, 0px\)\)/)
	assert.match(rule('.pbx[data-look="bubble"][data-overflows] .pbx-editor'), /padding-bottom:\s*calc\(var\(--pbx-pad\) \+ var\(--pbx-bar, 0px\) \+ var\(--pbx-fade-depth, 0px\)\)/)
})

// (2026-11-24: the blurred echo past the box's edges stopped at a line instead of melting into the conversation.)
test("the echo past the box's edges melts into the conversation, to nothing at the bands' far ends", () => {
	const melt = rule(".pbx-band").match(/--pbx-melt:\s*([^;]+);/)
	assert.ok(melt, "the bands fade")
	assert.match(melt[1].trim(), /^#000 0%,/)
	assert.match(melt[1].trim(), /transparent 100%$/)
	assert.match(rule(".pbx-band-top"), /(^|\s)mask-image:\s*linear-gradient\(to top, var\(--pbx-melt\)\)/)
	assert.match(rule(".pbx-band-bottom"), /(^|\s)mask-image:\s*linear-gradient\(to bottom, var\(--pbx-melt\)\)/)
	// The echo goes on through the whole band, not cut where the box's own text ends.
	assert.match(rule(".pbx-echo-window"), /height:\s*100%/)
})

console.log(`styles: ${checks} passed, ${failures} failed`)
if (failures) process.exit(1)
