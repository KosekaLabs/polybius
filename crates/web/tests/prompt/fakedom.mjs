// A small DOM, enough for the message box (public/prompt/prompt.js) to be mounted and driven in Node: elements, text
// nodes, fragments, tree order, one selection, events dispatched by hand. No layout: a test that needs one supplies it.

export const NodeConst = {
	ELEMENT_NODE: 1,
	TEXT_NODE: 3,
	DOCUMENT_FRAGMENT_NODE: 11,
	DOCUMENT_POSITION_DISCONNECTED: 1,
	DOCUMENT_POSITION_PRECEDING: 2,
	DOCUMENT_POSITION_FOLLOWING: 4,
	DOCUMENT_POSITION_CONTAINS: 8,
	DOCUMENT_POSITION_CONTAINED_BY: 16,
}

class FakeNode {
	constructor(type) {
		this.nodeType = type
		this.parentNode = null
		this.childNodes = []
	}
	get parentElement() {
		return this.parentNode && this.parentNode.nodeType === 1 ? this.parentNode : null
	}
	get firstChild() {
		return this.childNodes[0] ?? null
	}
	get lastChild() {
		return this.childNodes[this.childNodes.length - 1] ?? null
	}
	get nextSibling() {
		if (!this.parentNode) return null
		const list = this.parentNode.childNodes
		return list[list.indexOf(this) + 1] ?? null
	}
	get previousSibling() {
		if (!this.parentNode) return null
		const list = this.parentNode.childNodes
		return list[list.indexOf(this) - 1] ?? null
	}
	_adopt(node) {
		if (typeof node === "string") node = new FakeText(node)
		if (node.nodeType === 11) {
			const kids = node.childNodes.slice()
			node.childNodes = []
			for (const kid of kids) kid.parentNode = null
			return kids
		}
		if (node.parentNode) node.remove()
		return [node]
	}
	append(...nodes) {
		for (const given of nodes)
			for (const node of this._adopt(given)) {
				node.parentNode = this
				this.childNodes.push(node)
			}
	}
	insertBefore(node, ref) {
		const kids = this._adopt(node)
		const at = ref ? this.childNodes.indexOf(ref) : this.childNodes.length
		for (const kid of kids) kid.parentNode = this
		this.childNodes.splice(at, 0, ...kids)
		return node
	}
	replaceChildren(...nodes) {
		for (const kid of this.childNodes) kid.parentNode = null
		this.childNodes = []
		this.append(...nodes)
	}
	remove() {
		if (!this.parentNode) return
		const list = this.parentNode.childNodes
		list.splice(list.indexOf(this), 1)
		this.parentNode = null
	}
	contains(other) {
		for (let node = other; node; node = node.parentNode) if (node === this) return true
		return false
	}
	_path() {
		const path = []
		for (let node = this; node; node = node.parentNode) path.unshift(node)
		return path
	}
	compareDocumentPosition(other) {
		if (other === this) return 0
		if (this.contains(other)) return NodeConst.DOCUMENT_POSITION_FOLLOWING | NodeConst.DOCUMENT_POSITION_CONTAINED_BY
		if (other.contains(this)) return NodeConst.DOCUMENT_POSITION_PRECEDING | NodeConst.DOCUMENT_POSITION_CONTAINS
		const a = this._path()
		const b = other._path()
		if (a[0] !== b[0]) return NodeConst.DOCUMENT_POSITION_DISCONNECTED
		let i = 0
		while (a[i] === b[i]) i++
		const parent = a[i - 1]
		return parent.childNodes.indexOf(a[i]) < parent.childNodes.indexOf(b[i])
			? NodeConst.DOCUMENT_POSITION_FOLLOWING
			: NodeConst.DOCUMENT_POSITION_PRECEDING
	}
	get textContent() {
		return this.childNodes.map((kid) => kid.textContent).join("")
	}
	set textContent(value) {
		this.replaceChildren(String(value))
	}
}

export class FakeText extends FakeNode {
	constructor(data) {
		super(3)
		this.data = String(data)
		this.nodeName = "#text"
	}
	get textContent() {
		return this.data
	}
	set textContent(value) {
		this.data = String(value)
	}
	cloneNode() {
		return new FakeText(this.data)
	}
}

class ClassList {
	constructor(element) {
		this.element = element
	}
	get _list() {
		return this.element.className.split(/\s+/).filter(Boolean)
	}
	contains(name) {
		return this._list.includes(name)
	}
	add(name) {
		if (!this.contains(name)) this.element.className = [...this._list, name].join(" ")
	}
	remove(name) {
		this.element.className = this._list.filter((item) => item !== name).join(" ")
	}
	toggle(name, force) {
		const on = force ?? !this.contains(name)
		if (on) this.add(name)
		else this.remove(name)
		return on
	}
}

export class FakeElement extends FakeNode {
	constructor(tag) {
		super(1)
		this.tagName = tag.toUpperCase()
		this.nodeName = this.tagName
		this.className = ""
		this.attributes = new Map()
		this.classList = new ClassList(this)
		this.dataset = {}
		this.contentEditable = "inherit"
		this.scrollTop = 0
		this.scrollHeight = 0
		this.clientHeight = 0
		this.clientLeft = 0
		this.clientTop = 0
		const props = new Map()
		this.style = {
			setProperty: (name, value) => props.set(name, value),
			removeProperty: (name) => props.delete(name),
			getPropertyValue: (name) => props.get(name) ?? "",
		}
	}
	get children() {
		return this.childNodes.filter((node) => node.nodeType === 1)
	}
	get firstElementChild() {
		return this.children[0] ?? null
	}
	setAttribute(name, value) {
		this.attributes.set(name, String(value))
	}
	getAttribute(name) {
		return this.attributes.has(name) ? this.attributes.get(name) : null
	}
	hasAttribute(name) {
		return this.attributes.has(name)
	}
	removeAttribute(name) {
		this.attributes.delete(name)
	}
	toggleAttribute(name, force) {
		const on = force ?? !this.hasAttribute(name)
		if (on) this.setAttribute(name, "")
		else this.removeAttribute(name)
		return on
	}
	// Simple selectors, alone or listed with commas: a tag, classes and attributes (`[name]`, `[name="value"]`), the
	// `data-` ones read from `dataset` too (which here is no view of the attributes).
	matches(selector) {
		return selector
			.split(",")
			.map((part) => part.trim())
			.some((part) => {
				const parsed = /^([a-zA-Z]*)((?:\.[\w-]+)*)((?:\[[\w-]+(?:="[^"]*")?\])*)$/.exec(part)
				if (!parsed) return false
				const [, tag, classes, attrs] = parsed
				if (tag && this.tagName !== tag.toUpperCase()) return false
				for (const name of classes.split(".").filter(Boolean)) if (!this.classList.contains(name)) return false
				for (const [, name, value] of attrs.matchAll(/\[([\w-]+)(?:="([^"]*)")?\]/g)) {
					const key = name.startsWith("data-") ? name.slice(5).replace(/-(\w)/g, (_, c) => c.toUpperCase()) : null
					const has = this.hasAttribute(name) ? this.getAttribute(name) : key && key in this.dataset ? String(this.dataset[key]) : null
					if (has === null || (value !== undefined && has !== value)) return false
				}
				return true
			})
	}
	closest(selector) {
		for (let node = this; node && node.nodeType === 1; node = node.parentNode) if (node.matches(selector)) return node
		return null
	}
	_all(selector) {
		const out = []
		const walk = (node) => {
			for (const kid of node.childNodes) {
				if (kid.nodeType !== 1) continue
				if (kid.matches(selector)) out.push(kid)
				walk(kid)
			}
		}
		walk(this)
		return out
	}
	querySelector(selector) {
		return this._all(selector)[0] ?? null
	}
	querySelectorAll(selector) {
		return this._all(selector)
	}
	addEventListener(type, handler) {
		;(this._handlers ??= new Map()).set(type, [...(this._handlers.get(type) || []), handler])
	}
	removeEventListener(type, handler) {
		const list = this._handlers?.get(type)
		if (list)
			this._handlers.set(
				type,
				list.filter((item) => item !== handler)
			)
	}
	dispatch(type, init = {}) {
		const event = {
			type,
			target: this,
			defaultPrevented: false,
			preventDefault() {
				this.defaultPrevented = true
			},
			...init,
		}
		for (const handler of this._handlers?.get(type) || []) handler(event)
		return event
	}
	getBoundingClientRect() {
		return {left: 0, top: 0, right: 0, bottom: 0, width: 0, height: 0}
	}
	// (Shown, unless hidden: an element of a test is always in the page.)
	get isConnected() {
		return true
	}
	getClientRects() {
		return this.hidden ? [] : [this.getBoundingClientRect()]
	}
	focus() {
		document.activeElement = this
	}
	// Focus leaves it: its `focusout` goes up to its ancestors, as in a browser.
	blur() {
		if (document.activeElement === this) document.activeElement = null
		for (let at = this; at; at = at.parentNode) at.dispatch?.("focusout", {target: this})
	}
	get offsetWidth() {
		return 0
	}
	get offsetHeight() {
		return 0
	}
	get offsetTop() {
		return 0
	}
	get offsetLeft() {
		return 0
	}
	cloneNode(deep) {
		const copy = new FakeElement(this.tagName)
		copy.className = this.className
		for (const [name, value] of this.attributes) copy.attributes.set(name, value)
		if (deep) for (const kid of this.childNodes) copy.append(kid.cloneNode(true))
		return copy
	}
}

class FakeFragment extends FakeNode {
	constructor() {
		super(11)
	}
}

export const selection = {
	anchorNode: null,
	anchorOffset: 0,
	focusNode: null,
	focusOffset: 0,
	get rangeCount() {
		return this.anchorNode ? 1 : 0
	},
	get isCollapsed() {
		return this.anchorNode === this.focusNode && this.anchorOffset === this.focusOffset
	},
	setBaseAndExtent(anchorNode, anchorOffset, focusNode, focusOffset) {
		Object.assign(this, {anchorNode, anchorOffset, focusNode, focusOffset})
	},
	collapse(node, offset) {
		this.setBaseAndExtent(node, offset, node, offset)
	},
}

const documentHandlers = new FakeElement("document-events")

export const document = {
	createElement: (tag) => new FakeElement(tag),
	createDocumentFragment: () => new FakeFragment(),
	createTextNode: (data) => new FakeText(data),
	createRange: () => ({
		setStart() {},
		setEnd() {},
		collapse() {},
		getClientRects: () => [],
		getBoundingClientRect: () => ({left: 0, top: 0, right: 0, bottom: 0, width: 0, height: 0}),
	}),
	head: new FakeElement("head"),
	body: new FakeElement("body"),
	activeElement: null,
	// (Nothing lies over a test's box: no dialog.)
	querySelector: () => null,
	getSelection: () => selection,
	addEventListener: (type, handler) => documentHandlers.addEventListener(type, handler),
	removeEventListener: (type, handler) => documentHandlers.removeEventListener(type, handler),
	dispatch: (type, init) => documentHandlers.dispatch(type, init),
}
