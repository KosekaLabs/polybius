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

test("in a conversation, no send button but for a message edited; the record button never steps aside", () => {
	assert.match(rule('.pbx[data-look="bubble"] .pbx-record[hidden],\n.pbx[data-look="bubble"]:not([data-tools="none"]) .pbx-send,\n.pbx[data-look="bubble"][data-tools="none"]:not([data-ready]) .pbx-send'), /display:\s*none/)
	assert.ok(!/\[data-ready\][^{,]*\.pbx-record\s*[,{]/.test(css), "no rule hides the record button once there is something to send")
})

test("the send bar shows on a touch screen, with something to send, unless Polybius's keyboard is up", () => {
	const shown = '.pbx[data-look="bubble"][data-touch][data-ready]:not([data-tools="none"]):not([data-own-keyboard][data-focus])'
	assert.match(rule(".pbx-sendbar"), /display:\s*none/)
	assert.match(rule(`${shown} .pbx-sendbar`), /display:\s*flex/)
	assert.match(rule(`${shown} .pbx-round`), /bottom:\s*calc\(var\(--pbx-inset\) \+ var\(--pbx-bar\)\)/)
	assert.match(rule(shown), /padding-bottom:\s*var\(--pbx-bar\)/)
})

console.log(`styles: ${checks} passed, ${failures} failed`)
if (failures) process.exit(1)
