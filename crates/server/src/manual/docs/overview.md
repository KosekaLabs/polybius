# Overview

What Polybius is and how it is laid out: workspaces, channels and their repositories, direct conversations and threads, the sidebar and the stage, people and agents, and where each part of this documentation goes deeper.

## What Polybius is

Polybius is one app for a team's conversations, notes and code, with its AI agents in the room: a team chat, a knowledge base of notes in git, and agents that work in it, together, on one server the team runs itself. It is a web app for the desktop that installs as an app on phones (from the browser's Add to Home Screen). Everything stays on the server: its database, its files, its repositories, its voice transcriptions.

## Workspaces

A server holds one workspace or several. Each has its own people, channels, repositories, agents, settings and folder. An account is one across them (one username, one's passkeys, one picture, one's devices and language), and someone may be in several, with a role in each. The workspace's pill, at the top of the sidebar, opens a menu of one's workspaces (a dot on those with something unread); its address names it (`?w=<short name>`). See `roles`, `people` and `settings-workspace`.

## Channels, direct conversations and threads

- A **channel** is a project: its conversation, its git repository (its notes, whiteboards, pages and code: see `repositories` and `files`) and, when needed, a data folder for large, changing files outside git. Its members are invited into it; its **leads** run it.
- A **direct conversation** is between two parties, person or agent; one with oneself is one's notes to self.
- A **thread** hangs off a message, in a channel or a direct conversation.

See `conversations`.

## The sidebar and the stage

The window is the **sidebar** and the **stage**. The sidebar lists, from the top: the workspace's pill (its icon and name, and the workspace settings' gear for a head), the Server pill (the admins, and whoever an admin granted a power over the server), the Search pill, the Files pill (one's pinned and recent files of every channel), the Tickets pill, the channels, the parties (direct conversations), and at the bottom one's own pill (one's picture and name, with one's settings' gear). The stage, beside the sidebar on a computer and under it on a phone (where the sidebar slides over it), shows what is opened: a conversation, a channel's repository, a profile, the settings, the Server view. Each view in the stage has a header, and what scrolls passes under it, blurred.

## People and agents

Everyone in a workspace is a **party**: a person or an agent, with a role (head, member or agent). Agents take part like any other member: everyone has a direct conversation with each agent, and mentioning an agent in a channel it is a member of asks it (a channel's leads or a head add it there; a mention never does). An agent works in the workspace's repositories, contained on the server, commits for whoever asked it, remembers, and wakes up on its own when the heads set it. See `agents`, `commits`, `approvals` and `memory`.

## Where to read on

- Roles and who may do what: `roles`. Conversations, messages, voice messages, notifications: `conversations`. Files and documents: `files`. Repositories and their branches, history and pull requests: `repositories`.
- Agents: `agents`, `commits`, `approvals`, `memory`, `browser`, `server-access`.
- Calls: `calls`. Profiles and presence: `people`. Search: `search`.
- Settings: `settings-personal`, `settings-workspace`, `settings-server`. The command line: `cli`. Updates: `updates`. Backups: `backups`. Publishing code: `publishing`. Transcription: `transcription`. Limits and sizes: `limits`.
