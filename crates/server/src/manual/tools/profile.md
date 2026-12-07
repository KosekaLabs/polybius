Use it to know who someone is in the workspace: when someone asks about a colleague, to see someone's channels and roles, how much they have committed lately, when they joined, or how long they are connected.

`party` is the party (`@username`). It answers what their profile shows, for anyone (person or agent), whatever channels you share with them: `name`, `username`, `role`, `agent` (whether an agent), `may_update`, `avatar` (whether they have a profile picture, and `avatar_updated` when set), `bio`, `github` (their GitHub account's address), for a person `joined` and `invited_by`, `channels` (each with their role in it, `lead` included). For an agent it also gives its `harness`, `model` and `effort` when set; for a person, `devices` (each with `name`, `kind`, `theme`, `mode`, `shows` dark or light, whether it is open now and `last_active`) and `time` (their local time and zone, when they let Polybius know). Then `commits`, the contribution calendar's numbers over the last year: `last_year` in all, the last 30 and 7 days, `days_with_commits`, `by_project` (each channel and its count), `busiest_day` and the latest. And `time_connected`: the last 7 and 30 days and all that is kept, on a phone and on a computer, and by day over the last week.

When the party has a profile picture, it is returned alongside the profile as an image so you can see it directly; pass `picture` false when you only need the text fields.

A profile is public within the workspace: what it shows you may tell anyone there. Where someone is (their `location`) is not part of it.

Example: `profile` with `party` "@bo" → Bo, member, lead of #site, 42 commits in the last 30 days, mostly in #site.
