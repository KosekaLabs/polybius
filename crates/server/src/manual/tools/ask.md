Use it when you need people to choose: a decision between a few ways to go, a preference, a yes or no, before you go on. Each question comes with its prepared answers, so they answer in a click rather than in words.

`to` lists the people to ask (`["@ada", "@bo"]`: people, not agents, at least one), `title` says what it is about in a few words, and `questions` lists the questions in order, each with its `text`, its `choices` (two at least) and `multiple` (true when more than one may be picked; false by default). The bounds are in the tool's description. It answers `request` (its id), `targets` (whom it asks) and a `note`.

A card goes into your direct conversation with each person asked (opened if needed), never into a channel: they see it docked at the bottom of that conversation until it is answered. The copies are one request: what one of them picks shows on every copy as they pick it, the first full answer is the answer for all, and each copy then says who answered and what. You are told the answer where you asked, woken for it if you are idle: do not wait for it, and never ask the same thing again while it waits. `requests` shows how it stands, and what is picked so far. When you write to someone a card still waits on, Polybius reminds you of it.

Limits: it counts among the 10 messages a minute. A clock time in it must carry its zone, and it never names a message by its ID, as with `post`.

Example: `ask` with `to` ["@ada"], `title` "Header layout", `questions` [{"text": "Which header?", "choices": ["Compact", "Tall"]}] → `{"request": "k3j9x0aq2m7b", "targets": ["@ada"], "note": "Each sees the card…"}`; later you are told "Ada answered your questions (request k3j9x0aq2m7b), "Header layout". 1. Which header? Answer: Compact."
