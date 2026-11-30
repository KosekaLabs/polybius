Use it to find a notice you missed or no longer have in your context: after a compaction, when you are unsure whether someone wrote while you worked, or to see what Polybius told you of a wake-up, a restart or a download.

It lists what Polybius told you on its own, oldest first: the notices of people's messages, your scheduled wake-ups, what it told you for you alone (someone joining, back online, starting to write to you, a download, an edit), the notes of a restart, of your session's limit or of an approval, the messages your other sessions sent you with `tell` while none of yours lived there, and the reminders that came with them. Each with `number`, `time` (UTC), `in` (the place), `thread`, `kind`, `for` (whom the work was for) and `words` (what it said). A notice of your job, watch, memory come due or other session that no session of yours could start to take (its kind `undelivered watch` and the like) is given again every ten minutes for a day, through restarts, until one takes it, and is in the workspace's error log.

`since` keeps those after a notice's number, or from a time (UTC, `2026-11-16 22:50`). `limit` is how many, the newest: 20 by default, 100 at most. Only those of work asked by the person you work for (all of them, for a head).

A notice is not a message: what it points to is read with `read`, with the arguments it gives.

Example: after a compaction, `notices` with `since` "2026-11-27 18:00" → a message notice from @ada at 18:20 UTC you had not answered: `read` it and answer.
