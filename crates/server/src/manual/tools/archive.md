Use it to take something out of a channel's repository that is done with but worth keeping: old notes replaced by new ones, a folder of a former approach, a draft no longer followed. What is not worth keeping is deleted instead, in a commit of your own.

`channel` is the channel (`#name`, a live one, not archived); `path` the file or folder, as a path in its repository (`.polybius/Old plan.md`, `drafts`). It is copied as the channel's main branch holds it now, into the server's archive (a folder an admin chose, outside the workspace; with no archive set, it is refused), with a note beside it saying what it was, from which commit, and who archived it and when, then removed from the repository in a commit, and the channel's log says where it is kept. Commit what you changed in it first: what is only in your copy is not taken. Your copy follows once your work comes in.

It needs the heads to let you archive (your settings, at the end of your profile: Rights), and the person you work for to be allowed to change that channel; and the channel needs a repository.

It answers `archived` (the path), `channel` and `kept` (where it is in the archive).

Example: `archive` with `channel` "#site" and `path` ".polybius/Old plan.md" → `{"archived": ".polybius/Old plan.md", "channel": "#site", "kept": "<where it is in the archive>"}`.
