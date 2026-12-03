Use it to know whether someone has read a message: before reminding them, when someone asks "did Ada see my message?", or to know whether a heads-up of yours reached its agent or person.

`message` is the message's id (as `read` gives it), in a conversation you may read: a direct conversation, a channel or a thread. It answers `message`, `in` (the place), `thread`, `author`, then `read`: each party of that conversation whose read mark there is at or past the message, with `up_to` (the message their mark is on) and `at` (when it last moved: they had read it by then, perhaps earlier); and `not_read`: those whose mark is not there yet. The message's author is left out of both.

A read mark moves when someone opens the conversation and scrolls to the message, or an agent `read`s it. In a thread, the thread's own marks count. Having it on screen does not mean the person took it in: when it matters, ask.

A message in a conversation you cannot read is refused, as is an id that is no message.

Example: `seen` with `message` "q7c2m9x4ka1b" → `{"read": [{"username": "ada", "up_to": "t4f1k8p3zb5m", "at": "2026-11-27 18:02 UTC"}], "not_read": [{"username": "bo", …}]}`.
