// Loads the message box (public/prompt/prompt.js) in a sandbox with the fake DOM and hands back its inner functions, for
// the tests beside this file. Run them with Node: for test in crates/web/tests/prompt/*.test.mjs; do node "$test"; done
import fs from "node:fs"
import vm from "node:vm"
import {FakeElement, NodeConst, document, selection} from "./fakedom.mjs"

const NAMES = [
	"layoutOf",
	"treePrint",
	"domPrint",
	"buildTree",
	"scanEditor",
	"offsetIn",
	"pointIn",
	"inOwnText",
	"nextStop",
	"previousStop",
	"wordBefore",
	"wordAfter",
	"wordAround",
	"lineStartOf",
	"lineEndOf",
	"normalise",
	"OBJECT",
	"ANCHOR",
	"APPLE",
]

export function load(file, platform = "Linux x86_64") {
	let source = fs.readFileSync(file, "utf8")
	source = source.replaceAll("import.meta.url", JSON.stringify("http://test/prompt/prompt.js"))
	source += `\n;globalThis.__pbx = {${NAMES.map((name) => `${name}: typeof ${name} === "undefined" ? undefined : ${name}`).join(", ")}}\n`
	const frames = []
	const observers = []
	const context = vm.createContext({
		// (A window that keeps its listeners, for what is pressed with the focus outside the box.)
		window: new FakeElement("window"),
		document,
		getSelection: () => selection,
		getComputedStyle: () => ({
			getPropertyValue: () => "",
			fontSize: "16px",
			lineHeight: "24px",
			paddingLeft: "0px",
			paddingTop: "0px",
			marginLeft: "0px",
		}),
		// (Each kept, with what it calls, for a test to say a size changed: `observers`.)
		ResizeObserver: class {
			constructor(callback) {
				this.callback = callback
				observers.push(this)
			}
			observe() {}
			disconnect() {}
		},
		requestAnimationFrame: (callback) => frames.push(callback),
		cancelAnimationFrame() {},
		setTimeout,
		clearTimeout,
		Node: NodeConst,
		navigator: {platform},
		URL,
		matchMedia: () => ({matches: false, addEventListener() {}, removeEventListener() {}}),
		structuredClone,
		// (The host's, which a test may stand in for.)
		fetch: (...args) => globalThis.fetch(...args),
		console,
	})
	vm.runInContext(source, context, {filename: file})
	context.__pbx.window = context.window
	context.__pbx.frames = frames
	context.__pbx.observers = observers
	return context.__pbx
}
