Use it to know what is to be done, and in which order: as you begin work in a place, after a compaction or a restart, when someone asks what is under way, and before you choose what to do next. The first open task of a list (rank 1) is the next one to take up there.

`list` is a channel (`#name`) or `workspace`; without it, every list the person you work for sees: the workspace's, then each channel's that has tasks, in the channels' order. Each list comes with `may_rank` (whether that person may set its order) and its `tasks`, each with `task` (its number), `rank`, `title`, `text` (cut short past 600 characters, `cut` true: ask for that task alone with `task` to read it whole), `asked_by` and `asked` (when), `added_by` (an agent that put it in for them), `message` (the message it was asked in: `read` around it for its context), `state` (`open`, `under way`, `waiting` with `waiting_on`) and `agent` (who is on it).

`closed` true lists the latest done or dropped tasks instead (50 a list, `limit` up to 200), each with `outcome`, `closed_by`, `closed` (when) and `note` (what landed, or why it was dropped): what was done lately.

Only the lists the person you work for may see: a channel's for its members and the heads; the workspace's for everyone.

Example: `tasks` with `list` "#site" → task 31 "Search in the header" at rank 1, open, asked by @ada; task 32 at rank 2, waiting on Bo's go: take up task 31.
