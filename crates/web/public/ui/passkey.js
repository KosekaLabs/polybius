// Passkeys, for the app (Rust, `passkeys.rs`): the browser's WebAuthn, with the server's options and answers as JSON
// text (byte strings in base64url) on both sides. `create(options)` makes a passkey, `get(options)` signs with one (the
// browser offering those it holds for this address, or a phone nearby through its QR code); each resolves to the
// credential as JSON text, or rejects with the browser's error (its `name`: `NotAllowedError` when the person closed
// the prompt or it timed out). `supported()` says whether this browser can do it at all here (it needs HTTPS).

const decode = (text) => {
	const base64 = text.replace(/-/g, "+").replace(/_/g, "/")
	const binary = atob(base64 + "=".repeat((4 - (base64.length % 4)) % 4))
	const bytes = new Uint8Array(binary.length)
	for (let i = 0; i < binary.length; i++) bytes[i] = binary.charCodeAt(i)
	return bytes.buffer
}

const encode = (buffer) => {
	const bytes = new Uint8Array(buffer)
	let binary = ""
	for (const byte of bytes) binary += String.fromCharCode(byte)
	return btoa(binary).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "")
}

const withIds = (list) => (list || []).map((item) => ({...item, id: decode(item.id)}))

function creationOptions(text) {
	const options = JSON.parse(text)
	return {
		...options,
		challenge: decode(options.challenge),
		user: {...options.user, id: decode(options.user.id)},
		excludeCredentials: withIds(options.excludeCredentials),
	}
}

function requestOptions(text) {
	const options = JSON.parse(text)
	return {...options, challenge: decode(options.challenge), allowCredentials: withIds(options.allowCredentials)}
}

function answer(credential) {
	const response = credential.response
	const said = {
		id: encode(credential.rawId),
		rawId: encode(credential.rawId),
		type: credential.type,
		response: {clientDataJSON: encode(response.clientDataJSON)},
	}
	if (response.attestationObject) {
		said.response.attestationObject = encode(response.attestationObject)
		if (typeof response.getTransports === "function") said.response.transports = response.getTransports()
	} else {
		said.response.authenticatorData = encode(response.authenticatorData)
		said.response.signature = encode(response.signature)
		said.response.userHandle = response.userHandle ? encode(response.userHandle) : null
	}
	return JSON.stringify(said)
}

window.polybiusPasskey = {
	supported: () => window.isSecureContext && typeof window.PublicKeyCredential === "function" && !!navigator.credentials,
	async create(options) {
		return answer(await navigator.credentials.create({publicKey: creationOptions(options)}))
	},
	async get(options) {
		return answer(await navigator.credentials.get({publicKey: requestOptions(options)}))
	},
}
