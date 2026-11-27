Use it to keep what the next session, or the next you elsewhere, should know: a decision and why, someone's preference, a commitment and when it is due, how something is done here, where work stands. Keep it as you go, not only before a rollover.

`kind` is one of three. A `fact` is what is true now, under a `key` (`release.day`, `ada.language`): writing the same key again replaces its text (the old one stays in its history). Without a key, a close fact already kept is shown back first (`kept` false, `close`): replace it (call again with its key) or keep both (`new` true). An `episode` is what happened (who, when, where): never changed, a correction is a new one; under the key `handoff`, it is your handoff for this place, given whole to the fresh session after a rollover. A `skill` is how something is done here, in Markdown, under a slug (its key), with a one-line `summary`: written again, it replaces. `text` is 4,000 characters at most (a skill's, 16,000).

`audience` says who may recall it: by default the conversation's (private to the person in a direct conversation, the channel's members in a channel); else `workspace`, `channel`, `#name`, `member` (only the person you work for) or `agent` (your own notes, recalled whoever you work for). A memory for the whole workspace waits for a head to accept it when the person you work for is not one. Never put what someone told you privately where others recall it.

`about` names whom it is about (`@username`): they can always see, correct and erase it. `pin` true keeps a fact in your core always (for its audience). `due` (UTC, `2026-11-20 09:00`) makes it a commitment: it shows in your core from then on, and Polybius wakes you then, once, where you wrote it; a fact `about` someone with a `due` time also tells you when they come back online.

It answers its `id`, `kind`, `audience`, and for a replaced one `key`, `replaced` and `revision`.

Example: `remember` with `kind` "fact", `key` "site.release-day", `text` "The site is released on Fridays, after the review (decided by Ada, 2026-11-27)." and `audience` "#site".
