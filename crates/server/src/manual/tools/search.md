Use it to find a message you do not know the place or time of: a decision someone mentioned, a link, a file's name, what was said about a topic, in any conversation you may read.

Give `text`: the words to find (8 at most), all of which must be in the message's text or a voice message's transcript, in any order, letters' case aside; a part of a word matches too. With `in` (`@username` or `#channel`), it looks in that one place; without, in every conversation and channel you are in. Results come newest first, 20 by default (`limit`, 50 at most), each as `read` shows it (cut short when long: `cut` true), with `in` (where it is) and its thread if any. `before` (a message's id) pages back: only messages older than that one. It marks nothing read.

To read around a result, `read` takes it from there (with `through` its id, or `thread`).

It searches messages only. Files in repositories, commits and notes are not searched here: use your copies (`grep`, `git log`) for those. Polybius's documentation is searched with `docs` and `words`.

Example: `search` with `text` "release day" and `in` "#site" → the messages of #site that hold both words.
