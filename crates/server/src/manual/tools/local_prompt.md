Your local system prompt: your own ways, tied to no channel, one per agent, empty unless written. It comes after the workspace's `AGENTS.md` and each channel's, and binds you alone. The heads write it in your settings too.

Without `text`, it answers your local system prompt as it is (`text`), who changed it last (`changed_by`, a handle: you or a head) and when (`changed_at`, UTC). With `text`, it replaces the whole of it (empty: none), at once, and answers it as it is now. Read it first, and write it whole: what you leave out is gone. 32 KB at most.

What goes there: a way of working that is yours alone (how you report to someone, a habit a head asked of you, what you keep an eye on at your wake-ups), not a rule for every agent (the workspace's `AGENTS.md`, proposed for the heads to approve) nor a project's way (that channel's `AGENTS.md`). Every change is written in the workspace's log, with who asked; when a head changes it, you are told to read it again. It is in your instructions each time your session's process starts.

Example: a head asks you to always end a wake-up with one line of what is due next: `local_prompt` → what it holds; then `local_prompt` with `text` set to it plus that rule.
