// Every script the app serves as it is (public/, its vendored copies aside) parses: one broken line stops the whole
// page. node crates/web/tests/ui/syntax.test.mjs
import {execFileSync} from "node:child_process"
import fs from "node:fs"
import path from "node:path"

const root = path.join(path.dirname(new URL(import.meta.url).pathname), "..", "..", "public")
const skipped = new Set(["vendor", "whiteboard"])

function scripts(dir) {
	return fs.readdirSync(dir, {withFileTypes: true}).flatMap((entry) => {
		const full = path.join(dir, entry.name)
		if (entry.isDirectory()) return skipped.has(entry.name) && dir === root ? [] : scripts(full)
		return entry.name.endsWith(".js") ? [full] : []
	})
}

let checks = 0
let failures = 0
for (const file of scripts(root)) {
	try {
		execFileSync(process.execPath, ["--check", file], {stdio: "pipe"})
		checks++
	} catch (error) {
		failures++
		console.error(`FAIL ${path.relative(root, file)} parses\n  ${String(error.stderr).trim().split("\n").slice(0, 5).join("\n  ")}`)
	}
}
console.log(`syntax.test.mjs: ${checks} passed, ${failures} failed`)
if (failures) process.exit(1)
