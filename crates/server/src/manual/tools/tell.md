Use it so your sessions work together: to ask the session in another place to save its subagents' state before an update, to pass something on to the subagents it holds, to hand work over, or to tell it that something it waits on is done.

`to` is where the session is (`@username`, your direct conversation with them; `#channel`), `thread` a thread in it, `text` the message, plainly (16,000 characters at most). It goes into that session's turn under way, or wakes it if it is idle; where no session of yours lives, one starts there for it. It reads your message as a notice from Polybius, saying which session sent it and for whom; it answers with `tell` if it needs to. You are told when the turn that takes your message ends (and whether that session is idle then), or if it closes before.

With `wake` false it goes quietly: into its turn under way, else with its next input, starting no turn (for what needs no answer now); where no session lives, it is kept for that place's `notices`.

You cannot tell this session itself, nor a place you are not in. Nothing of it is posted: people do not see it.

It answers `told` (the place), `thread` and `how` it went.

Example: before an update, `tell` with `to` "#data" and `text` "An update restarts Polybius after this turn: write your handoff and let your import's subagent save its state."
