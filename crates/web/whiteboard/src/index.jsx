// The whiteboard island: Excalidraw (MIT) mounted by the Rust client through a tiny global API.
//
//   window.polybiusWhiteboard.mount(element, scene, dark, onChange)
//   window.polybiusWhiteboard.setDark(element, dark)
//   window.polybiusWhiteboard.flush(element)
//   window.polybiusWhiteboard.unmount(element)
//
// `scene` is the JSON text of a .excalidraw file ("" for a new drawing). `onChange(json)` receives the full
// .excalidraw JSON text, at most once per second, only when the drawing itself changed.

import {createRoot} from "react-dom/client"
import {Excalidraw, MainMenu, hashElementsVersion, restore, serializeAsJSON} from "@excalidraw/excalidraw"
import "@excalidraw/excalidraw/index.css"
import "./overrides.css"

const INTERVAL = 1000

const UI_OPTIONS = {
	canvasActions: {
		changeViewBackgroundColor: true,
		clearCanvas: true,
		export: {saveFileToDisk: true},
		loadScene: false,
		saveToActiveFile: false,
		saveAsImage: true,
		toggleTheme: null,
	},
	tools: {image: true},
}

// Without a `MainMenu` child, Excalidraw shows its default one, with its social links; this one keeps only
// what works offline on a Polybius board.
const MENU = (
	<MainMenu>
		<MainMenu.DefaultItems.SaveAsImage />
		<MainMenu.DefaultItems.Export />
		<MainMenu.DefaultItems.SearchMenu />
		<MainMenu.DefaultItems.Help />
		<MainMenu.DefaultItems.ClearCanvas />
		<MainMenu.Separator />
		<MainMenu.DefaultItems.ChangeCanvasBackground />
	</MainMenu>
)

const boards = new Map()

// The interface's language, as the web client set it before any board mounts (`window.polybiusLanguage`), named as
// Excalidraw names it; English for any other (its strings are the only others built in, see build.mjs).
const LANGUAGES = {fr: "fr-FR"}
function languageCode() {
	return LANGUAGES[window.polybiusLanguage] || "en"
}

// What a board may hold: no embedded page (an "iframe" element renders its own HTML, an "embeddable" one a web page),
// and no image whose data is a link to elsewhere rather than the image itself, so opening a board never loads or runs
// anything from another host.
function safeElements(elements) {
	return (elements || []).filter((element) => element && element.type !== "iframe" && element.type !== "embeddable")
}
function safeFiles(files) {
	const kept = {}
	for (const [id, file] of Object.entries(files || {})) {
		if (file && typeof file.dataURL === "string" && file.dataURL.startsWith("data:")) kept[id] = file
	}
	return kept
}

function parseScene(scene) {
	if (typeof scene !== "string" || scene.trim() === "") return {elements: [], appState: {}, files: {}}
	const data = JSON.parse(scene)
	if (!data || typeof data !== "object" || (data.type !== undefined && data.type !== "excalidraw")) {
		throw new Error(`polybiusWhiteboard: not an .excalidraw scene (type ${JSON.stringify(data && data.type)})`)
	}
	const restored = restore({...data, elements: safeElements(data.elements), files: safeFiles(data.files)}, null, null, {
		repairBindings: true,
	})
	return {...restored, elements: safeElements(restored.elements), files: safeFiles(restored.files)}
}

// The plain .excalidraw format: type, version, source, elements, appState (background and grid size), files.
function serialize(elements, appState, files) {
	const data = JSON.parse(serializeAsJSON(elements, appState, files, "local"))
	return JSON.stringify(
		{
			type: data.type,
			version: data.version,
			source: data.source,
			elements: safeElements(data.elements),
			appState: {viewBackgroundColor: data.appState.viewBackgroundColor, gridSize: data.appState.gridSize},
			files: safeFiles(data.files),
		},
		null,
		2
	)
}

// True while a pointer gesture is reshaping the drawing: the snapshot waits for it to end.
function inGesture(appState) {
	return Boolean(
		appState.newElement ||
		appState.resizingElement ||
		appState.multiElement ||
		appState.isResizing ||
		appState.isRotating ||
		appState.selectedElementsAreBeingDragged
	)
}

class Board {
	constructor(element, scene, dark, onChange) {
		const restored = parseScene(scene)
		this.element = element
		this.dark = Boolean(dark)
		this.onChangeCallback = typeof onChange === "function" ? onChange : () => {}
		this.lastJSON = serialize(restored.elements, restored.appState, restored.files || {})
		this.lastKey = null
		this.latest = null
		this.timer = null
		this.lastEmit = 0
		this.initialData = {
			elements: restored.elements,
			appState: restored.appState,
			files: restored.files,
			scrollToContent: true,
		}
		this.handleChange = this.handleChange.bind(this)
		this.root = createRoot(element)
		this.render()
	}

	render() {
		this.root.render(
			<Excalidraw
				initialData={this.initialData}
				onChange={this.handleChange}
				theme={this.dark ? "dark" : "light"}
				UIOptions={UI_OPTIONS}
				langCode={languageCode()}
				autoFocus={false}
				handleKeyboardGlobally={false}
				aiEnabled={false}
				validateEmbeddable={false}
				detectScroll={true}
			>
				{MENU}
			</Excalidraw>
		)
	}

	// Called by Excalidraw on every state change, pointer moves included: only a change to the elements, the
	// files, the background or the grid size counts.
	handleChange(elements, appState, files) {
		const key = [
			hashElementsVersion(elements),
			Object.keys(files).sort().join(","),
			appState.viewBackgroundColor,
			appState.gridSize,
		].join("|")
		this.latest = {elements, appState, files}
		if (key === this.lastKey) return
		this.lastKey = key
		this.schedule(INTERVAL)
	}

	schedule(delay) {
		if (this.timer !== null) return
		this.timer = setTimeout(() => {
			this.timer = null
			this.flush(false)
		}, delay)
	}

	flush(force) {
		if (this.timer !== null) {
			clearTimeout(this.timer)
			this.timer = null
		}
		if (!this.latest) return
		const {elements, appState, files} = this.latest
		if (!force) {
			if (inGesture(appState)) return this.schedule(250)
			const since = Date.now() - this.lastEmit
			if (since < INTERVAL) return this.schedule(INTERVAL - since)
		}
		const json = serialize(elements, appState, files)
		if (json === this.lastJSON) return
		this.lastJSON = json
		this.lastEmit = Date.now()
		try {
			this.onChangeCallback(json)
		} catch (error) {
			console.error("polybiusWhiteboard: onChange threw", error)
		}
	}

	setDark(dark) {
		if (this.dark === Boolean(dark)) return
		this.dark = Boolean(dark)
		this.render()
	}

	unmount() {
		this.flush(true)
		this.root.unmount()
	}
}

window.polybiusWhiteboard = {
	mount(element, scene, dark, onChange) {
		if (!(element instanceof HTMLElement)) throw new Error("polybiusWhiteboard.mount: element is not an HTMLElement")
		if (boards.has(element)) this.unmount(element)
		boards.set(element, new Board(element, scene, dark, onChange))
	},
	setDark(element, dark) {
		const board = boards.get(element)
		if (board) board.setDark(dark)
	},
	// Sends the pending change through onChange now, if there is one (before deciding to load another version).
	flush(element) {
		const board = boards.get(element)
		if (board) board.flush(true)
	},
	unmount(element) {
		const board = boards.get(element)
		if (!board) return
		boards.delete(element)
		board.unmount()
	},
}
