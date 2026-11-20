// A new theme faded in with the page live (public/ui/theme.js): its colours move from the old theme's to the new one's,
// frame by frame, and are let go of once there. node crates/web/tests/ui/theme.test.mjs
import assert from "node:assert/strict"
import fs from "node:fs"
import vm from "node:vm"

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

// A page with two themes: the root's attributes pick the values; inline values on the root win over them.
function page() {
	const themes = {
		light: {"--bg": "250 250 250", "--hover": "rgb(0 0 0 / 0.05)", "--link": "#336699", "--sheen": "linear-gradient(165deg, rgb(255 255 255 / 0.1), rgb(255 255 255 / 0) 62%)", "--font": "Geist"},
		dark: {"--bg": "20 20 20", "--hover": "rgb(255 255 255 / 0.07)", "--link": "#9fb9d3", "--sheen": "linear-gradient(165deg, rgb(0 0 0 / 0.2), rgb(0 0 0 / 0) 62%)", "--font": "Geist"},
	}
	const inline = new Map()
	const root = {
		mode: "light",
		style: {
			setProperty: (name, value) => inline.set(name, value),
			removeProperty: (name) => inline.delete(name),
		},
	}
	const frames = []
	let now = 0
	const rule = (mode) => {
		const names = Object.keys(themes[mode])
		const style = {length: names.length}
		names.forEach((name, i) => (style[i] = name))
		return {selectorText: `:root[data-mode="${mode}"]`, style}
	}
	const context = vm.createContext({
		document: {documentElement: root, styleSheets: [{cssRules: [{cssRules: [rule("light"), rule("dark")]}, {selectorText: ".x", style: {length: 1, 0: "--not-a-theme"}}]}]},
		getComputedStyle: () => ({getPropertyValue: (name) => inline.get(name) ?? themes[root.mode][name] ?? ""}),
		requestAnimationFrame: (callback) => frames.push(callback),
		cancelAnimationFrame: () => frames.splice(0),
		performance: {now: () => now},
		window: {},
		Math,
		Number,
		String,
		Map,
		Set,
		Array,
		parseInt,
		parseFloat,
	})
	vm.runInContext(fs.readFileSync(new URL("../../public/ui/theme.js", import.meta.url), "utf8"), context)
	const run = (ms) => {
		now += ms
		for (const frame of frames.splice(0)) frame(now)
	}
	const value = (name) => context.getComputedStyle().getPropertyValue(name)
	return {theme: context.window.polybiusTheme, root, inline, run, value, frames}
}

test("the colours move from the old theme's to the new one's, and are let go of once there", () => {
	const p = page()
	p.theme.fade(() => (p.root.mode = "dark"), 800)
	// At once: still the old colours, the new theme applied under them.
	assert.equal(p.root.mode, "dark")
	assert.equal(p.value("--bg"), "250 250 250")
	assert.equal(p.value("--link"), "rgb(51 102 153)")
	// Halfway: between the two.
	p.run(400)
	const [r] = p.value("--bg").split(" ").map(Number)
	assert.ok(r < 250 && r > 20, p.value("--bg"))
	assert.match(p.value("--hover"), /^rgb\(\d+(\.\d+)? \d+(\.\d+)? \d+(\.\d+)? \/ 0\.0\d+\)$/)
	assert.match(p.value("--sheen"), /^linear-gradient\(165deg, rgb\(/)
	// The tokens that do not change are never touched; only themes' tokens are.
	assert.equal(p.inline.has("--font"), false)
	assert.equal(p.inline.has("--not-a-theme"), false)
	// At the end: the theme's own values, nothing left inline.
	p.run(500)
	assert.equal(p.inline.size, 0)
	assert.equal(p.value("--bg"), "20 20 20")
	assert.equal(p.frames.length, 0, "no frame left asked for")
})

test("each frame moves on: the colours never step back", () => {
	const p = page()
	p.theme.fade(() => (p.root.mode = "dark"), 800)
	let last = 251
	for (let i = 0; i < 49; i++) {
		p.run(16)
		if (!p.inline.size) break
		const [r] = p.value("--bg").split(" ").map(Number)
		assert.ok(r <= last, `went back from ${last} to ${r}`)
		last = r
	}
})

test("a theme asked for during a fade starts from where the colours stand", () => {
	const p = page()
	p.theme.fade(() => (p.root.mode = "dark"), 800)
	p.run(400)
	const halfway = Number(p.value("--bg").split(" ")[0])
	p.theme.fade(() => (p.root.mode = "light"), 800)
	assert.equal(Number(p.value("--bg").split(" ")[0]), halfway, "it jumped")
	p.run(900)
	assert.equal(p.value("--bg"), "250 250 250")
	assert.equal(p.inline.size, 0)
})

test("without a duration, or with nothing that changes, the theme comes at once and nothing is held", () => {
	const p = page()
	p.theme.fade(() => (p.root.mode = "dark"), 0)
	assert.equal(p.value("--bg"), "20 20 20")
	assert.equal(p.inline.size, 0)
	p.theme.fade(() => {}, 800)
	assert.equal(p.inline.size, 0)
	assert.equal(p.frames.length, 0)
})

console.log(`theme.test.mjs: ${checks} passed, ${failures} failed`)
if (failures) process.exitCode = 1
