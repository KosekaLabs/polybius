// Scrolling stays in what actually scrolls. A gesture over an element that scrolls, and has more than it shows along
// that axis, stays in it, even at its edge: it never carries on into what is around it. Over anything else (an empty
// field, a choice of a few, a text as tall as its box, a pane that clips), it goes on to what scrolls around it, as if
// that element were not there.
//
// CSS alone cannot say it: `overscroll-behavior: contain` holds a gesture at every scroll container, whether it has
// anything to scroll or not (an empty textarea is one), so it stopped the page's scroll over a field. So the elements
// under the pointer or the finger are looked at as it arrives, and as their content changes under it (typing, a wheel
// turning, a scroll): each one that scrolls with more than it shows along an axis is marked `data-scroll-held="x y"`
// (styles.css holds the gesture there), and the mark goes as soon as it has nothing more to show.

const ATTRIBUTE = "data-scroll-held"
const SCROLLS = new Set(["auto", "scroll", "overlay"])

// Whether `element` scrolls along an axis now: it lets that axis scroll, and has more than it shows along it.
function held(element, style) {
	const axes = []
	if (SCROLLS.has(style.overflowX) && element.scrollWidth > element.clientWidth + 1) axes.push("x")
	if (SCROLLS.has(style.overflowY) && element.scrollHeight > element.clientHeight + 1) axes.push("y")
	return axes.join(" ")
}

// Marks `from` and every element around it, up to the page's body, as they scroll now: every size read first, then
// every mark written (a mark written between two reads made the browser work out the page's styles again at each
// element, many times for each key typed).
function mark(from) {
	const found = []
	for (let element = from; element && element !== document.body && element.nodeType === 1; ) {
		found.push([element, held(element, getComputedStyle(element))])
		element = element.parentElement ?? (element.getRootNode() instanceof ShadowRoot ? element.getRootNode().host : null)
	}
	for (const [element, axes] of found) {
		if (axes) {
			if (element.getAttribute(ATTRIBUTE) !== axes) element.setAttribute(ATTRIBUTE, axes)
		} else if (element.hasAttribute(ATTRIBUTE)) {
			element.removeAttribute(ATTRIBUTE)
		}
	}
}

// Typing is looked at once a frame, after the text changed, never at each key as it comes: a key read the sizes of
// everything around the field before its own change was drawn.
let typedIn = null
function markTyped(target) {
	if (typedIn) {
		typedIn = target
		return
	}
	typedIn = target
	requestAnimationFrame(() => {
		const target = typedIn
		typedIn = null
		if (target?.isConnected) mark(target)
	})
}

// The pointer arrives over an element (before any wheel turns there), a finger touches, a field is focused: what is
// under it is marked as it is now; a field typed in, once a frame.
for (const kind of ["pointerover", "touchstart", "focusin", "input"]) {
	document.addEventListener(
		kind,
		(event) => {
			const target = event.composedPath?.()[0] ?? event.target
			if (kind === "input") markTyped(target)
			else mark(target)
		},
		{capture: true, passive: true},
	)
}

// While the wheel turns or something scrolls, what is under it may change size (a list loading more, a note opening),
// and a finger's first swipe may start before its touch was looked at: looked at again, at most every tenth of a second
// for the same element.
let lastTarget = null
let lastAt = 0
for (const kind of ["wheel", "scroll"]) {
	document.addEventListener(
		kind,
		(event) => {
			const target = event.composedPath?.()[0] ?? event.target
			const now = performance.now()
			if (target === lastTarget && now - lastAt < 100) return
			lastTarget = target
			lastAt = now
			mark(target === document ? document.documentElement : target)
		},
		{capture: true, passive: true},
	)
}
