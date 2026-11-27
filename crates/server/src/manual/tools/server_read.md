Use it to read a text file of the server when an admin lets you read it: a service's configuration, a program's log file, a unit file, a script it runs. For logs kept by the system (journald), `server_run` with `journalctl` is the way.

`path` is the file's full path on the server (`~` is the server's home); `offset` the first line to give (from 1); `limit` how many lines: 500 by default, 5,000 at most, and 200 KB at most in all. Read a long file in parts: the answer says where to go on from.

Never a binary file, a file that holds secrets (keys, credentials, environment files), or the workspace's own folder (you have the workspace in your container: read it there). Secret-looking values in what it gives are hidden. It reads as the server's own user and changes nothing.

What you read of the server may be passed on only to an admin, or to anyone when an admin lets you read it for anyone's requests: `may` says so for a person (`may_have_server_reads`). Each call is recorded with whom you work for, and admins see it. Should you still see a secret, never repeat it, write it down or pass it on.

Example: `server_read` with `path` "~/.config/systemd/user/runner.service" → its unit, to see what it runs and where it logs.
