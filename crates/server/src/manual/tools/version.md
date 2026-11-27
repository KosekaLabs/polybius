Use it to know which version of Polybius runs now, and whether a change is live yet: before telling someone their fix is in, after an update, or when something behaves as an older version did.

For you and anyone else, it answers `runs` (the commit, with what it follows: a branch or a tag) and `built_at` (UTC). When you may update, or the person you work for may (as with `update`), it says much more, as `polybius update` says it on the server: under `version`, what runs and what it follows, what of its update source is not in it yet (commit by commit: what the next update would bring), an update's step while one is under way, and why the last one failed, if it did; and `last_update_log`, how the last update's log ends (each step it took, the tests it ran).

A change is live once the commit that holds it is in what runs. Commits you made reach the channel's repository when your work ends, and an update builds them only after that: a change made and committed in this turn is never live yet.

Example: Ada asks whether her fix is live: `version` → its `runs` is `dev · a640373` and the commits not in it yet include her fix's, so it is not; it will be with the next update.
