Use it to cite a commit of yours as the channel has it: Polybius makes your commits again as they come in (signed, by whom they are for), which gives them new ids with the same files, author and message. The id in your copy before it came in is not the one people see; your copy follows the channel's afterwards.

`channel` is the channel (`#name`); `ids` the commit ids as your copy has them (7 characters at least, 50 ids at most). For each it answers `id`, `in_channel` (the channel's id for it, as short as you gave it, at least 7 characters), `made_again` (whether its id changed) and `on_main_branch`; or `in_channel` null with a note: not come in yet (a turn's commits come in once it ends), not a commit id, or not in that channel.

The commits of a turn come in only after it ends: within the turn that made them, they are never there yet. Cite the channel's id in what you write afterwards (a log entry, a later message).

Example: `commits` with `channel` "#site" and `ids` ["9f3e2a1"] → `{"commits": [{"id": "9f3e2a1", "in_channel": "4b7c0d2", "made_again": true, "on_main_branch": true}]}`.
