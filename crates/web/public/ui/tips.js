// Tooltips: Polybius's own, in place of the browser's. Every element with a `title`, now and later, gets one without
// any work in its component: as soon as a mouse (or a pen) comes over it, or the keyboard's focus reaches it, its title
// moves into `data-title`, so the browser's own tooltip never shows, and after a short delay a small pill of glass
// says it, above the element (below it when there is no room above), kept inside the window. Once one has shown, the
// next shows at once while the pointer goes from one control to the next. Touch screens get none: a long press there
// shows a message's actions, and a tap is a click.
//
// Screen readers keep what the title said: an element that has no name of its own (an icon alone) gets it as its
// `aria-label`, any other as its `aria-description`. The pill itself is styled by `.tooltip` in styles.css.

const SHOW_DELAY = 450 // ms of hovering before the first tip shows
const WARM_MS = 500 // ms after a tip hides during which the next one shows at once
const GAP = 6 // px between the element and its tip
const MARGIN = 8 // px kept clear of the window's edges

let pill = null // the tip's element, made once
let shown = null // the element whose tip is showing (or about to)
let hovered = null // the element with a title under the mouse
let pressed = null // the element last pressed: no tip again until the mouse leaves it
let byFocus = false // whether the tip came from the keyboard's focus
let timer = 0
let hiddenAt = 0
let watch = 0

function tipElement() {
	if (!pill) {
		pill = document.createElement("div")
		pill.className = "tooltip"
		pill.setAttribute("aria-hidden", "true")
		document.body.append(pill)
	}
	return pill
}

// Takes an element's title from the browser and keeps it as data-title, giving its words to screen readers.
function adopt(element) {
	const title = element.getAttribute("title")
	if (title === null) return
	element.removeAttribute("title")
	const words = title.trim()
	if (!words) {
		delete element.dataset.title
		return
	}
	element.dataset.title = words
	const marked = element.dataset.titleLabel !== undefined
	const named = !marked && (element.hasAttribute("aria-label") || element.hasAttribute("aria-labelledby"))
	if (marked || (!named && !element.textContent.trim())) {
		// (An icon alone: the title was its name. Marked, so that a later title replaces it.)
		element.setAttribute("aria-label", words)
		element.dataset.titleLabel = ""
	} else if (element.getAttribute("aria-label") !== words && element.textContent.trim() !== words) {
		element.setAttribute("aria-description", words)
	}
}

// The element with a title an event's target is in, if any.
function anchorOf(target) {
	if (!(target instanceof Element)) return null
	const element = target.closest("[title], [data-title]")
	if (element) adopt(element)
	return element?.dataset.title ? element : null
}

function place(element) {
	const tip = tipElement()
	// (Measured at the window's corner, where nothing narrows it.)
	tip.style.left = "0px"
	tip.style.top = "0px"
	const box = element.getBoundingClientRect()
	const width = tip.offsetWidth
	const height = tip.offsetHeight
	const right = document.documentElement.clientWidth
	const bottom = window.innerHeight
	let top = box.top - GAP - height
	let side = "above"
	if (top < MARGIN) {
		top = Math.min(box.bottom + GAP, bottom - MARGIN - height)
		side = "below"
	}
	const left = Math.min(Math.max(box.left + box.width / 2 - width / 2, MARGIN), right - MARGIN - width)
	tip.style.left = `${Math.round(Math.max(left, MARGIN))}px`
	tip.style.top = `${Math.round(Math.max(top, MARGIN))}px`
	tip.dataset.side = side
}

function reveal(element) {
	clearTimeout(timer)
	if (!element.isConnected || !element.dataset.title) return hide()
	const tip = tipElement()
	tip.textContent = element.dataset.title
	place(element)
	tip.classList.add("shown")
	// A tip whose element goes away (it was taken off the page, or hidden) goes with it.
	clearInterval(watch)
	watch = setInterval(() => {
		if (!element.isConnected || !element.getClientRects().length) hide()
	}, 250)
}

function show(element, fromFocus) {
	if (element === shown && byFocus === fromFocus) return
	const wasShowing = pill?.classList.contains("shown")
	shown = element
	byFocus = fromFocus
	clearTimeout(timer)
	if (wasShowing || performance.now() - hiddenAt < WARM_MS) reveal(element)
	else timer = setTimeout(() => reveal(element), SHOW_DELAY)
}

function hide() {
	clearTimeout(timer)
	clearInterval(watch)
	if (pill?.classList.contains("shown")) {
		pill.classList.remove("shown")
		hiddenAt = performance.now()
	}
	shown = null
	byFocus = false
}

const hovers = (e) => e.pointerType === "mouse" || e.pointerType === "pen"

document.addEventListener(
	"pointerover",
	(e) => {
		if (!hovers(e)) return
		const element = anchorOf(e.target)
		hovered = element
		if (element !== pressed) pressed = null
		if (element && element !== pressed) show(element, false)
		else if (shown && !byFocus) hide()
	},
	true
)

document.addEventListener(
	"pointerout",
	(e) => {
		if (!hovers(e) || !hovered) return
		// Out of the window, or onto something without a title (pointerover sees the rest).
		if (!e.relatedTarget) {
			hovered = null
			if (!byFocus) hide()
		}
	},
	true
)

document.addEventListener(
	"focusin",
	(e) => {
		const target = e.target
		if (!(target instanceof Element) || !target.matches(":focus-visible")) return
		const element = anchorOf(target)
		if (element) show(element, true)
		else if (byFocus) hide()
	},
	true
)

document.addEventListener(
	"focusout",
	() => {
		if (byFocus) hide()
	},
	true
)

// A press, a key, a scroll or the window losing focus puts the tip away, as the browser's own does.
document.addEventListener(
	"pointerdown",
	() => {
		pressed = hovered
		hide()
	},
	true
)
document.addEventListener(
	"keydown",
	(e) => {
		if (e.key === "Escape" || !byFocus) hide()
	},
	true
)
document.addEventListener("scroll", () => shown && hide(), true)
window.addEventListener("resize", () => shown && hide())
window.addEventListener("blur", () => hide())

// A title set or changed later (a reactive one, a "Copied" after a click) is taken from the browser at once; on the
// element under the mouse, its tip shows the new words.
new MutationObserver((records) => {
	for (const record of records) {
		const element = record.target
		if (!(element instanceof Element) || element.getAttribute("title") === null) continue
		adopt(element)
		if (element === shown && pill?.classList.contains("shown")) reveal(element)
		else if (element === hovered && element.dataset.title) {
			shown = element
			reveal(element)
		}
	}
}).observe(document.documentElement, {subtree: true, attributes: true, attributeFilter: ["title"]})
