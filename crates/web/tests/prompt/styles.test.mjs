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

console.log(`styles: ${checks} passed, ${failures} failed`)
if (failures) process.exit(1)
