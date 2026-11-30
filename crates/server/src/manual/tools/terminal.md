Use it when a request needs what one of the server's terminals shows: a build that failed in an admin's terminal, an error someone sees there and cannot paste, the state of a command they ran. Do not use it to look around: what the server's files, services and logs say is for `server_list`, `server_read` and `server_run`, when you are given them.

Terminals are the shells admins open on the server, in Polybius's Server view. `session` names one (its name, `Terminal 2`, its number or its id); without it, the one used last. A terminal whose shell ended (it exited, or Polybius restarted) stays readable as it last was until an admin deletes it, and the answer says when it ended (`ended`). `lines` is how many of its last lines: 200 by default, 2000 at most. Say exactly why you read it, in a sentence (`reason`): it is recorded with the read.

Whether you may read terminals is an admin's setting for you, with no card. Let, it answers one read-only snapshot, its secret-looking values hidden: `terminal` (its name), `taken` (when), `lines` and `text`. Not let, it is refused: ask the person you work for to paste what you need.

Limits: 200 reads a piece of work; none when terminals are off. Never pass on a secret a terminal shows.

Example: `terminal` with `reason` "Ada asked why her update failed; its error is in her terminal." and `lines` 300.
