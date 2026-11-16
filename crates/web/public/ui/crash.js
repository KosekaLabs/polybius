// When the app's code (Rust, compiled to WebAssembly) breaks in a way its own panic notice cannot catch (its stack
// exhausted, a trap), the page would silently stop responding. The same notice as the app's (`crash.rs`) shows then,
// made here without the app: what happened, its words in short, and Reload. Only once: a panic already showed it.

const SHOWN_CHARS = 240

// The interface's words in the language shown (the app's translations, `i18n.rs`; English until the app has started).
const tr = (words) => window.polybiusStrings?.[words] ?? words

function show(detail) {
	if (!document.body || document.querySelector(".crash")) return
	const notice = document.createElement("div")
	notice.className = "crash glass"
	notice.setAttribute("role", "alert")
	const said = document.createElement("div")
	said.className = "crash-words"
	const title = document.createElement("p")
	title.className = "crash-title"
	title.textContent = tr("Polybius hit a bug and stopped responding.")
	const small = document.createElement("p")
	small.className = "crash-detail"
	const words = String(detail || "a trap")
	small.textContent = words.length > SHOWN_CHARS ? `${words.slice(0, SHOWN_CHARS - 1)}…` : words
	// (A link to the page itself: it reloads without the app's code.)
	const reload = document.createElement("a")
	reload.className = "btn btn-small btn-primary shrink-0"
	reload.href = location.href
	reload.textContent = tr("Reload")
	said.append(title, small)
	notice.append(said, reload)
	document.body.append(notice)
}

// A trap of the app's code, or a stack exhausted (how browsers report it, the app's or any script's).
const fatal = (error) =>
	(typeof WebAssembly === "object" && error instanceof WebAssembly.RuntimeError) ||
	(error instanceof Error && /call stack|too much recursion/i.test(error.message))

addEventListener("error", (event) => {
	if (fatal(event.error)) show(event.error.message)
})
addEventListener("unhandledrejection", (event) => {
	if (fatal(event.reason)) show(event.reason.message)
})
