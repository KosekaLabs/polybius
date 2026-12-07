// The message box: a self-contained editor for writing a message, which the composer (composer.rs) mounts into an empty
// element. Markdown is styled as it is typed while every character stays where it was written, so what is sent is what
// is shown. Files sit inside the text as small pills, one character each, with a miniature and their type (PNG, PDF…),
// taken out only once picked (a click or a tap selects it, then Backspace or Delete), never by a key from beside it, which
// leaves the caret on its side; a mouse resting on one, or a tap on it,
// shows its preview with its name. Round buttons attach a file and record a voice message (while one records, files
// can still be attached and words written, and sending sends them with it). An @ starting a word
// lists the parties who may be mentioned, narrowed as the word grows.
//
//   const box = window.polybiusPrompt.mount(host, {placeholder, labels, look, tools, submitIcon, initial, onSubmit,
//                                                  onChange, onAttach, onFiles, onRecord, onDiscard, onPlay, onSpeed,
//                                                  onSeek, onEscape, onSuggest, onPills, onCorrect})
//   box.insertFile(file)  box.updateFile(key, patch)  box.removeFile(key)  box.getContent()  box.setContent(content)
//   box.clear()  box.focus()  box.focus({end: true})  box.setRecording({state, label})  box.setDisabled(flag)  box.setParties(parties)
//   box.setSuggesting(flag)  box.offerSuggestion(text, words)  box.destroy()
//
// `look` is "glass" (the default: a pill of glass, the attach and record buttons at its start, the send button at its
// end) or "bubble", for a box that is a bubble of a conversation: no glass of its own, the attach button always at its
// start and the record button always at its end, and no send button. There, Enter sends on a computer, and on a touch
// screen while a keyboard plugged in types (Shift+Enter breaks the line); else, on a touch screen, the bar above Polybius's keyboard sends while it is up, else a thin bar under
// the text, while there is something to send (swiped up, or tapped twice). `tools: false` leaves out the attach and record
// buttons and takes no files (a message being edited: its send button saves); `submitIcon` names the send button's
// icon (an arrow pointing up by default; a message being edited takes a check); `onEscape`, if given, hears Escape.
//
// On a touch screen (a phone, a tablet) with no keyboard plugged in typing, the box types with Polybius's own keyboard
// (keyboard.js) instead of the system's, which it then never calls up (`inputmode="none"`): the keyboard types,
// deletes, breaks lines and writes tabs through the box's own editing, so undo, files and mentions work as ever. The
// box then draws its own caret and marks no spelling, and the system suggests no words (the box's own suggested words
// still show, above it). The keyboard has no send key: while it is up, the bar above it sends, swiped up (keyboard.js,
// through `ready()` and `send()`), the same whatever the message holds (words, a recording, files); once it is down,
// the box's own bar does. A box without tools (a message edited) keeps its own button at its end.
//
// Content is {text, files}: the text holds one U+FFFC OBJECT REPLACEMENT CHARACTER where each file sits, and `files`
// lists the files' descriptions ({key, name, mime, size, kind, url, pending, …}) in the order of those characters. A
// voice message's has its length (`voice_ms`, and `transcript` once known): its chip is the element its message will
// show (`attachments::voice_chip_html`), larger than a line, standing in it like a picture: what is left to hear, play
// (`onPlay` plays or pauses it, once uploaded, with its `id`), its bars (pressed and dragged, `onSeek(file, fraction)`),
// its length, its speed (`onSpeed`) and its transcript's button, which shows its preview as a menu. The host shows it
// as its player goes (`data-playing`, `--played`, what is left and the speed) on the chips with its `data-voice`.
//
// A voice message being recorded (`setRecording`, from idle to recording) shows in the text where the caret was, as a
// chip of its own, the same element as the voice message it will be: its time running, its bars moving, its transcript's
// menu showing what is heard so far (`setRecordingTranscript`); deleted as any file (picked, then Delete), it is thrown
// away (`onDiscard`); the record button stops it (`onRecord`), and the box stays, to write beside it (its margin keeps
// the words apart from it, never a space character). It is no file of the content: while it records, `voiceAt` says where it is (in characters
// of the text, as sent), so that a message sent meanwhile places it there. Stopped, it waits for its voice message,
// which takes its place as it comes (`insertFile`), the caret after it (`caretAfter`).
//
// Suggestions (`setSuggesting(true)`): once typing pauses with the caret at the text's end (in a box that holds words,
// never an empty one), the box asks the host how the message goes on (`onSuggest(text)`); the host answers with up to
// three words, the likeliest first, each with what taking it adds (`offerSuggestion(text, [{word, rest}])`). They show
// as pills above the box, outside its text (of three, the likeliest in the middle), until one is taken (a click, a tap,
// or Tab for the likeliest), typing makes them no longer fit, or Escape puts them away. The host is told as they come
// and go (`onPills(shown)`), to make room for them above the box.
//
// Parties are [{username, name, role, picture, tone, agent}]: the handle a mention writes, the name shown,
// the role in small text, and the face (the picture's address; else an agent's star; else a person on gradient
// `tone`, 0 to 2). Choosing one, by click, tap, Enter or Tab, writes `@username` and a space in place of the word.
//
// How it works: the browser types and deletes plain text in the editor itself, which keeps input methods, spelling and
// phone keyboards working; after each change the box reads the text back, works out how it should look and replaces
// what is on screen only if that differs. New lines, pastes, files and deletions that touch a file are done by the box,
// on the text, which it then draws again. A file is one character for the caret too: on a line holding one, the box
// moves the caret itself (by character, word, line and to the text's ends), so it stops on each side of every file;
// beside a file where the text has nothing to hold the caret, an anchor (an invisible character that is not part of the
// text) gives the caret a place, so it shows there and typing lands there. Its stylesheet (prompt.css) sits beside it
// and loads with the first box.

const OBJECT = "￼"
// An anchor's one character, a zero-width space: a place for the caret beside a chip where the text has none.
const ANCHOR = "\u200b"
const STYLESHEET = new URL("prompt.css", import.meta.url).href
const ICONS = new URL("../icons/solar/linear/", import.meta.url).href

window.polybiusPrompt = {mount}

// The interface's words in the language shown (the app's translations, `i18n.rs`; English until the app has started).
const tr = (words) => window.polybiusStrings?.[words] ?? words

// The buttons' names unless the composer gives its own, in the language shown when a box mounts. `recording` names the
// recording's pill with its length, `{time}`.
function defaultLabels() {
	return {
		attach: tr("Attach a file"),
		record: tr("Record a voice message"),
		recording: tr("Recording {time}"),
		send: tr("Send"),
		pause: tr("Pause"),
		resume: tr("Resume"),
		parties: tr("Mention"),
	}
}

// Where a chip keeps the description of its file.
const FILE = Symbol("file")

// How far a chip's preview stands above it (px).
const PREVIEW_GAP = 5
// How long a mouse rests on a chip before its preview shows (milliseconds).
const HOVER_DELAY = 300
// How far a finger may move on a chip for its lift to still be a tap (pixels).
const TAP_SLOP = 14
// How soon a second tap follows the first to make a double tap (milliseconds).
const DOUBLE_TAP = 350

// Plain-text editing, where the browser has it: no formatting can get in, whatever is pasted or dropped.
const PLAIN_ONLY = (() => {
	try {
		const probe = document.createElement("div")
		probe.contentEditable = "plaintext-only"
		return probe.contentEditable === "plaintext-only"
	} catch {
		return false
	}
})()

const coarsePointer = matchMedia("(pointer: coarse)")
const isTouch = () => coarsePointer.matches
// Typing as on a touch screen: a finger for a pointer, and no keyboard plugged in typing (`hard-keys`, keyboard.js: an
// iPad with its keyboard sends with Enter and shows no send bar, as a computer).
const touchTyping = () => isTouch() && !document.documentElement.classList.contains("hard-keys")

// ====================================================================================================================
// What every box on the page shares: the stylesheet, the internal clipboard and whether Ctrl or Cmd is held.
// ====================================================================================================================

let sheet = null

function whenStyled(callback) {
	if (!sheet) {
		sheet = {done: false, waiting: []}
		const link = document.createElement("link")
		link.rel = "stylesheet"
		link.href = STYLESHEET
		const finish = () => {
			if (sheet.done) return
			sheet.done = true
			for (const waiting of sheet.waiting.splice(0)) waiting()
		}
		link.addEventListener("load", finish)
		link.addEventListener("error", finish)
		document.head.append(link)
	}
	if (sheet.done) {
		callback()
		return () => {}
	}
	sheet.waiting.push(callback)
	return () => {
		const index = sheet.waiting.indexOf(callback)
		if (index >= 0) sheet.waiting.splice(index, 1)
	}
}

// What a box last copied: the plain text it gave the system clipboard, and the exact text with its files.
let clipboard = null

const boxes = new Set()
let boxesMounted = 0 // numbers each box's list of parties, for the ids it needs
let linksLive = false

function setLinksLive(live) {
	if (live === linksLive) return
	linksLive = live
	for (const box of boxes) box.showLinks(live)
}

const onModifierKey = (event) => setLinksLive(event.ctrlKey || event.metaKey)

// Enter sends, wherever the focus is in a conversation: the box focused or not, what it holds is sent (nothing, if it
// holds only spaces). Only a field, a menu or a dialog that takes Enter itself keeps it, and a button or link reached
// with the keyboard (the focus showing on it); a button the mouse pressed lets Enter send. The box is the one used
// last, else the one shown.
let lastBox = null
const OWN_ENTER =
	'input, textarea, select, [contenteditable=""], [contenteditable="true"], [role=dialog], [role=menu], [role=listbox], [role=option], [role=menuitem], [role=combobox]'
// Extracts files from a ClipboardEvent's DataTransfer, checking both `.files` and `.items` (Safari/Chrome often put
// screenshots and copied images in `.items` with `kind === "file"` even when `.files` is empty).
function clipboardFiles(data) {
	if (!data) return []
	const fromFiles = Array.from(data.files || []).filter(Boolean)
	const fromItems = []
	for (const item of Array.from(data.items || [])) {
		if (item?.kind !== "file" || typeof item.getAsFile !== "function") continue
		const file = item.getAsFile()
		if (file) fromItems.push(file)
	}
	return fromItems.length > fromFiles.length ? fromItems : fromFiles
}

// Whether a paste holding files should attach those files rather than paste text: screenshots, file-manager copies,
// non-image files, and copied web/app images (whose HTML is an `<img>` wrapper with no visible prose or table) attach
// as files; spreadsheet cells (`<table>`) and rich-text paragraphs that merely include a bitmap snapshot paste as text.
function prefersPastedFiles(files, data) {
	if (!files.length) return false
	const plain = typeof data.getData === "function" ? data.getData("text/plain") || "" : ""
	const html = typeof data.getData === "function" ? data.getData("text/html") || "" : ""
	const hasHtml = Boolean(html) || Array.from(data.types || []).includes("text/html")
	if (!plain.trim() || !hasHtml) return true
	if (files.some((file) => file.type && !file.type.startsWith("image/"))) return true
	if (!html) return false
	if (/<table\b/i.test(html)) return false
	const visibleText = html
		.replace(/<!--[\s\S]*?-->/g, "")
		.replace(/<(script|style)\b[\s\S]*?<\/\1>/gi, "")
		.replace(/<[^>]+>/g, "")
		.replace(/&nbsp;|&#160;/gi, " ")
		.trim()
	return visibleText === ""
}

// Returns the files a paste event should attach, or `null` when it should paste as text.
function pastedFiles(data) {
	const files = clipboardFiles(data)
	return prefersPastedFiles(files, data) ? files : null
}

// The active, visible message box in the current view (used last there, else the first shown there).
function activeBox(at, requireFiles = false) {
	const shown = (box) => {
		if (requireFiles && !box.takesFiles) return false
		const editor = box.editor
		if (!editor.isConnected || editor.getClientRects().length === 0 || editor.closest("[inert], .view-layer.away")) return false
		return typeof editor.checkVisibility !== "function" || editor.checkVisibility({visibilityProperty: true})
	}
	const layer = at && at !== document.body ? at.closest(".view-layer") : null
	const here = (box) => shown(box) && (!layer || layer.contains(box.editor))
	return lastBox && boxes.has(lastBox) && here(lastBox) ? lastBox : [...boxes].find(here)
}

function onEnterAnywhere(event) {
	if (event.key !== "Enter" || event.defaultPrevented || event.isComposing) return
	if (event.shiftKey || event.altKey || event.ctrlKey || event.metaKey) return
	const at = document.activeElement
	if (at && at !== document.body) {
		if (at.closest(OWN_ENTER)) return
		if (at.closest("button, a[href], [role=button], [role=tab], [role=radio], summary") && at.matches(":focus-visible")) return
	}
	if (document.querySelector("[role=dialog]:not([hidden])")) return
	const box = activeBox(at)
	if (!box) return
	event.preventDefault()
	box.sendFromAway()
}

// Pasting an image or file anywhere in an open conversation (even before clicking back into the message box) attaches
// it directly into the active message box, unless focus is in another field, menu or dialog.
function onPasteAnywhere(event) {
	if (event.defaultPrevented) return
	const at = document.activeElement
	if (at && at !== document.body && at.closest(OWN_ENTER)) return
	if (document.querySelector("[role=dialog]:not([hidden])")) return
	const files = pastedFiles(event.clipboardData)
	if (!files) return
	const box = activeBox(at, true)
	if (!box) return
	event.preventDefault()
	box.pasteFilesFromAway(files)
}
const onWindowBlur = () => setLinksLive(false)

function watchModifiers(on) {
	const method = on ? "addEventListener" : "removeEventListener"
	window[method]("keydown", onModifierKey, true)
	window[method]("keydown", onEnterAnywhere)
	window[method]("paste", onPasteAnywhere)
	window[method]("keyup", onModifierKey, true)
	window[method]("blur", onWindowBlur)
	if (!on) {
		linksLive = false
		lastBox = null
	}
}

// ====================================================================================================================
// Content.
// ====================================================================================================================

function copyFile(file) {
	if (!file || typeof file !== "object") return {key: "", name: "", mime: "", size: 0, kind: "file", pending: false}
	try {
		return structuredClone(file)
	} catch {
		return JSON.parse(JSON.stringify(file))
	}
}

// Content from the host, made consistent: LF line ends, one character per file, a character for every file.
function normalise(content) {
	const given = content && Array.isArray(content.files) ? content.files : []
	const raw = content && typeof content.text === "string" ? content.text.replace(/\r\n?/g, "\n") : ""
	let text = ""
	const files = []
	for (const char of raw) {
		if (char !== OBJECT) text += char
		else if (files.length < given.length) {
			text += OBJECT
			files.push(copyFile(given[files.length]))
		}
	}
	while (files.length < given.length) {
		text += OBJECT
		files.push(copyFile(given[files.length]))
	}
	return {text, files}
}

function countObjects(text, from, to) {
	let count = 0
	for (let i = from; i < to; i++) if (text.charCodeAt(i) === 0xfffc) count++
	return count
}

// The file's address, resolved against the page, or its name: what a chip becomes as plain text.
function fileAsText(file) {
	if (file && typeof file.url === "string" && file.url) {
		try {
			return new URL(file.url, location.href).href
		} catch {
			return file.url
		}
	}
	return file && typeof file.name === "string" ? file.name : ""
}

// A file's size, in the language shown (its units and its decimal mark: "1,5 Mo" in French).
function formatSize(size) {
	if (typeof size !== "number" || !Number.isFinite(size) || size < 0) return ""
	const number = (value, places) =>
		value.toLocaleString(window.polybiusLanguage || "en", {
			minimumFractionDigits: places,
			maximumFractionDigits: places,
			useGrouping: false,
		})
	if (size >= 1048576) return tr("{n} MB").replace("{n}", number(size / 1048576, 1))
	if (size >= 1024) return tr("{n} KB").replace("{n}", number(size / 1024, 0))
	return tr("{n} B").replace("{n}", number(size, 0))
}

function isImage(file) {
	return (
		file.kind === "image" ||
		String(file.mime || "")
			.toLowerCase()
			.startsWith("image/")
	)
}

// Whether a file shows as a page (a Markdown document or a PDF, once uploaded: its page's address, `file.page`).
const isPage = (file) => typeof file.page === "string" && file.page !== "" && !isImage(file)

// Whether a file is a PDF (its page a picture, drawn by the server; a Markdown document's, its beginning as text).
const isPdf = (file) => String(file.mime || "").toLowerCase().startsWith("application/pdf") || extensionOf(file) === "pdf"

// The Markdown documents' beginnings, by their page's address (a promise while fetched).
const pageTexts = new Map()

// Fills a Markdown document's page with its beginning, fetched once.
function fillPageText(node, url) {
	let text = pageTexts.get(url)
	if (text === undefined) {
		text = fetch(url, { credentials: "same-origin" })
			.then((response) => (response.ok ? response.text() : ""))
			.catch(() => "")
		pageTexts.set(url, text)
	}
	if (typeof text === "string") {
		node.textContent = text
		return
	}
	text.then((done) => {
		pageTexts.set(url, done)
		if (node.dataset.page === url) node.textContent = done
	})
}

// A file's type as known: what the browser said of it while it uploads, what the server told once it is in (plain bytes,
// `application/octet-stream`, for anything it does not show).
const mimeOf = (file) =>
	String(file.mime || "")
		.toLowerCase()
		.split(";")[0]
		.trim()

// Whether a file is a video (shown as a picture is, by its first frame) or sound (played by its own element, not a
// voice message's): by its type, else, with none known yet, by its name.
function isVideo(file) {
	const mime = mimeOf(file)
	if (mime) return mime.startsWith("video/")
	return ["mp4", "mov", "m4v", "webm", "ogv"].includes(extensionOf(file))
}

function isAudioFile(file) {
	if (isVoice(file) || isRecording(file)) return false
	const mime = mimeOf(file)
	if (mime) return mime.startsWith("audio/")
	return ["mp3", "m4a", "aac", "wav", "flac", "ogg", "oga", "opus", "aiff"].includes(extensionOf(file))
}

// Whether a file's page is a Markdown document's (else a text's or code's, as written).
const isMarkdown = (file) => ["md", "markdown"].includes(extensionOf(file)) || mimeOf(file) === "text/markdown"

// The extension of a file's name, in lower case ("" if it has none).
function extensionOf(file) {
	const found = /\.([a-z0-9]{1,8})$/i.exec(typeof file.name === "string" ? file.name : "")
	return found ? found[1].toLowerCase() : ""
}

// The picture formats by type, and the names some extensions go by.
const FORMATS = {
	"image/png": "PNG",
	"image/jpeg": "JPEG",
	"image/gif": "GIF",
	"image/webp": "WEBP",
	"image/avif": "AVIF",
	"image/svg+xml": "SVG",
	"application/pdf": "PDF",
}
const EXTENSIONS = {jpg: "JPEG", jpeg: "JPEG", tif: "TIFF", htm: "HTML"}

// What a chip says of its file: its type, short (a picture's format, else the extension of its name), not its name.
// A file once uploaded is plain bytes to the server, so its name tells its type best.
function typeOf(file) {
	const mime = String(file.mime || "")
		.toLowerCase()
		.split(";")[0]
		.trim()
	if (FORMATS[mime]) return FORMATS[mime]
	const extension = extensionOf(file)
	if (extension && extension.length <= 5) return EXTENSIONS[extension] || extension.toUpperCase()
	if (isImage(file)) return tr("Image")
	return tr("File")
}

function iconFor(file) {
	const mime = String(file.mime || "").toLowerCase()
	const extension = extensionOf(file)
	const either = (types, extensions) => types.test(mime) || extensions.includes(extension)
	if (isImage(file)) return "gallery"
	if (either(/^audio\//, ["mp3", "wav", "ogg", "oga", "opus", "m4a", "flac", "aac"])) return "file-audio"
	if (either(/^video\//, ["mp4", "mov", "webm", "mkv", "avi", "m4v"])) return "file-video-camera"
	if (either(/zip|compressed|x-tar|x-7z|x-rar|gzip/, ["zip", "tar", "gz", "tgz", "7z", "rar", "xz", "bz2", "zst"])) {
		return "file-zip"
	}
	if (either(/spreadsheet|ms-excel|csv/, ["csv", "tsv", "xls", "xlsx", "ods", "numbers"])) return "file-spreadsheet"
	const code = ["json", "js", "mjs", "ts", "rs", "py", "go", "c", "h", "cpp", "java", "sh", "html", "css", "xml", "toml"]
	if (either(/json|javascript|typescript|(^|[/+])xml\b|x-sh|wasm/, [...code, "yaml", "yml", "wasm", "sql"])) {
		return "file-code"
	}
	if (either(/^text\/|pdf|document|msword|rtf|opendocument/, ["pdf", "txt", "md", "doc", "docx", "odt", "rtf", "pages"])) {
		return "file-text"
	}
	return "file"
}

// Where a link in the text leads: web and mail addresses as written, an address without a scheme on the web, any
// other scheme nowhere.
function linkTarget(address) {
	if (!address) return null
	const scheme = /^([a-z][a-z0-9+.-]*):/i.exec(address)
	if (!scheme) return `https://${address.replace(/^\/+/, "")}`
	const name = scheme[1].toLowerCase()
	return name === "http" || name === "https" || name === "mailto" ? address : null
}

// ====================================================================================================================
// Markdown, as it is typed: what each line is, then what each part of a line is. Nothing is ever turned into HTML;
// every character stays, the markers dimmed.
// ====================================================================================================================

const FENCE_OPEN = /^ *```/
const FENCE_CLOSE = /^[ \t]*```[ \t]*$/
const BARE_FENCE = /^ *```$/
const BLANK = /^\s*$/
const RULE = /^ {0,3}([-*_])(?:[ \t]*\1){2,}[ \t]*$/
const HEADING = /^ {0,3}#{1,6}\s/
const LIST = /^(\s*)([-*+•]|\d{1,9}[.)])(?=\s)/
const QUOTE = /^(\s*)(> ?)/

// What each line is: "open", "code" and "close" for a code block (one never closed runs to the end), then "blank",
// "rule", "heading", "list", "quote" or "text".
function classify(lines) {
	const kinds = []
	let inBlock = false
	for (const line of lines) {
		if (inBlock) {
			if (FENCE_CLOSE.test(line)) {
				kinds.push("close")
				inBlock = false
			} else kinds.push("code")
		} else if (FENCE_OPEN.test(line)) {
			kinds.push("open")
			inBlock = true
		} else if (BLANK.test(line)) kinds.push("blank")
		else if (RULE.test(line)) kinds.push("rule")
		else if (HEADING.test(line)) kinds.push("heading")
		else if (LIST.test(line)) kinds.push("list")
		else if (QUOTE.test(line)) kinds.push("quote")
		else kinds.push("text")
	}
	return kinds
}

const ESCAPABLE = "\\`*_[]()#+-.!~>|@"
const WORDISH = /[\p{L}\p{N}]/u
const LINK = /\[([^\]\n]*)\]\(([^()\s￼]*)\)/y
const BARE_URL = /https?:\/\/[^\s<>￼]+/y
const MENTION = /@[\p{L}\p{N}_](?:[\p{L}\p{N}_.-]*[\p{L}\p{N}_])?/uy

const span = (cls, kids, href) => ({tag: "span", cls, kids, href})
const marker = (text) => span("pbx-mk", [text])
const isWordish = (char) => char !== undefined && WORDISH.test(char)
const isSpace = (char) => char === undefined || /\s/.test(char)

// The end of the backtick-quoted code that starts at `at`, or -1.
function codeEnd(text, at) {
	const close = text.indexOf("`", at + 1)
	return close > at + 1 ? close : -1
}

// Where emphasis opened by a run of `length` × `char` closes, or -1: the next run of the same length that does not follow
// a space (for `_`, nor precedes a letter or digit), escapes and code skipped.
function emphasisEnd(text, from, char, length) {
	let at = from
	while (at < text.length) {
		const c = text[at]
		if (c === "\\" && ESCAPABLE.includes(text[at + 1] ?? "\0")) {
			at += 2
			continue
		}
		if (c === "`") {
			const end = codeEnd(text, at)
			at = end < 0 ? at + 1 : end + 1
			continue
		}
		if (c === char) {
			let run = 1
			while (text[at + run] === char) run++
			if (run === length && !isSpace(text[at - 1]) && (char !== "_" || !isWordish(text[at + run]))) return at
			at += run
			continue
		}
		at++
	}
	return -1
}

const EMPHASIS = {"*": ["pbx-i", "pbx-b", "pbx-bi"], _: ["pbx-i", "pbx-b", "pbx-bi"], "~": [null, "pbx-s", null]}

// A line's inline parts, as strings (plain text) and spans.
function inline(text) {
	const out = []
	let plain = ""
	const flush = () => {
		if (plain) out.push(plain)
		plain = ""
	}
	let at = 0
	while (at < text.length) {
		const c = text[at]

		if (c === "\\" && at + 1 < text.length && ESCAPABLE.includes(text[at + 1])) {
			flush()
			out.push(marker("\\"))
			plain += text[at + 1]
			at += 2
			continue
		}

		if (c === "`") {
			const end = codeEnd(text, at)
			if (end > 0) {
				flush()
				out.push(marker("`"), span("pbx-code", [text.slice(at + 1, end)]), marker("`"))
				at = end + 1
				continue
			}
		}

		if (c === "[") {
			LINK.lastIndex = at
			const link = LINK.exec(text)
			if (link) {
				flush()
				const [whole, label, address] = link
				out.push(marker("["))
				if (label) out.push(span("pbx-link", inline(label), address))
				out.push(marker("]("))
				if (address) out.push(span("pbx-addr", [address]))
				out.push(marker(")"))
				at += whole.length
				continue
			}
		}

		if (c === "h" && !isWordish(text[at - 1])) {
			BARE_URL.lastIndex = at
			const found = BARE_URL.exec(text)
			if (found) {
				let url = found[0]
				while (/[.,;:!?'")\]]$/.test(url)) url = url.slice(0, -1)
				if (url.length > url.indexOf("//") + 2) {
					flush()
					out.push(span("pbx-link", [url], url))
					at += url.length
					continue
				}
			}
		}

		if (c === "@" && !/[\p{L}\p{N}_@]/u.test(text[at - 1] ?? "")) {
			MENTION.lastIndex = at
			const mention = MENTION.exec(text)
			if (mention) {
				flush()
				out.push(span("pbx-mention", [mention[0]]))
				at += mention[0].length
				continue
			}
		}

		if (c === "*" || c === "_" || c === "~") {
			let run = 1
			while (text[at + run] === c) run++
			const cls = EMPHASIS[c][run - 1]
			const opens = cls && !isSpace(text[at + run]) && (c !== "_" || !isWordish(text[at - 1]))
			const end = opens ? emphasisEnd(text, at + run, c, run) : -1
			if (end > at + run) {
				flush()
				const fence = c.repeat(run)
				out.push(marker(fence), span(cls, inline(text.slice(at + run, end))), marker(fence))
				at = end + run
				continue
			}
			plain += c.repeat(run)
			at += run
			continue
		}

		plain += c
		at++
	}
	flush()
	return out
}

// One line's parts, by its kind.
function lineParts(line, kind, out) {
	switch (kind) {
		case "open":
		case "close":
			if (line) out.push(span("pbx-fence", [line]))
			return
		case "code":
		case "blank":
			if (line) out.push(line)
			return
		case "rule":
			out.push(marker(line))
			return
		case "heading": {
			const mark = HEADING.exec(line)[0]
			out.push(marker(mark))
			if (line.length > mark.length) out.push(span("pbx-h", inline(line.slice(mark.length))))
			return
		}
		case "list": {
			const [whole, indent, bullet] = LIST.exec(line)
			if (indent) out.push(indent)
			out.push(marker(bullet))
			out.push(...inline(line.slice(whole.length)))
			return
		}
		case "quote": {
			const [whole, indent, mark] = QUOTE.exec(line)
			const kids = []
			if (indent) kids.push(indent)
			kids.push(marker(mark))
			kids.push(...inline(line.slice(whole.length)))
			out.push(span("pbx-quote", kids))
			return
		}
		default:
			out.push(...inline(line))
	}
}

// How content should look, as a tree of strings, spans, code blocks, chips ({chip: file}), anchors ({anchor: true}) and
// the empty last line ({tail: true}). Lines are not blocks of their own: the text flows with its line feeds, and only a
// code block is one.
function layoutOf(text, files) {
	const lines = text.split("\n")
	const kinds = classify(lines)
	const top = []
	let into = top
	lines.forEach((line, index) => {
		if (kinds[index] === "open") {
			const block = {tag: "div", cls: "pbx-block", kids: []}
			top.push(block)
			into = block.kids
		}
		lineParts(line, kinds[index], into)
		if (index < lines.length - 1) into.push("\n")
		if (kinds[index] === "close") into = top
	})
	// A trailing line feed would show no line of its own: a marked <br> makes the empty last line.
	if (lines.length > 1 && lines[lines.length - 1] === "") into.push({tail: true})
	const queue = {files, next: 0, text, at: 0}
	return withChips(top, queue)
}

// The tree with each OBJECT character replaced by the chip of the next file, with an anchor before a chip that has no
// text before it on its line (it starts the text or a line, or follows another chip) and after one that ends the text.
// The strings of the tree are the text in order, so `queue.at` follows where each one starts.
function withChips(nodes, queue) {
	const out = []
	for (const node of nodes) {
		if (typeof node === "string") {
			if (!node.includes(OBJECT)) {
				out.push(node)
				queue.at += node.length
				continue
			}
			node.split(OBJECT).forEach((piece, index) => {
				if (index > 0) {
					const file = queue.files[queue.next++]
					if (file) {
						const previous = queue.text[queue.at - 1]
						if (previous === undefined || previous === "\n" || previous === OBJECT) out.push({anchor: true})
						// (It leads its line when nothing but other leading files stands before it there: a picture that
						// leads stands at the line's start, the text after it on the lines beside it.)
						const lead = previous === undefined || previous === "\n" || (previous === OBJECT && queue.lead)
						queue.lead = lead
						out.push({chip: file, lead})
						if (queue.at === queue.text.length - 1) out.push({anchor: true})
					}
					queue.at++
				}
				if (piece) out.push(piece)
				queue.at += piece.length
			})
		} else if (node.kids) out.push({...node, kids: withChips(node.kids, queue)})
		else out.push(node)
	}
	return out
}

// A fingerprint of a tree, and the same of what is on screen: when they match, the screen is left alone.
function treePrint(nodes) {
	let out = ""
	for (const node of nodes) {
		if (typeof node === "string") out += node
		else if (node.chip) out += node.lead ? "\u0001C" : "\u0001c"
		else if (node.anchor) out += "\u0001a"
		else if (node.tail) out += "\u0001t"
		else out += `\u0002${node.tag.toUpperCase()}.${node.cls}|${node.href ?? ""}\u0003${treePrint(node.kids)}\u0004`
	}
	return out
}

function domPrint(parent) {
	let out = ""
	for (let node = parent.firstChild; node; node = node.nextSibling) {
		if (node.nodeType === Node.TEXT_NODE) out += node.data
		else if (node.nodeType !== Node.ELEMENT_NODE) continue
		else if (node.classList.contains("pbx-chip"))
			out += node[FILE] ? (node.classList.contains("pbx-lead") ? "\u0001C" : "\u0001c") : "\u0001?"
		// (An anchor something was typed into is drawn again, without it.)
		else if (node.classList.contains("pbx-anchor")) out += node.textContent === ANCHOR ? "\u0001a" : "\u0001?"
		else if (node.tagName === "BR") out += node.hasAttribute("data-pbx-tail") ? "\u0001t" : "\u0001b"
		else out += `\u0002${node.tagName}.${node.className}|${node.getAttribute("data-href") ?? ""}\u0003${domPrint(node)}\u0004`
	}
	return out
}

// ====================================================================================================================
// Mentions: who is offered when an @ starts a word, best matches first.
// ====================================================================================================================

// What a handle is made of, and what may not stand just before its @ (as for the mentions marked in the text).
const HANDLE_CHAR = /[\p{L}\p{N}_.-]/u
const BEFORE_MENTION = /[\p{L}\p{N}_@]/u
const MENTION_ROWS = 8
const collator = new Intl.Collator(undefined, {sensitivity: "base"})

// Text as it is matched: lowercase, without accents.
const fold = (text) =>
	String(text ?? "")
		.normalize("NFD")
		.replace(/\p{M}/gu, "")
		.toLowerCase()

// A party as the host gave it, made consistent, with what matching reads ready.
function prepareParty(given) {
	const username = given.username
	const name = typeof given.name === "string" && given.name.trim() ? given.name : username
	const folded = fold(name)
	return {
		party: {...given, username, name},
		handle: fold(username),
		name: folded,
		words: folded.split(/[^\p{L}\p{N}]+/u).filter(Boolean),
	}
}

// The parties for what is written after the @: those whose handle, name or a word of whose name starts with it, then
// those it is found inside; alphabetical among equals; at most MENTION_ROWS.
function rankParties(prepared, query) {
	const wanted = fold(query)
	const found = []
	for (const entry of prepared) {
		if (
			!wanted ||
			entry.handle.startsWith(wanted) ||
			entry.name.startsWith(wanted) ||
			entry.words.some((word) => word.startsWith(wanted))
		)
			found.push({rank: 0, entry})
		else if (entry.handle.includes(wanted) || entry.name.includes(wanted)) found.push({rank: 1, entry})
	}
	found.sort(
		(a, b) =>
			a.rank - b.rank ||
			collator.compare(a.entry.party.name, b.entry.party.name) ||
			collator.compare(a.entry.party.username, b.entry.party.username)
	)
	return found.slice(0, MENTION_ROWS).map((item) => item.entry.party)
}

// Whether the character at `offset` is code: in a code block (or on its fences), or in a code span on its line (an odd
// number of backticks before it there, even one not closed yet).
function inCode(text, offset) {
	const kind = classify(text.slice(0, offset).split("\n")).pop()
	if (kind === "open" || kind === "code" || kind === "close") return true
	let ticks = 0
	for (let i = text.lastIndexOf("\n", offset - 1) + 1; i < offset; i++) {
		if (text[i] === "\\" && ESCAPABLE.includes(text[i + 1] ?? "\0")) i++
		else if (text[i] === "`") ticks++
	}
	return ticks % 2 === 1
}

// ====================================================================================================================
// Small pieces of DOM.
// ====================================================================================================================

function element(tag, cls) {
	const node = document.createElement(tag)
	if (cls) node.className = cls
	return node
}

function icon(name) {
	const node = element("span", "pbx-icon")
	node.dataset.icon = name
	node.style.setProperty("--pbx-i", `url("${ICONS}${name}.svg")`)
	node.setAttribute("aria-hidden", "true")
	return node
}

function roundButton(cls, label, iconName) {
	const button = element("button", `pbx-round ${cls}`)
	button.type = "button"
	button.title = label
	button.setAttribute("aria-label", label)
	button.append(icon(iconName))
	return button
}

// Whether a file is a voice message (its length known): its chip is a pill that plays.
const isVoice = (file) => !!file && typeof file.voice_ms === "number"

// A length in seconds, as a voice message shows it (`0:12`).
function clockText(seconds) {
	const s = Number.isFinite(seconds) && seconds > 0 ? Math.round(seconds) : 0
	return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, "0")}`
}

// The heights of a voice message's 28 bars, drawn from its length in whole seconds as its message draws them
// (`attachments::bar_heights`), so its element looks the same before it is sent and after.
function barHeights(seconds) {
	const mask = (1n << 64n) - 1n
	let state = ((BigInt(seconds) * 0x9e3779b97f4a7c15n) & mask) | 1n
	const heights = []
	for (let i = 0; i < 28; i++) {
		state ^= (state << 13n) & mask
		state ^= state >> 7n
		state ^= (state << 17n) & mask
		const noise = Number(state % 1000n) / 1000
		const swell = Math.sin((i / 28) * Math.PI)
		heights.push(Math.min(1, Math.max(0.25, 0.3 + 0.35 * swell + 0.35 * noise)))
	}
	return heights
}

// Whether a file is the voice message being recorded in the box (`setRecording`): its chip shows its time running and
// throw away (the record button stops it); it is no file of the content (`getContent` says where it is, `voiceAt`).
const isRecording = (file) => !!file && file.recording === true

// A part of a voice message's chip, named by `data-part` (play, left, bars, speed, text; time and discard while it
// records).
function part(cls, name, label) {
	const node = element("span", cls)
	node.dataset.part = name
	if (label) {
		node.setAttribute("role", "button")
		node.setAttribute("aria-label", label)
		node.title = label
	}
	return node
}

// The part of a chip an event happened in, if any.
const partAt = (target, chip) => {
	const found = target && target.closest ? target.closest("[data-part]") : null
	return found && chip.contains(found) ? found.dataset.part : null
}

function makeChip(file) {
	const chip = element("span", "pbx-chip")
	chip.contentEditable = "false"
	chip.setAttribute("role", "img")
	const char = element("span", "pbx-chip-char")
	char.textContent = OBJECT
	chip.append(element("span", "pbx-chip-face"), element("span", "pbx-chip-type"), char)
	drawChip(chip, file)
	return chip
}

// Draws a chip for its file again, in place: picture or icon, type, uploading look. Its name shows in its preview.
function drawChip(chip, file) {
	chip[FILE] = file
	const [face, type] = chip.children
	const label = typeof file.name === "string" ? file.name : ""
	chip.dataset.key = String(file.key ?? "")
	chip.setAttribute("aria-label", label || tr("File"))
	chip.toggleAttribute("data-pending", !!file.pending)
	if (isRecording(file)) {
		drawRecording(chip, face, type, file)
		return
	}
	if (isVoice(file)) {
		drawVoice(chip, face, type, file)
		return
	}
	chip.classList.remove("pbx-voice", "pbx-rec-chip")
	if (isAudioFile(file)) {
		drawAudio(chip, face, type, file)
		return
	}
	chip.classList.remove("pbx-audio")
	delete chip.dataset.audio
	const video = isVideo(file) && !isImage(file)
	// (A picture, a video and a document stand as miniatures, taller than a line; any other file as a square with the
	// icon of its kind and its type.)
	chip.classList.toggle("pbx-shot", isImage(file) || isPage(file) || video)
	chip.classList.toggle("pbx-page", isPage(file))
	chip.classList.toggle("pbx-video", video)
	chip.classList.toggle("pbx-tile", !isImage(file) && !isPage(file) && !video)
	chip.removeAttribute("data-finishing")
	chip.setAttribute("role", "img")
	delete chip.dataset.voice
	delete face.dataset.drawn
	if (type.firstChild) type.replaceChildren()
	type.setAttribute("data-type", typeOf(file))
	chip.toggleAttribute("data-pending", !!file.pending)
	if (file.pending) chip.setAttribute("aria-busy", "true")
	else chip.removeAttribute("aria-busy")

	const shown = face.firstElementChild
	if (isImage(file) && typeof file.url === "string" && file.url) {
		if (shown && shown.tagName === "IMG") {
			if (shown.getAttribute("src") !== file.url) shown.src = file.url
		} else {
			const picture = element("img")
			picture.alt = ""
			picture.draggable = false
			picture.src = file.url
			face.replaceChildren(picture)
		}
	} else if (video && typeof file.url === "string" && file.url) {
		// A video as a picture: its first frame (the address's `#t` makes every browser draw one), a play glyph over it.
		const source = `${file.url}#t=0.1`
		if (shown && shown.tagName === "VIDEO" && shown.dataset.source === source) return
		const frame = element("video")
		frame.dataset.source = source
		frame.muted = true
		frame.playsInline = true
		frame.preload = "metadata"
		frame.disablePictureInPicture = true
		frame.tabIndex = -1
		frame.src = source
		face.replaceChildren(frame, element("span", "pbx-glyph"))
	} else if (isPage(file)) {
		// A document as a small page (as its message shows it, `attachments::chip_html`): a PDF's first page, drawn,
		// its icon under it in case it cannot be; a Markdown document's beginning, or a text's, as written.
		if (shown && shown.dataset.page === file.page) return
		const text = isMarkdown(file) ? "pbx-page-face pbx-page-text" : "pbx-page-face pbx-page-text pbx-page-code"
		const page = element("span", isPdf(file) ? "pbx-page-face pbx-page-pdf" : text)
		page.dataset.page = file.page
		if (isPdf(file)) {
			const drawn = element("img")
			drawn.alt = ""
			drawn.draggable = false
			drawn.addEventListener("error", () => drawn.setAttribute("data-failed", ""))
			drawn.src = file.page
			page.append(icon(iconFor(file)), drawn)
		} else {
			fillPageText(page, file.page)
		}
		face.replaceChildren(page)
	} else {
		// A square: the icon of its kind, its type under it.
		const name = iconFor(file)
		const label = typeOf(file)
		if (shown && shown.dataset.icon === name && shown.dataset.type === label) return
		const tile = element("span", "pbx-tile-face")
		tile.dataset.icon = name
		tile.dataset.type = label
		const said = element("span", "pbx-tile-type")
		said.textContent = label
		tile.append(icon(name), said)
		face.replaceChildren(tile)
	}
}

// A length as a sound file shows it: `3:24`, `1:02:09` past an hour.
function longClockText(seconds) {
	const whole = Number.isFinite(seconds) && seconds > 0 ? Math.floor(seconds) : 0
	const hours = Math.floor(whole / 3600)
	const minutes = Math.floor((whole % 3600) / 60)
	const rest = String(whole % 60).padStart(2, "0")
	return hours ? `${hours}:${String(minutes).padStart(2, "0")}:${rest}` : `${minutes}:${rest}`
}

// Draws a sound file (an MP3, say: not a voice message) as its message shows it (`attachments::audio_chip_html`):
// play, where it is and its length, a line to seek along, its speed and its type. It plays in the page's player for
// sound files (`public/audio/files.js`), from this device's copy while it uploads; its parts act there, never here
// (`data-audio`, `data-part`). A length not known yet is read from the file.
function drawAudio(chip, face, type, file) {
	chip.classList.add("pbx-audio")
	chip.classList.remove("pbx-shot", "pbx-page", "pbx-video", "pbx-tile")
	chip.setAttribute("role", "group")
	const address = typeof file.url === "string" ? file.url : ""
	if (address) chip.dataset.audio = address
	else delete chip.dataset.audio
	const ms = typeof file.audio_ms === "number" ? file.audio_ms : Number(chip.dataset.ms) || 0
	chip.dataset.ms = String(ms)
	const drawn = `${address}|${ms}`
	if (face.dataset.drawn === drawn) return
	face.dataset.drawn = drawn
	const play = element("span", "pbx-audio-play")
	play.dataset.part = "play"
	play.setAttribute("role", "button")
	play.setAttribute("aria-label", tr("Play"))
	play.title = tr("Play")
	const time = element("span", "pbx-audio-time")
	const at = element("span")
	at.dataset.part = "at"
	at.textContent = "0:00"
	const total = element("span")
	total.dataset.part = "total"
	total.textContent = ms > 0 ? longClockText(ms / 1000) : "–:––"
	time.append(at, " / ", total)
	face.replaceChildren(play, time)
	const track = element("span", "pbx-audio-track")
	track.dataset.part = "track"
	track.setAttribute("role", "slider")
	track.setAttribute("aria-label", tr("Position in {name}").replace("{name}", file.name || ""))
	track.append(element("span", "pbx-audio-line"))
	const speed = element("span", "pbx-audio-speed")
	speed.dataset.part = "speed"
	speed.setAttribute("role", "button")
	speed.setAttribute("aria-label", tr("Playback speed"))
	speed.title = tr("Playback speed")
	speed.textContent = "1×"
	type.removeAttribute("data-type")
	type.replaceChildren(track, speed)
	window.polybiusAudioFiles?.show(chip)
	// (Its length, read from the file when the server has not said it yet.)
	if (!(ms > 0) && address && window.polybiusAudioFiles) {
		window.polybiusAudioFiles.measure(address).then((read) => {
			if (!(read > 0) || chip[FILE] !== file || chip.dataset.audio !== address) return
			chip.dataset.ms = String(read)
			total.textContent = longClockText(read / 1000)
			window.polybiusAudioFiles.show(chip)
		})
	}
}

// Draws a voice message's chip as its message shows it (`attachments::voice_chip_html`): play (pause while it plays,
// `data-playing`) holding what is left to hear (its length before it plays), its bars (filling as it plays,
// `--played`; both set by the host as its player goes, which also writes what is left and the speed), its speed and its
// transcript's button, which shows its preview as a menu, where it can be corrected before it is sent. `data-voice` names it once it is uploaded.
function drawVoice(chip, face, type, file) {
	const seconds = file.voice_ms / 1000
	const time = clockText(seconds)
	chip.classList.add("pbx-voice")
	chip.classList.remove("pbx-rec-chip", "pbx-shot")
	chip.removeAttribute("data-finishing")
	chip.setAttribute("role", "group")
	chip.setAttribute("aria-label", tr("Voice message, {time}").replace("{time}", time))
	if (file.id != null) chip.dataset.voice = String(file.id)
	else delete chip.dataset.voice
	chip.dataset.ms = String(file.voice_ms)
	if (face.dataset.drawn === time) return
	face.dataset.drawn = time
	// (Play holds what is left to hear: its figures all as wide, and a voice message never past 9:59, it never changes
	// size.)
	const play = part("pbx-voice-play", "play", tr("Play"))
	const left = part("pbx-voice-time", "left")
	left.setAttribute("aria-hidden", "true")
	left.textContent = time
	play.append(left)
	face.replaceChildren(play)
	type.removeAttribute("data-type")
	const line = (cls) => {
		const bars = element("span", `pbx-voice-line ${cls}`)
		for (const height of barHeights(Math.round(seconds))) {
			const bar = element("span")
			bar.style.height = `${Math.round(height * 100)}%`
			bars.append(bar)
		}
		return bars
	}
	const bars = part("pbx-voice-bars", "bars")
	bars.setAttribute("role", "slider")
	bars.setAttribute("aria-label", tr("Position in the voice message"))
	bars.setAttribute("aria-valuemin", "0")
	bars.setAttribute("aria-valuemax", String(Math.round(seconds)))
	bars.setAttribute("aria-valuenow", "0")
	bars.append(line("faint"), line("full"))
	const existingSpeed = type.querySelector('[data-part="speed"]')
	const speed = existingSpeed || part("pbx-voice-speed", "speed", tr("Playback speed"))
	if (!existingSpeed) speed.textContent = "1×"
	const existingText = type.querySelector('[data-part="text"]')
	const text = existingText || part("pbx-voice-text", "text", tr("Transcript"))
	if (!existingText) {
		text.setAttribute("aria-haspopup", "dialog")
		text.append(icon("subtitles"))
	}
	if (chip.hasAttribute("data-previewed")) text.setAttribute("aria-expanded", "true")
	type.replaceChildren(bars, speed, text)
}

// Draws the voice message being recorded, where it goes in the text: the same element as the voice message it will
// be, as wide, in the record colour. Where play will be, a red pill with a white dot blinking where play's glyph will
// be and its time so far (`voice_label`, set as it runs) where what is left to hear will be; then its 28 bars, moving;
// its speed, locked (dimmed); and its transcript's button, whose menu shows what is heard so far (`heard`, as it grows).
// No ×: picked (a click), Delete throws it away, as any file; the record button stops it (it then becomes the voice
// message, in its place). Once stopped, it waits a moment for its voice message (`finishing`).
function drawRecording(chip, face, type, file) {
	chip.classList.add("pbx-rec-chip")
	chip.classList.remove("pbx-voice", "pbx-shot")
	delete chip.dataset.voice
	delete chip.dataset.ms
	chip.toggleAttribute("data-finishing", !!file.finishing)
	const time = typeof file.voice_label === "string" && file.voice_label ? file.voice_label : "0:00"
	chip.setAttribute("role", "group")
	chip.setAttribute("aria-label", tr("Recording {time}").replace("{time}", time))
	type.removeAttribute("data-type")
	if (face.dataset.drawn !== "recording") {
		face.dataset.drawn = "recording"
		const clock = element("span", "pbx-rec-clock")
		clock.append(element("span", "pbx-rec-dot"), part("pbx-rec-time", "time"))
		face.replaceChildren(clock)
		const bars = element("span", "pbx-voice-bars pbx-rec-bars")
		bars.setAttribute("aria-hidden", "true")
		const line = element("span", "pbx-voice-line")
		barHeights(7).forEach((height, i) => {
			const bar = element("span")
			bar.style.height = `${Math.round(height * 100)}%`
			// (Each its own pace and phase, as a voice's are: never a wave marching across.)
			bar.style.animationDuration = `${(0.7 + ((i * 37) % 11) / 20).toFixed(2)}s`
			bar.style.animationDelay = `${(-((i * 53) % 17) / 17).toFixed(2)}s`
			line.append(bar)
		})
		bars.append(line)
		// (Its speed, locked while it records (dimmed, see prompt.css): the transcript's button stands where it will be.)
		const speed = element("span", "pbx-voice-speed pbx-rec-speed")
		speed.setAttribute("aria-hidden", "true")
		speed.textContent = "1×"
		const text = part("pbx-voice-text", "text", tr("Transcript"))
		text.setAttribute("aria-haspopup", "dialog")
		text.append(icon("subtitles"))
		type.replaceChildren(bars, speed, text)
	}
	const shown = face.querySelector(".pbx-rec-time")
	if (shown && shown.textContent !== time) shown.textContent = time
}

// Draws the preview of a file: its name and size above, then the picture, or a card with its icon and type. `placed`
// is called once a picture is in, since its size moves the preview. A voice message's shows its transcript under its
// header ("Voice message" and its length, a pill of glass the menu's whole width that blurs what passes under it): it
// scrolls edge to edge of the menu (styled in Polybius's styles.css, `.voice-said`, as a sent
// message's, `attachments::voice_said_html`); and, with `correct` (still in the box, its transcript made), the
// transcript is corrected right there: typed into (Enter starts a new line, for paragraphs), kept when it loses focus
// or on ⌘/Ctrl+Enter, put back on Escape.
function drawPreview(preview, file, placed, correct) {
	if (isVoice(file) || isRecording(file)) {
		const transcript = typeof file.transcript === "string" ? file.transcript.trim() : ""
		// (Until its transcript is made, what was heard as it was recorded, if anything: never corrected, it is not
		// the transcript yet.)
		const heard = typeof file.heard === "string" ? file.heard.trim() : ""
		const text = transcript || heard || tr("No transcript yet.")
		const empty = !transcript && !heard
		const labelText = isRecording(file) ? tr("Recording") : tr("Voice message")
		const lengthText = isRecording(file) ? file.voice_label || "0:00" : clockText(file.voice_ms / 1000)

		// Update the open voice transcript menu in place whenever it is already mounted so live chunks and the final
		// timestamped transcript never rebuild the scroll container or jump the reader's scroll position.
		const existingScroll = preview.querySelector(".voice-said-scroll")
		const existingSaid = preview.querySelector(".voice-said-text")
		const existingHead = preview.querySelector(".voice-said-head")
		if (existingScroll && existingSaid && existingHead) {
			const atBottom = existingScroll.scrollTop + existingScroll.clientHeight >= existingScroll.scrollHeight - 10
			const savedScroll = existingScroll.scrollTop
			const editing = document.activeElement === existingSaid && existingSaid.hasAttribute("data-editable")
			if (!editing) {
				if (existingSaid.textContent !== text) existingSaid.textContent = text
				existingSaid.dataset.shown = transcript
				existingSaid.toggleAttribute("data-none", empty)
				existingSaid.classList.toggle("faint", empty)
				if (correct && transcript) {
					if (!existingSaid.hasAttribute("data-editable")) {
						existingSaid.contentEditable = "plaintext-only"
						if (existingSaid.contentEditable !== "plaintext-only") existingSaid.contentEditable = "true"
						existingSaid.spellcheck = true
						existingSaid.setAttribute("data-editable", "")
						existingSaid.setAttribute("role", "textbox")
						existingSaid.setAttribute("aria-multiline", "true")
						existingSaid.setAttribute("aria-label", tr("Transcript"))
					}
				} else if (existingSaid.hasAttribute("data-editable")) {
					existingSaid.removeAttribute("contenteditable")
					existingSaid.removeAttribute("data-editable")
					existingSaid.removeAttribute("role")
					existingSaid.removeAttribute("aria-multiline")
					existingSaid.removeAttribute("aria-label")
				}
			}
			const headLabel = existingHead.firstElementChild
			const headLength = existingHead.querySelector(".voice-said-length")
			if (headLabel && headLabel.textContent !== labelText) headLabel.textContent = labelText
			if (headLength && headLength.textContent !== lengthText) headLength.textContent = lengthText
			if (atBottom) existingScroll.scrollTop = existingScroll.scrollHeight
			else existingScroll.scrollTop = savedScroll
			return
		}

		const box = element("div", "voice-said")
		const scroll = element("div", "voice-said-scroll")
		const said = element("p", "voice-said-text")
		said.textContent = text
		said.dataset.shown = transcript
		said.toggleAttribute("data-none", empty)
		if (empty) said.classList.add("faint")
		if (correct && transcript) {
			said.contentEditable = "plaintext-only"
			if (said.contentEditable !== "plaintext-only") said.contentEditable = "true"
			said.spellcheck = true
			said.setAttribute("data-editable", "")
			said.setAttribute("role", "textbox")
			said.setAttribute("aria-multiline", "true")
			said.setAttribute("aria-label", tr("Transcript"))
		}
		scroll.append(said)
		const head = element("div", "voice-said-head")
		const label = element("span")
		label.textContent = labelText
		const length = element("span", "voice-said-length")
		length.textContent = lengthText
		head.append(label, length)
		box.append(scroll, head)
		preview.replaceChildren(box)
		return
	}
	const name = element("div", "pbx-preview-name")
	const label = element("span")
	label.textContent = typeof file.name === "string" && file.name ? file.name : tr("File")
	name.append(label)
	const size = formatSize(file.size)
	if (size) {
		const weight = element("span", "pbx-preview-size")
		weight.textContent = size
		name.append(weight)
	}
	let body
	if (isImage(file) && typeof file.url === "string" && file.url) {
		body = element("img", "pbx-preview-picture")
		body.alt = ""
		body.draggable = false
		body.addEventListener("load", placed, {once: true})
		body.src = file.url
	} else {
		body = element("div", "pbx-preview-card")
		const type = element("span", "pbx-preview-type")
		type.textContent = typeOf(file)
		body.append(icon(iconFor(file)), type)
	}
	preview.replaceChildren(name, body)
}

// ====================================================================================================================
// The text on screen: drawing a tree, reading the editor back as text and files, and turning offsets in the text into
// places in the editor and back. A chip is one character. An anchor is none: a span holding one zero-width space,
// which gives the caret a place in text beside a chip where the text has none (before a chip that starts a line or
// follows another, after one that ends the text), so that it shows there and what is typed lands there.
// ====================================================================================================================

// Draws a tree into `parent`. The chips drawn before (`previous`, by file) are kept, each used once; `cache` gets those
// drawn now.
function buildTree(nodes, parent, cache, previous) {
	let plain = ""
	const flush = () => {
		if (plain) parent.append(plain)
		plain = ""
	}
	for (const node of nodes) {
		if (typeof node === "string") {
			plain += node
			continue
		}
		flush()
		if (node.chip) {
			let chip = previous.get(node.chip)
			if (!chip || cache.has(node.chip)) chip = makeChip(node.chip)
			else drawChip(chip, node.chip)
			chip.classList.toggle("pbx-lead", !!node.lead)
			cache.set(node.chip, chip)
			parent.append(chip)
		} else if (node.anchor) {
			const anchor = element("span", "pbx-anchor")
			anchor.append(ANCHOR)
			parent.append(anchor)
		} else if (node.tail) {
			const line = element("br")
			line.setAttribute("data-pbx-tail", "")
			parent.append(line)
		} else {
			const part = element(node.tag, node.cls)
			if (node.href) part.setAttribute("data-href", node.href)
			buildTree(node.kids, part, cache, previous)
			parent.append(part)
		}
	}
	flush()
}

// Whether a character of a text node is no character of the text: an OBJECT character outside a chip (dragged in, say)
// belongs to no file, and an anchor's own character is only a place.
const dropped = (item, char) => char === OBJECT || (item.anchor && char === ANCHOR)

// A text node's characters that are the text's.
function keptOf(item, raw) {
	if (!raw.includes(OBJECT) && !(item.anchor && raw.includes(ANCHOR))) return raw
	let kept = ""
	for (const char of raw) if (!dropped(item, char)) kept += char
	return kept
}

// Where, in a text node, the character `kept` of its own text is (past what is dropped before it), or its end.
function rawIndex(item, kept) {
	const raw = item.raw
	let seen = 0
	for (let i = 0; i < raw.length; i++) {
		if (dropped(item, raw[i])) continue
		if (seen === kept) return i
		seen++
	}
	return raw.length
}

const keptLength = (item, offset) => keptOf(item, item.raw.slice(0, offset)).length

const before = (node) => ({node: node.parentNode, offset: Array.prototype.indexOf.call(node.parentNode.childNodes, node)})
const after = (node) => {
	const point = before(node)
	point.offset++
	return point
}

const isText = (node) => node.nodeType === Node.TEXT_NODE

// Whether a DOM position is in text the browser types into: a text node of the editor's own, not a chip's.
const inOwnText = (node) => !!node && isText(node) && !node.parentElement?.closest(".pbx-chip")

// The editor's text and files as shown, and where each piece of it sits.
function scanEditor(editor) {
	const items = []
	const files = []
	let text = ""
	const visit = (parent, anchor) => {
		for (let node = parent.firstChild; node; node = node.nextSibling) {
			if (isText(node)) {
				const item = {kind: "text", node, from: text.length, len: 0, raw: node.data, anchor}
				const kept = keptOf(item, node.data)
				item.len = kept.length
				items.push(item)
				text += kept
			} else if (node.nodeType !== Node.ELEMENT_NODE) continue
			else if (node.classList.contains("pbx-chip")) {
				if (!node[FILE]) continue
				items.push({kind: "chip", node, from: text.length, len: 1})
				files.push(node[FILE])
				text += OBJECT
			} else if (node.classList.contains("pbx-anchor")) visit(node, true)
			else if (node.tagName === "BR") {
				if (node.hasAttribute("data-pbx-tail")) items.push({kind: "tail", node, from: text.length, len: 0})
				else {
					items.push({kind: "br", node, from: text.length, len: 1})
					text += "\n"
				}
			} else {
				// A block the browser made: it starts a line.
				if (/^(DIV|P)$/.test(node.tagName) && !node.classList.contains("pbx-block") && text && !text.endsWith("\n")) {
					items.push({kind: "break", node, from: text.length, len: 1})
					text += "\n"
				}
				visit(node, anchor)
			}
		}
	}
	visit(editor, false)
	// A line break the browser leaves at the very end holds an empty editor open; it is no line.
	const last = items[items.length - 1]
	if (last && last.kind === "br") {
		last.kind = "tail"
		last.len = 0
		text = text.slice(0, -1)
	}
	return {text, files, items}
}

// A DOM position as a character offset.
function offsetIn(editor, state, node, offset) {
	if (node !== editor && !editor.contains(node)) return state.text.length
	const chip = (node.nodeType === Node.ELEMENT_NODE ? node : node.parentElement)?.closest(".pbx-chip")
	if (chip && editor.contains(chip)) {
		const item = state.items.find((candidate) => candidate.node === chip)
		if (item) return item.from + (node === chip && offset === 0 ? 0 : 1)
	}
	if (isText(node)) {
		const item = state.items.find((candidate) => candidate.node === node)
		if (item) return item.from + keptLength(item, offset)
	}
	const child = node.childNodes[offset] ?? null
	if (child) {
		for (const item of state.items) {
			if (item.node === child || child.contains(item.node)) return item.from
			if (child.compareDocumentPosition(item.node) & Node.DOCUMENT_POSITION_FOLLOWING) return item.from
		}
		return state.text.length
	}
	let end = null
	for (const item of state.items) {
		if (node.contains(item.node)) end = item.from + item.len
		else if (node.compareDocumentPosition(item.node) & Node.DOCUMENT_POSITION_FOLLOWING) return end ?? item.from
	}
	return end ?? state.text.length
}

// A character offset as a DOM position, in text wherever there is text to hold it, so that what is typed lands where
// the caret shows: beside a chip, at the start of its anchor, else at the end of the text just before it or the start
// of the text just after it; right after a line feed, at the start of the next line; never inside a chip.
function pointIn(editor, state, offset) {
	const {items, text} = state
	const chipAfter = text[offset] === OBJECT
	const chipBefore = offset > 0 && text[offset - 1] === OBJECT
	if (chipAfter || chipBefore) {
		const anchor = items.find((item) => item.kind === "text" && item.anchor && item.len === 0 && item.from === offset)
		if (anchor) return {node: anchor.node, offset: 0}
		const touching = chipAfter
			? items.find((item) => item.kind === "text" && item.len > 0 && item.from + item.len === offset)
			: items.find((item) => item.kind === "text" && item.len > 0 && item.from === offset)
		if (touching) return {node: touching.node, offset: rawIndex(touching, offset - touching.from)}
		const chip = items.find((item) => item.kind === "chip" && item.from === (chipAfter ? offset : offset - 1))
		if (chip) return chipAfter ? before(chip.node) : after(chip.node)
	}
	const afterBreak = offset > 0 && text[offset - 1] === "\n"
	let chosen = null
	for (const item of items) {
		if (item.from > offset) break
		let point = null
		if (item.kind === "text") {
			if (item.len > 0 && offset <= item.from + item.len) point = {node: item.node, offset: rawIndex(item, offset - item.from)}
		} else if (item.kind === "tail") {
			if (offset === item.from) point = before(item.node)
		} else if (item.kind === "break") {
			if (offset === item.from) point = before(item.node)
			else if (offset === item.from + 1) point = {node: item.node, offset: 0}
		} else if (offset === item.from) point = before(item.node)
		else if (offset === item.from + 1) point = after(item.node)
		if (!point) continue
		if (!afterBreak) return point
		chosen = point
	}
	return chosen ?? {node: editor, offset: offset === 0 ? 0 : editor.childNodes.length}
}

// ====================================================================================================================
// Moving through the text: where the caret goes by one character, one word or one line of the text. A chip is one
// character and a word of its own.
// ====================================================================================================================

const APPLE = /Mac|iPhone|iPad|iPod/.test(navigator.userAgentData?.platform || navigator.platform || "")
const graphemes = typeof Intl.Segmenter === "function" ? new Intl.Segmenter(undefined, {granularity: "grapheme"}) : null

const words = typeof Intl.Segmenter === "function" ? new Intl.Segmenter(undefined, {granularity: "word"}) : null

// The word of `text` at `offset` (the one it is in, else the one it touches), as [start, end): empty where there is
// none (spaces, punctuation).
function wordAround(text, offset) {
	const at = Math.max(0, Math.min(offset, text.length))
	if (words) {
		let touching = null
		for (const {segment, index, isWordLike} of words.segment(text)) {
			if (!isWordLike) continue
			const end = index + segment.length
			if (index <= at && at < end) return [index, end]
			if (end === at) touching = [index, end]
			if (index > at) break
		}
		return touching ?? [at, at]
	}
	const letter = /[\p{L}\p{N}\p{M}_'’-]/u
	let start = at
	let end = at
	while (start > 0 && letter.test(text[start - 1])) start--
	while (end < text.length && letter.test(text[end])) end++
	return [start, end]
}

// The offset one character after `offset` (a letter with its accents, an emoji, a chip).
function nextStop(text, offset) {
	if (offset >= text.length) return text.length
	if (text[offset] === OBJECT) return offset + 1
	if (graphemes) {
		const segment = graphemes.segment(text).containing(offset)
		if (segment) return segment.index + segment.segment.length
	}
	const code = text.charCodeAt(offset)
	return offset + (code >= 0xd800 && code <= 0xdbff && offset + 1 < text.length ? 2 : 1)
}

// The offset one character before `offset`.
function previousStop(text, offset) {
	if (offset <= 0) return 0
	if (text[offset - 1] === OBJECT) return offset - 1
	if (graphemes) {
		const segment = graphemes.segment(text).containing(offset - 1)
		// (An accent typed right after a chip makes one character with it for the browser; the chip stays one.)
		if (segment) return text[segment.index] === OBJECT && segment.index < offset - 1 ? segment.index + 1 : segment.index
	}
	const code = text.charCodeAt(offset - 1)
	return offset - (code >= 0xdc00 && code <= 0xdfff && offset >= 2 ? 2 : 1)
}

const WORD_CHAR = /[\p{L}\p{N}\p{M}_]/u
const charKind = (char) => (char === OBJECT ? "file" : /\s/.test(char) ? "space" : WORD_CHAR.test(char) ? "word" : "mark")

// Where a move by one word backward lands: past spaces and line feeds, then past one word (letters and digits, or a
// run of other marks, or one chip).
function wordBefore(text, offset) {
	let at = offset
	while (at > 0 && charKind(text[at - 1]) === "space") at--
	if (at === 0) return 0
	const kind = charKind(text[at - 1])
	if (kind === "file") return at - 1
	while (at > 0 && charKind(text[at - 1]) === kind) at--
	return at
}

// Where a move by one word forward lands: at the end of the next word on Apple's systems, at the start of the word
// after it elsewhere.
function wordAfter(text, offset, toEnd = APPLE) {
	let at = offset
	const pass = () => {
		const kind = charKind(text[at])
		if (kind === "file") at++
		else while (at < text.length && charKind(text[at]) === kind) at++
	}
	if (toEnd) {
		while (at < text.length && charKind(text[at]) === "space") at++
		if (at < text.length) pass()
		return at
	}
	if (at < text.length && charKind(text[at]) !== "space") pass()
	while (at < text.length && charKind(text[at]) === "space") at++
	return at
}

const lineStartOf = (text, offset) => (offset > 0 ? text.lastIndexOf("\n", offset - 1) + 1 : 0)
function lineEndOf(text, offset) {
	const end = text.indexOf("\n", offset)
	return end < 0 ? text.length : end
}

// ====================================================================================================================
// The text's blurred echo past the box's edges (the bands).
// ====================================================================================================================

function cssNumber(style, name, fallback) {
	const value = parseFloat(style.getPropertyValue(name))
	return Number.isFinite(value) ? value : fallback
}

// ====================================================================================================================
// A box.
// ====================================================================================================================

function mount(host, options) {
	options = options && typeof options === "object" ? options : {}
	const labels = {...defaultLabels(), ...(options.labels && typeof options.labels === "object" ? options.labels : {})}
	const placeholderText = typeof options.placeholder === "string" ? options.placeholder : ""
	const EDITABLE = PLAIN_ONLY ? "plaintext-only" : "true"

	const notify = (name, ...args) => {
		const callback = options[name]
		if (typeof callback !== "function") return
		try {
			callback(...args)
		} catch (error) {
			console.error(error)
		}
	}
	// Whether a voice message's transcript may be corrected here: in the box, before it is sent, once it is uploaded
	// (and the host corrects transcripts).
	const mayCorrect = (file) => isVoice(file) && file.id != null && !file.pending && typeof options.onCorrect === "function"
	// A voice message's chip, pressed: the host plays or pauses it (once it is uploaded).
	const play = (file) => {
		if (file && file.id != null) notify("onPlay", copyFile(file))
	}

	// ---- The parts -------------------------------------------------------------------------------------------------

	const root = element("div", "pbx")
	if (options.look === "bubble") root.setAttribute("data-look", "bubble")
	if (options.tools === false) root.setAttribute("data-tools", "none")
	// Unseen (yet able to take focus) until its stylesheet is in.
	root.style.opacity = "0"
	const glass = element("div", "pbx-glass")
	const editor = element("div", "pbx-editor")
	const placeholder = element("div", "pbx-placeholder")
	// Single-pass `blur.js` edge bands (same method as the stage): siblings of `.pbx-layer`, shown only on an edge with
	// hidden scrolled text (`data-more-above` / `data-more-below`).
	const blurTop = element("div", "pbx-blur pbx-blur-top fog-band")
	blurTop.setAttribute("data-blur", "to top")
	const blurBottom = element("div", "pbx-blur pbx-blur-bottom fog-band")
	blurBottom.setAttribute("data-blur", "to bottom")
	const caret = element("div", "pbx-caret")
	// Attach and record, side by side (in the bubble look, record at the end, in the send button's place while there is
	// nothing to send); while a voice message is recorded, its pill (pause, resume) takes the record button's place,
	// beside attach, and the send button shows (the recording is something to send).
	const bubble = options.look === "bubble"
	const takesFiles = options.tools !== false
	const tools = element("div", "pbx-tools")
	const attachButton = roundButton("pbx-attach", labels.attach, "add")
	// The record button says the record key, as this device has it (`recordKey`, `stopKey`: none on a phone).
	const withKey = (label, key) => (typeof key === "string" && key ? `${label} (${key})` : label)
	const recordButton = roundButton("pbx-record", withKey(labels.record, labels.recordKey), "microphone")
	const recording = element("button", "pbx-rec")
	const recordingGlyph = element("span", "pbx-rec-glyph")
	const recordingTime = element("span", "pbx-rec-time")
	const send = roundButton("pbx-send", labels.send, typeof options.submitIcon === "string" ? options.submitIcon : "arrow-up")
	const mentions = element("div", "pbx-mentions")
	const preview = element("div", "pbx-preview")
	// In a conversation, on a touch screen, a thin bar under the text sends while there is something to send and
	// Polybius's keyboard is not up (its own bar sends then): swiped up, or tapped twice. There is no send button.
	const sendBar = element("div", "pbx-sendbar")
	sendBar.setAttribute("role", "button")
	sendBar.setAttribute("aria-label", labels.send)
	sendBar.append(element("span", "pbx-sendbar-line"))

	placeholder.textContent = placeholderText
	for (const decoration of [placeholder, blurTop, blurBottom, caret]) decoration.setAttribute("aria-hidden", "true")
	for (const band of [blurTop, blurBottom]) band.inert = true
	recording.type = "button"
	recording.hidden = true
	recording.append(recordingGlyph, recordingTime)
	tools.append(attachButton, ...(bubble ? [] : [recordButton]), recording)
	send.setAttribute("aria-disabled", "true")
	mentions.id = `pbx-parties-${++boxesMounted}`
	mentions.setAttribute("role", "listbox")
	mentions.setAttribute("aria-label", labels.parties)
	mentions.hidden = true
	preview.setAttribute("role", "tooltip")
	preview.setAttribute("aria-hidden", "true")
	preview.hidden = true

	editor.contentEditable = EDITABLE
	editor.setAttribute("role", "textbox")
	editor.setAttribute("aria-multiline", "true")
	editor.setAttribute("aria-label", placeholderText || tr("Message"))
	editor.setAttribute("aria-placeholder", placeholderText)
	editor.setAttribute("autocapitalize", "sentences")
	editor.setAttribute("enterkeyhint", touchTyping() ? "enter" : "send")
	editor.setAttribute("aria-autocomplete", "list")
	editor.spellcheck = true

	// The text and what is drawn over it, apart from the glass and cut at the box's edges (prompt.css's `.pbx-layer`);
	// past them, the bands show the text's blurred echo, never the conversation passing behind.
	const layer = element("div", "pbx-layer")
	layer.append(editor, placeholder, caret)
	// The suggested words: thin pills of glass above the box (`offerSuggestion`), outside the text's layer, so the text
	// is never laid out again for them.
	const suggestRow = element("div", "pbx-suggest")
	suggestRow.setAttribute("role", "group")
	suggestRow.setAttribute("aria-label", tr("Suggestions"))
	suggestRow.hidden = true
	// What a screen reader is told of them as they come: the words, the likeliest first, and how to take them (the
	// pills themselves are left out of the keyboard's order: Tab takes the likeliest).
	const suggestSaid = element("div", "pbx-said")
	suggestSaid.setAttribute("aria-live", "polite")
	const sendBarPull = element("div", "pbx-sendbar-pull")
	sendBarPull.setAttribute("aria-hidden", "true")
	sendBarPull.hidden = true
	root.append(
		glass,
		layer,
		blurTop,
		blurBottom,
		tools,
		...(bubble ? [recordButton] : []),
		send,
		...(bubble && takesFiles ? [sendBar, sendBarPull] : [])
	)
	root.toggleAttribute("data-touch", touchTyping())
	root.append(suggestRow, suggestSaid, mentions, preview)

	// ---- State -----------------------------------------------------------------------------------------------------

	let model = {text: "", files: []}
	let history = []
	let at = 0
	let lastKind = null
	let lastTime = 0
	let remembered = null // the last selection in the editor, as character offsets {start, end, backward}
	let composing = false
	let disabled = false
	let recordingState = "idle"
	let lifting = false
	let liftTimer = 0
	let pendingKind = null
	let pendingBefore = null
	let swallowEnter = false
	let swallowTimer = 0
	let lastPointer = "mouse"
	let chipCache = new Map()
	let destroyed = false
	let parties = [] // who may be mentioned, ready for matching (prepareParty)
	let mention = null // the mention being written while its list shows: {start, end, query}, start at its @
	let offered = [] // the parties the list shows
	let chosen = 0 // the row selected in it
	let dismissed = -1 // where the @ is whose list Escape closed, so it stays closed while the caret is in that word
	let previewed = null // the chip whose preview shows
	let previewedFile = null // the file it was drawn for
	let previewTimer = 0 // a mouse resting on a chip: the preview shows when it runs
	let touch = null // a finger on a chip: {chip, x, y, shown, part} (shown: its preview showed as the finger came down)
	let recordingFile = null // the voice message being recorded, in the text: while it records, and until it is in
	let finishTimer = 0 // a recording stopped: how long its chip waits for its voice message
	let pointerHeld = false // a mouse button or a finger is down on the text: the browser is placing the caret

	let caretFrame = 0
	let caretFollow = false
	let caretReveal = false // the system's caret (a touch screen's own keyboard) to be brought into view at the next frame
	let caretSeen = null // the sizes the caret was last placed against, as it read them: the box's and its text's
	let caretShown = false
	let caretX = 0
	let caretY = 0
	let typingTimer = 0
	let preferUpper = false // after End: a wrapped line's end, not the next line's start
	let clickY = null // after a click: the line nearest to it
	let breath = "a"
	let drawsCaret = false // Polybius's own keyboard types here: the box draws its caret on a touch screen too
	let scrollEdge = null // how far inside the editor's edges the caret is kept (its padding, read once)
	let barPullFadeTimer = 0
	let barPullHideTimer = 0
	const cleanups = []
	const listen = (target, type, handler, capture = false) => {
		target.addEventListener(type, handler, capture)
		cleanups.push(() => target.removeEventListener(type, handler, capture))
	}

	const focused = () => document.activeElement === editor
	const clamp = (value, low, high) => Math.min(Math.max(value, low), high)
	const collapsed = (offset) => ({start: offset, end: offset, backward: false})
	const atEnd = () => collapsed(model.text.length)

	// ---- Reading the screen ----------------------------------------------------------------------------------------

	const scan = () => scanEditor(editor)
	const offsetOf = (state, node, offset) => offsetIn(editor, state, node, offset)
	const pointAt = (state, offset) => pointIn(editor, state, offset)

	// The DOM position under a point of the screen, if it is in the text.
	function pointFromScreen(x, y) {
		let point = null
		if (document.caretPositionFromPoint) {
			const position = document.caretPositionFromPoint(x, y)
			if (position) point = {node: position.offsetNode, offset: position.offset}
		} else if (document.caretRangeFromPoint) {
			const range = document.caretRangeFromPoint(x, y)
			if (range) point = {node: range.startContainer, offset: range.startOffset}
		}
		return point && point.node && (point.node === editor || editor.contains(point.node)) ? point : null
	}

	function selectionInEditor() {
		const selection = getSelection()
		if (!selection || !selection.rangeCount) return null
		const {anchorNode, focusNode} = selection
		if (!anchorNode || !focusNode) return null
		if (!(anchorNode === editor || editor.contains(anchorNode)) || !(focusNode === editor || editor.contains(focusNode)))
			return null
		return selection
	}

	function readSelection(state = scan()) {
		const selection = selectionInEditor()
		if (!selection) return null
		const anchor = offsetOf(state, selection.anchorNode, selection.anchorOffset)
		const focus = offsetOf(state, selection.focusNode, selection.focusOffset)
		return {start: Math.min(anchor, focus), end: Math.max(anchor, focus), backward: focus < anchor}
	}

	function writeSelection(range, state = scan()) {
		const selection = getSelection()
		if (!selection) return
		const length = state.text.length
		const anchor = pointAt(state, clamp(range.backward ? range.end : range.start, 0, length))
		const focus = pointAt(state, clamp(range.backward ? range.start : range.end, 0, length))
		try {
			selection.setBaseAndExtent(anchor.node, anchor.offset, focus.node, focus.offset)
		} catch {}
	}

	// What is written now, the word an input method is still composing included.
	function current() {
		if (!composing) return model
		const state = scan()
		return {text: state.text, files: state.files}
	}

	function adoptScreen() {
		const state = scan()
		model = {text: state.text, files: state.files}
	}

	// ---- Drawing ---------------------------------------------------------------------------------------------------

	// Draws the content. Unless `force`, the screen is replaced only when it would look different, which leaves the
	// browser's caret, spelling marks and keyboard suggestions alone while typing inside a word. `range` is the selection
	// to put back (by default the one there is).
	function render(force, range) {
		if (lifting) endLift()
		const tree = layoutOf(model.text, model.files)
		if (!force && treePrint(tree) === domPrint(editor)) {
			refresh()
			return
		}
		const hasFocus = focused()
		const keep = range !== undefined ? range : hasFocus ? readSelection() : null
		const fragment = document.createDocumentFragment()
		const cache = new Map()
		buildTree(tree, fragment, cache, chipCache)
		chipCache = cache
		editor.replaceChildren(fragment)
		if (keep && hasFocus) writeSelection(keep)
		refresh()
	}

	function refresh() {
		placeholder.toggleAttribute("data-shown", editor.textContent.length === 0 && !lifting)
		markOverflow()
		updateReady()
		markSelectedChips()
		refreshPreview()
		scheduleCaret(false)
	}

	// Something to send: words or files, or a voice message being recorded here (sent with them); never one recorded on
	// another device, which is sent from there.
	function canSend() {
		if (disabled) return false
		if (recordingState === "elsewhere") return getContent().text.trim() !== ""
		return current().text.trim() !== "" || recordingState !== "idle"
	}

	function updateReady() {
		const ready = canSend()
		root.toggleAttribute("data-ready", ready)
		send.setAttribute("aria-disabled", String(!ready))
		// (Polybius's keyboard puts Shift on again if the text now starts a sentence: sent, or put back.)
		if (drawsCaret) ownKeyboard()?.changed?.(keyboardHooks)
	}

	function markSelectedChips() {
		if (!editor.querySelector(".pbx-chip")) return
		const state = scan()
		const range = readSelection(state)
		for (const item of state.items) {
			if (item.kind !== "chip") continue
			item.node.toggleAttribute("data-sel", !!range && item.from >= range.start && item.from < range.end)
		}
	}

	function emit() {
		// A voice message recording whose chip left the text (deleted, cut, however) is thrown away: it stops, for good.
		if (recordingFile && !recordingFile.finishing && !recordingFile.elsewhere && recordingState !== "idle" && !model.files.includes(recordingFile)) {
			const file = recordingFile
			recordingFile = null
			clearTimeout(finishTimer)
			file.thrownAway = true
			notify("onDiscard")
		}
		notify("onChange", getContent())
		suggestionFollows()
	}

	// ---- History ---------------------------------------------------------------------------------------------------

	function snapshot(before) {
		const range = (focused() && readSelection()) || remembered || atEnd()
		return {text: model.text, files: model.files.slice(), range, before: before ?? range}
	}

	function resetHistory() {
		history = [{text: model.text, files: model.files.slice(), range: atEnd(), before: atEnd()}]
		at = 0
		lastKind = null
	}

	// Typing (or deleting) runs on as one step until a pause of 600 ms or another kind of edit; every other edit is a
	// step of its own, and the first, empty state is never merged into.
	function record(kind, before) {
		const now = Date.now()
		const entry = snapshot(before)
		history.length = at + 1
		if ((kind === "type" || kind === "delete") && kind === lastKind && now - lastTime < 600 && at > 0) {
			entry.before = history[at].before
			history[at] = entry
		} else {
			history.push(entry)
			at = history.length - 1
		}
		lastKind = kind
		lastTime = now
	}

	function restore(entry, range) {
		lastKind = null
		model = withoutThrownAway({text: entry.text, files: entry.files.slice()})
		remembered = range
		render(true, range)
		emit()
	}

	// A step of the history without the voice messages thrown away while they recorded: undone, they never come back.
	function withoutThrownAway(step) {
		if (!step.files.some((file) => file && file.thrownAway)) return step
		let text = ""
		const files = []
		for (let i = 0, seen = -1; i < step.text.length; i++) {
			if (step.text[i] === OBJECT) {
				const file = step.files[++seen]
				if (file && file.thrownAway) continue
				files.push(file)
			}
			text += step.text[i]
		}
		return {text, files}
	}

	function undo() {
		if (disabled || at === 0) return
		const undone = history[at]
		at--
		restore(history[at], undone.before)
	}

	function redo() {
		if (disabled || at >= history.length - 1) return
		at++
		restore(history[at], history[at].range)
	}

	// ---- Editing ---------------------------------------------------------------------------------------------------

	// Replaces [start, end) of the text with `text` and its files, as one edit of the given kind. `range` is where the
	// selection goes after it: by default, right after what was put in.
	function edit(start, end, text, files, kind, range) {
		if (composing) adoptScreen()
		const before = (focused() && !lifting && readSelection()) || remembered || collapsed(start)
		const prior = model.text
		start = clamp(start, 0, prior.length)
		end = clamp(end, start, prior.length)
		const nextFiles = model.files.slice()
		nextFiles.splice(countObjects(prior, 0, start), countObjects(prior, start, end), ...files)
		model = {text: prior.slice(0, start) + text + prior.slice(end), files: nextFiles}
		const after = range ?? collapsed(start + text.length)
		remembered = after
		if (files.length || !typeInPlace(prior, start, end, text, after)) render(true, after)
		record(kind, before)
		if (kind === "paste" || kind === "newline") closeFence(prior)
		emit()
	}

	// After the browser changed the text: take it in, draw it if it should look different, remember the step.
	function takeIn(kind) {
		const state = scan()
		const range = readSelection(state)
		const prior = model.text
		const same =
			state.text === prior &&
			state.files.length === model.files.length &&
			state.files.every((file, index) => file === model.files[index])
		model = {text: state.text, files: state.files}
		if (range) remembered = range
		render(false, range || undefined)
		if (same) return
		record(kind, pendingBefore)
		pendingBefore = null
		if (kind === "type") closeFence(prior)
		emit()
	}

	// A bare opening fence just made the last line, with the caret at the very end: the block gets its closing fence and
	// an empty line below it, the caret staying after the opening backticks.
	function closeFence(prior) {
		const text = model.text
		const lastLine = text.slice(text.lastIndexOf("\n") + 1)
		if (!BARE_FENCE.test(lastLine) || lastLine === prior.slice(prior.lastIndexOf("\n") + 1)) return
		const kinds = classify(text.split("\n"))
		if (kinds[kinds.length - 1] !== "open") return
		const range = focused() ? readSelection() : remembered
		if (!range || range.start !== range.end || range.end !== text.length) return
		const files = model.files.slice()
		model = {text: `${text}\n\`\`\`\n`, files}
		const caretRange = collapsed(text.length)
		remembered = caretRange
		render(true, caretRange)
		record("fence", caretRange)
	}

	// Puts plain text in place of [start, end) of `prior` right in the text node of the screen that holds it, as the
	// browser's own typing does, when the content's drawing would then be the same (no mark, line or chip changes:
	// else it is drawn again, as ever). Drawing the whole content again at every key (Polybius's own keyboard, which
	// types through `edit`) was slow on a phone, and iOS lost track of its caret. Whether it did.
	function typeInPlace(prior, start, end, text, range) {
		if (lifting || composing || !focused() || text.includes("\n") || text.includes(OBJECT)) return false
		const state = scan()
		if (state.text !== prior) return false
		const item = state.items.find((candidate) => candidate.kind === "text" && candidate.from <= start && end <= candidate.from + candidate.len)
		if (!item) return false
		const node = item.node
		const was = node.data
		const from = rawIndex(item, start - item.from)
		const to = rawIndex(item, end - item.from)
		node.data = was.slice(0, from) + text + was.slice(to)
		if (treePrint(layoutOf(model.text, model.files)) !== domPrint(editor)) {
			node.data = was
			return false
		}
		// Right after what was put in, in that node (the usual end of an edit); else where the edit says.
		const past = from + text.length
		if (range.start === range.end && range.end === start + text.length) {
			try {
				getSelection()?.setBaseAndExtent(node, past, node, past)
			} catch {}
		} else writeSelection(range)
		refresh()
		return true
	}

	function selectionOrRemembered() {
		return (!lifting && focused() && readSelection()) || remembered || atEnd()
	}

	// Where what is typed goes: in place of the selection, or after a voice message picked alone, never over it
	// (`voicePicked`).
	function typingRange() {
		const picked = voicePicked()
		return picked ? afterVoice(picked) : selectionOrRemembered()
	}

	function insertNewline() {
		if (disabled) return
		const range = typingRange()
		edit(range.start, range.end, "\n", [], "newline")
	}

	function insertPlain(text, kind) {
		const clean = text.replace(/\r\n?/g, "\n").split(OBJECT).join("")
		if (!clean) return
		const range = typingRange()
		edit(range.start, range.end, clean, [], kind)
	}

	// Where a deletion of the given kind from `offset` reaches, worked out on the text, or null to leave it to the browser.
	function deletionSpan(state, type, offset) {
		const text = state.text
		switch (type) {
			case "deleteContentBackward":
				return [previousStop(text, offset), offset]
			case "deleteContentForward":
				return [offset, nextStop(text, offset)]
			case "deleteWordBackward":
				return [wordBefore(text, offset), offset]
			case "deleteWordForward":
				return [offset, wordAfter(text, offset)]
			case "deleteSoftLineBackward":
				return [screenLineEdge(state, offset, false, preferUpper), offset]
			case "deleteSoftLineForward":
				return [offset, screenLineEdge(state, offset, true, preferUpper)]
			case "deleteHardLineBackward":
				return [lineStartOf(text, offset), offset]
			case "deleteHardLineForward":
				return [offset, lineEndOf(text, offset)]
			default:
				return null
		}
	}

	// A deletion the browser would get wrong is done here, on the text: one that touches a chip, and one from a place that
	// is no text of the editor's own (an anchor, a place between elements), where the browser would delete only the
	// anchor's invisible character, or nothing. A file goes only once picked (clicked or tapped, which selects it, its
	// outline showing: `pickChip`), or within a selection: from a caret beside it, a deletion of a character does nothing
	// (the caret stays on its side), and one reaching further (a word, a line) deletes the text on the caret's side of it
	// and keeps it.
	// Whether it did it.
	function deleteWithChips(event, type) {
		const state = scan()
		const range = readSelection(state)
		if (!range) return false
		const text = state.text
		let start = range.start
		let end = range.end
		if (start === end) {
			const node = selectionInEditor()?.focusNode
			const besideChip = text[start - 1] === OBJECT || text[start] === OBJECT
			const placeOnly = besideChip && (!inOwnText(node) || !!node.parentElement?.closest(".pbx-anchor"))
			const backward = type.endsWith("Backward")
			// A file stands as a block of characters that a key cannot delete: from beside it, Backspace (or Delete)
			// does nothing, and the caret stays where it is, never jumping to its other side.
			if (type === "deleteContentBackward" && text[start - 1] === OBJECT) {
				event.preventDefault()
				return true
			}
			if (type === "deleteContentForward" && text[end] === OBJECT) {
				event.preventDefault()
				return true
			}
			// Nothing before the text's start, or after its end, to delete: the browser would otherwise put an empty
			// line there.
			if ((backward && start === 0) || (!backward && end === text.length)) {
				event.preventDefault()
				return true
			}
			// A deletion reaching further (a word, a line) stops at the first file on its way: it deletes the text on
			// the caret's side of it, never what lies beyond.
			const caret = start
			const stopAtChip = ([a, b]) =>
				backward ? [Math.max(a, text.lastIndexOf(OBJECT, caret - 1) + 1), b] : [a, Math.min(b, chipFrom(text, caret))]
			if (placeOnly) {
				const span = deletionSpan(state, type, start)
				if (!span) return false
				event.preventDefault()
				const [a, b] = stopAtChip(span)
				if (a < b) edit(a, b, "", [], "delete", collapsed(a))
				return true
			}
			const target = event.getTargetRanges ? event.getTargetRanges()[0] : null
			if (target) {
				const a = offsetOf(state, target.startContainer, target.startOffset)
				const b = offsetOf(state, target.endContainer, target.endOffset)
				start = Math.min(a, b)
				end = Math.max(a, b)
			}
			if (start === end || !text.slice(start, end).includes(OBJECT)) return false
			event.preventDefault()
			const [a, b] = stopAtChip([start, end])
			if (a < b) edit(a, b, "", [], "delete", collapsed(a))
			return true
		}
		if (!text.slice(start, end).includes(OBJECT)) return false
		event.preventDefault()
		edit(start, end, "", [], "delete", collapsed(start))
		return true
	}

	// Where the first file at or after `offset` stands in `text` (its end, if none).
	function chipFrom(text, offset) {
		const at = text.indexOf(OBJECT, offset)
		return at < 0 ? text.length : at
	}

	// The caret moved there, nothing deleted.
	function stepTo(range) {
		remembered = range
		writeSelection(range)
		refresh()
	}

	// A file clicked or tapped is picked: selected alone, its outline showing (`data-sel`), so that Delete or Backspace
	// takes it away.
	function pickChip(chip) {
		const state = scan()
		const item = state.items.find((candidate) => candidate.kind === "chip" && candidate.node === chip)
		if (!item) return
		const range = {start: item.from, end: item.from + 1, backward: false}
		remembered = range
		if (!focused() && lastPointer === "mouse") editor.focus({preventScroll: true})
		if (focused()) writeSelection(range, state)
		refresh()
	}

	// Whether what is typed now lands where the caret shows if the browser types it: over no chip, and beside one only
	// from text of the editor's own (from elsewhere, the browser may put it on the chip's other side).
	function typesInPlace() {
		const selection = selectionInEditor()
		if (!selection) return true
		const state = scan()
		const range = readSelection(state)
		if (!range) return true
		if (range.start !== range.end) return !state.text.slice(range.start, range.end).includes(OBJECT)
		if (inOwnText(selection.focusNode)) return true
		return state.text[range.start] !== OBJECT && state.text[range.start - 1] !== OBJECT
	}

	// Moves the caret (with Shift, the selection's moving end) on a line holding a file, by a character, a word, a line on
	// screen or the whole text, a file being one character: browsers skip the place on one side of a file, or reach the
	// start of a line it starts only through its anchor's invisible character. Elsewhere the browser moves it as it
	// always does. Whether it moved it.
	function moveCaret(event, wasUpper) {
		if (disabled) return false
		const key = event.key
		const forward = key === "ArrowRight" || key === "ArrowDown" || key === "End"
		const sideways = key === "ArrowLeft" || key === "ArrowRight"
		const edge = key === "Home" || key === "End"
		const {ctrlKey: ctrl, metaKey: meta, altKey: alt} = event
		const only = (modifier) => modifier && [ctrl, meta, alt].filter(Boolean).length === 1
		const none = !ctrl && !meta && !alt
		let how = null
		if (sideways && none) how = "character"
		else if (sideways && only(APPLE ? alt : ctrl)) how = "word"
		else if ((edge && none) || (sideways && APPLE && only(meta))) how = "line"
		else if ((edge && !APPLE && only(ctrl)) || ((key === "ArrowUp" || key === "ArrowDown") && APPLE && only(meta))) how = "text"
		if (!how) return false
		const state = scan()
		const range = readSelection(state)
		if (!range) return false
		const text = state.text
		const focus = range.backward ? range.start : range.end
		const anchor = range.backward ? range.end : range.start
		let target
		if (how === "text") target = forward ? text.length : 0
		else if (how === "line") target = screenLineEdge(state, focus, forward, wasUpper)
		else if (how === "word") target = forward ? wordAfter(text, focus) : wordBefore(text, focus)
		else if (!event.shiftKey && range.start !== range.end) target = forward ? range.end : range.start
		else target = forward ? nextStop(text, focus) : previousStop(text, focus)
		const low = lineStartOf(text, Math.min(range.start, target))
		const high = lineEndOf(text, Math.max(range.end, target))
		if (!text.slice(low, high).includes(OBJECT)) return false
		event.preventDefault()
		const next = event.shiftKey
			? {start: Math.min(anchor, target), end: Math.max(anchor, target), backward: target < anchor}
			: collapsed(target)
		preferUpper = how === "line" && forward
		writeSelection(next, state)
		remembered = next
		scheduleCaret(true)
		return true
	}

	// A caret the browser left where there is no text (between elements, or on a chip clicked beside) goes into the text
	// at the same place, where what is typed lands.
	function settleCaret() {
		if (pointerHeld || composing || lifting || disabled || !focused()) return
		const selection = selectionInEditor()
		if (!selection || !selection.isCollapsed || inOwnText(selection.focusNode)) return
		const state = scan()
		const point = pointAt(state, offsetOf(state, selection.focusNode, selection.focusOffset))
		if (!isText(point.node)) return
		try {
			selection.setBaseAndExtent(point.node, point.offset, point.node, point.offset)
		} catch {}
	}

	function caretInCode() {
		const range = readSelection()
		if (!range) return false
		const text = current().text
		const line = countLineFeeds(text, range.start)
		const kind = classify(text.split("\n"))[line]
		return kind === "open" || kind === "code"
	}

	function countLineFeeds(text, to) {
		let count = 0
		for (let i = 0; i < to; i++) if (text.charCodeAt(i) === 10) count++
		return count
	}

	function submit() {
		if (!canSend()) return
		const content = getContent()
		const kept = content.text.trim()
		// (Where the recording is, counted in the text as sent: without the spaces trimmed at its start.)
		if (content.voiceAt != null) {
			const dropped = [...content.text].length - [...content.text.trimStart()].length
			content.voiceAt = clamp(content.voiceAt - dropped, 0, [...kept].length)
		}
		content.text = kept
		notify("onSubmit", content)
	}

	// ---- Sending: the text lifts away ------------------------------------------------------------------------------

	function endLift() {
		if (!lifting) return
		lifting = false
		clearTimeout(liftTimer)
		liftTimer = 0
		editor.classList.remove("pbx-lifting")
	}

	// ---- Mentions: the list of parties over the box ----------------------------------------------------------------

	// The mention the caret is writing, if any: an @ starting a word (not in an address like a@b, nor in code), then
	// a handle's characters up to the caret. {start, end, query}: from the @ to the end of the word, and what is written
	// between the @ and the caret.
	function mentionAtCaret() {
		if (disabled || lifting || !focused()) return null
		const state = scan()
		const range = readSelection(state)
		if (!range || range.start !== range.end) return null
		const text = state.text
		const caret = range.end
		let from = caret
		while (from > 0 && HANDLE_CHAR.test(text[from - 1])) from--
		const at = from - 1
		if (at < 0 || text[at] !== "@" || (at > 0 && BEFORE_MENTION.test(text[at - 1])) || inCode(text, at)) return null
		let end = caret
		while (end < text.length && HANDLE_CHAR.test(text[end])) end++
		return {start: at, end, query: text.slice(from, caret)}
	}

	// Shows, narrows or hides the list as the text and the caret change. Only typing opens it (the caret put into a
	// mention already written leaves it closed); moving the caret out of the word, or a word nobody matches, closes it.
	function updateMentions(typed) {
		if (destroyed) return
		const found = mentionAtCaret()
		if (!found) {
			dismissed = -1
			return hideMentions()
		}
		if (found.start === dismissed || (mentions.hidden && !typed)) return hideMentions()
		const list = rankParties(parties, found.query)
		if (!list.length) return hideMentions()
		const same =
			!mentions.hidden &&
			mention?.start === found.start &&
			list.length === offered.length &&
			list.every((party, index) => party === offered[index])
		mention = found
		if (!same) {
			offered = list
			chosen = 0
			mentions.replaceChildren(...list.map(partyRow))
			mentions.scrollTop = 0
		}
		if (mentions.hidden) {
			mentions.hidden = false
			root.setAttribute("data-mentions", "")
			editor.setAttribute("aria-controls", mentions.id)
		}
		placeMentions()
		markChosen(true)
	}

	function hideMentions() {
		mention = null
		if (mentions.hidden) return
		mentions.hidden = true
		mentions.replaceChildren()
		offered = []
		root.removeAttribute("data-mentions")
		editor.removeAttribute("aria-controls")
		editor.removeAttribute("aria-activedescendant")
	}

	// A row of the list: the party's face, name, handle and role.
	function partyRow(party, index) {
		const row = element("div", "pbx-party")
		row.id = `${mentions.id}-${index}`
		row.dataset.index = String(index)
		row.setAttribute("role", "option")
		const face = element("span", "pbx-face")
		face.setAttribute("aria-hidden", "true")
		if (typeof party.picture === "string" && party.picture) {
			const picture = element("img")
			picture.alt = ""
			picture.draggable = false
			picture.src = party.picture
			face.append(picture)
		} else if (party.agent) {
			face.setAttribute("data-agent", "")
			face.append(icon("stars-minimalistic"))
		} else {
			face.dataset.tone = String(clamp(Math.trunc(Number(party.tone) || 0), 0, 2))
			face.append(icon("user-rounded"))
		}
		const who = element("span", "pbx-party-who")
		const name = element("span", "pbx-party-name")
		name.textContent = party.name
		const handle = element("span", "pbx-party-handle")
		handle.textContent = `@${party.username}`
		who.append(name, handle)
		row.append(face, who)
		if (typeof party.role === "string" && party.role) {
			const role = element("span", "pbx-party-role")
			role.textContent = party.role
			row.append(role)
		}
		return row
	}

	// Marks the row selected (and, if `reveal`, scrolls the list so it is in full view).
	function markChosen(reveal) {
		const rows = mentions.children
		for (let index = 0; index < rows.length; index++) rows[index].setAttribute("aria-selected", String(index === chosen))
		const row = rows[chosen]
		if (!row) return
		editor.setAttribute("aria-activedescendant", row.id)
		if (!reveal) return
		const edge = parseFloat(getComputedStyle(mentions).paddingTop) || 0
		const top = row.offsetTop - edge
		const bottom = row.offsetTop + row.offsetHeight + edge
		if (top < mentions.scrollTop) mentions.scrollTop = top
		else if (bottom > mentions.scrollTop + mentions.clientHeight) mentions.scrollTop = bottom - mentions.clientHeight
	}

	function moveChosen(step) {
		if (!offered.length) return
		chosen = (chosen + step + offered.length) % offered.length
		markChosen(true)
	}

	// The list stands over the box with its faces under the @, as far as the box's width allows.
	function placeMentions() {
		if (mentions.hidden || !mention) return
		const box = root.getBoundingClientRect()
		const at = charBox(scan(), mention.start)
		const room = Math.max(0, box.width - mentions.offsetWidth)
		const left = at ? clamp(at.left - box.left - cssNumber(getComputedStyle(root), "--pbx-s", 10), 0, room) : 0
		mentions.style.left = `${Math.round(left)}px`
	}

	// Writes the party chosen in place of the mention being written: `@username` and a space (the one already after the
	// word, if there is one), the caret after it. One step to undo.
	function chooseMention(index) {
		const party = offered[index]
		const target = mention
		if (!party || !target || disabled) return
		hideMentions()
		if (!focused()) editor.focus({preventScroll: true})
		const handle = `@${party.username}`
		const spaced = current().text[target.end] === " "
		edit(target.start, target.end, spaced ? handle : `${handle} `, [], "mention", collapsed(target.start + handle.length + 1))
	}

	// ---- Chips: the preview of a file, on hover (a mouse resting on it) or a tap -----------------------------------

	function findMatchingChip(file) {
		if (!file) return null
		const id = file.id != null ? String(file.id) : null
		const key = file.key != null ? String(file.key) : null
		for (const chip of editor.querySelectorAll(".pbx-chip")) {
			const candidate = chip[FILE]
			if (!candidate) continue
			if (candidate === file) return chip
			if (id && candidate.id != null && String(candidate.id) === id) return chip
			if (key && candidate.key != null && String(candidate.key) === key) return chip
		}
		if (isRecording(file)) {
			return editor.querySelector(".pbx-rec-chip") || null
		}
		return null
	}

	function showPreview(chip) {
		clearTimeout(previewTimer)
		if (destroyed || !editor.contains(chip) || !chip[FILE]) return
		if (previewed && previewed !== chip) {
			previewed.removeAttribute("data-previewed")
			previewed.querySelector('[data-part="text"]')?.removeAttribute("aria-expanded")
		}
		previewed = chip
		previewedFile = chip[FILE]
		chip.setAttribute("data-previewed", "")
		chip.querySelector('[data-part="text"]')?.setAttribute("aria-expanded", "true")
		// (A voice message's is a menu, pressed into: its transcript scrolls, and may be corrected.)
		preview.toggleAttribute("data-menu", isVoice(previewedFile) || isRecording(previewedFile))
		drawPreview(preview, previewedFile, placePreview, mayCorrect(previewedFile))
		preview.hidden = false
		placePreview()
	}

	// What was typed into a voice message's transcript, in its menu, handed to the host to keep (unchanged or
	// emptied, nothing: emptied, it says what it said again).
	function keepTranscript(said) {
		const file = previewedFile
		if (!file || !mayCorrect(file)) return
		const was = typeof file.transcript === "string" ? file.transcript.trim() : ""
		// (Its lines as they show: a field that is not plain text only makes a line of each new line's element.)
		const now = linesOf(said).trim()
		if (!now) said.textContent = was
		if (!now || now === was) return
		const corrected = copyFile(file)
		corrected.transcript = now
		notify("onCorrect", corrected)
	}

	// Selects the word of `said` (a transcript being corrected) under the point (x, y) of the screen, and only it, its
	// field focused: whether there was a word there.
	function selectWordAt(said, x, y) {
		let node = null
		let at = 0
		if (document.caretPositionFromPoint) {
			const position = document.caretPositionFromPoint(x, y)
			if (position) [node, at] = [position.offsetNode, position.offset]
		} else if (document.caretRangeFromPoint) {
			const range = document.caretRangeFromPoint(x, y)
			if (range) [node, at] = [range.startContainer, range.startOffset]
		}
		if (!node || node.nodeType !== 3 || !said.contains(node)) return false
		const [from, to] = wordAround(node.data, at)
		if (from === to) return false
		if (document.activeElement !== said) said.focus({preventScroll: true})
		try {
			getSelection()?.setBaseAndExtent(node, from, node, to)
		} catch {
			return false
		}
		return true
	}

	// The text of a transcript being corrected, its new lines kept, however the browser made them.
	function linesOf(said) {
		const text = typeof said.innerText === "string" ? said.innerText : said.textContent
		return text.replace(/\r\n?/g, "\n").replace(/\u00a0/g, " ")
	}

	// What a transcript being corrected in its menu grew by (`was` the text the menu showed, the new one starting
	// with it), put at its end, what is typed kept.
	function growTranscript(said, patch) {
		const was = said.dataset.shown ?? ""
		const now = typeof patch.transcript === "string" ? patch.transcript.trim() : ""
		if (!now || !now.startsWith(was) || now === was) return
		said.dataset.shown = now
		said.append(document.createTextNode(`${was ? " " : ""}${now.slice(was.length).trim()}`))
	}

	function hidePreview() {
		clearTimeout(previewTimer)
		previewTimer = 0
		if (!previewed) return
		// (A transcript being corrected is kept as the menu closes: a press elsewhere closes it before it loses focus.)
		const editing = document.activeElement
		if (editing && preview.contains(editing) && editing.hasAttribute?.("data-editable")) keepTranscript(editing)
		previewed.removeAttribute("data-previewed")
		previewed.querySelector('[data-part="text"]')?.removeAttribute("aria-expanded")
		previewed = null
		previewedFile = null
		preview.hidden = true
		preview.replaceChildren()
	}

	// After a change: if a chip was rebuilt (e.g. setContent/upload/transcript update), rebind to the replacement chip
	// for the same file so an open voice transcript window stays open in place; only close if the file is truly gone.
	function refreshPreview() {
		if (!previewed) return
		if (!editor.contains(previewed)) {
			const match = findMatchingChip(previewedFile)
			if (match) {
				showPreview(match)
				return
			}
			hidePreview()
		} else if (previewed[FILE] !== previewedFile) {
			showPreview(previewed)
		}
	}

	// The preview stands right over its chip's line (over the box's top when the chip is scrolled above it), centred
	// on the chip, as far as the box's width allows: in a box of several lines, never far above the chip.
	function placePreview() {
		if (!previewed || preview.hidden) return
		const box = root.getBoundingClientRect()
		const chip = previewed.getBoundingClientRect()
		const room = Math.max(0, box.width - preview.offsetWidth)
		const left = clamp(chip.left + chip.width / 2 - box.left - preview.offsetWidth / 2, 0, room)
		const top = clamp(chip.top, box.top, box.bottom)
		preview.style.left = `${Math.round(left)}px`
		preview.style.bottom = `${Math.round(box.bottom - top + PREVIEW_GAP)}px`
	}


	// ---- The caret, on devices with a mouse ------------------------------------------------------------------------

	// The caret's work, done once a frame whatever asked for it (a key, the selection, the keyboard, a click): where it
	// is (`caretSpot`), the text scrolled to it when asked (`follow`, or `reveal` for the system's caret), and the drawn
	// caret placed there. Each of these reads the page's layout: asked twice in a frame, it is still done once.
	function scheduleCaret(follow, reveal = false) {
		if (follow) caretFollow = true
		if (reveal) caretReveal = true
		if (caretFrame || destroyed) return
		caretFrame = requestAnimationFrame(() => {
			caretFrame = 0
			const keep = caretFollow
			const show = caretReveal
			caretFollow = false
			caretReveal = false
			placeCaret(keep, show)
		})
	}

	function hideCaret() {
		if (!caretShown) return
		caretShown = false
		caret.removeAttribute("data-shown")
	}

	function breatheAgain() {
		breath = breath === "a" ? "b" : "a"
		caret.setAttribute("data-breath", breath)
	}

	function markTyping() {
		caret.setAttribute("data-typing", "")
		clearTimeout(typingTimer)
		typingTimer = setTimeout(() => {
			caret.removeAttribute("data-typing")
			breatheAgain()
		}, 600)
	}

	// The boxes of the character at `index` of a text item, as the browser measures them.
	function charRects(item, index) {
		let start = rawIndex(item, index - item.from)
		let end = start + 1
		const code = item.raw.charCodeAt(start)
		if (code >= 0xd800 && code <= 0xdbff) end++
		else if (code >= 0xdc00 && code <= 0xdfff && start > 0) start--
		const range = document.createRange()
		range.setStart(item.node, start)
		range.setEnd(item.node, Math.min(end, item.raw.length))
		return Array.from(range.getClientRects())
	}

	// The box of the character at `index`, or null.
	function charBox(state, index) {
		for (const item of state.items) {
			if (item.kind !== "text" || index < item.from || index >= item.from + item.len) continue
			const rects = charRects(item, index)
			const box = rects[rects.length - 1]
			return box && box.height > 0 ? box : null
		}
		return null
	}

	// The box of what shows the character at `index` (a chip, or the character's own), or null.
	function shownBox(state, index) {
		if (state.text[index] !== OBJECT) return charBox(state, index)
		const item = state.items.find((candidate) => candidate.kind === "chip" && candidate.from === index)
		const box = item?.node.getBoundingClientRect()
		return box && box.height > 0 ? box : null
	}

	const lineHeight = () => {
		const style = getComputedStyle(editor)
		return parseFloat(style.lineHeight) || 1.5 * (parseFloat(style.fontSize) || 16)
	}

	// Where the empty line the caret at `offset` is on shows: {x, middle}, or null. A place just after a line feed is
	// also the end of the line before, and browsers measure it as either, or both, or (for a line feed) not at all. So
	// the boxes measured around it are sorted: the line is the first below the line feed that ends the line before.
	// Failing any box, it is counted, in lines, from the nearest character that shows.
	function emptyLineSpot(state, offset) {
		const text = state.text
		const boxes = []
		const take = (rects) => {
			for (const rect of rects) if (rect.height > 0) boxes.push(rect)
		}
		const point = pointAt(state, offset)
		try {
			const range = document.createRange()
			range.setStart(point.node, point.offset)
			range.collapse(true)
			take(range.getClientRects())
		} catch {}
		const touching = boxes.length
		for (const item of state.items) {
			if (item.kind === "tail" && item.from === offset) take([item.node.getBoundingClientRect()])
			else if (item.kind === "text" && text[offset] === "\n" && offset >= item.from && offset < item.from + item.len)
				take(charRects(item, offset))
		}
		const above = offset > 0 ? charBox(state, offset - 1) : null
		let best = null
		if (above) {
			for (const box of boxes) if (box.top + box.height / 2 > above.bottom && (!best || box.top < best.top)) best = box
		} else if (offset === 0) {
			for (const box of boxes) if (!best || box.top < best.top) best = box
		} else {
			// (Without the line before to go by: of the boxes at the place itself, the lower.)
			boxes.slice(0, touching).forEach((box) => {
				if (!best || box.top > best.top) best = box
			})
			if (!best && boxes.length > touching) best = boxes[touching]
		}
		if (best) return {x: best.left, middle: best.top + best.height / 2}

		let previous = offset - 1
		while (previous >= 0 && text[previous] === "\n") previous--
		let next = offset
		while (next < text.length && text[next] === "\n") next++
		const from = previous >= 0 ? shownBox(state, previous) : null
		const to = !from && next < text.length ? shownBox(state, next) : null
		if (!from && !to) return null
		const lines = from ? offset - 1 - previous : offset - next
		const anchor = from || to
		const holder = (isText(point.node) ? point.node.parentElement : point.node)?.closest(".pbx-block") || editor
		const view = holder.getBoundingClientRect()
		const style = getComputedStyle(holder)
		const pitch = parseFloat(style.lineHeight) || lineHeight()
		const x = view.left + (parseFloat(style.borderLeftWidth) || 0) + (parseFloat(style.paddingLeft) || 0)
		return {x, middle: anchor.top + anchor.height / 2 + lines * pitch}
	}

	// Where the caret at `offset` shows: {x, top, height} in the viewport. Where a line wraps, the offset ends one line
	// and starts the next: `upper` chooses the first.
	function caretSpot(state, offset, upper = preferUpper) {
		const text = state.text
		const fontSize = parseFloat(getComputedStyle(editor).fontSize) || 16
		const tall = 1.2 * fontSize
		const previous = text[offset - 1]
		const next = text[offset]

		// Beside a chip: in the middle of its margin, centred on it.
		if (previous === OBJECT || next === OBJECT) {
			const from = previous === OBJECT ? offset - 1 : offset
			const item = state.items.find((candidate) => candidate.kind === "chip" && candidate.from === from)
			if (item) {
				const box = item.node.getBoundingClientRect()
				const style = getComputedStyle(item.node)
				// A character on one side, the chip on the other, on another line (a voice message standing on its own
				// line below the text, a file wrapped to the next line, words wrapped below a chip): the caret stands
				// beside that character, on its line, where the typing goes (`pointIn` puts the caret in the text on
				// either side of a chip). On one line when the character's middle is within the chip's line, its
				// margins included, as a line box holds them.
				const beforeChip = next === OBJECT && previous !== OBJECT && previous !== undefined && previous !== "\n"
				const afterChip = previous === OBJECT && next !== OBJECT && next !== undefined && next !== "\n"
				const character = beforeChip ? charBox(state, offset - 1) : afterChip ? charBox(state, offset) : null
				if (character) {
					const middle = character.top + character.height / 2
					const lineTop = box.top - (parseFloat(style.marginTop) || 0)
					const lineBottom = box.bottom + (parseFloat(style.marginBottom) || 0)
					if (middle < lineTop || middle > lineBottom) {
						return {x: beforeChip ? character.right : character.left, top: character.top, height: character.height}
					}
				}
				// Beside a file taller than a line (a picture, a page, a square: in the text's flow, its top on its line's
				// top, the words beside it on that first line): the caret stands on that first line, not halfway down its
				// side.
				if (box.height > lineHeight() * 1.5) {
					const margin = previous === OBJECT ? parseFloat(style.marginRight) || 0 : 0
					const x = previous === OBJECT ? box.right + margin / 2 : box.left
					const lineTop = box.top - (parseFloat(style.marginTop) || 0)
					return {x, top: lineTop + lineHeight() / 2 - tall / 2, height: tall}
				}
				const margin = parseFloat(style.marginLeft) || 0
				const x = previous === OBJECT ? box.right + margin / 2 : box.left - margin / 2
				return {x, top: box.top + box.height / 2 - tall / 2, height: tall}
			}
		}

		const left = previous !== undefined && previous !== "\n" ? charBox(state, offset - 1) : null
		const right = next !== undefined && next !== "\n" ? charBox(state, offset) : null
		if (left && right) {
			const middle = (box) => box.top + box.height / 2
			const sameLine = Math.abs(middle(left) - middle(right)) < Math.min(left.height, right.height) / 2
			let onUpper = sameLine
			if (!sameLine) {
				if (upper) onUpper = true
				else if (clickY !== null) onUpper = Math.abs(clickY - middle(left)) < Math.abs(clickY - middle(right))
				else onUpper = false
			}
			return onUpper
				? {x: left.right, top: left.top, height: left.height}
				: {x: right.left, top: right.top, height: right.height}
		}
		if (left) return {x: left.right, top: left.top, height: left.height}
		if (right) return {x: right.left, top: right.top, height: right.height}

		// An empty line: at its start, centred in it.
		const empty = text ? emptyLineSpot(state, offset) : null
		if (empty) return {x: empty.x, top: empty.middle - tall / 2, height: tall}

		// The empty editor: the content box's top-left.
		const view = editor.getBoundingClientRect()
		const style = getComputedStyle(editor)
		const x = view.left + editor.clientLeft + parseFloat(style.paddingLeft)
		const top = view.top + editor.clientTop + parseFloat(style.paddingTop) - editor.scrollTop
		return {x, top: top + lineHeight() / 2 - tall / 2, height: tall}
	}

	// The start or the end of the line on screen that the caret at `offset` is on (a wrapped line's part), within its line
	// of text.
	function screenLineEdge(state, offset, forward, upper) {
		const text = state.text
		const start = lineStartOf(text, offset)
		const end = lineEndOf(text, offset)
		const spot = caretSpot(state, offset, upper)
		const middle = spot.top + spot.height / 2
		const reach = lineHeight() / 2
		const onLine = (index) => {
			const box = shownBox(state, index)
			return !box || Math.abs(box.top + box.height / 2 - middle) < reach
		}
		if (forward) {
			for (let index = offset; index < end; index++) if (!onLine(index)) return index
			return end
		}
		for (let index = offset - 1; index >= start; index--) if (!onLine(index)) return index + 1
		return start
	}

	// Whether the text is longer than the box shows, and which edges have hidden scrolled text beyond them: each active
	// edge shows its single-pass `blur.js` band and soft edge fade (prompt.css).
	function markOverflow() {
		const overflows = editor.scrollHeight > editor.clientHeight + 1
		const moreAbove = overflows && editor.scrollTop > 1
		const moreBelow = overflows && editor.scrollTop + editor.clientHeight < editor.scrollHeight - 1
		if (overflows !== root.hasAttribute("data-overflows")) scrollEdge = null
		root.toggleAttribute("data-overflows", overflows)
		root.toggleAttribute("data-more-above", moreAbove)
		root.toggleAttribute("data-more-below", moreBelow)
	}

	// Scrolls the text just enough that the caret is in full view, inside the box, clear of the blurred edges when
	// scrolling. Whether it scrolled.
	function keepInView(spot) {
		if (editor.scrollHeight <= editor.clientHeight) return false
		const view = editor.getBoundingClientRect()
		// (Read once: a style read at every frame of typing made the browser work out the page's styles again.)
		if (scrollEdge === null) {
			const pad = parseFloat(getComputedStyle(editor).paddingTop) || 10
			scrollEdge = root.hasAttribute("data-overflows") ? Math.max(pad, 28) : pad
		}
		const edge = scrollEdge
		let delta = 0
		if (spot.top < view.top + edge) delta = spot.top - (view.top + edge)
		else if (spot.top + spot.height > view.bottom - edge) delta = spot.top + spot.height - (view.bottom - edge)
		if (Math.abs(delta) < 0.5) return false
		const before = editor.scrollTop
		editor.scrollTop += delta
		if (editor.scrollTop !== before) {
			markOverflow()
			return true
		}
		return false
	}

	// Places the drawn caret where the selection is (scrolling the text to it first with `follow`), or hides it where the
	// box draws none; with `reveal`, brings the system's caret into view where the box draws none (a touch screen's own
	// keyboard), as the browser does for its own typing.
	function placeCaret(follow, reveal = false) {
		if (destroyed) return
		caretSeen = null
		if (lifting || !focused()) return hideCaret()
		const drawn = !(isTouch() && !drawsCaret)
		const selection = selectionInEditor()
		if (!selection || (drawn && !selection.isCollapsed && !reveal) || (!drawn && !reveal)) return hideCaret()
		const state = scan()
		const offset = offsetOf(state, selection.focusNode, selection.focusOffset)
		let spot = caretSpot(state, offset)
		// (A selection draws no caret, nor does a box that draws none: `reveal` still brings the selection's moving end
		// into view, as the browser does.)
		if (!drawn || !selection.isCollapsed) {
			keepInView(spot)
			return hideCaret()
		}
		if ((follow || reveal) && keepInView(spot)) spot = caretSpot(state, offset)
		const view = editor.getBoundingClientRect()
		if (spot.top < view.top - 1 || spot.top + spot.height > view.bottom + 1) return hideCaret()
		const box = root.getBoundingClientRect()
		caretSeen = {root: [box.width, box.height], editor: [view.width, view.height]}
		// Never past the text's own sides: a space where a line wraps hangs past the right one (and a browser may
		// measure it there), and the caret after it went out of the box, out of sight.
		const inner = view.left + (editor.clientLeft || 0)
		const x = clamp(spot.x, inner, inner + (editor.clientWidth || Infinity)) - box.left - 1
		const y = spot.top - box.top
		const glide = caretShown && Math.abs(x - caretX) <= 40 && Math.abs(y - caretY) <= 2
		caret.style.transition = glide ? "transform 0.09s cubic-bezier(0.16, 1, 0.3, 1)" : "none"
		caret.style.transform = `translate(${x}px, ${y}px)`
		caret.style.height = `${spot.height}px`
		if (!caretShown || x !== caretX || y !== caretY) breatheAgain()
		caretX = x
		caretY = y
		if (!caretShown) {
			caretShown = true
			caret.setAttribute("data-shown", "")
		}
	}

	// ---- Polybius's own keyboard (keyboard.js), on a touch screen with no keyboard plugged in ---------------------

	const ownKeyboard = () => window.polybiusKeyboard
	const keyboardWanted = () => !disabled && !!ownKeyboard()?.wanted?.()

	// The system's keyboard stays down while Polybius's types (only the attribute changes: the box works as ever, a
	// keyboard plugged in included).
	function applyInputMode() {
		if (destroyed) return
		const own = keyboardWanted()
		if (own) editor.setAttribute("inputmode", "none")
		else editor.removeAttribute("inputmode")
		// With it, the box draws its caret, as with a mouse (styles in prompt.css): it follows what the keyboard types
		// frame by frame, where the system's (iOS's, which this keyboard never calls up) could stay behind, on a line
		// below the text. And it marks no spelling (the box's own suggested words still show, above it).
		drawsCaret = own
		editor.spellcheck = !own
		root.toggleAttribute("data-own-keyboard", own)
		// (A keyboard plugged in, or no longer: Enter and the send bar follow.)
		root.toggleAttribute("data-touch", touchTyping())
		editor.setAttribute("enterkeyhint", touchTyping() ? "enter" : "send")
		if (own && focused()) ownKeyboard().show(keyboardHooks)
		scheduleCaret(false)
	}

	// Scrolls the text so the caret is in view, as the browser does for its own typing, at the next frame (with the
	// caret's other work, see `scheduleCaret`).
	function revealCaret() {
		scheduleCaret(false, true)
	}

	// After the keyboard changed the text: the list of parties follows, the caret stays in view.
	function typed() {
		updateMentions(true)
		// (The drawn caret, placed at the next frame, scrolls the text to it itself.)
		if (drawsCaret) scheduleCaret(true)
		else revealCaret()
	}

	const keyboardHooks = {
		root,
		editor,
		// The text around the caret (the selection's ends), and whether the caret is in a block of code.
		text() {
			const {text} = current()
			const range = typingRange()
			return {before: text.slice(0, range.start), after: text.slice(range.end), code: caretInCode()}
		},
		// Writes `text` in place of the selection, as typing does (one step to undo for a run of it); after a voice
		// message picked alone, never over it (`typingRange`).
		insert(text) {
			if (disabled) return
			markTyping()
			if (!afterTakenWord(text)) insertPlain(text, "type")
			typed()
		},
		// Deletes the selection, else the character (or, `byWord`, the word) before the caret, stopping at any file
		// beside it (a file goes only once picked, or within a selection, as on a computer: `deleteWithChips`).
		backspace(byWord) {
			if (disabled) return
			steppedPast = null
			markTyping()
			const text = current().text
			const range = selectionOrRemembered()
			if (range.start !== range.end) edit(range.start, range.end, "", [], "delete", collapsed(range.start))
			else if (range.start > 0 && text[range.start - 1] !== OBJECT) {
				const raw = byWord ? wordBefore(text, range.start) : previousStop(text, range.start)
				const from = Math.max(raw, text.lastIndexOf(OBJECT, range.start - 1) + 1)
				if (from < range.start) edit(from, range.start, "", [], "delete", collapsed(from))
			}
			typed()
		},
		// A new line, as Enter on a touch screen; with the list of parties showing, the one chosen.
		enter() {
			if (disabled) return
			if (!mentions.hidden) chooseMention(chosen)
			else insertNewline()
			revealCaret()
		},
		// A tab, typed; with the list of parties showing, the one chosen, and with suggested words showing, the
		// likeliest taken, as Tab does.
		tab() {
			if (disabled) return
			if (!mentions.hidden) {
				chooseMention(chosen)
				revealCaret()
				return
			}
			if (pillsShown()) {
				takeSuggestion(0)
				revealCaret()
				return
			}
			markTyping()
			insertPlain("\t", "type")
			typed()
		},
		// Writes `text` in place of `before` characters before the selection, the selection, and `after` after it,
		// stopping at any file beside the range so a word correction never reaches into a chip.
		replace(before, after, text) {
			if (disabled) return
			steppedPast = null
			const textNow = current().text
			const range = typingRange()
			const floor = range.start > 0 ? textNow.lastIndexOf(OBJECT, range.start - 1) + 1 : 0
			const from = Math.max(floor, range.start - before)
			const to = Math.min(chipFrom(textNow, range.end), range.end + after)
			edit(from, to, text, [], "type")
			typed()
		},
		// Moves the caret by `steps` characters (back if negative). Whether it moved.
		move(steps) {
			steppedPast = null
			const text = current().text
			const range = selectionOrRemembered()
			// (A selection, a voice message picked say, first collapses to the side moved to, as the arrows do.)
			let offset = steps < 0 ? range.start : range.end
			for (let step = range.start === range.end ? 0 : 1; step < Math.abs(steps); step++) offset = steps < 0 ? previousStop(text, offset) : nextStop(text, offset)
			if (offset === range.start && offset === range.end) return false
			const next = collapsed(offset)
			writeSelection(next)
			remembered = next
			revealCaret()
			return true
		},
		blur: () => editor.blur(),
		// Whether there is something to send (the keyboard's bar sends it, swiped up), and sending it. A box without
		// tools (a message edited) sends with its own button: the bar sends nothing there.
		ready: () => takesFiles && canSend(),
		send() {
			if (takesFiles && canSend()) submit()
		},
	}

	listen(window, "polybius-keyboard", applyInputMode)

	// ---- Layout: the text's insets, overflow blur edges and the caret follow every change of size, in the same frame

	// (`entries`: the sizes the observer saw change, when it calls; none when called for a change it cannot see.)
	function layout(entries) {
		if (destroyed) return
		const left = takesFiles ? tools.offsetWidth || 64 : 0
		const value = `${left}px`
		// (Whether the text moved inside the box: its insets, or whether it scrolls.)
		let moved = false
		if (root.style.getPropertyValue("--pbx-left") !== value) {
			root.style.setProperty("--pbx-left", value)
			moved = true
		}
		// (Its size changed: whether its text scrolls may have too, its stylesheet just in, say.)
		const overflowed = root.hasAttribute("data-overflows")
		markOverflow()
		if (root.hasAttribute("data-overflows") !== overflowed) moved = true
		// The caret, placed again only if it was not placed against these sizes already, in this frame's caret work (a
		// key that adds a line places it, then the box grows to that line): its reads are done once a frame.
		if (moved || !placedAgainst(entries)) placeCaret(false)
		placeMentions()
		placePreview()
	}

	// Whether the caret was last placed against the sizes `entries` say the box and its text have now (the tools' own
	// size moves the text only through its insets, which `layout` sees).
	function placedAgainst(entries) {
		if (!caretSeen || !entries?.length) return false
		return entries.every((entry) => {
			if (entry.target === tools) return true
			const was = entry.target === root ? caretSeen.root : entry.target === editor ? caretSeen.editor : null
			const size = entry.borderBoxSize?.[0]
			return !!was && !!size && Math.abs(size.inlineSize - was[0]) < 0.5 && Math.abs(size.blockSize - was[1]) < 0.5
		})
	}

	const sizes = new ResizeObserver(layout)
	for (const watched of [root, editor, tools]) sizes.observe(watched)

	// ---- Suggestions -----------------------------------------------------------------------------------------------

	// Where the host suggests how the message goes on (`onSuggest(text)`, answered with `offerSuggestion(text, words)`),
	// up to three words show as thin pills of glass above the box (of three, the likeliest in the middle) while the box
	// has the focus, holds words and the caret is at their end: the word under way finished, or the next word. A click or
	// a tap on one takes it, as if typed, with a space after it (a full stop, a comma or an ellipsis typed right after
	// takes that space's place); Tab takes the likeliest; Escape puts them away. Typing what they say keeps
	// those that still fit; anything else asks again, after a pause. Nothing of them is drawn in the box: its text is
	// never laid out again for them, whatever is typed.
	let suggesting = false // the host suggests (`setSuggesting`)
	let suggestion = null // {text: the text it follows, words: [{word: as shown, rest: what taking it adds}], likeliest first}
	let suggestTimer = 0
	let askedFor = null // the text last asked about
	let shownWords = "" // the words the pills show, as drawn last (drawn again only when they change)
	let toldHow = false // whether a screen reader was told how to take or put away the words since the box was focused
	let takenSpace = null // {text, at}: the space after a word taken, which a full stop or a comma typed next replaces
	// How long a pause in typing is before asking.
	const SUGGEST_PAUSE = 450
	// What takes the place of the space after a word taken: what every language writes against the word (French puts
	// a space before ; : ! and ?, which stay as typed).
	const AFTER_WORD = /^[.,…]$/

	// Characters that carry no words of their own: file placeholders, zero-width anchors/joiners/BOM, and whitespace.
	const NO_WORD_CHARS = /[\uFFFC\u200B-\u200D\u2060\uFEFF\s]/g

	// Whether the box holds words to go on from: never empty, only spaces, stray zero-width anchors, or files alone.
	function holdsWords(text = model.text) {
		return text.replace(NO_WORD_CHARS, "") !== ""
	}

	// The box focused, its caret collapsed at the text's end.
	function caretAtEnd() {
		if (!focused()) return false
		const range = readSelection()
		return !!range && range.start === range.end && range.end === model.text.length
	}

	function suggestionWanted() {
		return (
			suggesting &&
			!destroyed &&
			!disabled &&
			!lifting &&
			!composing &&
			mentions.hidden &&
			!move &&
			recordingState === "idle" &&
			model.text.length <= 4000 &&
			holdsWords() &&
			caretAtEnd()
		)
	}

	function pillsShown() {
		return !suggestRow.hidden
	}

	// After a change of the text or the caret: the words keep those that still fit what was typed of them, else go,
	// and are asked again.
	function suggestionFollows() {
		if (!suggesting) return
		if (!holdsWords()) {
			suggestion = null
			takenSpace = null
			clearTimeout(suggestTimer)
			hidePills(true)
			return
		}
		if (takenSpace && takenSpace.text !== model.text) {
			// The mark typed in by the browser itself, past `beforeinput` (as Gecko may): put in the space's place now.
			const mark = model.text.startsWith(takenSpace.text) ? model.text.slice(takenSpace.text.length) : ""
			const at = takenSpace.at
			takenSpace = null
			if (AFTER_WORD.test(mark) && model.text[at - 1] === " " && caretAtEnd()) {
				edit(at - 1, at + 1, `${mark} `, [], "type", collapsed(at + 1))
				if (mark === ".") takenSpace = {text: model.text, at: at + 1}
				return
			}
		}
		if (suggestion && suggestion.text !== model.text) {
			const typed = model.text.startsWith(suggestion.text) ? model.text.slice(suggestion.text.length) : ""
			const words = typed
				? suggestion.words
						.filter((w) => w.rest.startsWith(typed) && typed.length < w.rest.length)
						.map((w) => ({word: w.word, rest: w.rest.slice(typed.length)}))
				: []
			suggestion = words.length ? {text: model.text, words} : null
		}
		drawPills()
		if (!suggestion) askSoon(SUGGEST_PAUSE)
	}

	function askSoon(delay) {
		clearTimeout(suggestTimer)
		if (!suggestionWanted()) return
		suggestTimer = setTimeout(() => {
			if (!suggestionWanted() || suggestion || askedFor === model.text) return
			askedFor = model.text
			notify("onSuggest", model.text)
		}, delay)
	}

	// The host's words for `text` (the likeliest first): shown if the text is still that, or went on as some of them say.
	function offerSuggestion(text, words) {
		if (destroyed || !suggesting || typeof text !== "string" || !Array.isArray(words)) return
		if (askedFor === text) askedFor = null
		if (!holdsWords(text) || !holdsWords()) return
		const clean = (value) => (typeof value === "string" ? value.split(OBJECT).join("").replace(/\r\n?/g, "\n") : "")
		let offered = words
			.map((w) => ({word: clean(w?.word).trim(), rest: clean(w?.rest)}))
			.filter((w) => w.word && w.rest.trim())
			.slice(0, 3)
		if (model.text !== text) {
			const typed = model.text.startsWith(text) ? model.text.slice(text.length) : null
			if (typed === null) return
			offered = offered
				.filter((w) => w.rest.startsWith(typed) && typed.length < w.rest.length)
				.map((w) => ({word: w.word, rest: w.rest.slice(typed.length)}))
		}
		if (!offered.length) return
		suggestion = {text: model.text, words: offered}
		drawPills()
	}

	// (Gone with the box's focus, they wait for a press elsewhere to land first: see `afterPress`.)
	function hidePills(now = false) {
		if (suggestRow.hidden) return
		if (!now && !destroyed && !focused() && holdsWords()) {
			afterPress(() => {
				if (focused()) drawPills()
				// (A pill focused by assistive technology keeps them, while there is still a suggestion to take.)
				else if (!suggestion || !holdsWords() || !suggestRow.contains(document.activeElement)) hidePills(true)
			})
			return
		}
		suggestRow.hidden = true
		suggestRow.replaceChildren()
		suggestSaid.textContent = ""
		shownWords = ""
		notify("onPills", false)
	}

	// The pills: of three, the likeliest in the middle, the next on its left, the third on its right; of two, the
	// likeliest first. Drawn again only when the words change.
	function drawPills() {
		if (!suggestion || suggestion.text !== model.text || !suggestionWanted()) {
			hidePills(!holdsWords())
			return
		}
		const words = suggestion.words
		const key = words.map((w) => w.word).join("\u0000")
		if (key === shownWords && !suggestRow.hidden) return
		shownWords = key
		const order = words.length === 3 ? [1, 0, 2] : words.map((_, i) => i)
		suggestRow.replaceChildren(
			...order.map((i) => {
				const pill = element("button", "pbx-suggest-pill")
				pill.type = "button"
				pill.tabIndex = -1
				pill.textContent = words[i].word
				if (i === 0) pill.setAttribute("data-likeliest", "")
				pill.dataset.choice = String(i)
				return pill
			}),
		)
		const coming = suggestRow.hidden
		suggestRow.hidden = false
		if (coming) notify("onPills", true)
		// (How to take them told once since the box was focused, then the words alone: told at every pause,
		// the whole sentence was too much to hear.)
		const how = tr("Tab takes {word}, Escape puts them away.")
		const said = tr("Suggested: {words}.").replace("{words}", words.map((w) => w.word).join(", "))
		suggestSaid.textContent = toldHow ? said : `${said} ${how.replace("{word}", words[0].word)}`
		toldHow = true
	}

	// Takes the word `index` (0: the likeliest) as if typed, a space after it.
	function takeSuggestion(index) {
		if (disabled || lifting) return false
		const chosen = suggestion?.text === model.text ? suggestion.words[index] : null
		if (!chosen) return false
		const end = atEnd()
		const taken = /\s$/.test(chosen.rest) ? chosen.rest : `${chosen.rest} `
		edit(end.start, end.end, taken, [], "type", collapsed(end.start + taken.length))
		takenSpace = /\s$/.test(chosen.rest) ? null : {text: model.text, at: model.text.length}
		suggestion = null
		askedFor = null
		// (A pill focused by assistive technology goes with the pills: the box takes the focus back, the caret after the
		// word.)
		if (suggestRow.contains(root.ownerDocument?.activeElement ?? null)) editor.focus({preventScroll: true})
		hidePills()
		scheduleCaret(true)
		askSoon(SUGGEST_PAUSE)
		return true
	}

	// A full stop, a comma or the like typed right after a word taken: in place of the space the word put after it, the
	// space after it instead ("word ." becomes "word. "). True if it did.
	function afterTakenWord(data) {
		if (!takenSpace || !AFTER_WORD.test(data || "") || takenSpace.text !== model.text) return false
		const range = readSelection()
		const at = takenSpace.at
		// (Not there: the mark goes in as typed, and `suggestionFollows` sees whether it went in the space's place.)
		if (!range || range.start !== at || range.end !== at || model.text[at - 1] !== " ") return false
		takenSpace = null
		edit(at - 1, at, `${data} `, [], "type", collapsed(at + 1))
		// (Full stops typed one after another make an ellipsis: each takes the space's place again.)
		if (data === ".") takenSpace = {text: model.text, at: at + 1}
		return true
	}

	function dropSuggestion() {
		suggestion = null
		askedFor = model.text
		clearTimeout(suggestTimer)
		hidePills()
	}

	function setSuggesting(flag) {
		if (destroyed) return
		suggesting = !!flag
		if (!suggesting) {
			suggestion = null
			askedFor = null
			takenSpace = null
			clearTimeout(suggestTimer)
			hidePills()
			return
		}
		askSoon(SUGGEST_PAUSE)
	}

	// A click or a tap on a pill takes its word, once the press ends where it began (a finger sliding off takes
	// nothing); the press itself takes no focus, so the box keeps it (on a phone its keyboard stays up), as with the
	// box's other controls.
	// (A pill focused by assistive technology, then the focus gone elsewhere than the box: the pills go.)
	listen(suggestRow, "focusout", (event) => {
		if (!root.contains(event?.relatedTarget ?? null)) drawPills()
	})
	listen(suggestRow, "pointerdown", (event) => event.preventDefault())
	listen(suggestRow, "mousedown", (event) => event.preventDefault())
	listen(suggestRow, "click", (event) => {
		const pill = event.target.closest?.(".pbx-suggest-pill")
		if (!pill) return
		event.preventDefault()
		takeSuggestion(Number(pill.dataset.choice))
	})

	// ---- Events: the editor ----------------------------------------------------------------------------------------

	listen(editor, "keydown", (event) => {
		// A file being moved goes back where it was on Escape; nothing else is typed meanwhile.
		if (move?.lifted) {
			event.preventDefault()
			if (event.key === "Escape") endMove(false)
			return
		}
		hidePreview()
		// A character typed (or pasted) while a voice message is picked goes after it: only Delete or Backspace takes it
		// away. So does what an input method composes (a phone's keyboard, an accent, a script of its own): its key comes
		// first (229), and the composition it starts replaces whatever is selected, past any stopping.
		const typed = event.key.length === 1 && !event.ctrlKey && !event.metaKey
		const pasted = (event.ctrlKey || event.metaKey) && (event.key === "v" || event.key === "V")
		const composes = event.isComposing || event.keyCode === 229 || event.key === "Dead" || event.key === "Process"
		const picked = (typed || pasted || composes) && voicePicked()
		steppedPast = null
		if (picked) {
			stepTo(afterVoice(picked))
			// (A phone's keyboard sends keyCode 229 / Process for its Backspace too: a deletion that follows is the voice message's.)
			if (composes && event.key !== "Dead") steppedPast = picked
		}
		// (Where the caret showed: at the end of a wrapped line's upper part after End.)
		const wasUpper = preferUpper
		preferUpper = false
		clickY = null
		if (!disabled) markTyping()
		if (composes) {
			// The Enter that ends a composition neither sends nor breaks the line.
			if (event.key === "Enter") {
				swallowEnter = true
				clearTimeout(swallowTimer)
				swallowTimer = setTimeout(() => (swallowEnter = false), 0)
			}
			return
		}
		const key = event.key
		const command = (event.ctrlKey || event.metaKey) && !event.altKey
		if (command) {
			const letter = key.toLowerCase()
			if (letter === "z") {
				event.preventDefault()
				if (event.shiftKey) redo()
				else undo()
				return
			}
			if (letter === "y") {
				event.preventDefault()
				redo()
				return
			}
			if (letter === "b" || letter === "i" || letter === "u") {
				event.preventDefault()
				return
			}
		}
		// While the list of parties shows, the arrows move in it, Enter and Tab choose (Enter never sends then), and
		// Escape closes it.
		if (!mentions.hidden) {
			const plain = !event.shiftKey && !command && !event.altKey
			if ((key === "ArrowDown" || key === "ArrowUp") && plain) {
				event.preventDefault()
				moveChosen(key === "ArrowDown" ? 1 : -1)
				return
			}
			if (key === "Enter" || (key === "Tab" && plain)) {
				event.preventDefault()
				chooseMention(chosen)
				return
			}
			if (key === "Escape") {
				event.preventDefault()
				dismissed = mention ? mention.start : -1
				hideMentions()
				return
			}
		}
		// The suggested words: Tab takes the likeliest; Escape puts them away.
		if (pillsShown()) {
			const bare = !event.shiftKey && !event.altKey && !event.ctrlKey && !event.metaKey
			if (key === "Tab" && bare) {
				event.preventDefault()
				takeSuggestion(0)
				return
			}
			if (key === "Escape" && bare) {
				event.preventDefault()
				dropSuggestion()
				return
			}
		}
		if (key === "Enter") {
			if (disabled) return
			event.preventDefault()
			// (Enter sends whatever the box holds, wherever the caret is, in a code block too: Shift+Enter breaks the line.)
			if (event.shiftKey || touchTyping()) insertNewline()
			else submit()
			return
		}
		if (key === "Escape" && typeof options.onEscape === "function") {
			event.preventDefault()
			notify("onEscape")
			return
		}
		if (moveCaret(event, wasUpper)) return
		// The end of a line on screen: where a line wraps, the caret shows at the end of its upper part.
		if (key === "End" || (APPLE && event.metaKey && key === "ArrowRight")) preferUpper = true
	})

	listen(editor, "beforeinput", (event) => {
		const type = event.inputType || ""
		if (disabled) {
			event.preventDefault()
			return
		}
		// (Backspace on a phone's keyboard, whose key stepped past the voice message picked: it takes the voice message,
		// as Backspace does anywhere, provided the caret has not moved away since.)
		const stepped = steppedPast
		steppedPast = null
		if (stepped && type.startsWith("delete")) {
			const at = readSelection() || remembered
			const expected = afterVoice(stepped)
			if (at && at.start === expected.start && at.end === expected.end && model.text[stepped.start] === OBJECT) {
				event.preventDefault()
				edit(stepped.start, stepped.end, "", [], "delete", collapsed(stepped.start))
				return
			}
		}
		if (type === "historyUndo" || type === "historyRedo") {
			event.preventDefault()
			if (type === "historyUndo") undo()
			else redo()
			return
		}
		if (type.startsWith("format") || type === "insertLink") {
			event.preventDefault()
			return
		}
		if (type === "insertParagraph" || type === "insertLineBreak") {
			event.preventDefault()
			// (A phone's keyboard may send its Enter only this way: with the list of parties showing, it chooses.)
			if (swallowEnter) return
			if (!mentions.hidden) chooseMention(chosen)
			else insertNewline()
			return
		}
		if (type === "insertFromPaste" || type === "insertFromPasteAsQuotation" || type === "insertFromYank") {
			// The paste event does it.
			event.preventDefault()
			return
		}
		if (composing || event.isComposing) return
		if (lifting) {
			// Typing is refused while the sent text lifts away.
			event.preventDefault()
			return
		}
		// (A full stop or a comma right after a word taken from the suggestions: in place of its space.)
		if (type === "insertText" && afterTakenWord(event.data)) {
			event.preventDefault()
			updateMentions(true)
			return
		}
		// (A keyboard that sends no keys, a phone's: what it types while a voice message is picked goes after it too;
		// a word it replaces elsewhere, a spelling corrected, is left to it.)
		const picked = type.startsWith("insert") && voicePicked()
		if (picked && aimsAt(event, picked)) {
			event.preventDefault()
			stepTo(afterVoice(picked))
			const text = event.data ?? event.dataTransfer?.getData("text/plain") ?? ""
			if (text) insertPlain(text, "type")
			updateMentions(true)
			return
		}
		if (type === "insertText" && event.data && /[\r\n]/.test(event.data)) {
			event.preventDefault()
			insertPlain(event.data, "paste")
			return
		}
		if (type === "insertText" && event.data && !typesInPlace()) {
			event.preventDefault()
			insertPlain(event.data, "type")
			updateMentions(true)
			return
		}
		if (type.startsWith("delete")) {
			if (deleteWithChips(event, type)) {
				updateMentions(true)
				return
			}
			pendingKind = "delete"
		} else pendingKind = type === "insertText" ? "type" : "other"
		pendingBefore = readSelection()
	})

	listen(editor, "input", (event) => {
		if (lifting) return // whatever changed is dropped when the lift ends
		if (composing || event.isComposing) {
			placeholder.toggleAttribute("data-shown", editor.textContent.length === 0)
			updateReady()
			scheduleCaret(false)
			updateMentions(true)
			return
		}
		const kind = pendingKind || "type"
		pendingKind = null
		takeIn(kind)
		updateMentions(true)
	})

	listen(editor, "compositionstart", () => {
		// (A composition begun with no key first: never over a voice message picked; one begun after a key means it was no Backspace.)
		steppedPast = null
		const picked = voicePicked()
		if (picked) stepTo(afterVoice(picked))
		composing = true
		pendingBefore = readSelection()
	})

	listen(editor, "compositionend", () => {
		composing = false
		// Some browsers send the composition's last input after this event: the text is taken in once they are done.
		setTimeout(() => {
			if (destroyed || composing || lifting) return
			takeIn("type")
			updateMentions(false)
		}, 0)
	})

	listen(editor, "paste", (event) => {
		event.preventDefault()
		if (disabled) return
		const data = event.clipboardData
		if (!data) return
		const files = pastedFiles(data)
		if (files) {
			if (takesFiles) {
				const range = typingRange()
				if (range.start !== range.end) edit(range.start, range.end, "", [], "paste", collapsed(range.start))
				else remembered = collapsed(range.start)
				notify("onFiles", files)
			}
			return
		}
		const plain = data.getData("text/plain") || ""
		if (clipboard && plain === clipboard.plain) {
			const range = typingRange()
			edit(range.start, range.end, clipboard.text, clipboard.files.map(copyFile), "paste")
			return
		}
		insertPlain(plain, "paste")
	})

	const copyOut = (event, cut) => {
		const state = scan()
		const range = readSelection(state)
		if (!range || range.start === range.end) return
		event.preventDefault()
		const text = state.text.slice(range.start, range.end)
		let index = countObjects(state.text, 0, range.start)
		const files = []
		let plain = ""
		for (const char of text) {
			if (char === OBJECT) {
				const file = state.files[index++]
				files.push(copyFile(file))
				plain += fileAsText(file)
			} else plain += char
		}
		event.clipboardData?.setData("text/plain", plain)
		clipboard = {plain, text, files}
		if (cut && !disabled) edit(range.start, range.end, "", [], "cut", collapsed(range.start))
	}
	listen(editor, "copy", (event) => copyOut(event, false))
	listen(editor, "cut", (event) => copyOut(event, true))

	listen(editor, "dragstart", (event) => {
		// (A file pressed is moved by the box, not dragged by the browser.)
		if (move) {
			event.preventDefault()
			return
		}
		// Chips would arrive as bare characters.
		const state = scan()
		const range = readSelection(state)
		if (range && state.text.slice(range.start, range.end).includes(OBJECT)) event.preventDefault()
	})

	listen(editor, "pointerdown", (event) => {
		steppedPast = null
		allowClick()
		lastPointer = event.pointerType || "mouse"
		if (event.isPrimary) pointerHeld = true
		preferUpper = false
		clickY = lastPointer === "mouse" ? event.clientY : null
		const chip = event.target.closest?.(".pbx-chip")
		if (!chip || !editor.contains(chip)) return
		// A tap on a chip leaves the caret (and a phone's keyboard) where they are.
		if (lastPointer !== "mouse") event.preventDefault()
		// Press alone does nothing yet: moving past the threshold (or holding on touch) lifts and drags the chip, and
		// only a press and release without moving triggers the chip's own action (play, seek, speed, transcript, preview).
		if (event.button === 0 && event.isPrimary !== false && movable(chip)) {
			// (A mouse pressed on a chip selects no text and drags nothing of the browser's: it may move it.)
			if (lastPointer === "mouse") event.preventDefault()
			beginMove(chip, event.pointerId, event.clientX, event.clientY, lastPointer !== "mouse")
		}
	})

	// ---- Events: a file moved in the text --------------------------------------------------------------------------

	// A file in the text (a picture, a voice message, a sound file, any other) moves as a picture in a document does:
	// with a mouse, pressed anywhere on it and dragged past `MOVE_SLOP` pixels; with a finger, held still for
	// `MOVE_HOLD` ms, then dragged (a finger that moves first scrolls, and a short tap stays a tap). Press alone never
	// starts the file's action (play, seek, speed, transcript, preview): only a release without moving does. Lifted, the
	// file itself goes live to where it would land, lifted from the page: the text flows around it there as the pointer
	// moves, once a frame at most, as it will stand once let go (the same node, so a picture is not drawn again and a
	// voice message keeps playing). No copy of it follows the pointer, and nothing stays where it was (2026-11-22: no
	// afterimage). Once it moved, it moves again only once the pointer has gone `MOVE_SLOP` pixels further, so the text
	// laid out anew under a still pointer never sends it back and forth. Let go, it stays there, as one step to undo,
	// and only then is the change said. Escape (or a pointer the browser takes back) puts it back where it was. A
	// recording stays where it records. Near the text's top or bottom edge (`MOVE_EDGE`), the text scrolls.
	const MOVE_SLOP = 6
	const MOVE_HOLD = 350
	const MOVE_EDGE = 28
	// {chip, pointer, touch, x, y, lifted, timer, start: {text, files}, before, last: {x, y}, placedAt: {x, y}, frame}
	let move = null
	let pan = null // a finger that moved off a file before its hold: it scrolls the text, {y, top}
	let suppressClick = false // a drag, scroll pan, or handled touch ended: any trailing click it brings does nothing
	let suppressTimer = 0
	const blockClick = () => {
		suppressClick = true
		clearTimeout(suppressTimer)
		suppressTimer = setTimeout(() => {
			suppressClick = false
			suppressTimer = 0
		}, 0)
	}
	const allowClick = () => {
		suppressClick = false
		clearTimeout(suppressTimer)
		suppressTimer = 0
	}

	function movable(chip) {
		if (disabled || !chip || !editor.contains(chip)) return false
		const file = chip[FILE]
		return !!file && !isRecording(file)
	}

	function beginMove(chip, pointer, x, y, byTouch) {
		endMove(false)
		move = {chip, pointer, touch: byTouch, x, y, lifted: false, timer: 0, start: null, before: null, last: {x, y}, placedAt: null, frame: 0}
		if (byTouch) move.timer = setTimeout(liftMove, MOVE_HOLD)
	}

	function liftMove() {
		if (!move || move.lifted || destroyed) return
		clearTimeout(move.timer)
		move.lifted = true
		move.start = {text: model.text, files: model.files.slice()}
		move.before = (focused() && readSelection()) || remembered || atEnd()
		// (Its lift is no tap: no preview, no play.)
		touch = null
		clearTimeout(previewTimer)
		hidePreview()
		move.chip.setAttribute("data-moving", "")
		editor.setAttribute("data-moving", "")
		if (move.touch) navigator.vibrate?.(8)
	}

	function followMove(x, y) {
		if (!move) return
		move.last = {x, y}
		if (!move.lifted) {
			if (Math.hypot(x - move.x, y - move.y) <= (move.touch ? TAP_SLOP : MOVE_SLOP)) return
			// A finger that moves before its hold is a scroll (the text's own: the browser's was kept from it).
			if (move.touch) {
				clearTimeout(move.timer)
				pan = {y: move.y, top: editor.scrollTop}
				move = null
				return
			}
			liftMove()
		}
		const box = editor.getBoundingClientRect()
		if (box.height > 0) {
			const past = reach()
			if (y < box.top + past + MOVE_EDGE) editor.scrollTop -= 8
			else if (y > box.bottom - past - MOVE_EDGE) editor.scrollTop += 8
		}
		// Where it would go, once a frame: what the pointer passes over between two is not looked at.
		if (!move.frame) {
			move.frame = requestAnimationFrame(() => {
				if (!move) return
				move.frame = 0
				aimMove()
			})
		}
	}

	// The file being moved goes live to where it would land for where the pointer is now, the text flowing around it
	// there (`placeMoved`); over itself, right beside itself, or outside the text, it stays. Within `MOVE_SLOP` pixels
	// of where the pointer was when it last moved it stays too (unless `settle`, at the lift's end).
	function aimMove(settle) {
		if (!move?.lifted) return
		const {x, y} = move.last
		if (!settle && move.placedAt && Math.hypot(x - move.placedAt.x, y - move.placedAt.y) <= MOVE_SLOP) return
		const target = moveTarget(x, y)
		if (target === null || target.to === null) return
		placeMoved(target.to)
		move.placedAt = {x, y}
	}

	// Where the file being moved would go for a point of the screen: `{to, state}`, `to` an offset of the text as it
	// is (null over the file itself, or right beside it: it stays), or null outside the text. Over another file, before
	// it on its left half, after it on its right one.
	function moveTarget(x, y) {
		const point = pointFromScreen(x, y)
		if (!point) return null
		const element = point.node.nodeType === Node.ELEMENT_NODE ? point.node : point.node.parentElement
		const over = element?.closest?.(".pbx-chip")
		const state = scan()
		if (over === move.chip) return {to: null, state}
		const own = state.items.find((candidate) => candidate.kind === "chip" && candidate.node === move.chip)
		let to = null
		if (over && editor.contains(over)) {
			const item = state.items.find((candidate) => candidate.kind === "chip" && candidate.node === over)
			if (!item) return null
			const rect = over.getBoundingClientRect()
			to = x < rect.left + rect.width / 2 ? item.from : item.from + 1
		} else to = offsetOf(state, point.node, point.offset)
		if (own && (to === own.from || to === own.from + 1)) to = null
		return {to, state}
	}

	// Puts the file being moved at `to` (an offset of the text as it is now).
	function placeMoved(to) {
		const state = scan()
		const item = state.items.find((candidate) => candidate.kind === "chip" && candidate.node === move.chip)
		if (!item) return
		const from = item.from
		if (to === from || to === from + 1) return
		const text = model.text
		const files = model.files.slice()
		const [file] = files.splice(countObjects(text, 0, from), 1)
		const without = text.slice(0, from) + text.slice(from + 1)
		const at = to > from ? to - 1 : to
		files.splice(countObjects(without, 0, at), 0, file)
		model = {text: without.slice(0, at) + OBJECT + without.slice(at), files}
		remembered = collapsed(at + 1)
		render(true, remembered)
	}

	// Ends the move: the file stays where it went (`keep`), or goes back where it was.
	function endMove(keep) {
		if (!move) return
		clearTimeout(move.timer)
		if (move.frame) cancelAnimationFrame(move.frame)
		const ended = move
		if (ended.lifted) {
			if (keep) aimMove(true)
			else {
				model = {text: ended.start.text, files: ended.start.files.slice()}
				remembered = ended.before
				render(true, ended.before)
			}
		}
		move = null
		if (!ended.lifted) return
		blockClick()
		ended.chip.removeAttribute("data-moving")
		editor.removeAttribute("data-moving")
		const {start} = ended
		const changed =
			model.text !== start.text ||
			model.files.length !== start.files.length ||
			model.files.some((file, index) => file !== start.files[index])
		if (!changed) return
		record("move", ended.before)
		emit()
	}

	listen(document, "pointermove", (event) => {
		if (!move || move.touch || event.pointerId !== move.pointer) return
		followMove(event.clientX, event.clientY)
		if (move?.lifted) event.preventDefault()
	})
	listen(document, "pointerup", (event) => {
		if (!move || move.touch || event.pointerId !== move.pointer) return
		if (Number.isFinite(event.clientX) && Number.isFinite(event.clientY)) move.last = {x: event.clientX, y: event.clientY}
		endMove(true)
	})
	listen(document, "pointercancel", (event) => {
		if (move && !move.touch && event.pointerId === move.pointer) endMove(false)
	})
	// A finger on a file it may move: the browser does nothing of its own with it. Held, Safari would start its own
	// selection (the file selected, its loupe), which takes the touch back and ends the move before it began; moved,
	// it would scroll the page, not the text. So the box does both: held, it lifts the file; moved first, it scrolls
	// the text under the finger (`pan`). A tap stays a tap (its lift is the box's: `touchend`).
	listen(
		editor,
		"touchstart",
		(event) => {
			pan = null
			if (event.touches.length !== 1 || !event.cancelable) return
			const chip = event.target.closest?.(".pbx-chip")
			if (chip && move?.touch && chip === move.chip) event.preventDefault()
		},
		{passive: false}
	)
	// A finger's move goes by its touches: once lifted, the text does not scroll under it.
	listen(
		editor,
		"touchmove",
		(event) => {
			const point = event.touches[0]
			if (pan) {
				if (!point || event.touches.length > 1) {
					pan = null
					return
				}
				editor.scrollTop = pan.top + (pan.y - point.clientY)
				if (event.cancelable !== false) event.preventDefault()
				return
			}
			if (!move || !move.touch) return
			if (!point || event.touches.length > 1) {
				endMove(false)
				return
			}
			followMove(point.clientX, point.clientY)
			// (Moved before its hold: it scrolls from where the finger came down.)
			if (pan) editor.scrollTop = pan.top + (pan.y - point.clientY)
			if ((move?.lifted || pan) && event.cancelable !== false) event.preventDefault()
		},
		{passive: false}
	)
	listen(editor, "touchend", (event) => {
		const panned = !!pan && !event.touches.length
		if (!event.touches.length) pan = null
		if (panned) {
			blockClick()
			if (event.cancelable !== false) event.preventDefault()
		}
		if (!move || !move.touch) return
		const lifted = move.lifted
		endMove(lifted)
		// (Its lift brings no click.)
		if (lifted && event.cancelable !== false) event.preventDefault()
	})
	listen(editor, "touchcancel", () => {
		pan = null
		if (move?.touch) endMove(false)
	})
	listen(document, "selectstart", (event) => {
		if (move?.lifted) event.preventDefault()
	})

	// Seeks a voice message's bars to where it was clicked or tapped without moving.
	function seekVoice(chip, clientX) {
		const file = chip[FILE]
		if (!isVoice(file) || file.id == null || !Number.isFinite(clientX)) return
		const bars = chip.querySelector('[data-part="bars"]')
		if (!bars) return
		const rect = bars.getBoundingClientRect()
		const fraction = rect.width > 0 ? clamp((clientX - rect.left) / rect.width, 0, 1) : 0
		notify("onSeek", copyFile(file), fraction)
	}

	// A part of a voice message's chip activated on release without moving (a tap, or a click): play (or anywhere on it
	// but its other parts), its bars (seek), its speed, its transcript (its preview, as a menu); while it records, its
	// transcript only (the record button stops it).
	function pressVoice(chip, name, clientX) {
		const file = chip[FILE]
		if (isRecording(file)) {
			// (Its transcript's menu, what is heard so far; nothing else of it is pressed.)
			if (name !== "text") return
			if (previewed === chip) hidePreview()
			else showPreview(chip)
			return
		}
		if (name === "bars") {
			seekVoice(chip, clientX)
			return
		}
		if (name === "text") {
			if (previewed === chip) hidePreview()
			else showPreview(chip)
			return
		}
		if (name === "speed") {
			if (file.id != null) notify("onSpeed", copyFile(file))
			return
		}
		play(file)
	}

	// A part of a sound file's chip activated on release without moving (delegated to public/audio/files.js).
	function pressAudio(chip, name, clientX) {
		const files = window.polybiusAudioFiles
		if (name === "play") {
			files?.toggle?.(chip)
			return true
		}
		if (name === "speed") {
			files?.nextSpeed?.(chip)
			return true
		}
		if (name === "track") {
			const track = chip.querySelector('[data-part="track"]')
			if (track && Number.isFinite(clientX)) files?.seekTo?.(chip, track, clientX)
			return true
		}
		return false
	}

	// Activates a chip on a press-and-release without moving (click or tap): uniform across every inline element.
	function activateChip(chip, part, clientX, wasShown, byTouch, event) {
		const file = chip[FILE]
		pickChip(chip)
		if (isVoice(file) || isRecording(file)) {
			event?.preventDefault()
			pressVoice(chip, part, clientX)
			return
		}
		if (isAudioFile(file) && pressAudio(chip, part, clientX)) {
			event?.preventDefault()
			return
		}
		if (byTouch) {
			event?.preventDefault()
			if (wasShown) hidePreview()
			else showPreview(chip)
		}
	}

	// A tap on a chip activates it on release (play, seek, speed, transcript, or preview); its lift does nothing else,
	// so the caret stays where it was and a phone's keyboard does not come up. A finger that moves is a scroll, and a
	// finger held lifts to move the chip.
	listen(
		editor,
		"touchstart",
		(event) => {
			const chip = event.touches.length === 1 ? event.target.closest?.(".pbx-chip") : null
			if (!chip || !editor.contains(chip)) {
				touch = null
				return
			}
			const point = event.touches[0]
			touch = {chip, x: point.clientX, y: point.clientY, shown: previewed === chip, part: partAt(event.target, chip)}
		},
		{passive: true}
	)
	listen(
		editor,
		"touchmove",
		(event) => {
			const point = event.touches[0]
			if (touch && point && Math.hypot(point.clientX - touch.x, point.clientY - touch.y) > TAP_SLOP) touch = null
		},
		{passive: true}
	)
	listen(editor, "touchend", (event) => {
		const tapped = touch
		touch = null
		if (!tapped || event.touches.length) return
		const targetChip = editor.contains(tapped.chip) ? tapped.chip : findMatchingChip(tapped.chip)
		if (!targetChip) return
		if (event.cancelable !== false) event.preventDefault()
		blockClick()
		activateChip(targetChip, tapped.part, tapped.x, tapped.shown, true)
	})
	listen(editor, "touchcancel", () => {
		touch = null
	})

	listen(editor, "click", (event) => {
		const link = event.target.closest?.(".pbx-link")
		if (link && editor.contains(link) && (event.ctrlKey || event.metaKey)) {
			allowClick()
			event.preventDefault()
			const target = linkTarget(link.getAttribute("data-href"))
			if (target) window.open(target, "_blank", "noopener")
			return
		}
		const chip = event.target.closest?.(".pbx-chip")
		if (!chip || !editor.contains(chip)) {
			allowClick()
			return
		}
		// (A trailing pointer click after a drag, a scroll pan, or a tap already handled on touchend: do nothing.
		// Keyboard-synthesized clicks carry `detail === 0` and are never suppressed.)
		if (suppressClick && event.detail !== 0) {
			allowClick()
			event.preventDefault()
			return
		}
		allowClick()
		activateChip(
			chip,
			partAt(event.target, chip),
			event.clientX,
			previewed === chip,
			event.detail !== 0 && lastPointer !== "mouse",
			event
		)
	})

	listen(
		document,
		"pointerdown",
		(event) => {
			// A finger on the chip whose preview shows keeps it until its lift decides; so does a press on the
			// transcript's button of the voice message whose transcript shows (its click closes it).
			const chip = event.target.closest?.(".pbx-chip")
			if (chip && chip === previewed && (event.pointerType !== "mouse" || partAt(event.target, chip) === "text")) return
			// (A press in the preview itself: its transcript scrolled, or pressed into to correct it.)
			if (preview.contains(event.target)) return
			// (The record button, or the recording's pill, stopping the recording whose transcript shows: its menu stays,
			// and goes on to show the voice message's transcript once it is made.)
			if (previewed && isRecording(previewed[FILE]) && (recordButton.contains(event.target) || recording.contains(event.target)))
				return
			// (A key of Polybius's keyboard, typing into the transcript.)
			if (event.target.closest?.(".pkb") && preview.contains(document.activeElement)) return
			hidePreview()
		},
		true
	)

	const letGo = () => {
		if (!pointerHeld) return
		pointerHeld = false
		setTimeout(() => {
			if (!destroyed) settleCaret()
		}, 0)
	}
	listen(document, "pointerup", letGo)
	listen(document, "pointercancel", letGo)

	// A finger held on a chip does not bring up the system's menu.
	listen(editor, "contextmenu", (event) => {
		if (lastPointer !== "mouse" && event.target.closest?.(".pbx-chip")) event.preventDefault()
	})

	// A mouse resting on a chip shows its preview.
	listen(editor, "pointerover", (event) => {
		if (event.pointerType !== "mouse" || event.buttons) return
		const chip = event.target.closest?.(".pbx-chip")
		if (!chip || !editor.contains(chip) || chip === previewed) return
		// (A voice message's transcript shows from its button, as a menu; a sound file shows all it has.)
		if (isVoice(chip[FILE]) || isRecording(chip[FILE]) || isAudioFile(chip[FILE])) return
		clearTimeout(previewTimer)
		previewTimer = setTimeout(() => showPreview(chip), HOVER_DELAY)
	})

	listen(editor, "pointerout", (event) => {
		if (event.pointerType !== "mouse") return
		const chip = event.target.closest?.(".pbx-chip")
		if (!chip || (event.relatedTarget && chip.contains(event.relatedTarget))) return
		clearTimeout(previewTimer)
		// (A voice message's transcript, a menu, stays until a press elsewhere; so does a recording's, the mouse going
		// to the record button to stop it.)
		if (previewed === chip && !isVoice(chip[FILE]) && !isRecording(chip[FILE])) hidePreview()
	})

	listen(editor, "focus", () => {
		toldHow = false
		lastBox = instance
		root.setAttribute("data-focus", "")
		if (suggesting) suggestionFollows()
		scheduleCaret(false)
		if (keyboardWanted()) ownKeyboard().show(keyboardHooks)
	})

	listen(editor, "blur", (event) => {
		steppedPast = null
		pointerHeld = false
		root.removeAttribute("data-focus")
		hideCaret()
		dismissed = -1
		hideMentions()
		ownKeyboard()?.hide?.(keyboardHooks)
		// (Assistive technology may focus a pill before its click: the pills stay for it.)
		if (suggesting && !suggestRow.contains(event?.relatedTarget ?? null)) drawPills()
	})

	// A press elsewhere that takes the focus from the box puts its pills away only once it is released and its click
	// has landed, never under it (`hidePills`, whatever hides them once the focus is gone: the blur, a change of the
	// selection that follows it): what stands above the pills while they show (the way back to the latest, the lines
	// above the box) would come down from under the pointer between its press and its release, and lose the click.
	// Without a press (the focus moved by a key, a tap), they go a moment later, once what moved it is done.
	let pressed = false // the main button of a mouse or a pen is down, anywhere in the page: a click under way
	let whenReleased = null
	const afterPress = (then) => {
		whenReleased = then
		if (!pressed) setTimeout(released)
	}
	const released = () => {
		const then = whenReleased
		whenReleased = null
		if (then && !destroyed) then()
	}
	const release = () => {
		if (!pressed) return
		pressed = false
		// (The click comes after the release, in the same turn of the page: what waited goes after both.)
		if (whenReleased) setTimeout(released)
	}
	// (Only the main button makes a click: another one's press, a context menu taking its release, holds nothing.)
	listen(document, "pointerdown", (event) => {
		if (event.pointerType !== "touch" && event.button === 0) pressed = true
	}, true)
	listen(document, "pointerup", release, true)
	listen(document, "pointercancel", release, true)
	// (A release the page never heard of, the button found up as the pointer moves on, is a release all the same.)
	listen(document, "pointermove", (event) => {
		if (event.pointerType !== "touch" && (event.buttons & 1) === 0) release()
	}, true)
	// (The window losing the focus mid-press, to another window or a dialog of the system's, ends it too: its own blur,
	// which goes to it alone, never an element's.)
	listen(window, "blur", (event) => {
		if (event.target === window) release()
	})

	listen(editor, "scroll", () => {
		// (A preview follows its chip while the chip stays in sight in the box, as its text moves under a change of
		// size, a chip drawn again; scrolled out of sight, it goes.)
		if (previewed) {
			const box = root.getBoundingClientRect()
			const chip = previewed.getBoundingClientRect()
			if (chip.bottom > box.top && chip.top < box.bottom) placePreview()
			else hidePreview()
		}
		scheduleCaret(false)
		markOverflow()
	})
	listen(window, "resize", () => {
		scrollEdge = null
		markOverflow()
		placePreview()
		scheduleCaret(false)
	})

	listen(document, "selectionchange", () => {
		if (destroyed) return
		settleCaret()
		if (focused() && !composing && !lifting) {
			const range = readSelection()
			if (range) remembered = range
		}
		markSelectedChips()
		scheduleCaret(true)
		// The system's caret (a phone's own keyboard), moved to the box's edge, is brought clear of its blurred edges, as
		// the drawn one is: under them it went out of sight.
		if (isTouch() && !drawsCaret && focused() && !composing && !lifting && selectionInEditor()?.isCollapsed) revealCaret()
		updateMentions(false)
		if (suggesting) {
			drawPills()
			if (!suggestion) askSoon(SUGGEST_PAUSE)
		}
	})

	listen(coarsePointer, "change", applyInputMode)

	// ---- Events: files dropped anywhere on the box -----------------------------------------------------------------

	const carriesFiles = (event) => Array.from(event.dataTransfer?.types || []).includes("Files")

	const onDragOver = (event) => {
		if (!carriesFiles(event)) return
		event.preventDefault()
		event.dataTransfer.dropEffect = disabled || !takesFiles ? "none" : "copy"
	}
	listen(root, "dragenter", onDragOver)
	listen(root, "dragover", onDragOver)
	listen(root, "drop", (event) => {
		if (!carriesFiles(event)) return
		event.preventDefault()
		if (disabled || !takesFiles) return
		// Where the files were dropped in the text, there their chips go.
		const point = pointFromScreen(event.clientX, event.clientY)
		if (point) remembered = collapsed(offsetOf(scan(), point.node, point.offset))
		notify("onFiles", Array.from(event.dataTransfer.files || []))
	})

	// ---- Events: the buttons, which never take the focus from the text ---------------------------------------------

	// The send bar (when the keyboard is retracted): a swipe up past `BAR_SEND` pixels, a quick flick up, or two taps
	// within `BAR_TAPS` ms sends (with the same smooth compositor-only accent pull glow as the keyboard's bar); a screen
	// reader's activation (a click with no finger) sends at once.
	const BAR_SEND = 24
	const BAR_PULL = 80
	const BAR_SLOP = 12
	const BAR_TAPS = 400
	const BAR_FLICK_MIN = 14
	const BAR_FLICK_SPEED = 0.35
	const BAR_FLICK_MS = 120
	let barHold = null // {pointer, y, armed, pulled, trail}
	let barTapped = 0
	const clearBarPullTimers = () => {
		clearTimeout(barPullFadeTimer)
		clearTimeout(barPullHideTimer)
		barPullFadeTimer = 0
		barPullHideTimer = 0
	}
	const settleBarPull = (sent) => {
		clearBarPullTimers()
		if (sent) {
			sendBarPull.removeAttribute("data-settling")
			sendBarPull.hidden = false
			sendBarPull.style.opacity = "1"
			sendBarPull.style.transform = "translateY(0px)"
			sendBarPull.setAttribute("data-sent", "")
		}
		if (sendBarPull.hidden) return
		sendBarPull.setAttribute("data-settling", "")
		barPullFadeTimer = setTimeout(
			() => {
				barPullFadeTimer = 0
				sendBarPull.style.opacity = "0"
				sendBarPull.style.transform = "translateY(16px)"
				barPullHideTimer = setTimeout(() => {
					barPullHideTimer = 0
					if (barHold?.pulled) return
					sendBarPull.hidden = true
					sendBarPull.removeAttribute("data-settling")
					sendBarPull.removeAttribute("data-sent")
					sendBarPull.style.removeProperty("transform")
				}, 300)
			},
			sent ? 110 : 0
		)
	}
	const barSend = () => {
		barTapped = 0
		if (!canSend()) {
			settleBarPull(false)
			return
		}
		settleBarPull(true)
		submit()
	}
	const barFlicked = (hold, y, now) => {
		if (!Number.isFinite(y) || !hold.trail?.length) return false
		const from = hold.trail.find((point) => now - point.time <= BAR_FLICK_MS)
		if (!from) return false
		const way = from.y - y
		const took = now - from.time
		return took >= 8 && way >= BAR_FLICK_MIN && way / took >= BAR_FLICK_SPEED
	}
	const barMove = (y) => {
		if (!barHold || !Number.isFinite(y)) return
		const now = Date.now()
		barHold.trail.push({y, time: now})
		if (barHold.trail.length > 12) barHold.trail.shift()
		const up = barHold.y - y
		const amount = clamp(up / BAR_PULL, 0, 1)
		sendBar.style.setProperty("--pbx-pull", amount.toFixed(3))
		if (up >= 6) {
			if (!barHold.pulled) {
				barHold.pulled = true
				clearBarPullTimers()
				sendBarPull.removeAttribute("data-settling")
				sendBarPull.removeAttribute("data-sent")
				sendBarPull.hidden = false
			}
			sendBarPull.style.opacity = String(canSend() ? amount : amount * 0.3)
			sendBarPull.style.transform = `translateY(${((1 - amount) * 16).toFixed(1)}px)`
		}
		const armed = up >= BAR_SEND
		if (armed !== barHold.armed) {
			barHold.armed = armed
			sendBar.toggleAttribute("data-armed", armed)
		}
	}
	listen(
		sendBar,
		"touchstart",
		(event) => {
			if (event.cancelable) event.preventDefault()
		},
		{passive: false}
	)
	listen(sendBar, "pointerdown", (event) => {
		event.preventDefault()
		clearBarPullTimers()
		const at = Date.now()
		barHold = {pointer: event.pointerId, y: event.clientY, armed: false, pulled: false, trail: [{y: event.clientY, time: at}]}
		sendBar.setAttribute("data-active", "")
		try {
			sendBar.setPointerCapture(event.pointerId)
		} catch {}
	})
	listen(sendBar, "pointermove", (event) => {
		if (!barHold || event.pointerId !== barHold.pointer) return
		barMove(event.clientY)
	})
	const barLift = (event, cancelled) => {
		if (!barHold || (event.pointerId != null && event.pointerId !== barHold.pointer)) return
		const hold = barHold
		barHold = null
		sendBar.removeAttribute("data-active")
		sendBar.removeAttribute("data-armed")
		sendBar.style.removeProperty("--pbx-pull")
		if (cancelled) {
			settleBarPull(false)
			return
		}
		const y = Number.isFinite(event.clientY) ? event.clientY : hold.y
		const up = hold.y - y
		const now = Date.now()
		if (up >= BAR_SEND || barFlicked(hold, y, now)) {
			barSend()
			return
		}
		if (Math.abs(up) > BAR_SLOP) {
			settleBarPull(false)
			return
		}
		if (barTapped && now - barTapped <= BAR_TAPS) {
			barSend()
			return
		}
		barTapped = now
		settleBarPull(false)
	}
	listen(sendBar, "pointerup", (event) => barLift(event, false))
	listen(sendBar, "pointercancel", (event) => barLift(event, true))
	// Page-level lift recovery in case iOS Safari delivers pointerup/touchend outside `sendBar`.
	listen(
		document,
		"pointerup",
		(event) => {
			if (barHold && event.pointerId === barHold.pointer && !sendBar.contains(event.target)) barLift(event, false)
		},
		true
	)
	listen(
		document,
		"pointercancel",
		(event) => {
			if (barHold && event.pointerId === barHold.pointer && !sendBar.contains(event.target)) barLift(event, true)
		},
		true
	)
	listen(
		document,
		"touchend",
		(event) => {
			if (!barHold || event.touches?.length) return
			const lifted = event.changedTouches?.[0]
			barLift({clientY: lifted?.clientY}, false)
		},
		true
	)
	listen(
		document,
		"touchcancel",
		() => {
			if (barHold) barLift({}, true)
		},
		true
	)
	listen(sendBar, "click", (event) => {
		event.preventDefault()
		if (event.detail === 0) barSend()
	})
	listen(sendBar, "mousedown", (event) => event.preventDefault())

	for (const control of [attachButton, recordButton, recording, send, mentions]) {
		listen(control, "pointerdown", (event) => event.preventDefault())
		listen(control, "mousedown", (event) => event.preventDefault())
	}
	const partyIndex = (event) => {
		const row = event.target.closest?.(".pbx-party")
		return row && mentions.contains(row) ? Number(row.dataset.index) : -1
	}
	// A voice message's transcript, corrected in its menu, takes Enter as the box does: Enter keeps what is typed and
	// closes the menu, back to the box; Shift+Enter starts a new line (a transcript has paragraphs), as Enter does when
	// typing on a touch screen. Enter never reaches the box. What is typed is kept too once it loses focus (a press
	// elsewhere), and handed to the host, which saves it; Escape puts back what it said. Emptied, it is put back too.
	const transcriptIn = (event) => {
		const said = event.target.closest?.(".voice-said-text[data-editable]")
		return said && preview.contains(said) ? said : null
	}
	listen(preview, "keydown", (event) => {
		const said = transcriptIn(event)
		if (!said || event.isComposing) return
		if (event.key === "Escape") {
			event.preventDefault()
			event.stopPropagation()
			said.textContent = typeof previewedFile?.transcript === "string" ? previewedFile.transcript.trim() : ""
			said.blur()
		} else if (event.key === "Enter" && !event.shiftKey && !touchTyping()) {
			event.preventDefault()
			event.stopPropagation()
			hidePreview()
			editor.focus({preventScroll: true})
		} else if (event.key === "Enter") {
			// (The new line is the field's own; nothing around it takes Enter for sending.)
			event.stopPropagation()
		}
	})
	listen(preview, "focusout", (event) => {
		const said = transcriptIn(event)
		if (said) keepTranscript(said)
	})
	// Two quick taps on a word of a transcript being corrected select that word, and only it: an iPhone's own double
	// tap there selected everything from the word to the transcript's end. The second tap's lift is the box's, never
	// the browser's (no zoom, no selection of its own).
	let saidTap = null
	listen(
		preview,
		"touchend",
		(event) => {
			const said = transcriptIn(event)
			const point = event.changedTouches?.[0]
			if (!said || !point || event.touches.length) {
				saidTap = null
				return
			}
			const now = Date.now()
			const again =
				saidTap && saidTap.said === said && now - saidTap.at <= DOUBLE_TAP && Math.hypot(point.clientX - saidTap.x, point.clientY - saidTap.y) <= TAP_SLOP * 3
			if (!again) {
				saidTap = {said, at: now, x: point.clientX, y: point.clientY}
				return
			}
			saidTap = null
			if (!selectWordAt(said, point.clientX, point.clientY)) return
			if (event.cancelable !== false) event.preventDefault()
		},
		{passive: false}
	)

	listen(mentions, "click", (event) => {
		const index = partyIndex(event)
		if (index >= 0) chooseMention(index)
	})
	listen(mentions, "pointermove", (event) => {
		if (event.pointerType !== "mouse") return
		const index = partyIndex(event)
		if (index < 0 || index === chosen) return
		chosen = index
		markChosen(false)
	})
	listen(send, "click", () => submit())
	listen(attachButton, "click", () => {
		if (!disabled) notify("onAttach")
	})
	// A recording starts (or pauses, or carries on) on a click, as every button acts: a phone grants the microphone
	// only to a tap whose finger has lifted, never to a finger coming down.
	for (const control of [recordButton, recording]) {
		listen(control, "click", () => {
			if (!disabled) notify("onRecord")
		})
	}

	// ---- The handle ------------------------------------------------------------------------------------------------

	// What is written: the text and its files. The voice message being recorded is none of them: while it records,
	// `voiceAt` says where it is, in characters (code points) of the text.
	function getContent() {
		const {text, files} = current()
		let kept = ""
		let count = 0
		let index = 0
		let voiceAt = null
		const keptFiles = []
		for (const char of text) {
			if (char === OBJECT) {
				const file = files[index++]
				if (isRecording(file)) {
					if (!file.finishing && !file.elsewhere && voiceAt === null) voiceAt = count
					continue
				}
				keptFiles.push(copyFile(file))
			}
			kept += char
			count++
		}
		const content = {text: kept, files: keptFiles}
		if (voiceAt !== null) content.voiceAt = voiceAt
		return content
	}

	function setContent(content) {
		if (destroyed) return
		hideMentions()
		suggestion = null
		takenSpace = null
		askedFor = null
		clearTimeout(suggestTimer)
		const recordingNow = recordingFile && !recordingFile.finishing && model.files.includes(recordingFile)
		model = normalise(content)
		// (A voice message recording stays, after what is put in.)
		if (recordingNow) model = {text: model.text + OBJECT, files: [...model.files, recordingFile]}
		remembered = null
		resetHistory()
		if (!holdsWords()) hidePills(true)
		render(true, focused() ? atEnd() : null)
	}

	// Where a chip goes in the text: at the live caret (never over a picked voice message), else at the remembered caret
	// or the end. Never with a space character of its own: the room between a file and the words beside it is its own
	// margin (prompt.css, `--chip-gap`), nothing to delete or leave behind once the file is gone.
	function chipPlace() {
		const text = model.text
		const picked = voicePicked()
		if (picked) return {offset: afterVoice(picked).start, insert: OBJECT}
		const range = (!lifting && focused() && readSelection()) || remembered
		if (!range) return {offset: text.length, insert: OBJECT}
		return {offset: clamp(range.end, 0, text.length), insert: OBJECT}
	}

	function insertFile(description) {
		if (destroyed || !description || typeof description !== "object") return
		if (composing) adoptScreen()
		// The voice message just recorded takes its recording's place.
		if (isVoice(description) && recordingFile && recordingFile.finishing && model.files.includes(recordingFile)) {
			const file = recordingFile
			// (Picked as it stopped, it stays picked once in: Delete throws it away at once.)
			const range = (focused() && readSelection()) || remembered
			const picked = !!range && range.end - range.start === 1 && model.text[range.start] === OBJECT &&
				model.files[countObjects(model.text, 0, range.start)] === file
			recordingFile = null
			clearTimeout(finishTimer)
			const heard = file.heard
			// (The same file, so every step of the history holds the voice message too.)
			for (const name of Object.keys(file)) delete file[name]
			Object.assign(file, copyFile(description))
			// (What was heard as it recorded shows in its menu until its transcript is made.)
			if (typeof heard === "string" && heard && !file.transcript) file.heard = heard
			for (const chip of editor.querySelectorAll(".pbx-chip")) if (chip[FILE] === file) drawChip(chip, file)
			// (Its menu, if it shows, is the voice message's now.)
			if (previewed && previewed[FILE] === file) showPreview(previewed)
			refresh()
			emit()
			caretAfter(file)
			if (picked) pickFile(file)
			return
		}
		const file = copyFile(description)
		const {offset, insert} = chipPlace()
		// On touch, focusing would raise the keyboard unasked.
		if (!disabled && !isTouch() && !focused()) editor.focus({preventScroll: true})
		edit(offset, offset, insert, [file], "file", collapsed(offset + insert.length))
	}

	// The file `file` picked alone (a voice message just recorded, say), the box taking focus on a computer; what is
	// typed while a voice message is picked goes after it (`voicePicked`).
	function pickFile(file) {
		const index = model.files.indexOf(file)
		if (index < 0) return
		let at = -1
		for (let i = 0, seen = -1; i < model.text.length; i++) {
			if (model.text[i] !== OBJECT || ++seen !== index) continue
			at = i
			break
		}
		if (at < 0) return
		const range = {start: at, end: at + 1, backward: false}
		remembered = range
		if (!focused() && !isTouch() && !disabled && !lifting) editor.focus({preventScroll: true})
		if (focused()) writeSelection(range)
		refresh()
	}

	// The caret after a voice message just recorded, to write on beside it (its margin keeps the words apart from it,
	// with no space character): a box without focus takes it, on a computer, its caret after the voice message, to
	// write on at once (the record key stopped it, from anywhere).
	function caretAfter(file) {
		const index = model.files.indexOf(file)
		if (index < 0) return
		let at = -1
		for (let i = 0, seen = -1; i < model.text.length; i++) {
			if (model.text[i] !== OBJECT || ++seen !== index) continue
			at = i
			break
		}
		if (at < 0) return
		if (!focused() && !disabled && !isTouch() && !lifting) takeFocusAt(collapsed(at + 1))
	}

	// The box takes focus, its caret at `range`.
	function takeFocusAt(range) {
		editor.focus({preventScroll: true})
		remembered = range
		if (!focused()) return
		writeSelection(range)
		scheduleCaret(true)
	}

	// ---- The voice message being recorded, in the text -------------------------------------------------------------

	// A recording starts: its chip goes where the caret is, and the caret after it, to write on beside it.
	function startRecording(label) {
		if (recordingFile && model.files.includes(recordingFile)) {
			// (Said stopped and recording again in the same moment, a flicker of the state: it never stopped, so its
			// chip records on, its time running, rather than waiting for a voice message that will not come.)
			if (recordingFile.finishing && recordingFile.justFinished) {
				const file = recordingFile
				clearTimeout(finishTimer)
				delete file.finishing
				delete file.justFinished
				if (label) file.voice_label = label
				for (const chip of editor.querySelectorAll(".pbx-rec-chip")) if (chip[FILE] === file) drawChip(chip, file)
			}
			return
		}
		clearTimeout(finishTimer)
		if (composing) adoptScreen()
		recordingFile = {key: `recording-${Date.now()}`, name: "", recording: true, voice_label: label || "0:00"}
		const {offset, insert} = chipPlace()
		// (It starts picked, the box focused, as a file clicked: Delete throws it away at once. What is typed goes after
		// it, never over it: `voicePicked`.)
		const at = offset + insert.indexOf(OBJECT)
		edit(offset, offset, insert, [recordingFile], "file", {start: at, end: at + 1, backward: false})
		// (On a computer, however it started, the record key from anywhere included: picked in a box with focus.)
		if (!focused() && (lastPointer === "mouse" || !isTouch()) && !disabled) editor.focus({preventScroll: true})
		// (Picked where its chip is now: what the host did as it changed may have moved it.)
		const index = model.files.indexOf(recordingFile)
		if (index >= 0) {
			let chipAt = -1
			for (let i = 0, seen = -1; i < model.text.length; i++) {
				if (model.text[i] === OBJECT && ++seen === index) {
					chipAt = i
					break
				}
			}
			if (chipAt >= 0) remembered = {start: chipAt, end: chipAt + 1, backward: false}
		}
		if (focused() && remembered) writeSelection(remembered)
		refresh()
	}

	// A voice message picked alone (as it records or comes in, or clicked or tapped): the selection, else nothing.
	// What is typed never takes its place, only Delete or Backspace does: a key pressed by mistake would throw away a
	// recording that cannot be made again (`typingRange`). (Another file picked is a selection as any: typing replaces
	// it, and it is attached again in a moment.)
	function voicePicked() {
		if (!model.files.length) return null
		const range = (focused() && readSelection()) || remembered
		if (!range || range.end - range.start !== 1 || model.text[range.start] !== OBJECT) return null
		const file = model.files[countObjects(model.text, 0, range.start)]
		return isVoice(file) || isRecording(file) ? range : null
	}

	// A voice message picked that an input method's key stepped past (`voicePicked`), till the input that key brings.
	let steppedPast = null

	// Where what is typed goes while a voice message is picked: after it and the space that follows it.
	function afterVoice(range) {
		const next = model.text[range.end]
		return collapsed(range.end + (next === " " || next === "\t" || next === "\u00a0" ? 1 : 0))
	}

	// Whether an input (`beforeinput`) would write over the voice message picked (`picked`): it says where it writes
	// (its target), and that takes it in; or it says nothing, writing over the selection.
	function aimsAt(event, picked) {
		const target = event.getTargetRanges ? event.getTargetRanges()[0] : null
		if (!target) return true
		const state = scan()
		const a = offsetOf(state, target.startContainer, target.startOffset)
		const b = offsetOf(state, target.endContainer, target.endOffset)
		return Math.min(a, b) <= picked.start && Math.max(a, b) >= picked.end
	}

	// What is heard so far of the voice message being recorded (the host asks the server as it records): shown in its
	// transcript's menu, as it grows.
	function setRecordingTranscript(text) {
		const file = recordingFile
		if (destroyed || !file || typeof text !== "string" || file.heard === text) return
		file.heard = text
		if (previewed && previewed[FILE] === file) showPreview(previewed)
	}

	// Its time, as it runs.
	function showRecordingTime(label) {
		const file = recordingFile
		if (!file || file.finishing || !label || file.voice_label === label) return
		file.voice_label = label
		for (const chip of editor.querySelectorAll(".pbx-rec-chip")) if (chip[FILE] === file) drawChip(chip, file)
	}

	// The recording stopped: its chip waits for its voice message (`insertFile`), which takes its place; if none
	// comes (it was thrown away elsewhere, or could not be made), it goes.
	function finishRecording() {
		const file = recordingFile
		if (!file) return
		if (!model.files.includes(file)) {
			recordingFile = null
			removeFile(file.key)
			return
		}
		file.finishing = true
		// (Only for this moment: recording again later is another recording.)
		file.justFinished = true
		Promise.resolve().then(() => delete file.justFinished)
		for (const chip of editor.querySelectorAll(".pbx-rec-chip")) if (chip[FILE] === file) drawChip(chip, file)
		clearTimeout(finishTimer)
		finishTimer = setTimeout(() => {
			if (destroyed || recordingFile !== file) return
			recordingFile = null
			removeFile(file.key)
		}, 30000)
	}

	function updateFile(key, patch) {
		if (destroyed || !patch || typeof patch !== "object") return
		key = String(key)
		const targets = new Set()
		const collect = (files) => {
			for (const file of files) if (file && String(file.key) === key) targets.add(file)
		}
		collect(model.files)
		for (const entry of history) collect(entry.files)
		if (clipboard) collect(clipboard.files)
		if (composing) collect(scan().files)
		if (!targets.size) return
		const shown = current().files.some((file) => targets.has(file))
		for (const file of targets) Object.assign(file, copyFile(patch))
		for (const chip of editor.querySelectorAll(".pbx-chip")) if (targets.has(chip[FILE])) drawChip(chip, chip[FILE])
		// (Its menu, if it shows, shows what changed: a transcript made, or corrected. One being corrected there as
		// more of it comes keeps what is typed, the rest put at its end.)
		if (previewed && targets.has(previewed[FILE])) {
			const typing = document.activeElement
			if (typing && preview.contains(typing) && typing.hasAttribute?.("data-editable")) growTranscript(typing, patch)
			else showPreview(previewed)
		}
		if (shown) emit()
	}

	// The text and files without the file `key`, and how an offset moves with it.
	function withoutFile(text, files, key) {
		let kept = ""
		const keptFiles = []
		const removed = []
		let index = 0
		for (let i = 0; i < text.length; i++) {
			const char = text[i]
			if (char === OBJECT) {
				const file = files[index++]
				if (file && String(file.key) === key) {
					removed.push(i)
					continue
				}
				keptFiles.push(file)
			}
			kept += char
		}
		const move = (offset) => offset - removed.filter((position) => position < offset).length
		const moveRange = (range) => range && {start: move(range.start), end: move(range.end), backward: range.backward}
		return {text: kept, files: keptFiles, changed: removed.length > 0, moveRange}
	}

	function removeFile(key) {
		if (destroyed) return
		key = String(key)
		// Out of every step too, so undo never brings it back; a step left doing nothing goes.
		const steps = []
		history.forEach((entry, index) => {
			const result = withoutFile(entry.text, entry.files, key)
			const step = result.changed
				? {text: result.text, files: result.files, range: result.moveRange(entry.range), before: result.moveRange(entry.before)}
				: entry
			const previous = steps[steps.length - 1]
			const same =
				previous &&
				previous.text === step.text &&
				previous.files.length === step.files.length &&
				previous.files.every((file, i) => file === step.files[i])
			if (same) {
				if (index <= at) at--
			} else steps.push(step)
		})
		history = steps
		at = clamp(at, 0, history.length - 1)
		lastKind = null
		if (clipboard && clipboard.files.some((file) => String(file.key) === key)) clipboard = null
		if (composing) adoptScreen()
		const result = withoutFile(model.text, model.files, key)
		if (!result.changed) return
		const range = focused() ? readSelection() : null
		model = {text: result.text, files: result.files}
		remembered = result.moveRange(remembered)
		render(true, range ? result.moveRange(range) : null)
		emit()
	}

	function clear() {
		if (destroyed) return
		hideMentions()
		const showing = !lifting && editor.firstChild !== null
		model = {text: "", files: []}
		remembered = null
		// (What is suggested for the same words may differ now: the message just sent is among the latest.)
		suggestion = null
		takenSpace = null
		askedFor = null
		clearTimeout(suggestTimer)
		hidePills(true)
		resetHistory()
		if (showing) {
			lifting = true
			hideCaret()
			placeholder.removeAttribute("data-shown")
			editor.classList.add("pbx-lifting")
			liftTimer = setTimeout(() => {
				liftTimer = 0
				// (The box then shrinks to its one line smoothly, rather than at once: from its height with the text sent
				// to its height empty.)
				const before = root.offsetHeight
				render(true, focused() ? collapsed(0) : null)
				const after = root.offsetHeight
				const still = typeof matchMedia === "function" && matchMedia("(prefers-reduced-motion: reduce)").matches
				if (before > after + 1 && !still && typeof root.animate === "function") {
					root.animate([{height: `${before}px`}, {height: `${after}px`}], {
						duration: 240,
						easing: "cubic-bezier(0.32, 0.72, 0, 1)",
					})
				}
			}, 170)
		} else render(true, focused() ? collapsed(0) : null)
		updateReady()
	}

	// The box takes focus, its caret where it last was (or, with `{end: true}`, after its last character or file: a
	// conversation shown again, ready for Enter to send what it holds).
	function focus(options) {
		if (destroyed) return
		editor.focus({preventScroll: true})
		if (!focused()) return
		const length = model.text.length
		const range = remembered && !(options && options.end)
			? {start: clamp(remembered.start, 0, length), end: clamp(remembered.end, 0, length), backward: remembered.backward}
			: atEnd()
		writeSelection(range)
		scheduleCaret(true)
	}

	// A voice message recorded on another device of the person's (`setRecording` with "elsewhere"): its chip at the
	// text's end, its time running as there, its transcript's menu showing what is heard of it; the microphone is not
	// red here, and nothing here stops it or throws it away. Its chip comes and goes without a change of the content:
	// this device is not writing.
	function showElsewhere(label) {
		if (recordingFile && !recordingFile.elsewhere) return
		if (!recordingFile) recordingFile = {key: `elsewhere-${Date.now()}`, name: "", recording: true, elsewhere: true, voice_label: label || "0:00"}
		if (model.files.includes(recordingFile)) return
		const kept = focused() ? readSelection() : null
		model = {text: model.text + OBJECT, files: [...model.files, recordingFile]}
		render(true, kept)
	}

	function hideElsewhere() {
		const file = recordingFile
		if (!file || !file.elsewhere) return
		recordingFile = null
		const index = model.files.indexOf(file)
		if (index < 0) return
		const kept = focused() ? readSelection() : null
		let seen = -1
		let text = ""
		for (const char of model.text) {
			if (char === OBJECT && ++seen === index) continue
			text += char
		}
		model = {text, files: model.files.filter((f) => f !== file)}
		render(true, kept && {start: Math.min(kept.start, text.length), end: Math.min(kept.end, text.length), backward: kept.backward})
	}

	function setRecording(update) {
		if (destroyed) return
		const given = update && update.state
		const state = given === "recording" || given === "paused" || given === "elsewhere" ? given : "idle"
		const label = update && update.label != null ? String(update.label) : ""
		if (state === "elsewhere") {
			if (recordingState !== "elsewhere" && recordingState !== "idle") return
			recordingState = "elsewhere"
			showElsewhere(label)
			showRecordingTime(label)
			updateReady()
			return
		}
		if (recordingState === "elsewhere") {
			hideElsewhere()
			recordingState = "idle"
		}
		if (recordingTime.textContent !== label) recordingTime.textContent = label
		if (state !== recordingState) {
			const was = recordingState
			recordingState = state
			// (Files can still be attached and words written while a voice message records: they go with it.)
			if (state === "idle") {
				root.removeAttribute("data-rec")
				recording.hidden = true
				recordButton.hidden = false
				finishRecording()
			} else {
				root.setAttribute("data-rec", state)
				// In a conversation, the recording shows in the text, as a chip (`startRecording`), and the record
				// button stays, to stop it. In the glass look, its pill takes the record button's place.
				recording.hidden = bubble
				recordButton.hidden = !bubble
				// The glyph changes with the state only, so the dot's pulse never starts over on a tick.
				recordingGlyph.replaceChildren(state === "recording" ? element("span", "pbx-rec-dot") : icon("pause"))
				if (was === "idle" && takesFiles) startRecording(label)
			}
			updateReady()
			layout()
			if (suggesting) drawPills()
		}
		if (state !== "idle") showRecordingTime(label)
		const action = state === "recording" ? labels.pause : labels.resume
		const recordLabel =
			state === "paused"
				? labels.resume
				: state === "recording" && bubble
					? withKey(tr("Put it in the message"), labels.stopKey)
					: withKey(labels.record, labels.recordKey)
		recordButton.title = recordLabel
		recordButton.setAttribute("aria-label", recordLabel)
		recording.title = action
		recording.setAttribute("aria-label", label ? `${action} (${String(labels.recording).replace("{time}", label)})` : action)
	}

	function setDisabled(flag) {
		if (destroyed) return
		flag = !!flag
		if (flag !== disabled) {
			disabled = flag
			root.toggleAttribute("data-disabled", flag)
			editor.contentEditable = flag ? "false" : EDITABLE
			if (flag) editor.setAttribute("aria-disabled", "true")
			else editor.removeAttribute("aria-disabled")
			attachButton.disabled = flag
			recordButton.disabled = flag
			send.disabled = flag
			recording.disabled = flag
			if (flag) hideMentions()
			applyInputMode()
			if (suggesting) drawPills()
		}
		updateReady()
	}

	// Who may be mentioned: the list follows at once if it shows.
	function setParties(list) {
		if (destroyed) return
		parties = (Array.isArray(list) ? list : [])
			.filter((party) => party && typeof party === "object" && typeof party.username === "string" && party.username)
			.map(prepareParty)
		updateMentions(false)
	}

	function destroy() {
		if (destroyed) return
		ownKeyboard()?.hide?.(keyboardHooks, true)
		destroyed = true
		if (move) clearTimeout(move.timer)
		move = null
		allowClick()
		hideMentions()
		hidePreview()
		endLift()
		cancelAnimationFrame(caretFrame)
		clearTimeout(typingTimer)
		clearTimeout(swallowTimer)
		clearTimeout(finishTimer)
		clearTimeout(suggestTimer)
		clearBarPullTimers()
		stopWaiting()
		sizes.disconnect()
		for (const cleanup of cleanups.splice(0)) cleanup()
		root.remove()
		boxes.delete(instance)
		if (!boxes.size) watchModifiers(false)
	}

	// ---- Starting ----------------------------------------------------------------------------------------------------

	const instance = {
		showLinks: (live) => root.toggleAttribute("data-linky", live),
		editor,
		takesFiles,
		// (Enter pressed with the focus elsewhere in the conversation: see `onEnterAnywhere`.)
		sendFromAway: () => {
			if (!disabled && !lifting) submit()
		},
		// (Files pasted with the focus elsewhere in the conversation: see `onPasteAnywhere`.)
		pasteFilesFromAway: (files) => {
			if (disabled || lifting || !takesFiles || !files?.length) return
			if (!isTouch() && !focused()) editor.focus({preventScroll: true})
			const range = typingRange()
			if (range.start !== range.end) edit(range.start, range.end, "", [], "paste", collapsed(range.start))
			else remembered = collapsed(range.start)
			notify("onFiles", files)
		},
	}
	if (!boxes.size) watchModifiers(true)
	boxes.add(instance)
	instance.showLinks(linksLive)

	model = normalise(options.initial)
	resetHistory()
	render(true, null)
	applyInputMode()
	host.append(root)
	const stopWaiting = whenStyled(() => {
		if (destroyed) return
		root.style.removeProperty("opacity")
		layout()
	})

	return {
		insertFile,
		updateFile,
		removeFile,
		getContent,
		setContent,
		clear,
		focus,
		setRecording,
		setRecordingTranscript,
		setDisabled,
		setParties,
		setSuggesting,
		offerSuggestion,
		destroy,
	}
}
