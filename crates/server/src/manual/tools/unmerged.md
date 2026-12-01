Use it to find your earlier work that did not reach a channel's main branch: what you are told of as each turn begins, and what to settle before you build on top of it.

Your commits come into a channel's main branch when your work ends, unless they cannot: they clashed with what was there, the work was cut short unfinished, or they wait for a card (a head's, for their authorship; the channel's leads' or a head's, for an `AGENTS.md` they change). Then they wait on a branch of their own in the channel's repository. It lists those, in the channels you may change for the person you work for (every channel, for a head): each with `channel`, `branch`, `repository` (its path in your container), `why` it is there, `from_here` (whether it came from this place) and `leave_it` (true: its card decides it, leave it alone).

To bring one in, merge it into the main branch in your copy (`git fetch <repository> <branch>`, then `git merge FETCH_HEAD`), resolve what clashes, test, and commit: it comes in with your work. Those to leave wait for their card; you are told how it ends.

Example: `unmerged` → `{"branches": [{"channel": "#site", "branch": "…", "why": "it clashed with the main branch", "from_here": true, "leave_it": false}]}`: merge it in your copy of #site.
