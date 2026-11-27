Use it to see what else of yours is under way: before an update (which cuts every session's turn), before you hand work over to another place, or when someone asks what you are working on elsewhere.

Each place where a session of yours lives (a conversation, or a thread in it) is listed, this one first. Each comes with `place` (as `read` names it), `thread`, `kind` (`stays between messages`, or `a piece of work run once`), `state` (`at work`, `its background tasks run`, or `idle`), `this_one` for this session, `for` (whom it last worked for), `started`, `step` (what it is doing, at work), `subagents` (each with what it was started for, and whether it runs in its turn or in the background) and `background_tasks` (its commands running in the background: what each is `for`, its `kind`, `since` when). `lives_through_restarts` says whether Polybius's keeper holds it through a restart (and `no_keeper` why not, when it cannot).

Another session's context is not yours: what it knows, it knows alone. Reach it with `tell`, and through it the subagents it holds.

Example: `sessions` → this one in `@ada`, at work; another in `#site`, idle, for @bo; a third in `#data`, its background tasks running (`for`: "the nightly import", since 17:02 UTC).
