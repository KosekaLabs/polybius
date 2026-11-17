// Builds the self-hosted Excalidraw island for the Polybius web client.
//
// Output, in `crates/web/public/whiteboard/` (served at `/whiteboard/`):
// - `excalidraw.js`: a minified ES2020 IIFE with Excalidraw, React and ReactDOM bundled in, which defines
//   `window.polybiusWhiteboard` (see `src/index.jsx`);
// - `excalidraw.css`: Excalidraw's stylesheet plus a few overrides (`src/overrides.css`), loaded separately;
// - `mermaid.js`: the Mermaid-to-Excalidraw converter, loaded by `excalidraw.js` only when it is needed;
// - `*.LEGAL.txt`: the licence comments esbuild found in the bundled sources;
// - `THIRD-PARTY-LICENSES.txt`: every npm package bundled in either script, with its version, licence and licence text;
// - `fonts/`: Excalidraw's fonts, which it fetches from `window.EXCALIDRAW_ASSET_PATH`.
//
// Run with `npm run build` from this directory. Xiaolai (the 12 MB Chinese/Japanese/Korean handwriting fallback,
// fetched only when such text is drawn) is left out unless `WHITEBOARD_WITH_CJK=1`; including it needs its line in
// the repository's NOTICE (SIL Open Font License 1.1).

import {build} from "esbuild"
import {cp, mkdir, readFile, readdir, rm, stat, writeFile} from "node:fs/promises"
import {dirname, join, relative, sep} from "node:path"
import {fileURLToPath} from "node:url"

const here = dirname(fileURLToPath(import.meta.url))
const out = join(here, "..", "public", "whiteboard")
const pkg = join(here, "node_modules", "@excalidraw", "excalidraw", "dist", "prod")
const skipCjk = process.env.WHITEBOARD_WITH_CJK !== "1"

// Only the strings of the interface's languages are kept, English and French (Excalidraw falls back to English for
// any other); the other 54 locales would otherwise all be inlined, since an IIFE cannot load chunks lazily. A language
// added to the web client (`crates/web/src/i18n.rs`) is added here and in `src/index.jsx`'s `LANGUAGES`.
const KEPT_LOCALES = /^\.\/locales\/(en|fr-FR|percentages)-[A-Z0-9]+\.js$/

const selfHosting = {
	name: "polybius-self-hosting",
	setup(b) {
		b.onResolve({filter: /^\.\/locales\//}, (args) =>
			KEPT_LOCALES.test(args.path) ? undefined : {path: args.path, namespace: "empty-locale"}
		)
		b.onLoad({filter: /.*/, namespace: "empty-locale"}, () => ({contents: "export default {}", loader: "js"}))

		// When a font is missing at the asset path, Excalidraw falls back to esm.sh. Point that fallback at our
		// own origin instead (the directory the bundle was loaded from), so nothing is ever fetched elsewhere.
		b.onLoad({filter: /@excalidraw[\\/]excalidraw[\\/]dist[\\/]prod[\\/].*\.js$/}, async (args) => {
			let contents = await readFile(args.path, "utf8")
			const fallback = /`https:\/\/esm\.sh\/\$\{.*?\/dist\/prod\/`/
			if (fallback.test(contents)) contents = contents.replace(fallback, "window.__polybiusWhiteboardBase")
			if (contents.includes("https://esm.sh/")) throw new Error(`esm.sh still referenced in ${args.path}`)
			return {contents, loader: "js"}
		})
	},
}

await rm(out, {recursive: true, force: true})
await mkdir(out, {recursive: true})

const common = {
	outdir: out,
	bundle: true,
	format: "iife",
	target: "es2020",
	minify: true,
	legalComments: "external",
	metafile: true,
	conditions: ["production"],
	define: {"process.env.NODE_ENV": '"production"', "import.meta.env": "{}"},
	logLevel: "warning",
}

const main = await build({
	...common,
	entryPoints: {excalidraw: join(here, "src", "index.jsx")},
	jsx: "automatic",
	// Runs before any module: the asset base defaults to the directory this script was loaded from.
	banner: {
		js: `(()=>{var s=document.currentScript,b=s&&s.src?new URL("./",s.src).href:new URL("/whiteboard/",location.href).href;window.__polybiusWhiteboardBase=b;if(window.EXCALIDRAW_ASSET_PATH===void 0)window.EXCALIDRAW_ASSET_PATH=b})();`,
	},
	// The stylesheet's own fonts (Assistant, for the interface) stay relative: `./fonts/` next to it.
	external: ["*.woff2"],
	// Mermaid (more than 3 MB minified) goes into its own bundle, loaded on first use.
	alias: {"@excalidraw/mermaid-to-excalidraw": join(here, "src", "mermaid-shim.js")},
	plugins: [selfHosting],
})

const mermaid = await build({...common, entryPoints: {mermaid: join(here, "src", "mermaid.js")}})

// Every npm package whose code ended up in a bundle, found from esbuild's list of inputs, with its licence text.
const packages = new Map()
for (const input of [...Object.keys(main.metafile.inputs), ...Object.keys(mermaid.metafile.inputs)]) {
	const parts = input.split(/[\\/]/)
	const at = parts.lastIndexOf("node_modules")
	if (at < 0) continue
	const name = parts[at + 1].startsWith("@") ? `${parts[at + 1]}/${parts[at + 2]}` : parts[at + 1]
	const dir = join(here, ...parts.slice(0, at + 1 + name.split("/").length))
	packages.set(dir, name)
}
const LICENCE_FILES = /^(licen[cs]e|copying|notice)(\.(md|txt|markdown))?$/i
const sections = []
for (const [dir, name] of [...packages].sort((a, b) => a[1].localeCompare(b[1]) || a[0].localeCompare(b[0]))) {
	const manifest = JSON.parse(await readFile(join(dir, "package.json"), "utf8"))
	const licence = typeof manifest.license === "string" ? manifest.license : JSON.stringify(manifest.license ?? "unknown")
	const texts = []
	for (const file of (await readdir(dir)).filter((f) => LICENCE_FILES.test(f)).sort()) {
		texts.push((await readFile(join(dir, file), "utf8")).trim())
	}
	const where = relative(here, dir).split(sep).join("/")
	sections.push(
		`${name} ${manifest.version} (${licence})\n${where}\n\n${
			texts.join("\n\n") ||
			`The package ships no licence file; its package.json declares the licence above, whose text is at https://spdx.org/licenses/${encodeURIComponent(licence)}.html.${
				name === "@excalidraw/excalidraw" ? "\nCopyright (c) 2020 Excalidraw." : ""
			}`
		}`
	)
}
await writeFile(
	join(out, "THIRD-PARTY-LICENSES.txt"),
	`The npm packages bundled in excalidraw.js and mermaid.js, with their licences (generated by build.mjs).\n\n${sections.join(`\n\n${"=".repeat(78)}\n\n`)}\n`
)
console.log(`${packages.size} bundled packages listed in THIRD-PARTY-LICENSES.txt`)

await cp(join(pkg, "fonts"), join(out, "fonts"), {
	recursive: true,
	filter: (src) => !(skipCjk && /[\\/]Xiaolai([\\/]|$)/.test(src)),
})
// The fonts' licences (the npm package ships none): the SIL Open Font License and Comic Shanns's MIT License.
await cp(join(here, "FONTS-LICENSE.txt"), join(out, "fonts", "LICENSE.txt"))

async function size(path) {
	const s = await stat(path)
	if (!s.isDirectory()) return s.size
	let total = 0
	for (const entry of await readdir(path)) total += await size(join(path, entry))
	return total
}
const mb = (n) => `${(n / 1024 / 1024).toFixed(2)} MB`
for (const entry of (await readdir(out)).sort()) {
	console.log(`${relative(here, join(out, entry)).padEnd(40)} ${mb(await size(join(out, entry)))}`)
}
console.log(`${"total".padEnd(40)} ${mb(await size(out))}`)
