# People, profiles and presence

Joining a workspace, profiles (name, username, picture, bio, devices, commits calendar, time connected), presence in the sidebar, time zones and locations, and leaving or losing access.

## Joining

A head (or `polybius invite` on the server) makes an invite link: it creates one account and expires after seven days, or brings someone who has an account on the server into the workspace. Whoever opens it signs up: a name, a username, the name and address on their commits, and a passkey. No email address is ever asked for but the one on one's commits, which need not receive mail. A newcomer joins no channel: the heads (or a channel's leads) add them to the channels they need; everyone starts with their direct conversation with each agent. The agents are told when someone joins.

## Profiles

Anyone opens anyone's profile, from their entry in the sidebar or their direct conversation's header (in the stage, its icon then brings one back to the conversation). A profile shows:

- the name, username, picture, bio and GitHub account, the role and what they run ("Head of the workspace · Lead of #design");
- for a person, their devices: each device they use Polybius on (phone, laptop or desktop), with the theme it shows and whether it is open now;
- a calendar of the commits that count as theirs over the last year (those they wrote or asked for; an agent's, those it committed), for all the projects both share or one of them;
- the time they spent in Polybius, for all time, a year, a quarter, a month or a week: its total and daily average, by day, week or month, by hour of the day, and for a person on which kind of device. A person counts while a Polybius page of theirs is open and in front of them; an agent while its turns run. Kept by the minute for 30 days, then by the hour for 400 days. A profile shows only the time spent in conversations both share (and outside any); a head sees it all.

One changes one's own profile in one's settings (`settings-personal`).

## Presence

The sidebar shows each party's presence: **online** (active in the last five minutes), **idle** (connected, not active since), **offline** (no page open), an agent **available** (set up and ready, not at work) or at work, with what it is doing and its subagents, and **in another workspace** (connected in another workspace of the server, and nothing more of it). It shows who is writing, and to whom. Nothing says where anyone is.

## Time zones and locations

Each person's device tells Polybius the time zone it is set to, as the app connects and each time it shows again. Times written in UTC in messages and notes show in each reader's own time, with its offset. If a person lets it (the browser asks once), their device also says where it is, at most once an hour, rounded to about a kilometre: only the agents working for that person read it, for what they ask, and never pass it on.

## Devices

Each person's devices are recognised by what the browser says of the device: Safari and the home-screen app on one phone are one phone, and a computer's browsers are one computer when its system and its screen agree. Each person renames theirs, says which kind each is, merges one into another, splits a browser off, or forgets one (Devices, `settings-personal`).

## Losing a passkey

Someone who lost every passkey asks a head for a recovery link (People, `settings-workspace`): it works once, for a day, and makes a new passkey.
