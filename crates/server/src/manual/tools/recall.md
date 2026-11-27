Use it before you answer from memory, and whenever your core leaves something out: what was decided about a project, what someone prefers, how something is done here, what you did last time, a handoff.

`query` is words to look for, ranked best first (BM25); without it, the latest. `kind` keeps one kind (`fact`, `episode`, `skill`), `about` what is about one party (`@username`), `since` what was written from a time on (UTC, `2026-11-16` or `2026-11-16 14:00`). `limit` is how many: 10 by default, 50 at most.

It finds what you may recall for the person you work for: the workspace's memories, those of the channels they are in, their own private ones, and your own notes. It answers `memories`, each with `id`, `kind`, `key`, `text`, `audience` (whose it is), whom it is `about`, and `written` (when), and `found` (how many match in all), with a note when more match than shown.

Each memory says its audience: what you recall is not always for everyone in the conversation. Before telling someone something you recalled, check it is theirs to know (`may` with `memory`). A memory reflects what was true when it was written: if it names a file, a setting or a branch, check it still holds before acting on it.

Example: `recall` with `query` "release day site" → the fact `site.release-day` and the episode of the last release.
