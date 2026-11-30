// Blur gradients: one method for every blur that grows from nothing to the glass's full blur, wherever content passes
// under something (a header, a message box, a pane's bar, a menu's header, a card's foot), and for the small blurred
// bands at the edges of a scroller. Elements ask for them with data attributes:
//
//   data-blur="to top|to bottom|to left|to right"   the element becomes a field whose blur grows in that direction
//   data-scroll-edges                                the scroller's content fades at its top and bottom, under two bands
//   data-scroll-edges="fade"                         the fade alone (inside a pane of glass, a band would show as a strip)
//   data-scroll-edges="soft"                         a deeper fade (a line and more), only at an edge with more beyond it:
//                                                    a menu's text, which never stops at a hard edge as it scrolls
//   data-size-var="--name [--other]"                 the element's height, in px, kept in --name (and each other) on its parent
//
// The method, the same everywhere: a
// field is its ramp, `--blur-ramp` (styles.css, a registered length), where the blur grows from nothing, along its curve
// (`--blur-curve` and `--blur-gain`, themes.css: as a quarter of the square of the distance), to the
// full blur (`--blur-radius`) and the tint comes in with it, then, past the ramp, full blur and full tint to the field's
// far edge: what a bar floats over is always fully blurred, whatever its size, and the ramp says only how far before
// the bar the blur begins. A field without a ramp of its own is all ramp. Only the ramp's length differs from place to
// place: the cap, the tint, the slope's shape and the steps are the same.
//
// A backdrop filter blurs its whole element evenly, so a blur that varies is a stack of layers, each masked to fade in
// over its own stretch: blurs laid over one another add up as the square root of the sum of their squares, so each
// layer's radius brings the total to what the slope asks for where that layer turns opaque, and never past the cap. The
// layers are siblings in the field, which itself carries no mask, filter or opacity: a backdrop filter only sees what
// lies behind its nearest ancestor that has one. Every colour is a theme token, so a change of theme needs no repaint.
//
// The classes put on the layers (fog-field, fog-layer, fog-tint, fog-band, fog-fade) are styled in styles.css. The
// browser test (tests/e2e/app.test.mjs, "every blur gradient…") measures the fields in the app against this method.

const DIRECTIONS = new Set(["to top", "to bottom", "to left", "to right"])

// What each element was set up as, and how to take that down again once it leaves the page.
const teardowns = new Map()

// One observer of sizes for every element here; each element has its own callbacks.
const sizeCallbacks = new Map()
const sizes = new ResizeObserver((entries) => {
	for (const entry of entries) {
		const callbacks = sizeCallbacks.get(entry.target)
		if (callbacks) for (const callback of [...callbacks]) callback()
	}
})

function watchSize(element, callback) {
	let callbacks = sizeCallbacks.get(element)
	if (!callbacks) {
		callbacks = new Set()
		sizeCallbacks.set(element, callbacks)
		sizes.observe(element, {box: "border-box"})
	}
	callbacks.add(callback)
	return () => {
		callbacks.delete(callback)
		if (!callbacks.size) {
			sizeCallbacks.delete(element)
			sizes.unobserve(element)
		}
	}
}

// A length or number token read from an element, or its fallback.
function token(style, name, fallback) {
	const value = parseFloat(style.getPropertyValue(name))
	return Number.isFinite(value) ? value : fallback
}

// The layers of a ramp `ramp` px long, in a field `reach` px long, whose blur grows from nothing to `cap` as the
// distance's power `curve` (1: evenly; 2: as its square, slowly at first, so that the eye sees it come in evenly, as it
// notices the first pixel of blur far more than the last): each layer's radius and the stretch over which it turns from
// transparent to opaque. Evenly, the blur goes up in steps of `step`; on a curve, in steps that double from `step`, so
// that its first steps are too small to see. Past the ramp, the blur stays full.
function layersFor(reach, ramp, curve, step, cap) {
	const layers = []
	if (!(reach > 0) || !(ramp > 0) || !(step > 0) || !(cap > 0) || !(curve >= 1)) return layers
	const at = (blur) => ramp * Math.pow(blur / cap, 1 / curve)
	let reached = 0
	let next = step
	while (reached < cap) {
		const from = at(reached)
		// (A hair's tolerance: the steps' sums are not exact in floating point.)
		if (from >= reach - 0.01 || cap - reached < 0.001) break
		const target = Math.min(next, cap)
		layers.push({radius: Math.sqrt(target * target - reached * reached), from, to: at(target)})
		reached = target
		next = curve > 1 ? target * 2 : target + step
	}
	return layers
}

// A field's ramp: `--blur-ramp` where it has one (a registered length, so read in px), within the field; else the
// whole field. The blur grows along it as `--blur-gain` times the distance's power `curve` (with the gain 0.25 and the
// curve 2, a quarter of the square: the blur at a distance d, in ramps, is ¼ d² of the full one), so it is full past
// `--blur-ramp`, where that reaches 1 (at 2 ramps).
function rampOf(style, reach, curve) {
	const ramp = token(style, "--blur-ramp", 0)
	const gain = token(style, "--blur-gain", 1)
	const stretched = (ramp > 0 ? ramp : reach) * (gain > 0 && gain < 1 ? Math.pow(gain, -1 / Math.max(curve, 1)) : 1)
	return Math.min(stretched, reach)
}

function setMask(element, gradient) {
	element.style.setProperty("-webkit-mask-image", gradient)
	element.style.setProperty("mask-image", gradient)
}

function setBackdrop(element, filter) {
	element.style.setProperty("-webkit-backdrop-filter", filter)
	element.style.setProperty("backdrop-filter", filter)
}

// A field of stacked blur layers and a tint, growing in `direction` over its ramp (`--blur-ramp`, else the whole field).
class Ramp {
	constructor(field, direction) {
		this.field = field
		this.direction = direction
		// The field's edge the blur grows from: where its layers start.
		this.nearSide = {"to top": "bottom", "to bottom": "top", "to left": "right", "to right": "left"}[direction] || "bottom"
		this.layers = []
		this.tint = document.createElement("div")
		this.tint.className = "fog-layer fog-tint"
		this.tint.setAttribute("aria-hidden", "true")
		field.append(this.tint)
		this.reach = -1
	}

	paint(reach) {
		reach = Math.max(0, Math.round(reach))
		if (reach === this.reach) return
		this.reach = reach
		const style = getComputedStyle(this.field)
		const cap = token(style, "--blur-radius", 8)
		const curve = token(style, "--blur-curve", 1)
		const ramp = rampOf(style, reach, curve)
		const step = curve > 1 ? token(style, "--blur-first", 0.25) : token(style, "--blur-step", 1.6)
		const plan = layersFor(reach, ramp, curve, step, cap)

		while (this.layers.length < plan.length) {
			const layer = document.createElement("div")
			layer.className = "fog-layer"
			layer.setAttribute("aria-hidden", "true")
			this.field.insertBefore(layer, this.tint)
			this.layers.push(layer)
		}
		this.layers.forEach((layer, index) => {
			const part = plan[index]
			if (!part) {
				layer.style.display = "none"
				return
			}
			layer.style.display = ""
			// A layer starts where it begins to show, `from` past the near edge, rather than at the edge under a mask
			// still clear there: a backdrop filter is drawn over its whole box, at every frame of a scroll, so a box
			// cut to where it shows spares the browser most of the work (the last, widest blur covers least).
			layer.style.setProperty(this.nearSide, `${part.from.toFixed(2)}px`)
			setBackdrop(layer, `blur(${part.radius.toFixed(3)}px)`)
			setMask(layer, `linear-gradient(${this.direction}, transparent 0px, #000 ${(part.to - part.from).toFixed(2)}px)`)
		})

		// The tint comes in along the same slope: full where the blur reaches its cap, at the ramp's end. (Its mask is
		// kept on the field too, for a tint's colour carried past the field's layers: styles.css, `.menu-blur`.)
		this.tint.style.display = reach > 0 ? "" : "none"
		const tintMask = `linear-gradient(${this.direction}, transparent 0px, #000 ${ramp.toFixed(2)}px)`
		setMask(this.tint, tintMask)
		this.field.style.setProperty("--fog-tint-mask", tintMask)
	}
}

// data-blur: the element itself becomes the field.
function edgeBlur(element, direction) {
	if (!DIRECTIONS.has(direction)) direction = "to top"
	if (getComputedStyle(element).position === "static") element.style.position = "absolute"
	element.classList.add("fog-field")
	const ramp = new Ramp(element, direction)
	const vertical = direction === "to top" || direction === "to bottom"
	const repaint = () => ramp.paint(vertical ? element.clientHeight : element.clientWidth)
	const unwatch = watchSize(element, repaint)
	repaint()
	return () => {
		unwatch()
		ramp.layers.forEach((layer) => layer.remove())
		ramp.tint.remove()
		element.style.removeProperty("--fog-tint-mask")
		element.classList.remove("fog-field")
	}
}

// data-scroll-edges="fade": the content fades out at the top and the bottom.
function fadeEdges(element) {
	element.classList.add("fog-fade")
	return () => element.classList.remove("fog-fade")
}

// data-scroll-edges="soft": the content fades out softly over a line and more at an edge it goes on beyond, and not at
// an edge it ends at (its first line, at rest, shows whole): `data-more-above`, `data-more-below`, kept as it scrolls
// and as its size changes.
function softEdges(element) {
	element.classList.add("fog-soft")
	const mark = () => {
		const above = element.scrollTop > 1
		const below = element.scrollTop + element.clientHeight < element.scrollHeight - 1
		element.toggleAttribute("data-more-above", above)
		element.toggleAttribute("data-more-below", below)
	}
	element.addEventListener("scroll", mark, {passive: true})
	const unwatch = watchSize(element, mark)
	mark()
	return () => {
		element.removeEventListener("scroll", mark)
		unwatch()
		element.classList.remove("fog-soft")
	}
}

// data-scroll-edges: the fade, and a band over each edge, placed in the scroller's parent.
function scrollEdges(scroller) {
	const undoFade = fadeEdges(scroller)
	const parent = scroller.parentElement
	if (!parent) return undoFade
	if (getComputedStyle(parent).position === "static") parent.style.position = "relative"

	const band = (direction) => {
		const element = document.createElement("div")
		element.className = "fog-field fog-band"
		element.setAttribute("aria-hidden", "true")
		parent.append(element)
		return {element, ramp: new Ramp(element, direction)}
	}
	const top = band("to top")
	const bottom = band("to bottom")

	const place = () => {
		const height = scroller.offsetHeight
		const hidden = height === 0
		for (const {element} of [top, bottom]) element.style.display = hidden ? "none" : ""
		if (hidden) return
		const tall = token(getComputedStyle(scroller), "--scroll-blur", 12)
		const box = parent.getBoundingClientRect()
		const rect = scroller.getBoundingClientRect()
		const left = rect.left - box.left - parent.clientLeft + parent.scrollLeft
		const above = rect.top - box.top - parent.clientTop + parent.scrollTop
		for (const [{element, ramp}, y] of [
			[top, above],
			[bottom, above + rect.height - tall],
		]) {
			element.style.left = `${left}px`
			element.style.top = `${y}px`
			element.style.width = `${rect.width}px`
			element.style.height = `${tall}px`
			ramp.paint(tall)
		}
	}
	const unwatchScroller = watchSize(scroller, place)
	const unwatchParent = watchSize(parent, place)
	place()
	return () => {
		unwatchScroller()
		unwatchParent()
		top.element.remove()
		bottom.element.remove()
		undoFade()
	}
}

// data-size-var: the height as laid out, in whole px, on the parent (or on the closest ancestor `data-size-var-on`
// names, if it is in one, for what is shared above the parent: the stage's blurs, under its header and over its message
// box), as soon as it changes. Shared above the parent, only the view that shows writes it: one kept in the page under
// another (in a `view-layer` away) writes nothing, and writes again as soon as it shows.
function sizeVar(element, names) {
	// (Several names, apart by spaces: the same height in each, as the conversation's header gives the stage's blur its
	// own.)
	const all = names.split(/\s+/).filter((n) => n.startsWith("--"))
	if (!all.length) return () => {}
	const on = element.getAttribute("data-size-var-on")
	const host = (on && element.parentElement?.closest(on)) || element.parentElement
	const shared = host && host !== element.parentElement
	const write = () => {
		if (!host || (shared && element.closest(".view-layer.away"))) return
		const height = `${element.offsetHeight}px`
		for (const name of all) host.style.setProperty(name, height)
	}
	const unwatch = watchSize(element, write)
	let layers = null
	if (shared) {
		layers = new MutationObserver(write)
		for (let layer = element.closest(".view-layer"); layer && host.contains(layer); layer = layer.parentElement?.closest(".view-layer"))
			layers.observe(layer, {attributes: true, attributeFilter: ["class"]})
	}
	write()
	return () => {
		unwatch()
		layers?.disconnect()
	}
}

// Sets an element up for the first of its marks that applies, once.
function setUp(element) {
	if (teardowns.has(element)) return
	let teardown = null
	if (element.hasAttribute("data-blur")) teardown = edgeBlur(element, element.getAttribute("data-blur").trim())
	else if (element.getAttribute("data-scroll-edges") === "fade") teardown = fadeEdges(element)
	else if (element.getAttribute("data-scroll-edges") === "soft") teardown = softEdges(element)
	else if (element.hasAttribute("data-scroll-edges")) teardown = scrollEdges(element)
	else if (element.hasAttribute("data-size-var")) teardown = sizeVar(element, element.getAttribute("data-size-var").trim())
	if (teardown) teardowns.set(element, teardown)
}

const MARKS = "[data-blur],[data-scroll-edges],[data-size-var]"

function setUpWithin(root) {
	if (root.nodeType !== Node.ELEMENT_NODE) return
	if (root.matches(MARKS)) setUp(root)
	for (const element of root.querySelectorAll(MARKS)) setUp(element)
}

// What has left the page is taken down (and set up again if it comes back).
function sweep() {
	for (const [element, teardown] of teardowns) {
		if (element.isConnected) continue
		teardowns.delete(element)
		teardown()
	}
}

new MutationObserver((records) => {
	let removed = false
	for (const record of records) {
		if (record.type === "attributes") {
			if (record.target.isConnected) setUp(record.target)
			continue
		}
		for (const node of record.addedNodes) if (node.isConnected) setUpWithin(node)
		if (record.removedNodes.length) removed = true
	}
	if (removed) sweep()
}).observe(document.documentElement, {
	childList: true,
	subtree: true,
	attributes: true,
	attributeFilter: ["data-blur", "data-scroll-edges", "data-size-var"],
})

setUpWithin(document.documentElement)

// For other scripts and the console.
window.polybiusBlur = {
	edgeBlur(element, direction) {
		if (!element || teardowns.has(element)) return
		teardowns.set(element, edgeBlur(element, direction))
	},
	scrollEdges(element) {
		if (!element || teardowns.has(element)) return
		teardowns.set(element, scrollEdges(element))
	},
}
