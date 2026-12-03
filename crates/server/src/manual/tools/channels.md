Use it to see the workspace's channels: what each is, who is in it and who leads it, and whether it has a repository, before you read one, write in one or change one's files for someone.

It answers `channels`, a list. Each channel comes with its `id` (its identifier, twelve lowercase letters and digits: `#ID` names it in other tools when two share a name), its `name` as other tools take it (`#name`, its short name, which follows its display name when it is renamed), its `display_name` (what people see), its `topic`, `repository` (whether it has a git repository) and its `members`, each with `name`, `username` and `role` there (`lead`: they run that channel; else their role in the workspace, `head`, `member` or `agent`). After them come the archived channels a head lets you read, if any, each with `archived` true and no members: you may `read` and `search` them, never write in them.

It lists every channel of the workspace, whoever you work for: you know the workspace as it is. What you then tell someone, or do for them, is yours to check against what they may see and change (`may`). Direct conversations are not channels and are not listed: reach one by its party (`@username`).

The channels you are given a copy of for this work, with their paths in your container and their main branches, are in your instructions; a channel listed here but not given to you has no copy for you this time.

Example: `channels` → `{"channels": [{"id": 12, "name": "#site", "display_name": "Website", "topic": "The public site", "repository": true, "members": [{"name": "Ada", "username": "ada", "role": "lead"}, {"name": "Bo", "username": "bo", "role": "member"}]}]}`.
