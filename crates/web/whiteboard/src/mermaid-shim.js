// Stands in for `@excalidraw/mermaid-to-excalidraw` in the main bundle: the real module is loaded from
// `mermaid.js`, next to `excalidraw.js`, the first time Excalidraw needs it.

let loading = null

function load() {
	if (window.__polybiusMermaid) return Promise.resolve(window.__polybiusMermaid)
	if (!loading) {
		loading = new Promise((resolve, reject) => {
			const script = document.createElement("script")
			script.src = new URL("mermaid.js", window.__polybiusWhiteboardBase).href
			script.async = true
			script.onload = () =>
				window.__polybiusMermaid ? resolve(window.__polybiusMermaid) : reject(new Error("mermaid.js loaded nothing"))
			script.onerror = () => {
				loading = null
				reject(new Error(`could not load ${script.src}`))
			}
			document.head.appendChild(script)
		})
	}
	return loading
}

export async function parseMermaidToExcalidraw(definition, config) {
	const mermaid = await load()
	return mermaid.parseMermaidToExcalidraw(definition, config)
}
