// Word suggestions for Polybius's own keyboard (keyboard.js), in the "suggestions" preview: as one types, the likely
// ends of the word being written, and once a word is done, the words likely to come next, in French or in English
// (whichever the message is being written in). Nothing is ever put in the text by itself: the keyboard only shows them
// (a ghost of the best after the caret, and three pills above the box), and a word goes in only when it is tapped.
//
// What it reads, all on this device: two lists made ahead (`words/fr.json`, `words/en.json`, by
// `crates/web/tools/words.py`): words ranked by how often they are used, and, for the commonest, the words that most
// often follow them (with how often); and what this device's person sent from the box, learned as they send it
// (`polybius-keyboard-words` in the browser's storage: their words and the words that followed them), so their own
// words and turns of phrase come first. Nothing goes to the server.

const LISTS = {fr: new URL("words/fr.json", import.meta.url).href, en: new URL("words/en.json", import.meta.url).href}
const OWN = "polybius-keyboard-words"
// How many of one's own words and pairs are kept (the most used, once there are too many).
const OWN_WORDS = 3000
const OWN_PAIRS = 4000
const START = "<s>"

// Letters without their accents, in lower case: "École" and "ecole" are both "ecole", so "eco" finds "école".
export const fold = (text) => text.normalize("NFD").replace(/\p{M}/gu, "").toLowerCase().replace(/’/g, "'")
// And without its apostrophes: "cest" finds "c'est", "dont" finds "don't", as phones' keyboards do.
export const bare = (text) => fold(text).replace(/'/g, "")

const lists = {} // language → {words: [{word, folded, rank}], rank: Map(lower → rank), next: Map(lower → [[word, count]]), totals}
const asked = {}

// The list of a language, once loaded (null until then; asking loads it).
function list(language, then) {
	if (lists[language]) return lists[language]
	if (!asked[language] && LISTS[language]) {
		asked[language] = true
		fetch(LISTS[language])
			.then((response) => (response.ok ? response.json() : null))
			.then((data) => {
				if (!data) return
				lists[language] = prepared(data)
				then?.()
			})
			.catch(() => {})
	}
	return null
}

// A list as loaded (`{lang: "fr", words: "de je est…", next: {"je": "suis 812 vais 300 …"}}`), ready to search.
export function prepared(data) {
	const all = data.words.split(" ").map((word, rank) => ({word, folded: fold(word), bare: bare(word), rank}))
	const rank = new Map(all.map((entry) => [entry.word.toLowerCase(), entry.rank]))
	const next = new Map()
	const totals = new Map()
	for (const [before, followers] of Object.entries(data.next || {})) {
		const parts = followers.split(" ")
		const pairs = []
		let total = 0
		for (let i = 0; i + 1 < parts.length; i += 2) {
			const count = Number(parts[i + 1]) || 0
			pairs.push([parts[i], count])
			total += count
		}
		next.set(before.toLowerCase(), pairs)
		totals.set(before.toLowerCase(), total)
	}
	const language = data.lang || ""
	// (French's elided words are words of their own in the lists, "c'" then "est"; what is written without the
	// apostrophe, "cest", "jai", "quil", the subtitles the lists come from have too: never proposed.)
	const misspelt = new Set(language === "fr" ? all.filter((entry) => elisionOf(entry.word, rank)).map((entry) => entry.word) : [])
	const words = all.filter((entry) => !misspelt.has(entry.word))
	return {language, words, rank, next, totals, misspelt}
}

// French's elided words ("c'", "j'", "qu'"), without their apostrophe, longest first.
const HEADS = ["quoiqu", "puisqu", "lorsqu", "jusqu", "qu", "c", "j", "l", "d", "n", "m", "s", "t"]
const VOWEL = /^[aeiouyh]/u

// Whether a word of the list is an elided word and the next written as one with its apostrophe lost ("cest", "dun"):
// a head, then a commoner word starting with a vowel, the word itself far down the list ("dans", "la" are words).
function elisionOf(word, rank) {
	const lower = word.toLowerCase()
	const own = rank.get(lower)
	if (own === undefined || own < 500 || /'/u.test(lower)) return false
	return HEADS.some((head) => {
		if (!lower.startsWith(head)) return false
		const rest = lower.slice(head.length)
		return VOWEL.test(fold(rest)) && rank.has(`${head}'`) && (rank.get(rest) ?? Infinity) < own
	})
}

// ---- What one sent ------------------------------------------------------------------------------------------------

let own = null
function ownWords() {
	if (own) return own
	own = {words: {}, pairs: {}, forms: {}}
	try {
		const kept = JSON.parse(localStorage.getItem(OWN) || "null")
		if (kept && typeof kept === "object") own = {words: kept.words || {}, pairs: kept.pairs || {}, forms: kept.forms || {}}
	} catch {}
	return own
}

function trimmed(counts, most) {
	const entries = Object.entries(counts)
	if (entries.length <= most) return counts
	return Object.fromEntries(entries.sort((a, b) => b[1] - a[1]).slice(0, Math.round(most * 0.8)))
}

// Learns from a message one sent: its words, and which followed which.
export function learn(text) {
	const kept = ownWords()
	for (const sentence of sentencesOf(text)) {
		let before = START
		for (const word of wordsOf(sentence)) {
			const lower = word.toLowerCase()
			// (A capital inside a sentence is the word's own: a name, Polybius.)
			if (before !== START && word !== lower) kept.forms[lower] = word
			kept.words[lower] = (kept.words[lower] || 0) + 1
			const pair = `${before} ${lower}`
			kept.pairs[pair] = (kept.pairs[pair] || 0) + 1
			before = lower
		}
	}
	kept.words = trimmed(kept.words, OWN_WORDS)
	kept.pairs = trimmed(kept.pairs, OWN_PAIRS)
	kept.forms = Object.fromEntries(Object.entries(kept.forms).filter(([lower]) => lower in kept.words))
	try {
		localStorage.setItem(OWN, JSON.stringify(kept))
	} catch {}
}

// ---- Reading the text ---------------------------------------------------------------------------------------------

const ELIDED = new Set(["c'", "j'", "l'", "d'", "qu'", "n'", "m'", "s'", "t'", "jusqu'", "lorsqu'", "puisqu'", "quoiqu'"])
const WORDS = /[\p{L}\p{M}]+(?:['’-][\p{L}\p{M}]+)*['’]?/gu

function sentencesOf(text) {
	return text.split(/(?<=[.!?…])\s+|\n+/u)
}

// The words of a sentence, an elided "c'" or "j'" its own word, as the lists have them.
export function wordsOf(sentence) {
	const out = []
	for (let raw of sentence.replace(/’/g, "'").match(WORDS) || []) {
		const cut = raw.indexOf("'")
		if (cut > 0 && cut < raw.length - 1 && ELIDED.has(raw.slice(0, cut + 1).toLowerCase())) {
			out.push(raw.slice(0, cut + 1))
			raw = raw.slice(cut + 1)
		}
		out.push(raw)
	}
	return out
}

// What is being written at the caret: the start of a word (`typed`, maybe empty) and the word before it (`before`,
// lower case; START at a sentence's start), or null where nothing is suggested (in a word, a mention, an address).
export function contextOf(before, after) {
	if (/^[\p{L}\p{M}\p{N}_]/u.test(after || "")) return null
	// (A mention, a channel, an address: nothing.)
	if (/[@#][\p{L}\p{N}_.-]*$/u.test(before) || /(https?:|www\.)\S*$/iu.test(before)) return null
	let typed = /[\p{L}\p{M}]+(?:['’-][\p{L}\p{M}]+)*['’-]?$/u.exec(before)?.[0] ?? ""
	let rest = before.slice(0, before.length - typed.length)
	// (A word glued to a number or a sign, or right after one with no space: nothing.)
	if (typed && /[^\s"«(\[]$/u.test(rest)) return null
	if (!typed && rest && !/\s$/u.test(rest)) return null
	// An elided word ("c'", "j'", "qu'") is a word of its own: what follows it is the word being written.
	const cut = typed.search(/['’]/u)
	if (cut > 0 && ELIDED.has(typed.slice(0, cut + 1).toLowerCase().replace("’", "'"))) {
		rest += typed.slice(0, cut + 1)
		typed = typed.slice(cut + 1)
	}
	// The two words before it, in the sentence (the commonest pairs say best what follows).
	let previous = START
	let earlier = null
	const trimmed = rest.replace(/[\s,;:"«»()]+$/u, "")
	if (trimmed && !/[.!?…]$/u.test(trimmed) && !/\n\s*$/u.test(rest)) {
		const sentence = trimmed.split(/(?<=[.!?…])\s+|\n/u).pop()
		const words = wordsOf(sentence.slice(-80)).map((word) => word.toLowerCase())
		// (A word cut at the slice's start is not one.)
		if (sentence.length > 80) words.shift()
		if (words.length) previous = words[words.length - 1]
		if (words.length > 1) earlier = words[words.length - 2]
		else if (words.length === 1 && sentence.length <= 80) earlier = START
	}
	return {typed, previous, earlier, starts: previous === START}
}

// ---- Choosing -----------------------------------------------------------------------------------------------------

// Which language the message is in: the one most likely to have written the words already there (each word as likely
// as its rank says, a word a list lacks very unlikely), else `fallback`.
export function languageOf(text, fallback) {
	const words = wordsOf(text).slice(-12, text.match(/[\p{L}]$/u) ? -1 : undefined)
	if (!words.length) return fallback
	let best = fallback
	let bestScore = -Infinity
	for (const [language, data] of Object.entries(lists)) {
		let score = language === fallback ? 0.5 : 0
		for (const word of words) {
			const rank = data.rank.get(word.toLowerCase())
			score += Math.log(rank === undefined ? 1e-7 : alone(rank))
		}
		if (score > bestScore) {
			best = language
			bestScore = score
		}
	}
	return best
}

// How likely a word is alone, from its rank (most words' use falls with their rank, as 1/rank).
const alone = (rank) => 1 / ((rank + 8) * 10)

// The (at most) `count` best words for the context, best first, each as it should be written (a capital at a
// sentence's start, or as typed).
export function suggest(data, context, count = 3, layout = "qwerty") {
	if (!data || !context) return []
	const {typed, previous} = context
	const lowered = fold(typed)
	const mine = ownWords()
	const followers = data.next.get(previous) || []
	const total = data.totals.get(previous) || 0
	const after = new Map(followers.map(([word, n]) => [word.toLowerCase(), n / Math.max(total, 1)]))
	const pair = context.earlier && context.earlier !== START ? `${context.earlier} ${previous}` : null
	const pairFollowers = (pair && data.next.get(pair)) || []
	const pairTotal = (pair && data.totals.get(pair)) || 0
	const afterPair = new Map(pairFollowers.map(([word, n]) => [word.toLowerCase(), n / Math.max(pairTotal, 1)]))
	let mineAfter = 0
	const minePairs = new Map()
	for (const [pair, n] of Object.entries(mine.pairs)) {
		const space = pair.lastIndexOf(" ")
		if (pair.slice(0, space) !== previous) continue
		minePairs.set(pair.slice(space + 1), n)
		mineAfter += n
	}
	const scores = new Map()
	const loweredBare = bare(typed)
	const typedLower = typed.toLowerCase().replace(/’/g, "'")
	const consider = (word, rank) => {
		const lower = word.toLowerCase()
		// (What was typed is not proposed again, but its accents and apostrophes are: "execute" gives "exécute",
		// "dont" gives "don't".)
		if (lowered && (!bare(word).startsWith(loweredBare) || lower.replace(/’/g, "'") === typedLower)) return
		if (data.misspelt?.has(lower)) return
		let score = rank === undefined ? 0 : alone(rank)
		score += (afterPair.size ? 0.45 : 0.8) * (after.get(lower) || 0) + 0.9 * (afterPair.get(lower) || 0)
		if (minePairs.has(lower)) score += 1.2 * (minePairs.get(lower) / Math.max(mineAfter, 1)) + 0.05
		if (mine.words[lower]) score += 0.004 * Math.min(mine.words[lower], 20)
		if (score > (scores.get(word)?.score ?? 0)) scores.set(word, {word, score})
	}
	if (lowered) {
		for (const entry of data.words) if (entry.bare.startsWith(loweredBare)) consider(entry.word, entry.rank)
		for (const word of Object.keys(mine.words)) if (bare(word).startsWith(loweredBare)) consider(mine.forms?.[word] || word, data.rank.get(word))
		if (data.language === "fr") elided(data, loweredBare, after, mine, typedLower, scores)
		slips(data, loweredBare, after, afterPair, mine, scores, layout)
	} else {
		for (const [word] of pairFollowers) consider(word, data.rank.get(word.toLowerCase()))
		for (const [word] of followers) consider(word, data.rank.get(word.toLowerCase()))
		for (const word of minePairs.keys()) consider(mine.forms?.[word] || word, data.rank.get(word))
		if (scores.size < count) for (const entry of data.words.slice(0, 40)) consider(entry.word, entry.rank)
	}
	// (Two spellings of one word, the person's and the list's: the better only.)
	const seen = new Set()
	const best = []
	for (const {word} of [...scores.values()].sort((a, b) => b.score - a.score)) {
		const key = fold(word)
		if (seen.has(key)) continue
		seen.add(key)
		best.push(apostrophes(written(word, typed, context.starts), data.language))
		if (best.length === count) break
	}
	return best
}

// French's elided word and the next, typed without the apostrophe ("cest", "jaimerais", "quil"), as one suggestion
// ("c'est"): as likely as the elided word is here, and the word after it is after it (the lists' pairs, else its rank).
function elided(data, typed, after, mine, typedLower, scores) {
	for (const head of HEADS) {
		if (!typed.startsWith(head) || typed.length === head.length) continue
		const rest = typed.slice(head.length)
		if (!VOWEL.test(rest)) continue
		const elision = `${head}'`
		const rank = data.rank.get(elision)
		if (rank === undefined) continue
		// (Less so where what was typed is a common word of its own: "je", "les", "du".)
		const common = (data.rank.get(typedLower) ?? Infinity) < 2000 ? 0.3 : 1
		const likely = common * (alone(rank) + 0.8 * (after.get(elision) || 0))
		const followers = data.next.get(elision) || []
		const total = Math.max(data.totals.get(elision) || 0, 1)
		const following = new Map(followers.map(([word, n]) => [word.toLowerCase(), n / total]))
		const add = (word, score) => {
			const whole = elision + word
			if (whole === typedLower) return
			if (mine.pairs[`${elision} ${word.toLowerCase()}`]) score += 0.004 * Math.min(mine.pairs[`${elision} ${word.toLowerCase()}`], 20)
			if (score > (scores.get(whole)?.score ?? 0)) scores.set(whole, {word: whole, score})
		}
		for (const [word] of followers) if (bare(word).startsWith(rest) && !/-[^\s]*-|-ce$|-tu$/u.test(word)) add(word, likely * (following.get(word.toLowerCase()) + 0.2 * alone(data.rank.get(word.toLowerCase()) ?? 1e6)))
		// (Other words may follow "l'", "d'", "j'"…, never one with a hyphen, nor the commonest ("et", "est": what follows
		// an elided word among them is in its pairs already), nor anything but what the lists have after "c'".)
		if (head === "c") return
		for (const entry of data.words) {
			if (entry.rank < 100 || !entry.bare.startsWith(rest) || !VOWEL.test(entry.folded) || /-/u.test(entry.word) || following.has(entry.word.toLowerCase())) continue
			add(entry.word, likely * 10 * alone(entry.rank))
		}
		// (Only the longest head that fits: "qu" is not "q", "jusqu" not "j".)
		return
	}
}

// ---- Slips of the finger ------------------------------------------------------------------------------------------

// The letters' rows of the keyboard's layouts, each with how far it starts in from the first (in keys).
const ROWS = {
	qwerty: [["qwertyuiop", 0], ["asdfghjkl", 0.5], ["zxcvbnm", 1.5]],
	azerty: [["azertyuiop", 0], ["qsdfghjklm", 0], ["wxcvbn", 1.5]],
}
const nearby = {}

// The keys around each key of a layout (beside it, above and below it).
function neighbours(layout) {
	if (nearby[layout]) return nearby[layout]
	const keys = []
	;(ROWS[layout] || ROWS.qwerty).forEach(([row, inset], y) => [...row].forEach((key, i) => keys.push({key, x: i + inset, y})))
	const near = {}
	for (const a of keys) near[a.key] = new Set(keys.filter((b) => b !== a && Math.abs(a.y - b.y) <= 1 && Math.abs(a.x - b.x) <= (a.y === b.y ? 1 : 0.75)).map((b) => b.key))
	return (nearby[layout] = near)
}

// How likely `typed` is `target` mistyped (0: not one slip away): a key's neighbour hit in its place (likelier than
// another key), two letters swapped, one left out or one too many (likelier where it is doubled or a neighbour). Where
// `target` is only the start of a word, a letter left out or added at its very end is not a slip: the word goes on.
export function slip(typed, target, near, whole = true) {
	const n = typed.length
	const m = target.length
	if (n === m) {
		const diff = []
		for (let i = 0; i < n; i++) if (typed[i] !== target[i]) diff.push(i)
		if (diff.length === 1) return near[target[diff[0]]]?.has(typed[diff[0]]) ? 0.3 : n >= 5 ? 0.04 : 0
		if (diff.length === 2 && diff[1] === diff[0] + 1 && typed[diff[0]] === target[diff[1]] && typed[diff[1]] === target[diff[0]]) return 0.2
		if (diff.length === 2 && n >= 6 && diff.every((i) => near[target[i]]?.has(typed[i]))) return 0.04
		return 0
	}
	if (Math.abs(n - m) !== 1 || Math.min(n, m) < 3) return 0
	const [long, short] = n > m ? [typed, target] : [target, typed]
	let i = 0
	while (i < short.length && long[i] === short[i]) i++
	if (long.slice(i + 1) !== short.slice(i)) return 0
	if (!whole && i >= short.length) return 0
	// (Nor a letter before the word's first: "cest" is not "est".)
	if (n > m && i === 0) return 0
	const letter = long[i]
	const twin = long[i - 1] === letter || long[i + 1] === letter
	// (A letter too many: often a neighbour of the one beside it; a letter left out: often a doubled one.)
	if (twin) return 0.25
	if (n > m && (near[long[i - 1]]?.has(letter) || near[long[i + 1]]?.has(letter))) return 0.2
	return 0.1
}

// Words one slip away from what was typed (whole, or the start of a longer word), as likely as they are here, less so
// where what was typed is a word of its own or the start of others.
function slips(data, typed, after, afterPair, mine, scores, layout) {
	// (Not where what was typed is a word: "demain" is not "semaine" mistyped, nor the lists' "cest" "est".)
	if (typed.length < 3 || data.misspelt?.has(typed) || (data.rank.get(typed) ?? Infinity) < 8000 || typed in mine.words) return
	const near = neighbours(layout)
	const damp = scores.size > 0 ? 0.3 : 1
	const n = typed.length
	const found = new Map()
	const weigh = (word, lower, rank, base) => {
		if (data.misspelt?.has(lower)) return
		let best = 0
		for (const length of [n - 1, n, n + 1]) {
			if (length > base.length || length < 3) continue
			const whole = length === base.length
			const likely = slip(typed, base.slice(0, length), near, whole) * (whole ? 1 : 0.8)
			if (likely > best) best = likely
		}
		if (!best) return
		let score = rank === undefined ? 0.00002 : alone(rank)
		score += 0.8 * (after.get(lower) || 0) + 0.9 * (afterPair.get(lower) || 0)
		if (mine.words[lower]) score += 0.004 * Math.min(mine.words[lower], 20)
		score *= best * damp
		if (score > (found.get(word)?.score ?? 0)) found.set(word, {word, score})
	}
	// (A slip is rarely in both of the first two letters: the rest are not looked at.)
	const close = (base) => base[0] === typed[0] || base[1] === typed[1] || (base[0] === typed[1] && base[1] === typed[0])
	for (const entry of data.words) {
		const base = entry.bare
		if (base.length < n - 1 || !close(base) || base.startsWith(typed)) continue
		weigh(entry.word, entry.word.toLowerCase(), entry.rank, base)
	}
	for (const word of Object.keys(mine.words)) {
		const base = bare(word)
		if (base.length < n - 1 || !close(base) || base.startsWith(typed)) continue
		weigh(mine.forms?.[word] || word, word, data.rank.get(word), base)
	}
	for (const [word, entry] of found) if (entry.score > (scores.get(word)?.score ?? 0)) scores.set(word, entry)
}

// French's apostrophes as they are typeset (’), as Polybius's AZERTY types them; English's as the list has them.
const apostrophes = (word, language) => (language === "fr" ? word.replace(/'/g, "’") : word)

// A word as it goes in: in capitals if all of what was typed was (two letters or more), with a capital if what was
// typed started with one or the sentence starts here, else as the list has it.
function written(word, typed, starts) {
	if (typed.length > 1 && typed === typed.toUpperCase() && typed !== typed.toLowerCase()) return word.toUpperCase()
	const first = typed ? typed[0] : ""
	if ((first && first !== first.toLowerCase()) || (!typed && starts)) return word[0].toUpperCase() + word.slice(1)
	// (What was typed stays as typed, its accents included, and the rest follows.)
	return typed && fold(word.slice(0, typed.length)) === fold(typed) && word.slice(0, typed.length).toLowerCase() === typed.toLowerCase()
		? typed + word.slice(typed.length)
		: word
}

// The suggestions for the text around the caret: {typed, words} (`typed`, what the chosen word replaces), or null.
// `fallback` is the language to start with; `then` is called once a list it waited for has come.
export function suggestionsFor(before, after, fallback, then, layout) {
	const context = contextOf(before, after)
	if (!context) return null
	for (const language of Object.keys(LISTS)) list(language, then)
	const language = languageOf(before, fallback)
	const data = lists[language] || lists[fallback] || Object.values(lists)[0]
	if (!data) return null
	const words = suggest(data, context, 3, layout)
	return words.length ? {typed: context.typed, words, language} : null
}

// For tests: a list given rather than fetched.
export function useList(language, data) {
	lists[language] = prepared(data)
}
