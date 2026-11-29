Use it when something that matters in a project is decided or done: a design chosen and why, a release cut, a migration finished, a run's result, an incident and its cause. A channel's log is its history, kept by Polybius outside git, in place of a log file in its repository; the next person, or the next you, finds it with `logs`.

`place` is the channel (`#name`): only a channel's log is written here, the workspace's being Polybius's own. `title` is what happened in a few words, shown first in bold; `text` is the entry, in Markdown, 16,000 characters at most. Write it short and plain: what, why, where it lives (a commit, a file, a note), what is left. It is written under the moment it is written, in that day's file (UTC), as `note`, by you for the person you work for (`<your name> for Ada`).

Only for someone who may change that channel; others are refused. An entry is never changed or removed: a correction is a new entry.

It answers `written`, `log` (the channel) and `at` (the moment, UTC).

Example: `log` with `place` "#site", `title` "Header redesigned" and `text` "The header now holds the search and the menu; the old navigation bar is gone (commit 1a2b3c4). Asked by Ada."
