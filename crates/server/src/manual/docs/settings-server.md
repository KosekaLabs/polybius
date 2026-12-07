# Server settings

The server's settings, for its admins (and, for a few cards, whoever an admin lets): updates, workspaces, admins, backups, the archive, build folders, the agents at work at once, transcription, the tools, the address, what agents reach of the server, and the error log. They are cards in the Server view, beside its resources and terminals. Most have a command of `polybius` on the server that does the same (`cli`).

## Where they are

The Server pill, under the workspace's pill in the sidebar, shows to admins (and to whoever may use one of its cards). It opens the Server view in the stage: the server's resources (processor, memory, disks, graphics cards, network) at the top, its terminals, and its settings' cards, which scroll under the header's blur. On a computer, a line between the key numbers and the terminals can be dragged to resize them, and double-clicked (or Enter) to fold the cards away and back; on a phone, tabs (Resources, Admin) switch between them. Each card shows only to whoever may use it.

An **admin** is not a role in a workspace but an access to the server itself: its terminals, updates, backups and address. There is always one admin at least, and admins are made only on the server, as root (`polybius admin grant`).

## Updates

What runs, what its source has that is not in it yet, and how Polybius updates (see `updates`).

- **Running** `{version}`: what runs now, with what it follows, and **Up to date**, or the release to install (from releases), or the new commits (a new version may need care: read what changed before moving to it). A version built by hand says so; a build whose commit is not in the source's history (rewritten) installs the source's latest when updated.
- **Check now**: checks the source at once.
- To update now or go back, from a terminal on the server, in the Server view: `polybius update apply` updates it now, `polybius rollback` puts the version before back. Each builds the version (from releases: downloads the release and checks its signature), backs up the database, then restarts Polybius into it: everyone is disconnected for a few seconds.
- **Checks every … min** (a folder on the server every minute, another git address every 2 minutes, the releases every hour), and it never installs an update by itself: one starts only when asked (see `updates`, Only when asked).
- **Updates from**: **Releases** (the project's signed releases, downloaded for this machine: nothing is built on the server) or **Developer mode** (a git repository, built on the server, for those who develop Polybius). Only an admin changes where Polybius updates from.
- **Repository** (from releases): the repository on GitHub whose releases Polybius installs; empty for the project's own.
- **Source** (developer mode): any git address (https or ssh) or a folder on the server; empty for the project's own repository.
- **What Polybius follows**: a version (Versions, from releases: its newest release; Version branches, in developer mode: fixes and features, never a breaking change), in developer mode Development (`dev`, for those who develop Polybius: each new commit is an update) or another branch, or a tag (Tags: it stays on one version).
- **Agents that may update**: each agent, with **May update**. An agent one lets updates only when someone with a terminal on the server asks it.

## Workspaces

The server's workspaces: each has its own people, channels and agent, and its heads invite people into it. Each is listed with one's role there (Head, Member, Agent), **Open** (switch to it), **Join** or **Not now** for one one is invited to, and **Shown** (whether it shows in one's switcher). **New workspace** (admins): its Name, then Create the workspace; one is its head, and invites people into it from its settings. On the server: `polybius workspaces`, `polybius workspace create`.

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

## Agents at work

How many agents may be at work at once on the server, all its workspaces together. Admins only.

- **Agents at work at once**: **Unlimited** (the default), or **A limit**: any number from 1 up, in the field beside it (it starts at as many as are at work then). It applies as it is picked, with no restart. Lowered, it stops no work under way: an agent asked while as many are at work waits for a place, shows **Waiting for a place…** (never Thinking…), and, if it still waits a few seconds later, Polybius says in the conversation why, once, notifying nobody; it starts when a place frees up and its turn comes (first come, first served). An agent whose turn has ended but whose background work (a command of its harness, a subagent) still runs is at work, and keeps its place until that ends.
- It says how many agents are at work now.

## Transcription

How voice messages get their transcripts, and agents transcribe audio and video files (see `transcription`).

- **Transcribe speech**: on, voice messages get their transcript as they arrive, and agents transcribe audio and video files when asked (Polybius keeps nothing of those). Parakeet Redux, on the server's processor: no recording leaves the server. Off, voice messages arrive without a transcript (their senders can write one), and agents cannot transcribe files.
- It says the state of the model: downloading, loading, ready (and the memory it holds), or what failed. A command of the server's may transcribe instead (`POLYBIUS_TRANSCRIBE`).
- **Hints**: one a line, a word or phrase to expect (a name, a product, jargon, a number as it should be written), which the model leans towards as it decodes every transcript, whatever their case (not a server command's): a hint tips a close call, where the model hears it nearly as well as what it would have written, and counts only as whole words (a word begun for a hint stays only if the model hears it to its end). One holding a character the model never writes is refused. 200 at most.
- **Corrections**: one a line, what the model writes wrongly, then `=>` and what it should be (`Polybus => Polybius`, a name it does not know), applied to every transcript before it is kept (a server command's too): whole words, whatever their case, the punctuation around them kept. **Save** keeps both.

## Tools

The tools that come with Polybius, which the agents' containers are given (see `polybius tools`): Node and npm, Wrangler, uv and Python, Rust and trunk; Playwright and Claude Code, which Polybius itself needs, always (**Included**, no switch); Codex and Antigravity, installed once an agent works through one; ffmpeg and the Tailscale command line from the system's packages. Admins only.

- Each tool with its version in use (and the others kept), or **Not installed yet**; one from the system says whether the system has it.
- **Its switch**: turned off, a tool is no longer given to the agents' containers started from then on (one from the system's packages is hidden in them); those running keep what they started with.
- **Key**, for the tools that take one (Wrangler: a Cloudflare API token; Tailscale: an OAuth client's secret; Node and Python: a private registry's token): sealed on the server, never shown again (only its last characters), and used only by Polybius outside the containers: the agents never see it. Each agent's tools reach the key's host (Cloudflare's API for Wrangler's, Tailscale's for its own) through a proxy of Polybius's, outside its containers, which swaps the stand-in (`CLOUDFLARE_API_TOKEN=polybius-brokered`) for the real key (or adds it where a tool uses no stand-in), leaving any other credentials (such as a short-lived upload JWT) untouched, and logs each use on the server, without the key. A private registry's token (Node's, Python's) is kept, and not used yet: the proxy will add it once the registry's address can be given.
- **Update now** brings every tool installed and on to its latest version now, as Polybius does each day and after each update of Polybius (never while something builds): each new version is installed beside the one in use, tried in a container, and only then used; the version before is kept, older ones go once no agent's container uses them. Playwright's version moves with Polybius's; when its browsers need libraries the system lacks, the card says to run `sudo polybius install --tools`, and the version before stays in use. **Last checked** says when, and what failed, if anything did.

## Address

How people reach Polybius. **People open** its address. **Port**: a number from 1 to 65535; Tailscale serves Polybius on this port, over HTTPS, to the team's devices, or Polybius listens on this port itself. **Move**: moving it moves everyone: open links and installed apps then need the new address, and people may need to sign in again there. The sign-in's cookie is named after the port the address shows, unless it shows none or 3500, since browsers send a host's cookies to every port: a move to or from any other port has everyone sign in again, but the admin who moved it here; one between no port shown and 3500 does not. So two servers on one host keep their own sign-ins, but in one case: one whose address shows no port (`https://polybius.example.net`) and one on port 3500 (`http://polybius.example.net:3500`) share the cookie's name, so signing in on one signs out of the other; give one of them another port. On the server: `polybius port`.

**Behind a proxy** (a web server or a tunnel in front of Polybius, on another port than its own), set `POLYBIUS_URL` to the whole address people open (`https://polybius.example.net`, or with its port): without it, Polybius takes its own address for theirs and names the sign-in's cookie after the port it listens on, which another server on the same host may share, each then signing the other's people out. The server's log says the cookie's name as it starts. An address without `http://` or `https://`, naming a user (`user@host`), without a host, or with a port that is not a number from 1 to 65535, is refused: Polybius does not start.

## Agents' server access

Only the admins see this: what each agent reaches of the server beyond its container, from its next piece of work.

- **Graphics cards**: the server's cards in its container (CUDA, Vulkan, wgpu), shared with whatever else runs on them.
- **Read the server**: it lists folders, reads text files and runs programs that only read, on the whole server beyond its container, as the server's user. Never a file of secrets, and secret-looking values are hidden. For an admin's requests.
- **Read terminals**: its terminal tool reads the server's terminals, a snapshot at a time, secret-looking values hidden, with no card. Off, it cannot read them.
- **Anyone may ask it to read the server**: it reads the server and the terminals for anyone's requests, not only an admin's.
- **Server reads**: its latest reads of the server, each with what, for whom and how it went.
- **Server folders**: folders of the server mounted in its container, each read only or read and write, and for whose requests it may write there.

## Errors

The error log: what went wrong in the workspace, each day in a file of its own, in UTC; **Refresh**. The agents read it too, with their `logs` tool (its `error` entries). Shown to whoever has a terminal on the server.
