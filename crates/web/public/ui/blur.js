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
// The method, the same everywhere: a field is its ramp, `--blur-ramp` (styles.css, a registered length — shared via
// `--blur-distance` across every bar content passes under), stretched to `--blur-fade` ramps (themes.css), over which
// what passes under it goes from sharp to the glass's full blur (`--blur-radius`) and saturation, its tint coming in
// with it; then, past the ramp, full blur and full tint to the field's far edge: what a bar floats over is always fully
// blurred, whatever its size, and the ramp says only how far before the bar the blur begins. A field without a ramp of
// its own is all ramp. The distance, the blur, the tint and the fade are shared everywhere.
//
// A field is drawn in one pass: one layer, the full blur over its whole box (`--blur`, the glass's own) under the
// tint, masked to fade in along the ramp, so the sharp content shows through where the mask is clear and the fully
// blurred where it is opaque. A field without a tint (a band at a scroller's edge, a few others: styles.css) blurs
// only. The layer is a child of the field, which itself carries no mask, filter or opacity: a backdrop filter only sees
// what lies behind its nearest ancestor that has one. Every colour is a theme token, so a change of theme needs no
// repaint.
//
// A field over a scroller blurs only while the scroller's content passes under it, and rests otherwise, with no blur
// (`restOver`).
//
// The classes put on the elements (fog-field, fog-layer, fog-band, fog-fade, fog-soft) are styled in styles.css. The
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

// A field's ramp: `--blur-ramp` where it has one (a registered length, so read in px), stretched to `--blur-fade` ramps,
// within the field; else the whole field.
function rampOf(style, reach) {
	const ramp = token(style, "--blur-ramp", 0)
	const fade = token(style, "--blur-fade", 1)
	return Math.min(ramp > 0 ? ramp * (fade > 0 ? fade : 1) : reach, reach)
}

function setMask(element, gradient) {
	element.style.setProperty("-webkit-mask-image", gradient)
	element.style.setProperty("mask-image", gradient)
}

// A field's one layer, fading in along `direction` over its ramp (`--blur-ramp`, else the whole field).
class Ramp {
	constructor(field, direction) {
		this.field = field
		this.direction = direction
		this.layer = document.createElement("div")
		this.layer.className = "fog-layer"
		this.layer.setAttribute("aria-hidden", "true")
		field.append(this.layer)
		this.reach = -1
	}

	paint(reach) {
		reach = Math.max(0, Math.round(reach))
		if (reach === this.reach) return
		this.reach = reach
		const ramp = rampOf(getComputedStyle(this.field), reach)
		this.layer.style.display = reach > 0 ? "" : "none"
		// (Its mask is kept on the field too, for a tint's colour carried past the layer: styles.css, `.menu-blur`.)
		const mask = `linear-gradient(${this.direction}, transparent 0px, #000 ${ramp.toFixed(2)}px)`
		setMask(this.layer, mask)
		this.field.style.setProperty("--fog-mask", mask)
	}
}

// A field over a scroller (a pane's bar over its sibling `.under-bars`, which leaves room under the bar when scrolled to
// its end; a band over its scroller's edge) rests while nothing of the scroller's content passes under it:
// `data-resting`, which drops its blur and keeps its tint, if it has one (styles.css, `.fog-field[data-resting]`). Under
// a resting field lies only the pane's own glass, the same to the eye blurred or not; and a browser drawing in software
// no longer works out a blur over the whole field at every frame, a cost that grows with the field (each pill in the
// sidebar's header makes its field taller). The content comes in under the field at its inner edge, where its ramp is
// clear: the blur comes back there, unseen. Upper fields rest at the scroller's top, lower ones at its bottom.
//
// Where the content lies is read from the scroller's offsets and its padding, the room it leaves: at each scroll, as
// its content's height changes (its children's sizes, children coming and going), and as the field or the scroller
// changes size (`measure`, called as the field is laid out again). A bar finds its scroller again as its siblings come
// and go (a page's "Loading…" giving way to its text). (What moves within the content without changing a size, a
// transform, a margin, is not followed: nothing in the app moves under a bar that way.) Null when a bar is not over a
// scroller and never can be: no parent.
function restOver(field, upper, given) {
	const parent = field.parentElement
	if (!given && !parent) return null
	let scroller = null
	// (Where the field's inner edge lies in the scroller's box: measured as either changes size, so a scroll reads only
	// the scroller's offsets and its padding.)
	let edge = 0
	const rest = (value) => {
		if (value !== field.hasAttribute("data-resting")) field.toggleAttribute("data-resting", value)
	}
	const mark = () => {
		if (!scroller) return rest(false)
		const style = getComputedStyle(scroller)
		const room = parseFloat(upper ? style.paddingTop : style.paddingBottom) || 0
		const content = upper ? room - scroller.scrollTop : scroller.scrollHeight - room - scroller.scrollTop
		rest(upper ? content >= edge - 1 : content <= edge + 1)
	}
	const measure = () => {
		if (!scroller) return rest(false)
		const f = field.getBoundingClientRect()
		const s = scroller.getBoundingClientRect()
		const top = s.top + scroller.clientTop
		edge = upper ? f.bottom - top : f.top - top
		mark()
	}
	// (Its content's height: each child's size, and children coming and going.)
	const unwatchChildren = new Map()
	const children = () => {
		for (const [child, unwatch] of unwatchChildren) {
			if (child.parentElement === scroller) continue
			unwatch()
			unwatchChildren.delete(child)
		}
		if (scroller) for (const child of scroller.children) if (!unwatchChildren.has(child)) unwatchChildren.set(child, watchSize(child, mark))
		mark()
	}
	const list = new MutationObserver(children)
	let unwatchScroller = null
	const bind = () => {
		const found = given || [...parent.children].find((c) => c !== field && c.classList.contains("under-bars")) || null
		if (found === scroller) return
		if (scroller) {
			scroller.removeEventListener("scroll", mark)
			unwatchScroller()
			list.disconnect()
		}
		scroller = found
		if (scroller) {
			scroller.addEventListener("scroll", mark, {passive: true})
			unwatchScroller = watchSize(scroller, measure)
			list.observe(scroller, {childList: true})
		}
		children()
		measure()
	}
	const siblings = given ? null : new MutationObserver(bind)
	siblings?.observe(parent, {childList: true})
	bind()
	return {
		measure,
		stop() {
			siblings?.disconnect()
			list.disconnect()
			if (scroller) {
				scroller.removeEventListener("scroll", mark)
				unwatchScroller()
			}
			for (const unwatch of unwatchChildren.values()) unwatch()
			field.removeAttribute("data-resting")
		},
	}
}

// data-blur: the element itself becomes the field.
function edgeBlur(element, direction) {
	if (!DIRECTIONS.has(direction)) direction = "to top"
	if (getComputedStyle(element).position === "static") element.style.position = "absolute"
	element.classList.add("fog-field")
	const ramp = new Ramp(element, direction)
	const vertical = direction === "to top" || direction === "to bottom"
	const resting = vertical ? restOver(element, direction === "to top") : null
	const repaint = () => {
		ramp.paint(vertical ? element.clientHeight : element.clientWidth)
		resting?.measure()
	}
	const unwatch = watchSize(element, repaint)
	repaint()
	return () => {
		unwatch()
		resting?.stop()
		ramp.layer.remove()
		element.style.removeProperty("--fog-mask")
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
		for (const resting of rests) resting.measure()
	}
	const unwatchScroller = watchSize(scroller, place)
	const unwatchParent = watchSize(parent, place)
	const rests = [restOver(top.element, true, scroller), restOver(bottom.element, false, scroller)]
	place()
	return () => {
		unwatchScroller()
		unwatchParent()
		for (const resting of rests) resting.stop()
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
