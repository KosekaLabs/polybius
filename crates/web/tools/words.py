"""Builds the word lists the keyboard's suggestions read ("suggestions" preview): words ranked by how often they are
used, and which words follow which (and which follow the commonest pairs), into public/prompt/words/<lang>.json.

    python3 -I crates/web/tools/words.py fr fr_50k.txt fra_sentences.tsv.bz2 crates/web/public/prompt/words/fr.json
    python3 -I crates/web/tools/words.py en en_50k.txt eng_sentences.tsv.bz2 crates/web/public/prompt/words/en.json

Sources: FrequencyWords (github.com/hermitdave/FrequencyWords, content/2018/<lang>/<lang>_50k.txt, CC BY-SA 4.0) for
French's ranks; Tatoeba's sentences (downloads.tatoeba.org/exports/per_language/<lang>/<lang>_sentences.tsv.bz2,
CC BY 2.0 FR) for what follows what, and for English's ranks. Their licences are to settle before this goes beyond a
preview."""
import bz2, collections, json, re, sys

ELIDED = {"c", "j", "l", "d", "qu", "n", "m", "s", "t", "jusqu", "lorsqu", "puisqu", "quoiqu"}
TOKEN = re.compile(r"[^\W\d_]+(?:['’-][^\W\d_]+)*'?", re.UNICODE)
WORD = re.compile(r"^[^\W\d_]+(?:['’-][^\W\d_]+)*'?$", re.UNICODE)
SINGLE = {"fr": {"a", "à", "y", "ô"}, "en": {"a", "i"}}
# The names the sentences use over and over (Tatoeba's Tom and Mary), never proposed after a word.
NAMES = {"tom", "mary", "sami", "layla", "john", "ken", "jim", "bob", "alice", "marie", "jean", "pierre", "paul", "jack", "ziri", "yanni", "rima", "skura", "mennad", "baya", "taninna", "mohamed", "ken", "maria", "muiriel"}


def tokens(sentence, lang):
    out = []
    for raw in TOKEN.findall(sentence.lower().replace("’", "'")):
        if lang == "fr" and "'" in raw:
            head, _, rest = raw.partition("'")
            if head in ELIDED and rest:
                out.append(head + "'")
                raw = rest
        out.append(raw)
    return out


def shown(word, lang):
    """A word as it is written: English's I with its capital."""
    if lang == "en" and (word == "i" or word.startswith("i'")):
        return "I" + word[1:]
    return word


def main(lang, freq_path, sentences_path, out_path, keep=20000, prevs=6000, follow=8, pairs_kept=5000):
    words = []
    for line in open(freq_path, encoding="utf-8"):
        w = line.split(" ")[0].strip().lower().replace("’", "'")
        if not WORD.match(w) or (len(w) == 1 and w not in SINGLE[lang]):
            continue
        if lang == "fr" and w.endswith("'") and w[:-1] not in ELIDED:
            continue
        if w not in words:
            words.append(w)
        if len(words) >= keep:
            break
    if lang == "en":
        # (The subtitles' English list cuts "don't" in two: English's words are counted in the sentences instead.)
        counts = collections.Counter()
        with bz2.open(sentences_path, "rt", encoding="utf-8") as f:
            for line in f:
                parts = line.rstrip("\n").split("\t")
                if len(parts) >= 3:
                    counts.update(t for t in tokens(parts[2], lang) if t not in NAMES and (len(t) > 1 or t in SINGLE[lang]))
        words = [w for w, _ in counts.most_common(keep)]
    vocab = set(words)
    pairs = collections.Counter()
    triples = collections.Counter()
    seen = collections.Counter()
    with bz2.open(sentences_path, "rt", encoding="utf-8") as f:
        for line in f:
            parts = line.rstrip("\n").split("\t")
            if len(parts) < 3:
                continue
            for sentence in re.split(r"(?<=[.!?…])\s+", parts[2]):
                prev, prev2 = "<s>", None
                for t in tokens(sentence, lang):
                    if t in vocab:
                        pairs[(prev, t)] += 1
                        if prev2 not in (None, "?") and prev != "?":
                            triples[(prev2 + " " + prev, t)] += 1
                        seen[prev] += 1
                        prev2, prev = prev, t
                    else:
                        prev2, prev = prev, "?"
    followers = collections.defaultdict(list)
    for (a, b), n in pairs.items():
        if a not in ("?", None) and n >= 3 and b not in NAMES:
            followers[a].append((n, b))
    rank = {w: i for i, w in enumerate(words)}
    chosen = sorted((a for a in followers if a == "<s>" or a in rank), key=lambda a: (a != "<s>", rank.get(a, -1)))[:prevs]
    nxt = {}
    for a in chosen:
        best = sorted(followers[a], reverse=True)[:follow]
        nxt[a] = " ".join(f"{shown(b, lang)} {n}" for n, b in best)
    words = [shown(w, lang) for w in words]
    # The commonest pairs of words, and what follows them.
    after_pair = collections.defaultdict(list)
    for (ab, c), n in triples.items():
        if n >= 4 and c not in NAMES:
            after_pair[ab].append((n, c))
    busiest = sorted(after_pair, key=lambda ab: -sum(n for n, _ in after_pair[ab]))[:pairs_kept]
    for ab in busiest:
        best = sorted(after_pair[ab], reverse=True)[:6]
        if sum(n for n, _ in best) >= 20:
            nxt[" ".join(shown(w, lang) for w in ab.split(" "))] = " ".join(f"{shown(c, lang)} {n}" for n, c in best)
    json.dump({"lang": lang, "words": " ".join(words), "next": nxt}, open(out_path, "w", encoding="utf-8"), ensure_ascii=False, separators=(",", ":"))


if __name__ == "__main__":
    main(*sys.argv[1:5])
