// A page as an agent reads it (see `browser.rs`): its text as people see it, each element one can act on given an
// id (kept on the element, so the same element keeps its id between reads): links, buttons, fields, choices, and
// images, which are only named (an agent looks at one by its id). Run in the page, given where to start in the text
// and how much of it to give.
(function (from, most) {
  const ATTR = "data-polybius";
  let next = window.__polybiusNext || 1;
  const idOf = (el) => {
    let id = el.getAttribute(ATTR);
    if (!id) {
      id = String(next++);
      el.setAttribute(ATTR, id);
    }
    return id;
  };
  const squeeze = (s) => (s || "").replace(/\s+/g, " ").trim();
  const cut = (s, n) => (s.length > n ? s.slice(0, n - 1) + "…" : s);
  const SKIP = new Set(["SCRIPT", "STYLE", "NOSCRIPT", "TEMPLATE", "HEAD", "META", "LINK", "svg", "SVG", "CANVAS"]);
  const BLOCK = new Set([
    "P", "DIV", "SECTION", "ARTICLE", "HEADER", "FOOTER", "NAV", "MAIN", "ASIDE", "UL", "OL", "TABLE", "TR",
    "FORM", "FIELDSET", "BLOCKQUOTE", "PRE", "DL", "DT", "DD", "FIGURE", "FIGCAPTION", "BR", "HR", "DETAILS",
    "SUMMARY", "LABEL", "TBODY", "THEAD", "DIALOG",
  ]);
  const ROLES = new Set(["button", "link", "tab", "menuitem", "checkbox", "switch", "radio", "option", "combobox", "textbox"]);
  const hidden = (el) => {
    if (el.getAttribute("aria-hidden") === "true" || el.hidden) return true;
    const style = getComputedStyle(el);
    return style.display === "none" || style.visibility === "hidden";
  };
  const fieldLabel = (el) => {
    const byAria = el.getAttribute("aria-label");
    if (byAria) return squeeze(byAria);
    if (el.id) {
      const label = document.querySelector(`label[for="${CSS.escape(el.id)}"]`);
      if (label) return squeeze(label.innerText);
    }
    const around = el.closest("label");
    if (around) return squeeze(around.innerText);
    return squeeze(el.getAttribute("placeholder") || el.getAttribute("name") || el.title || "");
  };
  const named = (el) => {
    const text = squeeze(el.getAttribute("aria-label") || el.innerText || el.title || el.value || "");
    if (text) return cut(text, 120);
    const img = el.querySelector && el.querySelector("img");
    return img ? (img.alt ? cut(squeeze(img.alt), 120) : "(an image)") : "";
  };
  const out = [];
  const walk = (node) => {
    if (node.nodeType === Node.TEXT_NODE) {
      out.push(node.data.replace(/\s+/g, " "));
      return;
    }
    if (node.nodeType !== Node.ELEMENT_NODE) return;
    const el = node;
    const tag = el.tagName;
    if (SKIP.has(tag) || hidden(el)) return;
    const role = el.getAttribute("role");
    if (tag === "A" && el.hasAttribute("href")) {
      let href = el.getAttribute("href") || "";
      if (!href.startsWith("javascript:")) {
        try {
          const url = new URL(el.href);
          href = url.origin === location.origin ? url.pathname + url.search + url.hash : url.href;
        } catch (_) {}
      }
      out.push(` [${idOf(el)} link: ${named(el) || "(no text)"} → ${cut(href, 100)}] `);
      return;
    }
    if (tag === "BUTTON" || (tag === "INPUT" && ["submit", "button", "reset"].includes(el.type))) {
      out.push(` [${idOf(el)} button${el.disabled ? " (disabled)" : ""}: ${named(el) || "(no text)"}] `);
      return;
    }
    if (tag === "INPUT") {
      if (el.type === "hidden") return;
      const label = fieldLabel(el);
      if (el.type === "checkbox" || el.type === "radio") {
        out.push(` [${idOf(el)} ${el.type} ${el.checked ? "on" : "off"}: ${label}] `);
      } else if (el.type === "file") {
        out.push(` [${idOf(el)} file field: ${label}] `);
      } else {
        const value = el.type === "password" ? "•".repeat(el.value.length) : el.value;
        out.push(` [${idOf(el)} field (${el.type})${label ? ` "${label}"` : ""}: ${cut(value, 200)}] `);
      }
      return;
    }
    if (tag === "TEXTAREA") {
      const label = fieldLabel(el);
      out.push(` [${idOf(el)} text area${label ? ` "${label}"` : ""}: ${cut(el.value, 500)}] `);
      return;
    }
    if (tag === "SELECT") {
      const options = [...el.options].map((o) => squeeze(o.text));
      const chosen = el.selectedIndex >= 0 ? squeeze(el.options[el.selectedIndex].text) : "";
      out.push(` [${idOf(el)} choice "${fieldLabel(el)}": ${chosen} (of: ${cut(options.join(" | "), 400)})] `);
      return;
    }
    if (tag === "IMG") {
      const box = el.getBoundingClientRect();
      if (el.alt || (box.width >= 32 && box.height >= 32)) {
        out.push(` [image ${idOf(el)}${el.alt ? `: ${cut(squeeze(el.alt), 120)}` : ""}] `);
      }
      return;
    }
    if (el.isContentEditable && !(el.parentElement && el.parentElement.isContentEditable)) {
      out.push(` [${idOf(el)} editable: ${cut(squeeze(el.innerText), 500)}] `);
      return;
    }
    if (role && ROLES.has(role)) {
      const state = el.getAttribute("aria-checked") || el.getAttribute("aria-selected");
      out.push(` [${idOf(el)} ${role}${state ? ` ${state === "true" ? "on" : "off"}` : ""}: ${named(el) || "(no text)"}] `);
      return;
    }
    const heading = /^H([1-6])$/.exec(tag);
    if (heading) out.push("\n\n" + "#".repeat(Number(heading[1])) + " ");
    else if (tag === "LI") out.push("\n- ");
    else if (tag === "TD" || tag === "TH") out.push(" | ");
    else if (BLOCK.has(tag)) out.push("\n");
    if (tag === "IFRAME") {
      try {
        if (el.contentDocument && el.contentDocument.body) walk(el.contentDocument.body);
      } catch (_) {}
    }
    for (const child of el.shadowRoot ? el.shadowRoot.childNodes : []) walk(child);
    for (const child of el.childNodes) walk(child);
    if (heading || BLOCK.has(tag)) out.push("\n");
  };
  if (document.body) walk(document.body);
  window.__polybiusNext = next;
  const text = out
    .join("")
    .replace(/[ \t]+/g, " ")
    .replace(/ *\n */g, "\n")
    .replace(/\n{3,}/g, "\n\n")
    .trim();
  return {
    title: document.title,
    url: location.href,
    text: text.slice(from, from + most),
    from: from,
    length: text.length,
    scroll: { y: Math.round(scrollY), height: document.documentElement.scrollHeight, view: innerHeight },
  };
})
