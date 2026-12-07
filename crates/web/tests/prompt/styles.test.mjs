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
	assert.match(rule(`${shown} .pbx-sendbar`), /display:\s*grid/)
	assert.match(rule(":root.own-keyboard .pbx .pbx-sendbar"), /display:\s*none/)
	assert.match(rule(`${shown} .pbx-round`), /bottom:\s*calc\(var\(--pbx-inset\) \+ var\(--pbx-bar\)\)/)
})

// Unified phone send bar: identical 56px × 4px pill with continuous shimmer animation, generous 28px touch zone,
// never a second oversized bar alongside the keyboard's grip.
test("the send bar matches the keyboard grip pill with a generous touch zone and subtle shimmer", () => {
	const shown = '.pbx[data-look="bubble"][data-touch][data-ready]:not([data-tools="none"]):not([data-own-keyboard][data-focus])'
	const bar = rule(`${shown} .pbx-sendbar`)
	assert.match(bar, /height:\s*28px/)
	assert.ok(!/backdrop-filter/.test(bar), "no per-frame backdrop blur on the sendbar hit zone")
	const line = rule(".pbx-sendbar-line")
	assert.match(line, /width:\s*56px/)
	assert.match(line, /height:\s*4px/)
	assert.match(rule(".pbx-sendbar-line::after"), /animation:\s*pbx-bar-shimmer/)
	// The text layer reserves --pbx-bar below itself so overflowing text never scrolls behind the retracted send bar.
	assert.ok(!/padding-bottom/.test(rule(shown)), "no band under the text")
	assert.match(rule(".pbx-layer"), /margin-bottom:\s*var\(--pbx-bar, 0px\)/)
	assert.match(rule(".pbx-blur-bottom"), /bottom:\s*var\(--pbx-bar, 0px\)/)
})

// Message box overflow uses single-pass blur.js bands + clean pbx-layer fade (no 16-copy pbx-echo or nested masks).
test("overflowing text uses single-pass blur.js bands and a soft pbx-layer edge fade, never echo copies", () => {
	assert.ok(!css.includes(".pbx-echo"), "no multi-copy echo layers")
	assert.ok(!css.includes(".pbx-band"), "no off-box double-masked bands")
	assert.match(rule(".pbx-blur"), /display:\s*none/)
	assert.match(rule(".pbx[data-more-above] .pbx-blur-top,\n.pbx[data-more-below] .pbx-blur-bottom"), /display:\s*block/)
	assert.match(rule(".pbx[data-more-above] .pbx-layer,\n.pbx[data-more-below] .pbx-layer"), /mask-image:\s*linear-gradient\(/)
})

console.log(`styles: ${checks} passed, ${failures} failed`)
if (failures) process.exit(1)
