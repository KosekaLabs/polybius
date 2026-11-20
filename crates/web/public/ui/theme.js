// A new theme, faded in where the browser cannot cross-fade the page itself without freezing it (WebKit: Safari, and
// every browser on an iPhone, pictures the page for a view transition without the blurs behind the glass, and shows
// that still picture for the fade's length). Here the page stays live: its colours move from the old theme's to the
// new one's, frame by frame, while everything else (the blurs, what scrolls, what plays) goes on as ever.
//
// How: every colour of the interface is a theme token (themes.css), set on the root by `data-theme` and `data-mode`.
// The tokens' values are read before and after the change; for the duration, the root holds values between the two,
// inline, eased; then they are let go of, and the theme's own take over (the same values). A value moves only where
// its old and new ones have the same shape (the same words, numbers apart: "29 26 24", "rgb(255 236 220 / 0.07)", a
// gradient, a shadow); one whose shape changes takes its new value at once. Hex colours are read as rgb().
//
// window.polybiusTheme = {fade(apply, ms)}: runs `apply` (which changes the root's theme), the colours fading over
// `ms` milliseconds. A fade asked for during another takes over from where the first one stands.

// The tokens the themes set (custom properties declared in rules that name `data-theme` or `data-mode`), read once
// from the page's stylesheets.
let tokens = null

function themeTokens() {
	if (tokens) return tokens
	const found = new Set()
	const visit = (rules) => {
		for (const rule of rules) {
			if (rule.cssRules && !rule.style) {
				visit(rule.cssRules)
				continue
			}
			const selector = rule.selectorText || ""
			if (!rule.style || !/data-(theme|mode)/.test(selector)) continue
			for (let i = 0; i < rule.style.length; i++) {
				const name = rule.style[i]
				if (name.startsWith("--")) found.add(name)
			}
			if (rule.cssRules) visit(rule.cssRules)
		}
	}
	for (const sheet of Array.from(document.styleSheets)) {
		try {
			visit(sheet.cssRules)
		} catch {
			// (A sheet from elsewhere cannot be read: it sets no theme.)
		}
	}
	tokens = [...found]
	return tokens
}

// A value as its shape (its words, with each number a hole) and its numbers. Hex colours become rgb().
function shapeOf(value) {
	const text = String(value)
		.trim()
		.replace(/#([0-9a-f]{3,8})\b/gi, (hex, digits) => {
			const full = digits.length <= 4 ? [...digits].map((d) => d + d).join("") : digits
			if (full.length !== 6 && full.length !== 8) return hex
			const [r, g, b] = [0, 2, 4].map((i) => parseInt(full.slice(i, i + 2), 16))
			if (full.length === 8) return `rgb(${r} ${g} ${b} / ${+(parseInt(full.slice(6, 8), 16) / 255).toFixed(3)})`
			return `rgb(${r} ${g} ${b})`
		})
		.replace(/\s+/g, " ")
	const numbers = []
	const shape = text.replace(/-?\d*\.?\d+(e-?\d+)?/gi, (number) => {
		numbers.push(parseFloat(number))
		return "\u0000"
	})
	return {shape, numbers}
}

// A value between two (`k` from 0 to 1), or null if they do not have the same shape.
function between(from, to, k) {
	const a = shapeOf(from)
	const b = shapeOf(to)
	if (a.shape !== b.shape || a.numbers.length !== b.numbers.length) return null
	let i = 0
	return a.shape.replace(/\u0000/g, () => {
		const value = a.numbers[i] + (b.numbers[i] - a.numbers[i]) * k
		i++
		return String(+value.toFixed(3))
	})
}

// The theme's curve: soft at both ends.
const ease = (t) => (t < 0.5 ? 4 * t * t * t : 1 - Math.pow(-2 * t + 2, 3) / 2)

let running = null

function read(names) {
	const style = getComputedStyle(document.documentElement)
	const values = new Map()
	for (const name of names) values.set(name, style.getPropertyValue(name).trim())
	return values
}

function fade(apply, ms) {
	const root = document.documentElement
	const names = themeTokens()
	// (A fade under way: its values as they stand now are where this one starts.)
	const before = read(names)
	if (running) {
		cancelAnimationFrame(running.frame)
		for (const name of running.names) root.style.removeProperty(name)
		running = null
	}
	apply()
	const duration = Number(ms) > 0 ? Number(ms) : 0
	if (!duration || !names.length) return
	const after = read(names)
	const moving = []
	for (const name of names) {
		const from = before.get(name)
		const to = after.get(name)
		if (from === to || !from || !to) continue
		if (between(from, to, 0) === null) continue
		moving.push({name, from, to})
	}
	if (!moving.length) return
	const set = (k) => {
		for (const {name, from, to} of moving) root.style.setProperty(name, between(from, to, k))
	}
	set(0)
	const started = performance.now()
	const fading = {names: moving.map((m) => m.name), frame: 0}
	const step = (now) => {
		const t = Math.min(1, (now - started) / duration)
		if (t >= 1) {
			for (const name of fading.names) root.style.removeProperty(name)
			if (running === fading) running = null
			return
		}
		set(ease(t))
		fading.frame = requestAnimationFrame(step)
	}
	fading.frame = requestAnimationFrame(step)
	running = fading
}

window.polybiusTheme = {fade}
