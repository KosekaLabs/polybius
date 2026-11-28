Use it when someone who may asks you to update Polybius: to bring in what its update source has that the running version lacks (your own changes to Polybius, once they are in, or anyone's).

It needs four things: an admin lets you update (Server → Settings → Updates), the person you work for has a terminal on the server (people update only from there), no call is under way on the server (a restart ends them all: `presence` shows them), and none of your own subagents or background commands still run in this session (the restart would wait for them). Whether the person asking may have it is yours to check too (`may`, and what the workspace's instructions say about updates).

It builds what Polybius follows in its update source (a version branch, `dev` or a tag, as an admin set it), runs its checks, then restarts into it. It starts in the background and answers at once: `updating_to` (the commit, short) and `next`. Polybius restarts only once your work ends, so say that it started, keep your handoff current and end your turn at once: do not wait for it or check on it. Once it is back, Polybius wakes you where you called it, to see that it is live and carry on. Its notice in the conversation says how it goes, step by step; if it fails, nothing changes and the notice says why (`version` says it too).

With `after_turn` true it starts only once this turn ends and your commits of it are in, so that it builds them: call it last, then end your turn; it answers `updating` and `next`. If it cannot start then, your next input says why.

Example: Polybius changes you committed for Ada, who has a terminal: `update` with `after_turn` true, then a short message "The update starts once this turn ends", and end the turn.
