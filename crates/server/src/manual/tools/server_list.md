Use it to find your way around the server when an admin lets you read it (your settings, at the end of your profile: Read the server): where a service keeps its files, what a folder holds, how large something is, whether a file is there and when it changed. It shows only names, never contents.

`path` is the folder's full path on the server, as the server sees it (`~` is the server's home, not yours); a file's path lists that file alone. It answers each entry with its kind (file, folder, link and where it leads, or other), size, the time it was changed (UTC), mode and owner: 2,000 entries at most.

It reads as the server's own user, beyond your container: what that user cannot read is refused. It changes nothing. Paths into your own container's folders are better looked at from inside it.

What you read of the server may be passed on only to an admin, or to anyone when an admin lets you read it for anyone's requests: `may` says so for a person (`may_have_server_reads`). Each call is recorded with whom you work for, and admins see it.

Example: `server_list` with `path` "~/.config/systemd/user" → the server's user services, to find the one that failed.
