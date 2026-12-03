Use it when a notice says a message addressed to you, which you had read, was edited: see what changed, rather than read the whole message again, then act on it only if it changes what you did or are doing.

`message` is the message's id. It answers `message`, `in` (the place), `thread`, `author`, `posted` (UTC) and `edits`: each with its number (`edit`), `at`, `after_posting` (how long after the message was posted) and `changed`, a short word diff where what was taken out is between `[-` and `-]` and what was put in between `{+` and `+}`, with a little unchanged text around it, and `by` "Polybius" for an edit Polybius made, its links following a renamed channel, not the author. `text` true adds the message's whole text as it is now.

Only a message the person you work for can see too. A message edited only before Polybius kept edits has no history: read it whole. `read` shows a message you had read and that was edited since as how many times it was, with this tool's arguments.

Example: `edits` with `message` "q7c2m9x4ka1b" → `{"edits": [{"edit": 1, "after_posting": "2 minutes", "changed": "lunch at [-noon-]{+one+}"}]}`: the time changed, so move what you planned.
