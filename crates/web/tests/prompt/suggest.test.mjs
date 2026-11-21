// Headless checks of the keyboard's word suggestions (public/prompt/suggest.js, the "suggestions" preview), on the
// lists it ships with. node crates/web/tests/prompt/suggest.test.mjs
import assert from "node:assert/strict"
import fs from "node:fs"

globalThis.localStorage = {getItem: () => null, setItem() {}}
const base = new URL("../../public/prompt/", import.meta.url)
const S = await import(new URL("suggest.js", base))
for (const language of ["fr", "en"]) S.useList(language, JSON.parse(fs.readFileSync(new URL(`words/${language}.json`, base))))

const words = (before, fallback = "fr") => S.suggestionsFor(before, "", fallback)?.words ?? []
let passed = 0
const check = (name, fn) => {
	fn()
	passed++
}

check("an elided word typed without its apostrophe comes back with it, typeset", () => {
	assert.equal(words("cest")[0], "c’est")
	assert.equal(words("Pas mal, Cest")[0], "C’est")
	assert.equal(words("jaimerais")[0], "j’aimerais")
	assert.equal(words("dabord")[0], "d’abord")
	assert.equal(words("quil")[0], "qu’il")
	assert.equal(words("jusqua")[0], "jusqu’à")
	assert.ok(words("jecris").includes("j’écris"))
	assert.ok(words("jécris").includes("j’écris"))
	assert.ok(words("laméliore").includes("l’améliore"))
	assert.ok(words("aujourdh").includes("aujourd’hui"))
})

check("the lists' own apostrophe-less forms are never proposed", () => {
	for (const typed of ["ce", "ces", "je", "ja", "du"]) {
		for (const word of words(typed)) assert.ok(!["cest", "jai", "dun", "quil"].includes(word), `${typed}: ${word}`)
	}
})

check("real words written alike stay: dans, la, les", () => {
	assert.ok(words("da").includes("dans"))
	assert.ok(!words("les").some((word) => word.startsWith("l’est")))
	assert.ok(!words("je").includes("j’est"))
})

check("a word typed whole is offered with its accents", () => {
	assert.ok(words("ensuite execute").some((word) => word.startsWith("exécut")))
	assert.ok(words("explique moi d’abord c’est du").includes("dû"))
	assert.ok(words("il manque des mots ou").includes("où"))
	assert.ok(!words("il manque des mots ou").includes("ou"))
})

check("after an elided word typed with its apostrophe, the word that follows", () => {
	assert.equal(words("c’es")[0], "est")
	assert.equal(words("c'es")[0], "est")
})

check("English: an apostrophe dropped comes back", () => {
	assert.equal(words("I dont", "en")[0], "don't")
	assert.ok(words("it is its", "en").includes("it's"))
})

check("a slip of the finger is corrected: a neighbour's key, two letters swapped, one left out or too many", () => {
	const azerty = (before) => S.suggestionsFor(before, "", "fr", null, "azerty")?.words ?? []
	assert.equal(azerty("par exemole")[0], "exemple")
	assert.equal(azerty("exemo")[0], "exemple")
	assert.equal(azerty("bonjoir")[0], "bonjour")
	assert.equal(azerty("comemnt")[0], "comment")
	assert.equal(azerty("beaucoip")[0], "beaucoup")
	assert.equal(azerty("maintenat")[0], "maintenant")
	assert.equal(azerty("sinplement")[0], "simplement")
	assert.equal(S.suggestionsFor("I wnat", "", "en", null, "qwerty").words[0], "want")
})

check("a word typed right is not taken for a slip", () => {
	assert.deepEqual(words("demain"), [])
	assert.ok(!words("les").includes("mes"))
	assert.ok(!words("cest").includes("est"))
	assert.equal(S.slip("demain", "semain", {s: new Set(["d"])}), 0.3)
	assert.equal(S.slip("xest", "est", {}), 0)
})

console.log(`suggest: ${passed} passed`)
