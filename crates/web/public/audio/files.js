// Audio files (an MP3, a podcast, a song: a file that is sound, not a voice message recorded in Polybius) play here,
// one at a time, wherever their element shows: in a message (`attachments::audio_chip_html`) and in the message box
// (`prompt.js`, `drawAudio`). Their element is not a voice message's: no bars and no transcript (an agent transcribes
// one with its own tool, if asked), no limit to its length. It has play (pause while it plays), where it is and its
// length, a line to seek along (pressed or dragged, it goes there; with the keyboard, the arrows), its speed and,
// in a message, a download button.
//
// An element says what it plays with `data-audio` (its address: the server's, or the box's own copy of a file still
// uploading) and its length, when known, with `data-ms`; its parts are named by `data-part` (play, at, total, track,
// speed, download). The one player here plays with the browser's audio element, streamed (byte ranges), so a long file
// starts at once; its pitch is kept at every speed. Each file is taken up again where it was left, on this page.
//
// One set of listeners for the page, in the capture phase, for audio chips in messages so a press on a part acts on it
// alone without opening the message. Inside the message box (`.pbx-editor`), `partOf` leaves pointer/click/touch events
// to `prompt.js` so pressing and dragging moves the chip uniformly and only a release without moving calls back here.
// A voice message starting pauses it; it starting pauses the voice message (`window.polybiusVoicePlaying`, set by the
// app's player, if any).

const SPEEDS = [1, 1.25, 1.5, 2, 0.5, 0.75]

let audio = null
// What the player holds (an element's `data-audio`), and where each file was left, by address.
let held = ""
const places = new Map()
const speeds = new Map()
// A line being dragged: {element, track, pointer}.
let drag = null

function clock(seconds) {
	const whole = Number.isFinite(seconds) && seconds > 0 ? Math.floor(seconds) : 0
	const hours = Math.floor(whole / 3600)
	const minutes = Math.floor((whole % 3600) / 60)
	const rest = String(whole % 60).padStart(2, "0")
	return hours ? `${hours}:${String(minutes).padStart(2, "0")}:${rest}` : `${minutes}:${rest}`
}

// A speed as the voice messages say theirs, in the language's decimal mark (1,5× in French).
const speedText = (speed) => `${speed.toLocaleString(document.documentElement.lang || undefined)}×`

const tr = (words) => window.polybiusStrings?.[words] ?? words

function elementsOf(address) {
	if (!address) return []
	return document.querySelectorAll(`[data-audio="${CSS.escape(address)}"]`)
}

// A file's length in seconds: the element's own, else what the player read, else none yet.
function lengthOf(element) {
	const ms = Number(element.dataset.ms)
	if (ms > 0) return ms / 1000
	if (audio && held === element.dataset.audio && Number.isFinite(audio.duration)) return audio.duration
	return 0
}

function placeOf(address) {
	return audio && held === address ? audio.currentTime : places.get(address) || 0
}

// Shows where a file is on every element of it: playing or not, where it is, its length, its speed.
function show(address) {
	const playing = !!audio && held === address && !audio.paused
	const at = placeOf(address)
	const speed = speeds.get(address) || 1
	for (const element of elementsOf(address)) {
		const total = lengthOf(element)
		element.toggleAttribute("data-playing", playing)
		element.style.setProperty("--played", total > 0 ? String(Math.min(1, at / total)) : "0")
		const atPart = element.querySelector('[data-part="at"]')
		if (atPart) atPart.textContent = clock(at)
		const totalPart = element.querySelector('[data-part="total"]')
		if (totalPart && total > 0) totalPart.textContent = clock(total)
		const speedPart = element.querySelector('[data-part="speed"]')
		if (speedPart) speedPart.textContent = speedText(speed)
		const play = element.querySelector('[data-part="play"]')
		if (play) {
			const label = playing ? tr("Pause") : tr("Play")
			play.setAttribute("aria-label", label)
			play.title = label
		}
		const track = element.querySelector('[data-part="track"]')
		if (track) {
			track.setAttribute("aria-valuemax", String(Math.round(total)))
			track.setAttribute("aria-valuenow", String(Math.round(at)))
			track.setAttribute("aria-valuetext", clock(at))
		}
	}
}

function player() {
	if (audio) return audio
	audio = new Audio()
	audio.preload = "auto"
	audio.preservesPitch = true
	const showHeld = () => show(held)
	for (const name of ["timeupdate", "play", "pause", "loadedmetadata", "durationchange", "ratechange", "seeked"]) {
		audio.addEventListener(name, showHeld)
	}
	// Played to its end, it goes back to its start.
	audio.addEventListener("ended", () => {
		places.set(held, 0)
		audio.currentTime = 0
		show(held)
	})
	return audio
}

// The player, holding `address` (where it was left), at its speed.
function hold(address) {
	const playing = player()
	if (held === address) return playing
	const before = held
	if (before) {
		places.set(before, playing.currentTime)
		playing.pause()
	}
	held = address
	playing.src = address
	playing.playbackRate = speeds.get(address) || 1
	const from = places.get(address) || 0
	if (from > 0) {
		const go = () => {
			playing.currentTime = from
		}
		if (playing.readyState >= 1) go()
		else playing.addEventListener("loadedmetadata", go, {once: true})
	}
	if (before) show(before)
	return playing
}

function toggle(element) {
	const address = element.dataset.audio
	if (!address) return
	const playing = hold(address)
	if (playing.paused) {
		window.polybiusVoicePause?.()
		playing.play().catch(() => show(address))
	} else {
		playing.pause()
	}
	show(address)
}

// Seeks to the place of a line under `clientX`.
function seekTo(element, track, clientX) {
	const address = element.dataset.audio
	const box = track.getBoundingClientRect()
	const fraction = box.width > 0 ? Math.min(1, Math.max(0, (clientX - box.left) / box.width)) : 0
	const total = lengthOf(element)
	if (total > 0) {
		const at = fraction * total
		if (held === address && audio) audio.currentTime = at
		else places.set(address, at)
		show(address)
		return
	}
	// (Its length not known yet: the player reads it, then goes there.)
	const playing = hold(address)
	playing.addEventListener(
		"loadedmetadata",
		() => {
			if (Number.isFinite(playing.duration)) playing.currentTime = fraction * playing.duration
			show(address)
		},
		{once: true}
	)
	playing.load()
}

function stepBy(element, seconds) {
	const address = element.dataset.audio
	const total = lengthOf(element)
	const at = Math.max(0, Math.min(total || Infinity, placeOf(address) + seconds))
	if (held === address && audio) audio.currentTime = at
	else places.set(address, at)
	show(address)
}

function nextSpeed(element) {
	const address = element.dataset.audio
	const now = speeds.get(address) || 1
	const next = SPEEDS[(SPEEDS.indexOf(now) + 1) % SPEEDS.length]
	speeds.set(address, next)
	if (held === address && audio) audio.playbackRate = next
	show(address)
}

// The part of an audio file's element an event happened on: [element, part name, part], or null. Inside the message
// box, prompt.js decides drag vs click uniformly across every inline element and calls back into polybiusAudioFiles on
// a press-and-release without moving; keyboard seeking (`allowEditor`) still goes straight here.
function partOf(target, allowEditor = false) {
	const part = target?.closest?.("[data-part]")
	const element = part?.closest?.("[data-audio]")
	if (!element) return null
	if (!allowEditor && element.closest?.(".pbx-editor")) return null
	return [element, part.dataset.part, part]
}

function onPointerDown(event) {
	const found = partOf(event.target)
	if (!found) return
	const [element, name, part] = found
	event.stopPropagation()
	if (name === "track" && event.button === 0) {
		event.preventDefault()
		drag = {element, track: part, pointer: event.pointerId}
		try {
			part.setPointerCapture(event.pointerId)
		} catch {}
		element.setAttribute("data-dragging", "")
		seekTo(element, part, event.clientX)
	}
}

function onPointerMove(event) {
	if (!drag || event.pointerId !== drag.pointer) return
	seekTo(drag.element, drag.track, event.clientX)
}

function onPointerEnd(event) {
	if (!drag || event.pointerId !== drag.pointer) return
	drag.element.removeAttribute("data-dragging")
	drag = null
}

function onClick(event) {
	const found = partOf(event.target)
	if (!found) return
	const [element, name] = found
	// (The download is a link: it goes on, to download, and nothing else hears it.)
	event.stopPropagation()
	if (name === "download") return
	event.preventDefault()
	if (name === "play") toggle(element)
	else if (name === "speed") nextSpeed(element)
}

function onKey(event) {
	const found = partOf(event.target, true)
	if (!found || found[1] !== "track") return
	const step = {ArrowLeft: -5, ArrowRight: 5, ArrowDown: -5, ArrowUp: 5, PageDown: -30, PageUp: 30}[event.key]
	if (step === undefined) return
	event.preventDefault()
	event.stopPropagation()
	stepBy(found[0], step)
}

// In a message, a press on a part stays its own so the message opens nothing; inside `.pbx-editor`, `partOf` returns
// null so `prompt.js` handles drag vs click uniformly.
function swallow(event) {
	if (partOf(event.target)) event.stopPropagation()
}

document.addEventListener("pointerdown", onPointerDown, true)
document.addEventListener("pointermove", onPointerMove, true)
document.addEventListener("pointerup", onPointerEnd, true)
document.addEventListener("pointercancel", onPointerEnd, true)
document.addEventListener("click", onClick, true)
document.addEventListener("keydown", onKey, true)
for (const name of ["mousedown", "touchstart", "touchend", "dblclick", "contextmenu"]) {
	document.addEventListener(name, swallow, true)
}

window.polybiusAudioFiles = {
	// Pauses what plays (a voice message starting).
	pause() {
		if (audio && !audio.paused) audio.pause()
	},
	// Plays or pauses a sound file element (called by prompt.js on a click or tap without moving).
	toggle(element) {
		if (element?.dataset?.audio) toggle(element)
	},
	// Steps a sound file's playback speed (called by prompt.js on a click or tap without moving).
	nextSpeed(element) {
		if (element?.dataset?.audio) nextSpeed(element)
	},
	// Seeks a sound file along its track (called by prompt.js on a click or tap without moving).
	seekTo(element, track, clientX) {
		if (element?.dataset?.audio && track) seekTo(element, track, clientX)
	},
	// Shows an element drawn anew where its file is (the message box draws its own).
	show(element) {
		if (element?.dataset?.audio) show(element.dataset.audio)
	},
	// Reads a file's length from its address (a file still uploading, in the message box), in milliseconds.
	measure(address) {
		return new Promise((resolve) => {
			const probe = new Audio()
			probe.preload = "metadata"
			probe.addEventListener("loadedmetadata", () => resolve(Number.isFinite(probe.duration) ? Math.round(probe.duration * 1000) : 0), {once: true})
			probe.addEventListener("error", () => resolve(0), {once: true})
			probe.src = address
		})
	},
}
