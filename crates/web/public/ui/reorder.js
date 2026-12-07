// Dragging an entry of a list to another place: the channels in the sidebar, which the admin orders for everyone.
//
// A list marked `data-reorder` (its value names it: "channels") holds entries marked `data-reorder-id`. Where the
// person may drag them, the list is marked `data-reorder-drag` too, and an entry is pressed by its part marked
// `data-reorder-handle`: a mouse presses and holds a moment, a finger rests longer, so that a click or a tap still
// opens the entry and a swipe still scrolls (a part of it marked `data-press-own` keeps its press to itself). Then the entry lifts (glass, a soft shadow) and follows the pointer up and
// down, the entries it passes sliding out of its way, the list scrolling by itself near its visible edges. Let go, it
// settles into its place, and the list says so with a `polybius-reorder` event (bubbling, its detail {list, ids}: the
// list's name and its entries' ids in their new order, as strings), which the app takes in (chat.rs). Escape, the window losing
// the focus, or the browser taking the touch over put it back. A finger that rests and lifts without moving clicks
// the entry's part marked `data-reorder-hold` (a channel's settings). While a finger drags, the page neither scrolls
// nor selects text nor shows its callout: the app stops the touch's moves on the list while it is marked
// `data-reordering` (chat.rs), so the sidebar's swipe does not see them either.
//
// The app keeps the entries in the page in their order: the island never moves them, it only slides them with
// transforms. Just before the app reorders a list (an order heard from the server, or one dropped here),
// `window.polybiusReorder.snapshot()` pictures the entries where they are, and they then slide from there to their
// new places. Everything here honours `prefers-reduced-motion`: the entries then jump, and only the one dragged moves
// with the pointer. The look is in styles.css (`[data-reorder-drag]`, `[data-lifted]`, `html.reordering`).

const HOLD_MOUSE = 200 // ms a mouse button is held before the entry lifts
const HOLD_TOUCH = 450 // ms a finger rests first (as long as the press that shows a message's actions)
const SLOP_MOUSE = 4 // px a mouse may move meanwhile
const SLOP_TOUCH = 10 // px a finger may move meanwhile (farther, it is a scroll or a swipe)
const SHIFT_MS = 200 // the entries making way, or sliding to an order heard
const SETTLE_MS = 180 // the entry let go, into its place
const EDGE = 56 // px from the list's visible edges where it scrolls by itself
const MAX_SPEED = 14 // px per frame, at the very edge
const EASE = "cubic-bezier(0.2, 0.8, 0.2, 1)" // the app's --ease (themes.css)

const reducedMotion = matchMedia("(prefers-reduced-motion: reduce)")
const duration = (ms) => (reducedMotion.matches ? 0 : ms)

let press = null // a press waiting to lift its entry: {item, list, pointerId, touch, x, y, timer}
let drag = null // the entry lifted, and what it was measured against
let swallowUntil = 0 // the click a drag's (or a held finger's) release sends before this time is dropped
const pictured = new Map() // list → (id → top), from the last snapshot
const observed = new WeakSet()

const entries = (list) => [...list.querySelectorAll("[data-reorder-id]")].filter((el) => el.closest("[data-reorder]") === list)
const idOf = (el) => el.dataset.reorderId // as the entry gives it: a channel's or a ticket's identifier
const px = (value) => Number.parseFloat(value) || 0

// The element that scrolls the list (the sidebar's), if any.
function scrollerOf(list) {
	for (let el = list.parentElement; el; el = el.parentElement) {
		const overflow = getComputedStyle(el).overflowY
		if (overflow === "auto" || overflow === "scroll") return el
	}
	return null
}

function swallowNextClick() {
	swallowUntil = performance.now() + 600
}

// ---------------------------------------------------------------------------------------------------------------
// Pressing, lifting, following.

document.addEventListener(
	"pointerdown",
	(e) => {
		if (press || drag || !e.isPrimary || e.button !== 0) return
		// (A part of the handle whose press is its own, `data-press-own`, such as a voice message's playing mark, starts
		// no drag.)
		if (e.target instanceof Element && e.target.closest("[data-press-own]")) return
		const handle = e.target instanceof Element ? e.target.closest("[data-reorder-handle]") : null
		const item = handle?.closest("[data-reorder-id]")
		const list = item?.closest("[data-reorder]")
		if (!list || !list.hasAttribute("data-reorder-drag")) return
		const touch = e.pointerType !== "mouse"
		press = { item, list, pointerId: e.pointerId, touch, x: e.clientX, y: e.clientY, timer: 0 }
		press.timer = setTimeout(lift, touch ? HOLD_TOUCH : HOLD_MOUSE)
	},
	true,
)

function cancelPress() {
	if (!press) return
	clearTimeout(press.timer)
	press = null
}

function lift() {
	const { item, list, pointerId, touch, y } = press
	press = null
	const items = entries(list)
	const from = items.indexOf(item)
	if (from < 0 || !item.isConnected) return
	const top = list.getBoundingClientRect().top
	const boxes = items.map((el) => el.getBoundingClientRect())
	const tops = boxes.map((box) => box.top - top)
	const heights = boxes.map((box) => box.height)
	const scroller = scrollerOf(list)
	drag = {
		item,
		list,
		pointerId,
		touch,
		items,
		ids: items.map(idOf),
		from,
		to: from,
		tops,
		heights,
		gap: items.length > 1 ? tops[1] - (tops[0] + heights[0]) : 0,
		y0: y,
		pointerY: y,
		scroller,
		scroll0: scroller ? scroller.scrollTop : 0,
		moved: false,
		frame: 0,
	}
	observe(list)
	list.setAttribute("data-reordering", "")
	document.documentElement.classList.add("reordering")
	// (The entry dragged follows the pointer without delay; it only grows a little as it lifts.)
	for (const el of items) {
		el.style.transition = el === item ? `scale ${duration(150)}ms ${EASE}` : `translate ${duration(SHIFT_MS)}ms ${EASE}`
	}
	item.setAttribute("data-lifted", "")
	// (Held by the list, so that a mouse let go outside the window still drops it.)
	try {
		list.setPointerCapture(pointerId)
	} catch {}
	if (touch) navigator.vibrate?.(10)
	drag.frame = requestAnimationFrame(scrollNearEdges)
}

document.addEventListener(
	"pointermove",
	(e) => {
		if (press && e.pointerId === press.pointerId) {
			const slop = press.touch ? SLOP_TOUCH : SLOP_MOUSE
			if (Math.abs(e.clientX - press.x) > slop || Math.abs(e.clientY - press.y) > slop) cancelPress()
			return
		}
		if (!drag || e.pointerId !== drag.pointerId) return
		drag.pointerY = e.clientY
		if (!drag.moved && Math.abs(e.clientY - drag.y0) < 2) return
		drag.moved = true
		follow()
	},
	true,
)

// Moves the entry with the pointer (within the list), and the others out of its way.
function follow() {
	const d = drag
	const n = d.items.length
	const scrolled = (d.scroller ? d.scroller.scrollTop : 0) - d.scroll0
	const start = d.tops[d.from]
	const height = d.heights[d.from]
	const first = d.tops[0]
	const last = d.tops[n - 1] + d.heights[n - 1]
	const top = Math.min(Math.max(start + d.pointerY - d.y0 + scrolled, first), last - height)
	d.item.style.translate = `0 ${top - start}px`
	const centre = top + height / 2
	let to = 0
	for (let i = 0; i < n; i++) if (i !== d.from && d.tops[i] + d.heights[i] / 2 < centre) to++
	if (to === d.to) return
	d.to = to
	const step = height + d.gap
	d.items.forEach((el, i) => {
		if (i === d.from) return
		const shift = d.from < i && i <= to ? -step : to <= i && i < d.from ? step : 0
		el.style.translate = shift ? `0 ${shift}px` : ""
	})
}

// Near the list's visible edges (inside the sidebar's bars), the list scrolls by itself, faster closer to them.
function scrollNearEdges() {
	const d = drag
	if (!d) return
	if (d.scroller && d.moved) {
		const box = d.scroller.getBoundingClientRect()
		const style = getComputedStyle(d.scroller)
		const top = box.top + px(style.getPropertyValue("--bar-top"))
		const bottom = box.bottom - px(style.getPropertyValue("--bar-bottom"))
		let speed = 0
		if (d.pointerY < top + EDGE) speed = -MAX_SPEED * Math.min(1, (top + EDGE - d.pointerY) / EDGE)
		else if (d.pointerY > bottom - EDGE) speed = MAX_SPEED * Math.min(1, (d.pointerY - bottom + EDGE) / EDGE)
		if (speed) {
			const before = d.scroller.scrollTop
			d.scroller.scrollTop = before + speed
			if (d.scroller.scrollTop !== before) follow()
		}
	}
	d.frame = requestAnimationFrame(scrollNearEdges)
}

// ---------------------------------------------------------------------------------------------------------------
// Letting go.

document.addEventListener(
	"pointerup",
	(e) => {
		if (press && e.pointerId === press.pointerId) return cancelPress()
		if (!drag || e.pointerId !== drag.pointerId) return
		if (drag.moved) return drop()
		// Lifted, not moved: a finger opens what the entry holds for it (a channel's settings), a mouse opens the entry
		// as a click does. (The release's own click no longer reaches the entry: the list held the pointer.)
		const { item, touch } = drag
		putBack(false)
		item.querySelector(touch ? "[data-reorder-hold]" : "[data-reorder-handle]")?.click()
		swallowNextClick()
	},
	true,
)

document.addEventListener(
	"pointercancel",
	(e) => {
		if (press && e.pointerId === press.pointerId) cancelPress()
		else if (drag && e.pointerId === drag.pointerId) putBack()
	},
	true,
)

addEventListener(
	"keydown",
	(e) => {
		if (e.key !== "Escape") return
		if (press) cancelPress()
		if (!drag) return
		e.preventDefault()
		e.stopPropagation()
		putBack()
	},
	true,
)

addEventListener("blur", () => {
	cancelPress()
	if (drag) putBack()
})

// A long press on a touch screen shows no menu over an entry that can be dragged.
document.addEventListener(
	"contextmenu",
	(e) => {
		if (drag || press?.touch) e.preventDefault()
	},
	true,
)

document.addEventListener(
	"click",
	(e) => {
		if (performance.now() < swallowUntil) {
			swallowUntil = 0
			e.preventDefault()
			e.stopPropagation()
		}
	},
	true,
)

// Ends the drag: the entry slides to `top` (from where it started) as it lands and shrinks back, then `done` runs and
// every transform goes. The click the release sends is dropped, unless `swallow` is false.
function land(top, done, swallow = true) {
	const d = drag
	drag = null
	cancelAnimationFrame(d.frame)
	try {
		d.list.releasePointerCapture(d.pointerId)
	} catch {}
	if (swallow) swallowNextClick()
	const settle = duration(SETTLE_MS)
	d.item.style.transition = `translate ${settle}ms ${EASE}, scale ${settle}ms ${EASE}`
	d.item.removeAttribute("data-lifted")
	d.item.setAttribute("data-dropping", "")
	d.item.style.translate = top ? `0 ${top}px` : ""
	const finish = () => {
		done?.(d)
		still(d.list)
		d.list.removeAttribute("data-reordering")
		document.documentElement.classList.remove("reordering")
	}
	if (settle) setTimeout(finish, settle + 20)
	else finish()
}

// Puts the entry back where it was, and the others too.
function putBack(swallow = true) {
	for (const [i, el] of drag.items.entries()) if (i !== drag.from) el.style.translate = ""
	land(0, null, swallow)
}

// Lands the entry in its new place, and says the new order.
function drop() {
	const { from, to, tops, heights } = drag
	if (to === from) return putBack()
	const top = to > from ? tops[to] + heights[to] - (tops[from] + heights[from]) : tops[to] - tops[from]
	land(top, (d) => {
		const ids = [...d.ids]
		ids.splice(to, 0, ...ids.splice(from, 1))
		d.committing = ids
		d.list.dispatchEvent(new CustomEvent("polybius-reorder", { bubbles: true, detail: { list: d.list.dataset.reorder, ids } }))
		// (Once the app has put the entries in their new order, the transforms go at once: until then they hold them
		// there. The app does it as it hears the event, else the list's observer takes them away when it does.)
		if (inOrder(d.list, ids)) return
		committing.set(d.list, ids)
		// (Should the app not take the order in, the entries go back to where it keeps them.)
		setTimeout(() => {
			if (committing.get(d.list) !== ids) return
			committing.delete(d.list)
			still(d.list)
		}, 500)
	})
}

const committing = new Map() // list → ids, while the app has not reordered it yet

function inOrder(list, ids) {
	const now = entries(list).map(idOf)
	return now.length === ids.length && now.every((id, i) => id === ids[i])
}

// Takes every transform away from the list's entries at once, without a slide.
function still(list) {
	if (committing.has(list)) return
	const items = entries(list)
	for (const el of items) {
		el.style.transition = "none"
		el.style.translate = ""
		el.removeAttribute("data-lifted")
		el.removeAttribute("data-dropping")
	}
	void list.offsetHeight
	for (const el of items) el.style.transition = ""
}

// ---------------------------------------------------------------------------------------------------------------
// Orders changed by the app: the entries slide from where they were pictured to their new places.

function observe(list) {
	if (observed.has(list)) return
	observed.add(list)
	new MutationObserver(() => reordered(list)).observe(list, { childList: true })
}

function reordered(list) {
	if (committing.has(list)) {
		const ids = committing.get(list)
		committing.delete(list)
		if (inOrder(list, ids)) return still(list)
	}
	// Changed under a drag (an order heard, a channel joined): the drag ends, the entries where they now are.
	if (drag?.list === list) {
		const d = drag
		drag = null
		cancelAnimationFrame(d.frame)
		still(list)
		list.removeAttribute("data-reordering")
		document.documentElement.classList.remove("reordering")
		swallowNextClick()
	}
	const before = pictured.get(list)
	pictured.delete(list)
	if (!before) return
	const sliding = []
	for (const el of entries(list)) {
		const was = before.get(el.dataset.reorderId)
		if (was === undefined) continue
		const shift = was - el.getBoundingClientRect().top
		if (Math.abs(shift) < 0.5) continue
		el.style.transition = "none"
		el.style.translate = `0 ${shift}px`
		sliding.push(el)
	}
	if (!sliding.length) return
	void list.offsetHeight
	const time = duration(SHIFT_MS)
	for (const el of sliding) {
		el.style.transition = time ? `translate ${time}ms ${EASE}` : "none"
		el.style.translate = ""
	}
	setTimeout(() => {
		for (const el of sliding) if (!el.style.translate) el.style.transition = ""
	}, time + 50)
}

window.polybiusReorder = {
	// Pictures every list's entries where they are, just before the app reorders them.
	snapshot() {
		for (const list of document.querySelectorAll("[data-reorder]")) {
			if (drag?.list === list || committing.has(list)) continue
			observe(list)
			pictured.set(list, new Map(entries(list).map((el) => [el.dataset.reorderId, el.getBoundingClientRect().top])))
		}
		// (Kept for the change that follows, and no longer: a picture left over would slide a later change wrongly.)
		requestAnimationFrame(() => requestAnimationFrame(() => pictured.clear()))
	},
}
