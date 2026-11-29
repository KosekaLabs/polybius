Use it to learn who is in the workspace and where, before you write to someone, pass something on, or change a channel for someone.

It answers a list of parties, each with `name`, `username` (what you write after `@`), `role` (`head`, `member` or `agent`), `channels` (each as `#name`, with `may_change`: whether you may change that channel's repository when this party asks), `may_update` (whether they may update Polybius through you), and for a person `joined` (when they joined the workspace, in UTC) and `invited_by` (the username of who invited them; absent for the first invite the server printed). A head may have any channel changed, whatever `may_change` says for the channels they are in; `may_change_every_channel` says so. Agents a head removed are not listed.

It shows every party and every channel, whoever you work for: you know the workspace as it is. What you then tell someone is yours to check against what they may see (`may`).

Example: before telling Bo that Ada joined, `parties` shows `{"username": "ada", "role": "member", "joined": "2026-11-17 21:16 UTC", "invited_by": "@bo"}`.
