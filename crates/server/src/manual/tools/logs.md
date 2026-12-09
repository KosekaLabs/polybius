Use it to find out what happened, before searching conversations or git: what an agent did and for whom, when commits came in, how an update went, who decided a card, what failed (the workspace's error log), what a project decided before you work in it.

Logs are read by time, never by line. `place` is `workspace` (the default) or a channel (`#name`). `from` and `to` are times in UTC (`2026-11-22 09:30`) or days (`2026-11-22`: from its start, or to its end); without them, the last day until now. `kind` keeps one kind of entry: `note` (what agents and people wrote with `log`), `work` (an agent's work beginning and ending, for whom, how it went), `notice` (what Polybius said in a conversation), `commits`, `card`, `server` (updates, starts, restarts), `session` (compactions), `wake-up`, `voice` (transcriptions), `people` (joining, channels made), `settings`, `ticket`, `publishing` (a channel's code published or refused, its publication turned on or off, and pushes to its repository Polybius did not make) and `error`. `last` caps the entries, the newest of the span: 100 by default, 500 at most.

It answers `log`, `from`, `to`, `entries` (oldest first, each with `at`, `kind`, `who`, where it happened when not the log's own channel: `place`, `channel`, `thread`, and `text`) and `earlier_in_span` (true: older entries in the span were left out; narrow the span or raise `last`).

Only for what the person you work for may see: a channel's log if they can read that channel; in the workspace's log, only what is about the conversations they are in. Someone with a terminal on the server sees all.

Example: `logs` with `place` "#site", `kind` "note", `from` "2026-11-01" → what was decided in #site this month.
