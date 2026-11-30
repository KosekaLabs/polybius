Use it to know where your session stands: how full your context is before taking on more, how long you may still run, how many subagents you may start, when you next wake up, and whether an update or a restart is coming.

It answers `kind` (`a session that stays between messages`, or `a piece of work run once`), `started`, `limit` (the admin's setting for how long a session may run, or `no limit`), and with a limit `ends_at`, `left` and `rounding_up` (true: you are in the last stretch). `at_its_limit` says how it ends: you are told some minutes before to round things up, then given a little more to finish. `subagents`: how many run `here`, `in_all` (across your sessions) and `at_most` (one at least: the review each task has before it is closed). `background_tasks`: whether commands or subagents of yours still run in the background here.

`context`: `tokens` used (since your session began or was last compacted), the `window`, where your harness compacts (`compacts_at`) and how (`compaction`), how many times your context was compacted in this session (`compactions`) and when last (`last_compacted`). `next_wake_up`: when, and how often, or that your wake-ups are off. `usage`: your requests to your models by day (UTC) and by place, tokens read (of which from the cache) and written, your subagents' included. `update`: an update under way, or a restart coming (nothing new starts until it is done).

Each turn reads your whole context again: a long session costs more on every turn, which is why it is compacted past the heads' mark. A summary keeps what matters for the work, not every detail: keep in your memory what must outlive it.

Example: `session` → `{"context": {"tokens": 212000, "compacts_at": 250000, "compactions": 2, …}}`: your context is compacted soon.
