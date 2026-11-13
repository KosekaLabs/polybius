// A separate bundle (`mermaid.js`, about half of Excalidraw's weight) for the Mermaid-to-Excalidraw
// conversion, loaded by `mermaid-shim.js` only when a diagram is converted or Mermaid text is pasted.

import {parseMermaidToExcalidraw} from "@excalidraw/mermaid-to-excalidraw"

window.__polybiusMermaid = {parseMermaidToExcalidraw}
