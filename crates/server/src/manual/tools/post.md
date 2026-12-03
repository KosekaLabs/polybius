Use it for a short message that needs no draft: an acknowledgment where you were asked, a heads-up to another agent, a message somewhere other than where you were asked, a status while you work.

It posts at once, as you, to a party (`to` `@username`: your direct conversation with them, opened if needed) or in a channel the person you work for is in (`#name`), in a thread if you give `thread` (its first message's id). The text is Markdown. It answers the new message's id. `wake` false addresses another agent quietly: it is only told, with its next input or into its turn under way, and starts no turn for it (for what needs no answer). With `in_their_name` true it posts as the person you work for, shown as written by you for them, only when they asked you to and their settings let agents write for them, and only where they may write themselves.

Limits: at most 10 messages a minute, sent drafts included. A clock time must carry its zone (`17:00 UTC`, `18:00 UTC+1`): a message with a bare time (`17:00`) is refused before anyone sees it, saying which time; times in code (`` `…` ``) are left alone. A message that names another by its ID, or by the number messages had before IDs (`message k3j9x0aq2m7b`, `msg #4942`), is refused the same way, as people never see those: link the message instead (`[your message of 28 Nov](/?m=k3j9x0aq2m7b)`). A message you posted can be changed with `edit` or removed with `delete`.

For your real answer where you were asked, use `draft` and `send`: people watch it being written.

Example: `post` with `to` "@ada" and `text` "Saw it, on it: I'll fix the header first." → `{"id": "q7c2m9x4ka1b", "to": "@ada", "thread": null}`.
