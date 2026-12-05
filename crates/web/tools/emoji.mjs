// Writes the emoji of Polybius's own keyboard (public/prompt/emoji.js) from Unicode's `emoji-test.txt`:
//
//   node crates/web/tools/emoji.mjs path/to/emoji-test.txt [highest emoji version, 15.0 if not given]
//
// Every fully-qualified emoji up to that version, in Unicode's order (smileys first, flags last), without the
// components and without the skin tones, which a held emoji offers instead: those whose five tones are all there,
// each the emoji with the tone right after its first character (keyboard.js `tonesOf`). The version is kept a step
// behind the newest, so that every phone in use draws them all.
import fs from "node:fs"
import {fileURLToPath} from "node:url"

const [source, highest = "15.0"] = process.argv.slice(2)
if (!source) {
	console.error("usage: node crates/web/tools/emoji.mjs path/to/emoji-test.txt [version]")
	process.exit(2)
}
const TONES = ["\u{1F3FB}", "\u{1F3FC}", "\u{1F3FD}", "\u{1F3FE}", "\u{1F3FF}"]
const toned = (emoji) => TONES.some((tone) => emoji.includes(tone))
const top = Number(highest)

const text = fs.readFileSync(source, "utf8")
const unicode = /^# Version: ([\d.]+)/m.exec(text)?.[1] ?? "?"
const all = new Set()
const list = []
// Each group's name and where it begins in the list (the keyboard's categories).
const groups = []
let group = ""
for (const line of text.split("\n")) {
	const named = /^# group: (.+)$/.exec(line)
	if (named) {
		group = named[1].trim()
		continue
	}
	const entry = /^[0-9A-F ]+;\s*fully-qualified\s*#\s*(\S+)\s+E([\d.]+)/.exec(line)
	if (!entry) continue
	const [, emoji, version] = entry
	if (Number(version) > top) continue
	all.add(emoji)
	if (group === "Component" || toned(emoji)) continue
	if (groups.at(-1)?.[0] !== group) groups.push([group, list.length])
	list.push(emoji)
}

// An emoji's tone: the tone right after its first character (a presentation selector there gives way to it).
function withTone(emoji, tone) {
	const [first, ...rest] = [...emoji]
	if (rest[0] === "\u{FE0F}") rest.shift()
	return first + tone + rest.join("")
}
const tonable = list.filter((emoji) => TONES.every((tone) => all.has(withTone(emoji, tone))))

const out = `// The emoji of Polybius's own keyboard (keyboard.js), written by crates/web/tools/emoji.mjs from Unicode's
// emoji-test.txt (version ${unicode}, emoji up to ${highest}): never edit it by hand. Unicode's data is under the Unicode
// License v3 (NOTICE). Each device draws them in its own style.

// Every emoji, in Unicode's order, one space between each.
export const EMOJI = ${JSON.stringify(list.join(" "))}

// Those a finger holding them may give a skin tone (keyboard.js \`tonesOf\`).
export const TONABLE = ${JSON.stringify(tonable.join(" "))}

// Unicode's groups, each [its name, where it begins in EMOJI (counted in emoji)]: the keyboard's categories.
export const GROUPS = ${JSON.stringify(groups)}
`
const target = fileURLToPath(new URL("../public/prompt/emoji.js", import.meta.url))
fs.writeFileSync(target, out)
console.log(`${list.length} emoji in ${groups.length} groups, ${tonable.length} with tones, written to ${target}`)
