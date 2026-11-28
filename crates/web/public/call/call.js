// Calls: the browser's side (WebRTC), for the app (Rust, `calls.rs`) to drive. The page in a call holds its own sound
// and camera, and one peer connection to each other page in the call (every page to every other). What the pages say to
// find each other (offers, answers, candidates) goes through the app's live connection: the app gives it to `onSend`,
// and hands what comes back to `signal`. The page that joins offers to those already there; the others answer. Every
// connection carries one sound and one picture from the start, so the camera turns on and off by changing the picture
// sent (the camera's, the screen shared, or none), never by negotiating again. The app shows each page of the call in a
// tile with a video element, which it registers here (`attach`): the picture goes into it as soon as both are there.
// Each other page's sound plays in an audio element of its own, apart from its picture, so that it is heard whether
// its picture comes or not (a video element waits for a picture before it plays, its sound with it); the call's sound
// may be turned off on this page alone (those elements muted). A connection that fails is offered again, its way
// found anew, by the page that offered it; and what each picture may use is shared out among the connections, so that
// a call of three or more stays smooth on one person's uplink.

const state = {
	leg: null,
	ice: [],
	local: null, // MediaStream: the microphone, and the camera while on
	audio: true,
	video: false,
	sound: true, // the others' sound played here
	screen: null, // {track, stream}: the screen shared, sent in the camera's stead
	peers: new Map(), // leg -> {pc, video, sound, audio, offerer, pending}: see `peer`
	elements: new Map(), // leg ("me" for this page) -> video element
	onSend: null,
	onFail: null,
	onScreenEnd: null,
	ringing: null,
}

function fail(reason) {
	if (state.onFail) state.onFail(String(reason))
}

function send(to, message) {
	if (state.onSend) state.onSend(to, JSON.stringify(message))
}

function audioTrack() {
	return state.local?.getAudioTracks()[0] || null
}

function videoTrack() {
	return state.local?.getVideoTracks()[0] || null
}

// The picture sent: the screen shared, else the camera while on, else none.
function sentVideo() {
	return state.screen?.track || (state.video ? videoTrack() : null)
}

function videoSender(pc) {
	return pc.getTransceivers().find((t) => t.receiver.track?.kind === "video")?.sender || null
}

function sendVideo() {
	for (const {pc} of state.peers.values()) videoSender(pc)?.replaceTrack(sentVideo()).catch(() => {})
	tune()
}

// What each picture sent may use: the more connections, the less each (every page sends its picture to every other,
// all on its one uplink); short of it, a camera's picture gets smaller rather than blurred into blocks, a screen's
// slower rather than smaller.
const BITRATES = [1_500_000, 1_500_000, 900_000, 600_000, 450_000]

function tune() {
	const maxBitrate = BITRATES[Math.min(state.peers.size, BITRATES.length - 1)]
	const degradationPreference = state.screen ? "maintain-resolution" : "maintain-framerate"
	for (const {pc} of state.peers.values()) {
		const sender = videoSender(pc)
		if (!sender || !sender.getParameters) continue
		const set = (preference) => {
			const parameters = sender.getParameters()
			if (!parameters.encodings || !parameters.encodings.length) return Promise.resolve()
			parameters.encodings[0].maxBitrate = maxBitrate
			if (preference) parameters.degradationPreference = preference
			return sender.setParameters(parameters)
		}
		// (A browser that refuses the preference still takes the bitrate.)
		set(degradationPreference).catch(() => set(null).catch(() => {}))
	}
}

function play(element) {
	const playing = element.play()
	if (playing && playing.catch) playing.catch(() => {})
}

// Where the others' sound plays: audio elements of the page's own, unseen.
function soundBox() {
	let box = document.getElementById("call-sound")
	if (!box) {
		box = document.createElement("div")
		box.id = "call-sound"
		box.hidden = true
		document.body.append(box)
	}
	return box
}

// Plays a leg's sound, once it has some.
function hear(leg) {
	const entry = state.peers.get(leg)
	if (!entry || !entry.sound.getTracks().length) return
	if (!entry.audio) {
		entry.audio = document.createElement("audio")
		entry.audio.autoplay = true
		entry.audio.dataset.leg = String(leg)
		soundBox().append(entry.audio)
	}
	entry.audio.muted = !state.sound
	if (entry.audio.srcObject !== entry.sound) entry.audio.srcObject = entry.sound
	play(entry.audio)
}

// Puts a picture into the element shown for a leg, when both are there: this page's own (with its sound, never
// played back to it), or another's (its picture alone, its sound playing apart).
function show(leg) {
	const element = state.elements.get(leg)
	if (!element) return
	const stream = leg === "me" ? state.screen?.stream || state.local : state.peers.get(leg)?.video
	if (!stream) return
	element.muted = true
	element.playsInline = true
	element.autoplay = true
	if (element.srcObject !== stream) element.srcObject = stream
	play(element)
}

function peer(leg) {
	let entry = state.peers.get(leg)
	if (entry) return entry
	const pc = new RTCPeerConnection({iceServers: state.ice})
	// (`video` and `sound`: what comes from the leg, apart; `audio`: the element its sound plays in; `offerer`: whether
	// this page offered the connection, and so offers it again when it fails; `pending`: candidates waiting for the
	// description.)
	entry = {pc, video: new MediaStream(), sound: new MediaStream(), audio: null, offerer: false, pending: []}
	state.peers.set(leg, entry)
	pc.onicecandidate = (event) => {
		if (event.candidate) send(leg, {candidate: event.candidate.toJSON()})
	}
	pc.ontrack = (event) => {
		const into = event.track.kind === "audio" ? entry.sound : entry.video
		if (!into.getTracks().includes(event.track)) into.addTrack(event.track)
		hear(leg)
		show(leg)
	}
	pc.onconnectionstatechange = () => {
		if (pc.connectionState === "failed" && entry.offerer && state.peers.get(leg) === entry) offerTo(leg, true)
	}
	return entry
}

// The sound and the picture this page sends on a connection: one transceiver each, made by the side that offers, and
// taken over by the side that answers.
function sendOn(pc) {
	const kinds = {audio: audioTrack(), video: sentVideo()}
	for (const kind of ["audio", "video"]) {
		const transceiver = pc.getTransceivers().find((t) => t.receiver.track?.kind === kind)
		if (transceiver) {
			transceiver.direction = "sendrecv"
			transceiver.sender.replaceTrack(kinds[kind]).catch(() => {})
		} else {
			const added = pc.addTransceiver(kind, {direction: "sendrecv"})
			added.sender.replaceTrack(kinds[kind]).catch(() => {})
		}
	}
}

// Offers a connection to `leg` (`again`: the same one, its way through the networks found anew).
async function offerTo(leg, again = false) {
	const entry = peer(leg)
	const {pc} = entry
	entry.offerer = true
	sendOn(pc)
	try {
		await pc.setLocalDescription(await pc.createOffer(again ? {iceRestart: true} : undefined))
		send(leg, {description: pc.localDescription.toJSON()})
		tune()
	} catch (e) {
		fail(e)
	}
}

async function heard(from, message) {
	const entry = peer(from)
	const {pc} = entry
	try {
		if (message.description) {
			await pc.setRemoteDescription(message.description)
			for (const candidate of entry.pending.splice(0)) await pc.addIceCandidate(candidate).catch(() => {})
			if (message.description.type === "offer") {
				sendOn(pc)
				await pc.setLocalDescription(await pc.createAnswer())
				send(from, {description: pc.localDescription.toJSON()})
			}
			tune()
		} else if (message.candidate) {
			if (pc.remoteDescription) await pc.addIceCandidate(message.candidate).catch(() => {})
			else entry.pending.push(message.candidate)
		}
	} catch (e) {
		fail(e)
	}
}

function drop(leg) {
	const entry = state.peers.get(leg)
	if (!entry) return
	entry.pc.close()
	if (entry.audio) {
		entry.audio.srcObject = null
		entry.audio.remove()
	}
	state.peers.delete(leg)
	tune()
}

function stopScreen() {
	if (!state.screen) return
	state.screen.track.onended = null
	state.screen.track.stop()
	state.screen = null
}

function stopLocal() {
	stopScreen()
	for (const track of state.local?.getTracks() || []) track.stop()
	state.local = null
}

// The ring: two short tones, again and again, while a call rings this page.
function ringOn() {
	if (state.ringing) return
	let context
	try {
		context = new (window.AudioContext || window.webkitAudioContext)()
	} catch {
		return
	}
	const tone = (at, frequency) => {
		const oscillator = context.createOscillator()
		const gain = context.createGain()
		oscillator.frequency.value = frequency
		gain.gain.setValueAtTime(0, at)
		gain.gain.linearRampToValueAtTime(0.12, at + 0.02)
		gain.gain.setValueAtTime(0.12, at + 0.35)
		gain.gain.linearRampToValueAtTime(0, at + 0.4)
		oscillator.connect(gain).connect(context.destination)
		oscillator.start(at)
		oscillator.stop(at + 0.42)
	}
	const ring = () => {
		const now = context.currentTime
		tone(now, 660)
		tone(now + 0.5, 880)
		if (navigator.vibrate) navigator.vibrate([300, 200, 300])
	}
	ring()
	state.ringing = {context, timer: setInterval(ring, 2600)}
}

function ringOff() {
	if (!state.ringing) return
	clearInterval(state.ringing.timer)
	state.ringing.context.close().catch(() => {})
	state.ringing = null
}

window.polybiusCall = {
	// Where what the page says goes (`(to, data)`), its problems (`(reason)`), and the end of its screen's sharing
	// stopped from the browser (`(camera)`: whether the camera is sent again).
	listen(onSend, onFail, onScreenEnd) {
		state.onSend = onSend
		state.onFail = onFail
		state.onScreenEnd = onScreenEnd || null
	},
	// Takes the microphone, and the camera if asked, with the servers to find a way through (`{iceServers}`); resolves
	// to whether the camera is on (a page may refuse the camera and keep the call with sound alone), rejects when the
	// microphone is refused.
	async prepare(video, setup) {
		state.ice = (setup && setup.iceServers) || []
		ringOff()
		if (!navigator.mediaDevices?.getUserMedia) throw new Error("unsupported")
		stopLocal()
		const camera = {facingMode: "user", width: {ideal: 1280}, height: {ideal: 720}}
		try {
			state.local = await navigator.mediaDevices.getUserMedia({audio: true, video: video ? camera : false})
		} catch (e) {
			if (!video) throw e
			state.local = await navigator.mediaDevices.getUserMedia({audio: true, video: false})
		}
		state.audio = true
		state.video = Boolean(videoTrack())
		show("me")
		return state.video
	},
	// This page is in the call as `leg`: it offers to each of the `others`.
	joined(leg, others) {
		state.leg = leg
		for (const other of others) offerTo(other)
	},
	// The legs in the call now: connections to those gone are closed.
	legs(legs) {
		const present = new Set(legs)
		for (const leg of [...state.peers.keys()]) if (!present.has(leg)) drop(leg)
	},
	// What another page said.
	signal(from, data) {
		let message
		try {
			message = JSON.parse(data)
		} catch {
			return
		}
		heard(from, message)
	},
	// Plays the others' sound here, or not.
	setSound(on) {
		state.sound = on
		for (const {audio} of state.peers.values()) if (audio) audio.muted = !on
	},
	// Whether this browser can share a screen.
	canShare() {
		return Boolean(navigator.mediaDevices?.getDisplayMedia)
	},
	// Shares the screen in the camera's stead (the camera let go), or stops; resolves to whether it is shared.
	async setScreen(on) {
		if (on && !state.screen) {
			let track
			try {
				track = (await navigator.mediaDevices.getDisplayMedia({video: true, audio: false})).getVideoTracks()[0]
			} catch (e) {
				fail(e)
				return false
			}
			if (!track) return false
			const camera = videoTrack()
			if (camera) {
				camera.stop()
				state.local?.removeTrack(camera)
			}
			state.video = false
			state.screen = {track, stream: new MediaStream([track])}
			// (Stopped from the browser's own bar.)
			track.onended = () => {
				stopScreen()
				sendVideo()
				const element = state.elements.get("me")
				if (element) element.srcObject = null
				show("me")
				if (state.onScreenEnd) state.onScreenEnd(false)
			}
		} else if (!on) {
			stopScreen()
		}
		sendVideo()
		const element = state.elements.get("me")
		if (element) element.srcObject = null
		show("me")
		return Boolean(state.screen)
	},
	setAudio(on) {
		state.audio = on
		const track = audioTrack()
		if (track) track.enabled = on
	},
	// Turns the camera on (the screen's sharing stopped) or off; resolves to whether it is on.
	async setVideo(on) {
		if (on) stopScreen()
		if (on && !videoTrack()) {
			try {
				const stream = await navigator.mediaDevices.getUserMedia({video: {facingMode: "user"}})
				const track = stream.getVideoTracks()[0]
				if (!state.local) state.local = new MediaStream()
				state.local.addTrack(track)
			} catch (e) {
				fail(e)
				return false
			}
		}
		if (!on) {
			const track = videoTrack()
			if (track) {
				track.stop()
				state.local.removeTrack(track)
			}
		}
		state.video = on
		sendVideo()
		const element = state.elements.get("me")
		if (element) element.srcObject = null
		show("me")
		return on
	},
	// The connections are gone (the live connection dropped): the page joins again, keeping its sound and camera.
	resetPeers() {
		for (const leg of [...state.peers.keys()]) drop(leg)
		state.leg = null
	},
	// Leaves: every connection closed, the microphone and the camera let go.
	// Lets the microphone and the camera go when the page is in no call (`calls::sweep`): never held with no call.
	idle() {
		if (state.local || state.screen) stopLocal()
	},
	hangUp() {
		for (const leg of [...state.peers.keys()]) drop(leg)
		stopLocal()
		state.sound = true
		state.leg = null
		for (const element of state.elements.values()) element.srcObject = null
	},
	// The element that shows a leg (`"me"` for this page), or none.
	attach(leg, element) {
		if (element) {
			state.elements.set(leg, element)
			show(leg)
		} else {
			state.elements.delete(leg)
		}
	},
	ring(on) {
		if (on) ringOn()
		else ringOff()
	},
}
