# Server settings

The server's settings, for its admins (and, for a few cards, whoever an admin lets): updates, workspaces, model providers, admins, backups, the archive, build folders, transcription, the address, what agents reach of the server, and the error log. They are cards in the Server view, beside its resources and terminals. Most have a command of `polybius` on the server that does the same (`cli`).

## Where they are

The Server pill, under the workspace's pill in the sidebar, shows to admins (and to whoever may use one of its cards). It opens the Server view in the stage: the server's resources (processor, memory, disks, graphics cards, network) at the top, its terminals, and its settings' cards, which scroll under the header's blur. On a computer, a line between the key numbers and the terminals can be dragged to resize them, and double-clicked (or Enter) to fold the cards away and back; on a phone, tabs (Resources, Admin) switch between them. Each card shows only to whoever may use it.

An **admin** is not a role in a workspace but an access to the server itself: its terminals, updates, backups and address. There is always one admin at least, and admins are made only on the server, as root (`polybius admin grant`).

## Updates

What runs, what its source has that is not in it yet, and how Polybius updates (see `updates`).

- **Running** `{version}`: what runs now, with what it follows, and **Up to date**, or the new commits (a new version may need care: read what changed before moving to it). A version built by hand says so; a build whose commit is not in the source's history (rewritten) installs the source's latest when updated.
- **Check now**: checks the source at once.
- Polybius is updated only from a terminal on the server, in the Server view: `polybius update apply` updates it, `polybius rollback` puts the version before back. Each builds the version, backs up the database, then restarts Polybius into it: everyone is disconnected for a few seconds.
- **Installs updates by itself** (restarting once no call is under way) or **Installs an update only when someone asks, from the server**.
- **Source**: any git address (https or ssh) or a folder on the server; empty for the project's own repository. Only an admin changes where Polybius updates from.
- **What Polybius follows**: a version branch (Version branches: fixes and features, never a breaking change), Development (`dev`, for those who develop Polybius: each new commit is an update) or a tag (Tags: it stays on one version).
- **Agents that may update**: each agent, with **May update**. An agent one lets updates only when someone with a terminal on the server asks it.

## Workspaces

The server's workspaces: each has its own people, channels and agent, and its heads invite people into it. Each is listed with one's role there (Head, Member, Agent), **Open** (switch to it), **Join** or **Not now** for one one is invited to, and **Shown** (whether it shows in one's switcher). **New workspace** (admins): its Name, then Create the workspace; one is its head, and invites people into it from its settings. On the server: `polybius workspaces`, `polybius workspace create`.

## Providers

Where agents working through OpenCode, and the suggestions, get their models: an API, or a server on this machine.

- **Add a provider**: its Name, its Kind (choose its kind), its Address (with `/v1`) and its API key, if it needs one. **Every workspace**: shared by the installation's workspaces (only an admin changes it).
- Each provider: its usage over the last 30 days, **Replace the key**, **Remove**.
- Keys stay on the server, sealed: an agent's container never holds one. Its harness reaches the provider through Polybius, with a token valid only for its session.

## Admins

Lists the admins: those with access to the server from the web app (its terminals, updates, backups, address). There is always one at least. An admin is made, or unmade, only on the server, as root: `sudo polybius admin grant USERNAME`, `sudo polybius admin revoke USERNAME`.

## Backups

A copy of the whole workspace, once a day: its conversations, files and repositories. Unchanged files are shared between copies, so each takes little room.

- **Folder**: a full path on the server, to a folder of Polybius's own, empty at first (`polybius` in one's backups' folder, say); empty for no backups.
- **Keep**: how many backups are kept.
- **Back up now**; the backups made, newest first.

A backup is put back only on the server, the server stopped: `polybius restore` (see `backups`).

## Archive

Where files and folders archived from a channel's repository are kept, outside the workspace: by workspace, channel and moment, each with who archived it. **Folder**: a full path on the server, to a folder of Polybius's own, empty at first; empty for no archive (agents then cannot archive). On the server: `polybius archive folder`.

## Build folders

Only Polybius's own build folders: the agent's builds and the updates'. Whole pieces go, never what a build is using, and the next build makes them again.

- Each folder with what it holds (Measuring…), and the last clean.
- **Remove what wasn't used for**: whole pieces of a folder that no build used for that long.
- **Keep each folder under**: over it, what was used least recently goes first.
- **Clean by itself**: once a day at a quiet moment, and after each update.
- **Clean now**. Cleaning the updates' folder makes the next update take longer.

## Transcription

How voice messages get their transcripts, and agents transcribe audio and video files (see `transcription`).

- **Transcribe speech**: on, voice messages get their transcript as they arrive, and agents transcribe audio and video files when asked (Polybius keeps nothing of those). Whisper large v3 turbo, on the server's graphics card: no recording leaves the server. Off, voice messages arrive without a transcript (their senders can write one), and agents cannot transcribe files.
- It says the state of the model, the server's graphics cards and their free memory; when Polybius was built without CUDA, or no card answered, it says so. A command of the server's may transcribe instead (`POLYBIUS_TRANSCRIBE`).
- The busy file is set on the server: `polybius transcription busy-file`.

## Address

How people reach Polybius. **People open** its address. **Port**: a number from 1 to 65535; Tailscale serves Polybius on this port, over HTTPS, to the team's devices, or Polybius listens on this port itself. **Move**: moving it moves everyone: open links and installed apps then need the new address. On the server: `polybius port`.

## Agents' server access

Only the admins see this: what each agent reaches of the server beyond its container, from its next piece of work.

- **Graphics cards**: the server's cards in its container (CUDA, Vulkan, wgpu), shared with whatever else runs on them.
- **Read the server**: it lists folders, reads text files and runs programs that only read, on the whole server beyond its container, as the server's user. Never a file of secrets, and secret-looking values are hidden. For an admin's requests.
- **Read terminals without asking**: its terminal tool then reads an admin's terminal at once, with no card, secret-looking values hidden. For an admin's requests.
- **Anyone may ask it to read the server**: it reads the server and the terminals for anyone's requests, not only an admin's.
- **Server reads**: its latest reads of the server, each with what, for whom and how it went.
- **Server folders**: folders of the server mounted in its container, each read only or read and write, and for whose requests it may write there.

## Errors

The error log: what went wrong in the workspace, each day in a file of its own, in UTC; **Refresh**. The agents read it too, with their `logs` tool (its `error` entries). Shown to whoever has a terminal on the server.
