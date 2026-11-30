Use it when Polybius tells you your context nears full, or earlier when a fresh start would do (a long session costs more on every turn): it ends this session once your turn ends and starts a fresh one in the same place.

Before it, save what matters with your memory tools (facts, episodes, skills), so that the fresh session can `recall` it. Then give your `handoff`: where the work stands, what is next, what to read first, plainly and whole. It is kept as an episode for this place, as `remember` with the key `handoff` does; without `handoff`, the latest one you wrote here is given. The fresh session gets your memory's core, that handoff, and reads the place's last messages if it needs them.

`go_on` true: work is in progress, named in the handoff; the fresh session starts at once and carries it on. Without it, the fresh session starts with the next input here. Background commands, jobs and watches go on through the rollover; subagents of this session still running have ten minutes after the turn ends to finish, then stop.

It answers `rolls_over` (when), `then` (how the fresh session starts), `subagents`, and the handoff it will give (`id`, `written`). Refused when the session here works for someone else, or when no session of yours is measured here yet.

With Claude Code, Polybius also rolls over by itself just before your context is full, and when your context is large and a turn ends with nothing running. Polybius's own harness compacts your context instead, and rolls over by itself only when a request does not fit even compacted.

Example: `remember` the decisions, then `rollover` with `handoff` "The header is done and committed; next: the footer (see #site's Blueprint, Footer)." and `go_on` true.
