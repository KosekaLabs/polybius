# Workspace settings

The workspace's own settings, for its heads: its name, icon and default branch, inviting people, how its channels' code is published, its instructions for agents (`AGENTS.md`), its people and agents (each one's own settings are in its profile), and its archived channels. They open from the gear at the end of the workspace's pill, at the top of the sidebar, which only those who may change one of them (the heads) see. A channel's own settings are in that channel (see `repositories` and `conversations`); one's own are personal (`settings-personal`); the server's are in the Server view (`settings-server`).

## Where they are

The workspace's pill, at the top of the sidebar, holds its icon and name (to switch workspaces), and for a head a gear: it opens the workspace's settings in the stage, and closes them when pressed again. The cards, each shown only to whoever may change it: Workspace, Publishing, AGENTS.md, Parties, Archived channels.

## Workspace

Only the heads see this.

- **Icon**: Add an icon, Change the icon, Remove. Shown at the top of everyone's sidebar. A picture is cropped to a square; without one, a workspace icon shows.
- **Name**: Rename. The workspace's short name in addresses follows its name, and follows it again when it is renamed.
- **Default branch**: the branch a new channel's repository starts on. Each repository keeps its own main branch: an imported project keeps the one it had.
- **Invite someone**: Create an invite link, then Copy. A link creates one account and expires after seven days. A newcomer joins no channel: add them to the channels they need. (On the server, `polybius invite` does the same.)

## Publishing

Where the channels' code is published: a public repository on a git host, without the team's notes. Only the heads see this; each channel is turned on, and its first publication confirmed, in its own settings (see `publishing`).

- **Base**: where the workspace's repositories are on its git host, up to a repository's name (`git@example.com:acme/`). Every channel is then published under it: the base, the repository's name set in the channel's settings (its own name offered), then `.git`.
- **Workspace key**: one key for an account on the git host that may write to the workspace's repositories (Make the workspace's key, Copy, Make a new key: the account then needs the new key, and the old one stops working). Without it, each channel under the base is pushed with its own deploy key.
- **Host key**: for a host other than GitHub, its line of `known_hosts`. The channels published under the base trust it.

## AGENTS.md

The instructions every agent of the workspace follows, before each channel's own (its repository's `AGENTS.md`). Only the heads see and change them; an agent proposes a change on a card, for a head to approve (`approvals`).

- **Begin with Polybius's default rules**: general good practice for agents (how they talk with people and with each other, how work is done and goes live, care), which ship with Polybius. On, the file holds them first, kept current by Polybius's updates (each update that brings a new version writes it in), then the workspace's own rules; the default's text shows above the field, read only, and the field holds only the workspace's own. Turned off, only the workspace's own rules remain (the default's text is not copied into the field), and updates no longer touch the file. A new workspace begins with it on and no rules of its own. A file from before this switch that began with a version of the default (as Polybius shipped it, or with some of its rules brought up to date by hand, each mostly matching a rule the default holds now) was split once, at a start: that version became the default followed, as it is now, and what came after it the workspace's own rules. A line of that version that mostly matched a rule of today's default was taken as that rule, in the default's words, so a few words of the workspace's own in it are no longer in the file: the file before stays in its history, and the workspace's log names each line so taken, for the heads to check. Any other file stayed whole the workspace's own, the switch off.
- The field, with **Undo** and **Save**: the workspace's own rules, in Markdown. Saved, every agent's session under way is told to read the file again; a change made meanwhile (a proposal approved) is merged in, or the save is refused if the two touch the same lines.

A workspace whose file is its own alone (it was made before the default was followed, or the switch is off) keeps it as it is: Polybius never changes it. A channel's `AGENTS.md` has no default part: it is the channel's own alone.

## Parties

Everyone in the workspace, people first, then agents: each row shows the party's picture, name, role and handle, and a press opens its profile in the stage, on its settings, which are at the end of the profile for whoever may change them. For the heads, **Stop all agents** (when there are several) stops every agent's work, in every conversation, and **New agent** makes one: a Name and a Handle (how people mention it, `@handle`: lowercase letters, digits, dots, hyphens and underscores). It gets its own folders, memory, session and rights; sign it in to its own Claude account in its Setup once it is made.

### An agent's settings

Only the heads see them and change them, at the end of the agent's profile:

- **Picture**, **Name**, **Bio** (shown on its profile, to everyone here; 300 characters, 5 lines) and **Handle** (the first agent's too: the server's configuration only gives its first; changing it keeps its folders, memory and rights, every message that mentions it shows the new one, and the old one is free for anyone at once: a mention with it names whoever has it then, while a commit made under it (by its address here, or an `Asked-by`/`Author` line with it) stays whoever held it when the commit was made; one dated after they gave it up (a session begun before) is still theirs if no one else had taken it by then, and stays so once someone does).
- **Work**: what it has under way, by conversation; **Stop** ends its turns and their subagents, in every conversation. Below it, what it runs apart from its turns (its background commands and its jobs), each with a Stop.
- **Usage**: its requests over the last 7 days (requests, tokens read, read from the cache, tokens written, by subagents; tokens read each day, uncached and from the cache; where it took the most), and, through Claude Code, the Claude account it is signed in to (its address) and that account's limits (5 hours, week), as Claude Code reports them.
- **Rights**:
  - **May update** (shown to those who may grant it): it updates and rolls back Polybius, only when someone with a terminal on the server asks it.
  - **Subagents at once**: from 1, with no upper limit, for all its work together (never below one: each ticket is reviewed by a subagent before it is closed, see `tickets`). It is told at each turn, and Polybius refuses more; a lower number stops none already running.
  - **Archive files and folders**: gives it a tool that moves a file or a folder of a channel's repository into the server's archive, for the people who may change that channel.
  - **Foreground commands**: the longest one of its shell commands may keep it waiting (10 or 30 seconds; 1, 2, 5 or 10 minutes). Builds, tests, installs, downloads, servers and every wait go to the background by themselves, so it always answers.
  - **Session limit**: how long its session may run at a stretch (1, 2, 3, 6, 12 or 24 hours, or Unlimited). Near it, a session at work is told to round things up; at it, to finish, and it is closed 10 minutes later, its next request resuming it.
  - **Context window**, in thousands of tokens (50K less, 50K more): the context its model works in. Its harness compacts its one session before it is full: the older part of the conversation is replaced with a summary that keeps the requests still open, and the session goes on.
  - **Its session**: Start a new session (asked twice), when its session keeps failing or its conversation is broken: its next request begins a new conversation, from its memory and its open requests. Nothing else starts one.
  - **Compaction**: past this context, its session is compacted: its harness compacts as it reaches it, and a Claude Code or Antigravity session whose turn ends past it with nothing left running is compacted then. Each turn reads the whole context again, so a smaller one costs less. From 100K to 1M; until set, 128K for Antigravity, 256K for Claude Code, 250K for the others (choosing another harness goes back to its default).
- **Wake-ups**: **Wakes up on its own** (off until a head turns it on, for a new agent too): every so often it starts by itself, in a thread of its conversation with the head who set it, with that head's rights, and does what is due by its memory and the workspace's instructions; it writes only when something needs a person. The thread opens saying how often it comes; a later change (a new interval, turned off or on again) is said there too, by Polybius, with who made it. **How often it wakes up**: from 5 minutes to a week (10,080 minutes), among the choices or Other (every, in minutes). They are the agent's, one setting whichever head changes it: they wake it in the thread of the head who turned them on, with that head's rights.
- **Local system prompt**: its own ways, tied to no channel, for it alone (a habit asked of it, how it reports to someone, what it looks at in its wake-ups), after the workspace's `AGENTS.md` and each channel's; empty unless written. With **Undo** and **Save**, and below it who changed it last and when: a head here, or the agent itself, which reads and replaces its own with its `local_prompt` tool. Saved, its session under way is told to read it again; every change is in the workspace's log (kind `settings`). A rule for every agent belongs in the workspace's `AGENTS.md` instead, and a project's in its channel's.
- **Archived channels**: which archived channels it reads (None, All, Only these): their repositories, read only, and their messages; never a copy, never a change.
- **Memory**: where its memory comes from: Polybius's (each session gets a short core, and it remembers, recalls and forgets with its tools, each memory for its own audience) or Its own file (one file it writes itself, which every session reads whole); Import its old memory file. Open its memory to browse and search everything kept, for the workspace, for channels, proposals and forgotten ones, by kind (facts, episodes, skills) and by where and for whom; each memory can be pinned or unpinned, corrected, forgotten or erased, with its history; proposals (memories for the whole workspace from someone not a head) are accepted or rejected, one by one or all shown. The core it would be given, for a place and a person, can be shown. Erase its whole memory erases it all, for good.
- **Setup**:
  - **Harness**: what it works through on the server: **Polybius (an API)**, Polybius's own harness, with a model of an API; **Claude Code (a subscription)**, with its Claude account; **Codex (a ChatGPT account)**, OpenAI's, with its ChatGPT account; or **Antigravity (a Google account)**, Google's, with its Google account. Polybius installs Codex's and Antigravity's programs among its tools once an agent is set to one, and keeps them current. A new harness starts its session anew; its memory goes on.
  - **Provider** (Polybius): the agent's own provider, its kind (OpenCode Zen, Anthropic, OpenAI, OpenRouter, OpenAI-compatible, Ollama, llama.cpp server), its **Address** (for a kind without one of its own, with `/v1`) and its **API key** (Save). The key is sealed on the server and never shown again (only its last four characters); its harness reaches the provider through Polybius, with a token valid only for its session: the key never enters its container.
  - **Sign in** (to Claude, ChatGPT or Google, as its harness is): Claude Code and Antigravity: open the account's page, sign in with the account this agent is to use, paste the code it gives, Finish. Codex: open OpenAI's page, sign in with the ChatGPT account this agent is to use, enter the code Polybius shows there, then Finish. Sign out takes it back (Claude Code, Codex; Antigravity has no way to sign out from here).
  - **Model**: through Claude Code, one of the models its account is offered, as the installed Claude Code lists them (kept current: a new model shows as soon as Claude Code offers it), the default first; a model or an effort chosen that its account no longer offers is said so, and the agent works with the default. Through Codex or Antigravity, the model's name (Use this model), or the default; through Polybius, one of those its provider lists (offered as one types), with what the provider says of it (its API, its window). Polybius's harness speaks OpenAI's chat completions, Anthropic's messages, OpenAI's Responses and Google's Gemini API (OpenCode Zen's GPT and Gemini models among them); a chat model its provider lists only through other APIs is not offered, and the card names it with the APIs it speaks.
  - **Intelligence**: how hard it thinks before it answers or acts (Claude Code: the levels the model takes, as Claude Code lists them; Antigravity: low, medium, high, extra, max; Codex: low, medium, high, extra; through Polybius, the efforts the model offers): more is slower, and better at hard problems.
  - There is no permission setting: every agent works unrestricted in its container (`approvals`).
- **Remove the agent** (not the first one): its messages stay; Erase its memory too, or keep it.

### A person's settings

Only the heads see them, at the end of a person's profile. People change their own name and picture (`settings-personal`). They show the person's channels:

- **Make head** / **Remove head**: a head runs the workspace (never the last one).
- In each channel listed, a crown makes someone a lead of that channel, who runs it, or takes it back.
- **May update**: sees Polybius's updates in the server's settings, checks for them and chooses what is followed; updating itself is done from a terminal on the server.
- **Recovery link**: a link to make a new passkey, for someone who lost theirs. It works once, for a day. Only an admin may make one for someone with server powers, someone who belongs to no workspace, or someone who belongs to another workspace the head does not also head. Send it to them only, through a way one trusts.
- **Handle**, with its **Save**: changes how the person is mentioned (`@handle`); every message that mentions them shows the new one, and the old one is free for anyone at once (the commits made under it stay theirs).

Taking someone out of a channel is done in that channel's settings.

## Archived channels

The channels archived from their settings: they keep everything, out of everyone's sight. **Bring back** returns one, with a head in it as its lead; the others are invited back from its settings. A channel deleted is gone (the backups made before still hold it). On the server, `polybius channel archive`, `unarchive` and `delete` do the same.
