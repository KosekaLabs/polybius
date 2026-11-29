// The guided tour of the "barre-icones" preview: what it changes, shown step by step over the app itself.
//
// Only in that preview (the cookie the server sets when it is opened, `polybius-preview=barre-icones`). The first time
// the preview opens on a device, once the app is up, a card offers the choice: explore freely, or take the tour. The
// tour lights each change in turn (a hole in a veil, round the element, the rest dimmed) with a card saying what it is
// and how to use it; it opens what a step needs itself (the sidebar, the notes, the folders' view, a note), and puts
// it back as it goes. The veil lets every touch through, so each change can be tried while its step shows. Next,
// Back, Escape or the cross; Settings → Previews offers it again (`window.polybiusTour`, the event
// `polybius-tour-start`).
//
// It asks the app (app.rs, `tour_hooks`) for what a click cannot do (an event `polybius-tour` on the window): the
// sidebar, which a swipe brings in on a phone (`detail` `sidebar-open` or `sidebar-close`), and a channel open, which
// the rail opens with a sweep (`channel`).

const PREVIEW = "barre-icones"
const OFFERED = `polybius-tour-${PREVIEW}`
const STYLESHEET = new URL("tour.css", import.meta.url).href

const tr = (words) => window.polybiusStrings?.[words] ?? words

const inPreview = () => document.cookie.split(";").some((c) => c.trim() === `polybius-preview=${PREVIEW}`)
const phone = () => matchMedia("(max-width: 767px)").matches
const $ = (selector) => document.querySelector(selector)
const wait = (ms) => new Promise((done) => setTimeout(done, ms))

// The element `selector` once it is on the page and drawn, or null after `ms`.
async function waitFor(selector, ms = 2500) {
	const until = Date.now() + ms
	for (;;) {
		const found = $(selector)
		if (found && found.getClientRects().length) return found
		if (Date.now() > until) return null
		await wait(80)
	}
}

const ask = (what) => window.dispatchEvent(new CustomEvent("polybius-tour", {detail: what}))

// The app's own back to the notes, when a note is open.
async function closeNote() {
	const back = $(".note-back")
	if (back && back.getClientRects().length) {
		back.click()
		await wait(450)
	}
}

// The folders' view put away, when it is up.
async function closeFolders() {
	if ($(".folders-sheet.shown")) {
		$(".folders-handle")?.click()
		await wait(450)
	}
}

// One's notes to self open (from the sidebar's foot: oneself), the sidebar put away on a phone.
async function openNotes() {
	await closeFolders()
	await closeNote()
	if (!$(".notes-grid")) {
		$(".side-foot .side-row")?.click()
		await waitFor(".notes-grid", 3000)
	}
	if (phone()) ask("sidebar-close")
	await wait(350)
}

// The steps: what each lights (an element, several taken together, or nothing: the card alone, in the middle), what
// it opens first, and what it says (on a phone and on a computer, when they differ).
const STEPS = [
	{
		light: () => $(".rail"),
		prepare: async () => {
			await closeFolders()
			await closeNote()
			ask("sidebar-close")
			ask("channel")
			await waitFor(".pbx", 2500)
			await wait(300)
		},
		title: () => tr("The rail"),
		text: () =>
			tr(
				"Every channel and every person now sits in this column at the right edge. Lay a finger (or the mouse) on it and slide up or down: a wave enlarges the pictures near it, shows the name, and the conversation follows. Try it now.",
			),
	},
	{
		light: () => $(".rail"),
		title: () => tr("What is new, at a glance"),
		text: () =>
			tr(
				"A ring round a picture: something new there. A small dot: that person is online. Three blinking dots beside a picture: they are writing to you, or an agent is working on what you asked. The same three dots show in the conversation itself, beside whoever is writing.",
			),
	},
	{
		light: () => $(".rail-more"),
		title: () => tr("Managing the rail"),
		text: () =>
			tr(
				"The ⋮ above the column makes a channel (the real form, for those who may), and shows how editing the rail will look: moving, renaming and deleting channels. That part only shows for now: nothing in it acts.",
			),
	},
	{
		light: () => $(".pbx"),
		title: () => tr("The quick search"),
		text: () =>
			phone()
				? tr(
						"Swipe up from the message box to search: a field comes down at the top, with the keyboard, and the channels and people narrow as you type; a tap opens one. Swipe down or tap beside it to put it away. A swipe up that starts on the send bar, or under it, sends the message instead.",
					)
				: tr(
						"On a phone, a swipe up from the message box opens a quick search of the channels and people, narrowed as you type (a swipe up from the send bar sends instead). Try it on your phone.",
					),
	},
	{
		light: () => $(".sidebar-pane"),
		prepare: async () => {
			ask("sidebar-open")
			await wait(500)
		},
		title: () => tr("The sidebar"),
		text: () =>
			phone()
				? tr(
						"The sidebar keeps the rest: the workspace, your quick notes, yourself and the settings. On a phone it takes the whole screen, over a frosted blur. Swipe right from the left edge to bring it in, left to put it away.",
					)
				: tr("The sidebar keeps the rest: the workspace, your quick notes, yourself and the settings."),
	},
	{
		light: () => {
			const heading = $(".sidebar-pane .side-heading")
			return heading ? [heading, heading.nextElementSibling].filter(Boolean) : null
		},
		prepare: async () => {
			ask("sidebar-open")
			await wait(300)
		},
		title: () => tr("Quick notes"),
		text: () => tr("Your notes to yourself are now quick notes, listed right in the sidebar. The + writes a new one."),
	},
	{
		light: () => $(".notes-grid"),
		prepare: openNotes,
		title: () => tr("Notes as cards"),
		text: () =>
			tr(
				"Your notes open as cards, the latest first, each with its title and the start of its text. A card opens its note in place; held (or right-clicked), it is copied, moved to a folder or deleted.",
			),
	},
	{
		light: () => $(".notes-shelf"),
		prepare: openNotes,
		title: () => tr("Folders"),
		text: () =>
			tr(
				"The strip at the foot goes from Quick notes to your folders, and the button at its end (or a swipe up on it) opens the folders' view. For now, folders are kept on this device only.",
			),
	},
	{
		light: () => $(".folders-sheet.shown .folders-grid"),
		prepare: async () => {
			await openNotes()
			if (!$(".folders-sheet.shown")) $(".note-folder-add")?.click()
			await waitFor(".folders-sheet.shown .folders-grid", 2500)
			await wait(400)
		},
		leave: closeFolders,
		title: () => tr("The folders' view"),
		text: () =>
			tr(
				"Every folder, drawn as one, its latest notes peeking out. The ⋮ by the search makes or edits folders; hold a folder for its menu: rename it, give it a colour, delete it. Swipe down or tap the handle to go back.",
			),
	},
	{
		light: () => $(".note-tools"),
		prepare: async () => {
			await openNotes()
			if (!$(".note-tools")) $(".note-open")?.click()
			await waitFor(".note-tools", 3000)
			await wait(300)
		},
		title: () => tr("Writing a note"),
		text: () =>
			$(".note-tools")
				? tr(
						"A note is written as it looks. Its bar floats at the bottom, and rides on the keyboard: the + adds a voice note, photos or files; then a checklist, the text's colour and highlight, its style and size, undo and redo, bold, italic, underline, strikethrough, lists, alignment and indent. Slide it sideways for the rest.",
					)
				: tr(
						"Open a note to see its bar of formatting: a + for voice notes, photos and files, then a checklist, colours, styles, sizes, undo and redo, bold, italic, lists and alignment.",
					),
	},
	{
		light: () => $(".note-head"),
		title: () => tr("The note's top"),
		text: () =>
			tr(
				"At the top, the way back to your notes and when the note last changed, floating on the blur, then a larger title. On a phone, the back button or gesture also takes you back to your notes.",
			),
	},
	{
		light: () => null,
		prepare: closeNote,
		title: () => tr("Polybius's keyboard"),
		text: () =>
			tr(
				"On a phone or a tablet, Polybius's own keyboard now suggests words as you type, in three pills above it, and corrects slips of the finger; French apostrophes come back, and a comma sits beside the full stop. A note's title and text get suggestions too. Turn it on in Settings, under Keyboard.",
			),
	},
	{
		light: () => null,
		title: () => tr("That is the tour"),
		text: () =>
			tr(
				"Explore freely now: everything here works on your real conversations. Settings → Previews offers the tour again, and the pill at the top leaves the preview.",
			),
	},
]

// ---- Drawing -------------------------------------------------------------------------------------------------------

let layer = null // {veil, hole, card}
let at = -1 // the step shown, or -1
let frame = 0
let moving = false // a step being prepared: Next and Back wait

function loadStyles() {
	if (document.querySelector(`link[href="${STYLESHEET}"]`)) return
	const link = document.createElement("link")
	link.rel = "stylesheet"
	link.href = STYLESHEET
	document.head.append(link)
}

function button(words, kind, onClick) {
	const b = document.createElement("button")
	b.type = "button"
	b.className = `btn ${kind}`
	b.textContent = words
	b.addEventListener("click", onClick)
	return b
}

function build() {
	loadStyles()
	const veil = document.createElement("div")
	veil.className = "tour-veil"
	const hole = document.createElement("div")
	hole.className = "tour-hole"
	const card = document.createElement("div")
	card.className = "glass pane layered tour-card"
	card.setAttribute("role", "dialog")
	card.setAttribute("aria-live", "polite")
	document.body.append(veil, hole, card)
	layer = {veil, hole, card}
}

function destroy() {
	cancelAnimationFrame(frame)
	if (layer) for (const element of Object.values(layer)) element.remove()
	layer = null
	at = -1
	document.removeEventListener("keydown", onKey, true)
}

// The box round what a step lights (several elements: the box round them all), on the screen, or null.
function boxOf(light) {
	const elements = (Array.isArray(light) ? light : [light]).filter((e) => e?.getClientRects?.().length)
	if (!elements.length) return null
	let [top, left, bottom, right] = [Infinity, Infinity, -Infinity, -Infinity]
	for (const element of elements) {
		const r = element.getBoundingClientRect()
		top = Math.min(top, r.top)
		left = Math.min(left, r.left)
		bottom = Math.max(bottom, r.bottom)
		right = Math.max(right, r.right)
	}
	// (Clipped to the window: a list taller than it lights what shows.)
	top = Math.max(top, 0)
	left = Math.max(left, 0)
	bottom = Math.min(bottom, innerHeight)
	right = Math.min(right, innerWidth)
	if (bottom - top < 4 || right - left < 4) return null
	return {top, left, bottom, right}
}

// The hole and the card follow what is lit at each frame (it moves: the keyboard, a sheet sliding, a scroll).
function place() {
	if (!layer || at < 0) return
	const step = STEPS[at]
	const box = boxOf(step.light())
	const {veil, hole, card} = layer
	const pad = 6
	const gap = 12
	const edge = 12
	const w = card.offsetWidth
	const h = card.offsetHeight
	if (!box) {
		veil.dataset.shown = ""
		hole.removeAttribute("data-shown")
		card.style.left = `${Math.round((innerWidth - w) / 2)}px`
		card.style.top = `${Math.round((innerHeight - h) / 2)}px`
	} else {
		veil.removeAttribute("data-shown")
		hole.dataset.shown = ""
		hole.style.left = `${box.left - pad}px`
		hole.style.top = `${box.top - pad}px`
		hole.style.width = `${box.right - box.left + 2 * pad}px`
		hole.style.height = `${box.bottom - box.top + 2 * pad}px`
		let x
		let y
		if (box.bottom + pad + gap + h <= innerHeight - edge) {
			y = box.bottom + pad + gap
			x = (box.left + box.right) / 2 - w / 2
		} else if (box.top - pad - gap - h >= edge) {
			y = box.top - pad - gap - h
			x = (box.left + box.right) / 2 - w / 2
		} else if (box.left - pad - gap - w >= edge) {
			x = box.left - pad - gap - w
			y = (box.top + box.bottom) / 2 - h / 2
		} else if (box.right + pad + gap + w <= innerWidth - edge) {
			x = box.right + pad + gap
			y = (box.top + box.bottom) / 2 - h / 2
		} else {
			// (What is lit fills the screen, the sidebar on a phone: the card at the foot, over it.)
			x = (innerWidth - w) / 2
			y = innerHeight - h - edge - (Number.parseFloat(getComputedStyle(document.documentElement).getPropertyValue("--safe-bottom")) || 0)
		}
		card.style.left = `${Math.round(Math.min(Math.max(x, edge), innerWidth - w - edge))}px`
		card.style.top = `${Math.round(Math.min(Math.max(y, edge), innerHeight - h - edge))}px`
	}
	frame = requestAnimationFrame(place)
}

function fill(step, index) {
	const {card} = layer
	card.replaceChildren()
	const count = document.createElement("p")
	count.className = "tour-count"
	count.textContent = `${index + 1} / ${STEPS.length}`
	const title = document.createElement("h2")
	title.className = "tour-title"
	title.textContent = step.title()
	const text = document.createElement("p")
	text.className = "tour-text"
	text.textContent = step.text()
	const bar = document.createElement("div")
	bar.className = "tour-bar"
	const last = index === STEPS.length - 1
	const quit = button(tr("Leave the tour"), "btn-small tour-quit", () => end())
	const moves = document.createElement("div")
	moves.className = "tour-moves"
	if (index > 0) moves.append(button(tr("Back"), "btn-glass btn-small", () => go(index - 1)))
	const next = button(last ? tr("Done") : tr("Next"), "btn-primary btn-small", () => (last ? end() : go(index + 1)))
	moves.append(next)
	bar.append(last ? document.createElement("span") : quit, moves)
	card.append(count, title, text, bar)
	card.setAttribute("aria-label", step.title())
	next.focus({preventScroll: true})
}

async function go(index) {
	if (moving || !layer) return
	moving = true
	layer.card.dataset.moving = ""
	try {
		await STEPS[at]?.leave?.()
		at = index
		await STEPS[index].prepare?.()
		if (!layer) return
		fill(STEPS[index], index)
	} finally {
		moving = false
		layer?.card.removeAttribute("data-moving")
	}
}

function onKey(event) {
	if (!layer) return
	if (event.key === "Escape") {
		event.preventDefault()
		event.stopPropagation()
		end()
	} else if (event.key === "ArrowRight" && at >= 0 && !moving) {
		event.preventDefault()
		if (at < STEPS.length - 1) go(at + 1)
	} else if (event.key === "ArrowLeft" && at > 0 && !moving) {
		event.preventDefault()
		go(at - 1)
	}
}

async function end() {
	const leaving = STEPS[at]
	destroy()
	await leaving?.leave?.()
}

// The tour from its first step.
function start() {
	try {
		localStorage.setItem(OFFERED, "1")
	} catch {}
	destroy()
	build()
	document.addEventListener("keydown", onKey, true)
	at = 0
	frame = requestAnimationFrame(place)
	go(0)
}

// ---- The offer -----------------------------------------------------------------------------------------------------

// The card that greets the preview the first time: the tour, or the preview alone.
function offer() {
	try {
		localStorage.setItem(OFFERED, "1")
	} catch {}
	destroy()
	build()
	document.addEventListener("keydown", onKey, true)
	const {card, veil} = layer
	veil.dataset.shown = ""
	card.classList.add("tour-offer", "spawn")
	const title = document.createElement("h2")
	title.className = "tour-title"
	title.textContent = tr("What this preview changes")
	const text = document.createElement("p")
	text.className = "tour-text"
	text.textContent = tr(
		"This version changes how you move around Polybius: a rail of the channels and people, a quick search, notes with folders and formatting, and word suggestions on the keyboard. Take a short guided tour of each change, or explore freely?",
	)
	const later = document.createElement("p")
	later.className = "tour-count"
	later.textContent = tr("Settings → Previews offers the tour again whenever you like.")
	const bar = document.createElement("div")
	bar.className = "tour-bar"
	const take = button(tr("Take the guided tour"), "btn-primary", () => start())
	bar.append(button(tr("Explore freely"), "btn-glass", () => destroy()), take)
	card.append(title, text, bar, later)
	card.setAttribute("aria-label", tr("What this preview changes"))
	const center = () => {
		if (!layer || at >= 0) return
		card.style.left = `${Math.round((innerWidth - card.offsetWidth) / 2)}px`
		card.style.top = `${Math.round((innerHeight - card.offsetHeight) / 2)}px`
		frame = requestAnimationFrame(center)
	}
	frame = requestAnimationFrame(center)
	take.focus({preventScroll: true})
}

if (inPreview()) {
	window.polybiusTour = {start}
	window.addEventListener("polybius-tour-start", () => start())
	let offered = false
	try {
		offered = localStorage.getItem(OFFERED) === "1"
	} catch {}
	if (!offered) {
		// Once the app is up and someone is signed in (the rail drawn), a moment after.
		const since = Date.now()
		const look = setInterval(() => {
			if ($(".rail") && $(".app-root")) {
				clearInterval(look)
				setTimeout(offer, 900)
			} else if (Date.now() - since > 10 * 60_000) {
				clearInterval(look)
			}
		}, 500)
	}
}
