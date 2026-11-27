Use it when a request needs what one of the server's terminals shows: a build that failed in an admin's terminal, an error someone sees there and cannot paste, the state of a command they ran. Do not use it to look around: what the server's files, services and logs say is for `server_list`, `server_read` and `server_run`, when you are given them.

Terminals are the shells admins open on the server, in Polybius's Server view. `session` names one (its name, `Terminal 2`, its number or its id); without it, the one used last. A terminal whose shell ended (it exited, or Polybius restarted) stays readable as it last was until an admin deletes it, and the answer says when it ended (`ended`). `lines` is how many of its last lines: 200 by default, 2000 at most.

By default it asks: a card goes to the admins alone, showing the terminal, how many lines and your `reason` (say exactly why, in a sentence), with a warning that a terminal may show secrets. Your call waits up to 10 minutes. Approved, it answers one read-only snapshot: `terminal` (its name), `taken` (when), `approved_by`, `lines` and `text`. Denied, it is refused: go on without it, say so, and do not ask again unless an admin asks you to. Unanswered, the card stays open: do not ask again; carry on, and Polybius tells you when an admin decides (an approval brings the snapshot with it). `requests` shows where it stands.

When an admin lets you read terminals without asking, the snapshot comes at once, with no card, its secret-looking values hidden, and the call is recorded with your reason.

Limits: 20 requests a piece of work when asking, 200 reads without; none when terminals are off. Never pass on a secret a terminal shows.

Example: `terminal` with `reason` "Ada asked why her update failed; its error is in her terminal." and `lines` 300.
