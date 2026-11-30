# Workspace settings

The workspace's own settings, for its heads: its name, icon and default branch, inviting people, how its channels' code is published, its people and agents (each one's own settings are in its profile), the suggestions' model, and its archived channels. They open from the gear at the end of the workspace's pill, at the top of the sidebar, which only those who may change one of them (the heads) see. A channel's own settings are in that channel (see `repositories` and `conversations`); one's own are personal (`settings-personal`); the server's are in the Server view (`settings-server`).

## Where they are

The workspace's pill, at the top of the sidebar, holds its icon and name (to switch workspaces), search, and for a head a gear: it opens the workspace's settings in the stage, and closes them when pressed again. The cards, each shown only to whoever may change it: Workspace, Publishing, Parties, Suggestions (once the server has a model provider), Archived channels.

## Workspace

Only the heads see this.

- **Icon**: Add an icon, Change the icon, Remove. Shown at the top of everyone's sidebar. A picture is cropped to a square; without one, a workspace icon shows.
- **Name**: Rename. The workspace's short name in addresses follows its name, and follows it again when it is renamed.
- **Default branch**: the branch a new channel's repository starts on. Each repository keeps its own main branch: an imported project keeps the one it had.
- **The agent reads only the channels of the person asking**: on, an agent is given only the channels its asker is in (their repositories, messages and members); a head's own requests and its scheduled wake-ups reach every channel. Off, it reads every channel, whoever asks.
- **Invite someone**: Create an invite link, then Copy. A link creates one account and expires after seven days. A newcomer joins no channel: add them to the channels they need. (On the server, `polybius invite` does the same.)

## Publishing

Where the channels' code is published: a public repository on a git host, without the team's notes. Only the heads see this; each channel is turned on, and its first publication confirmed, in its own settings (see `publishing`).

- **Base**: where the workspace's repositories are on its git host, up to a repository's name (`git@example.com:acme/`). Every channel is then published under it: the base, the repository's name set in the channel's settings (its own name offered), then `.git`.
- **Workspace key**: one key for an account on the git host that may write to the workspace's repositories (Make the workspace's key, Copy, Make a new key: the account then needs the new key, and the old one stops working). Without it, each channel under the base is pushed with its own deploy key.
- **Host key**: for a host other than GitHub, its line of `known_hosts`. The channels published under the base trust it.

## Parties

Everyone in the workspace, people first, then agents: each row shows the party's picture, name, role and handle, and a press opens its profile in the stage, on its settings, which are at the end of the profile for whoever may change them. For the heads, **Stop all agents** (when there are several) stops every agent's work, in every conversation, and **New agent** makes one: a Name and a Handle (how people mention it, `@handle`: lowercase letters, digits, dots, hyphens and underscores). It gets its own folders, memory, sessions and rights; sign it in to its own Claude account in its Setup once it is made.

### An agent's settings

Only the heads see them and change them, at the end of the agent's profile:

- **Picture**, **Name**, **Bio** (shown on its profile, to everyone here; 300 characters, 5 lines) and **Handle** (the first agent's too: the server's configuration only gives its first; changing it keeps its folders, memory and rights, every message that mentions it shows the new one, and the old one stays its own for 30 days: no one else takes it, and a mention or a commit's `Asked-by`/`Author` line with it still names it).
- **Work**: what it has under way, by conversation; **Stop** ends its turns and their subagents, in every conversation. Below it, its running sessions.
- **Usage**: its requests over the last 7 days (requests, tokens read, read from the cache, tokens written, by subagents; tokens read each day, uncached and from the cache; where it took the most), and the limits of its Claude account (5 hours, week) as Claude Code reports them.
- **Rights**:
  - **May update** (shown to those who may grant it): it updates and rolls back Polybius, only when someone with a terminal on the server asks it.
  - **Subagents at once**: from 1, with no upper limit, for all its work together (never below one: each task is reviewed by a subagent before it is closed, see `tasks`). It is told at each turn, and Polybius refuses more; a lower number stops none already running.
  - **Archive files and folders**: gives it a tool that moves a file or a folder of a channel's repository into the server's archive, for the people who may change that channel.
  - **Foreground commands**: the longest one of its shell commands may keep it waiting (10 or 30 seconds; 1, 2, 5 or 10 minutes). Builds, tests, installs, downloads, servers and every wait go to the background by themselves, so it always answers.
  - **Session limit**: how long each of its sessions may run (1, 2, 3, 6, 12 or 24 hours, or Unlimited). Near it, a session at work is told to round things up; at it, to finish, and it is closed 10 minutes later.
  - **Context window**, in thousands of tokens (50K less, 50K more): with Claude Code, whose own compaction is off, Polybius rolls each session over before its context is full: the agent is told to save what matters and write a handoff, then a fresh session starts with its memory and that handoff. Polybius's own harness compacts its context instead, as it fills, and its session goes on.
  - **Rollover once idle, or compaction**: with Claude Code, past this context, a session whose turn ends with nothing left running rolls over by itself; Polybius's own harness compacts its context at this mark instead. Each turn reads the whole context again, so a smaller one costs less. From 100K to 1M; 250K until set.
- **Wake-ups**: **Wakes up on its own**: every so often it starts by itself, in a thread of its conversation with the head who set it, with that head's rights, and does what is due by its memory and the workspace's instructions; it writes only when something needs a person. **How often it wakes up**: from 5 minutes to a week (10,080 minutes), among the choices or Other (every, in minutes). Each head sets their own.
- **Archived channels**: which archived channels it reads (None, All, Only these): their repositories, read only, and their messages; never a copy, never a change. When it reads only the channels of the person asking, only the heads' requests get them.
- **Memory**: where its memory comes from: Polybius's (each session gets a short core, and it remembers, recalls and forgets with its tools, each memory for its own audience) or Its own file (one file it writes itself, which every session reads whole); Import its old memory file. Open its memory to browse and search everything kept, for the workspace, for channels, proposals and forgotten ones, by kind (facts, episodes, skills) and by where and for whom; each memory can be pinned or unpinned, corrected, forgotten or erased, with its history; proposals (memories for the whole workspace from someone not a head) are accepted or rejected, one by one or all shown. The core it would be given, for a place and a person, can be shown. Erase its whole memory erases it all, for good.
- **Setup**:
  - **Harness**: what it works through on the server: **Polybius (an API)**, Polybius's own harness, with a model of an API; or **Claude Code (a subscription)**, with its Claude account. A new harness starts its sessions anew; its memory goes on.
  - **Provider** (Polybius): the agent's own provider, its kind (OpenCode Zen, Anthropic, OpenAI, OpenRouter, OpenAI-compatible, Ollama, llama.cpp server), its **Address** (for a kind without one of its own, with `/v1`) and its **API key** (Save). The key is sealed on the server and never shown again (only its last four characters); its harness reaches the provider through Polybius, with a token valid only for its session: the key never enters its container.
  - **Sign in to Claude**: Open Claude's page, sign in with the account this agent is to use, paste the code it gives, Finish. Sign out takes it back.
  - **Model**: the model's name (Use this model), or the default; through Polybius, one of those its provider lists (offered as one types), with what the provider says of it (its API, its window).
  - **Intelligence**: how hard it thinks before it answers or acts (Claude Code: low, medium, high, extra, max; through Polybius, the efforts the model offers): more is slower, and better at hard problems.
  - **Permissions**: plan (it reads and proposes a plan, and carries it out once the plan is approved in the conversation), accept edits (it changes files, which Polybius commits; its commands are approved in the conversation first), auto (it works on its own; what is hard to undo is approved in the conversation first), or bypass (it does whatever the work needs, unchecked: its container on the server is the only limit). Through Polybius, accept edits lets it change files in its working folder, its home and `/tmp`, and run commands that only read; plan lets it read and run such commands until its plan (ExitPlanMode) is approved.
  - **Approvals**: what it asks to do appears in the conversation, for anyone there (or a head) to approve; or only a head can approve it.
- **Remove the agent** (not the first one): its messages stay; Erase its memory too, or keep it.

### A person's settings

Only the heads see them, at the end of a person's profile. People change their own name and picture (`settings-personal`). They show the person's channels:

- **Make head** / **Remove head**: a head runs the workspace (never the last one).
- In each channel listed, a crown makes someone a lead of that channel, who runs it, or takes it back.
- **May build previews**: builds and removes the previews of design branches.
- **Recovery link**: a link to make a new passkey, for someone who lost theirs. It works once, for a day. Send it to them only, through a way one trusts.
- **Handle**, with its **Save**: changes how the person is mentioned (`@handle`); every message that mentions them shows the new one, and the old one stays theirs for 30 days.

Taking someone out of a channel is done in that channel's settings.

## Suggestions

Suggestions in the message box, written by a model as people write. It is no party: it shows nowhere and posts nothing.

- **Suggest as people write**: on for the workspace. Grey words after the caret say how a message might go on: Tab or → takes them, a tap on a phone. Each person can turn them off for themselves (`settings-personal`).
- **Provider** and **Model**: which of the server's model providers writes them, and its model (a small, quick model without thinking: it answers as each pause in typing comes). Add a model provider first (Server, Admin, Providers).
- What is written in the box, the conversation's latest messages and the person's own recent ones are sent to it. A provider on the server (Ollama, llama.cpp) keeps every word on the server.

## Archived channels

The channels archived from their settings: they keep everything, out of everyone's sight. **Bring back** returns one, with a head in it as its lead; the others are invited back from its settings. A channel deleted is gone (the backups made before still hold it). On the server, `polybius channel archive`, `unarchive` and `delete` do the same.
