# The command line

`polybius`, the program that is the server, is also its command line, on the server: every command, what it does, what it needs and what it answers. Most settings of the web app have a command here; a few things are done only here (making admins, restoring a backup, applying an update, importing a project).

## How it runs

- `polybius` alone (or `polybius serve`) runs the server. Every other word is a command.
- `--data DIR` (or `--data=DIR`) names the workspace's folder; else the environment variable `POLYBIUS_DATA`; else `~/polybius` once installed (`./data` otherwise).
- With the server running, a command goes through it: through a socket in the program folder's `run/`, which only the server's own user can open. With the server stopped, it works on the workspace directly, holding the workspace's lock so that the two never meet.
- A server with several workspaces is told which one a workspace's command is for with `--workspace SLUG` (its short name): for `invite`, `workspace`, `channels`, `channel`, `import`, `export`, `memory`, `agent` and `mirror`. With one workspace, it is that one.
- A few commands are for root only (`sudo polybius …`): making and unmaking admins, setting someone's commit identity. Installed with `polybius install`, `/usr/local/bin/polybius` is root's launcher: as root, it connects to the server (or, the server stopped, opens a file only root may open) and hands that proof to the installed program, run as the service's user, so nothing it writes belongs to root; run by an admin of the server (the `polybius-admins` group), it runs the program as the service's user through `sudo`. (A user-level install puts the command where `sudo` finds it with `polybius link`.)
- Each command prints what it did, or why it could not, and exits with a non-zero code when it failed.

## The server and its program

### `polybius serve`

Runs the server: what `polybius` alone does. It serves the web app and its API on its address (see `polybius port`), runs the agents' work, the backups, the checks for updates and the cleaning of build folders. Usually run by the system service `polybius install` sets up (as its own user, `polybius`), or by a user service set up by hand; the service restarts it after an update.

### `polybius install`

Installs Polybius on the server, as root (`sudo polybius install`), and repairs or upgrades an installation when run again: the service's user (`polybius`, a system user whose password is locked, in the groups that open the graphics cards and read the journal), its six folders (`/opt/polybius` the program and its tools, `/etc/polybius` its settings, root's and readable by its user, `/var/lib/polybius` the data, `/var/cache/polybius`, `/var/log/polybius`, `/run/polybius`), the mark that names them, the systemd unit, the system's packages (bubblewrap, git, ffmpeg, gnupg, and those Playwright's browsers need), the sudoers rule that lets the `polybius-admins` group run the command line as its user, lingering, then, as its user and never as root, the tools and the program (built from `--source URL|DIR`, given with `--binary FILE` and `--web DIR`, or this very binary); then it starts the service. `--prefix DIR` installs under a root of its own, `--no-system` leaves the system alone (as yourself, under a prefix), `--dry-run` says each step, `--check` says whether all is as it should be, `--tools` only installs the libraries the tools' browsers need.

### `polybius serve --inert [PORT]`

Runs the server for a rehearsal on a copy of the data: on the loopback's `PORT` (3600 by default) alone, it opens the workspaces and answers, and does nothing else that touches the world or the live installation: no agent, no session or job taken back, no request run again, no backup, update, clean, terminal, transcription, call relay, command socket, Tailscale serve, notification or publication.

### `polybius link`

Puts the command line where every `PATH` finds it, `sudo`'s too: `/usr/local/bin/polybius`, a link to the installed binary that follows its updates. Run as root, once: `sudo ~/.polybius/bin/polybius link`.

### `polybius tools`

Lists the tools that come with Polybius, which the agents' containers are given: Node and npm, Wrangler, uv and Python, Rust and trunk, Playwright and its browsers, Claude Code, and Codex and Antigravity once an agent works through one; ffmpeg and the Tailscale command line come from the system's packages. Each with the version in use and the others kept.

### `polybius tools install NAME...|--all`

Installs each tool named (its latest version, or `NAME@VERSION`), or every one with `--all`, as Polybius's own user, never as root: from its official source, checked before anything of it is used (Node's checksums signed by one of its releasers, the others' published checksums; npm, rustup and uv check what they install), into the program's `tools/<tool>/<version>/`, tried, then made the one in use. A failure leaves the version in use as it was. A tool installed with another needs it first (Wrangler and Playwright need Node, Python needs uv, trunk needs Rust).

### `polybius tools update [NAME...]`

Installs the latest version of each tool installed (or of those named) beside the one in use, and makes it the one in use.

### `polybius tools check`

Runs each tool in use for its version, and says which fail (exiting with a non-zero code if one does).

### `polybius tools libraries`

Lists the system's packages Playwright's browsers need that the system lacks, read from the Playwright in use (`install-deps --dry-run`): what `sudo polybius install --tools` installs, and why the daily update of the tools keeps Playwright's version before in use while any is missing.

### `polybius layout`

Says where the workspace's data and the program are kept: the workspace's folder, the database, the files, the repositories, the data folders, the logs, the program and its versions.

### `polybius port [N]`

Shows the address people open and its port; with `N` (1 to 65535), moves Polybius to port `N`. When Tailscale serves Polybius over HTTPS to the team's devices, it serves it on that port; otherwise Polybius listens on it itself. Moving it moves everyone: open links and installed apps then need the new address, and people may need to sign in again there. The sign-in's cookie is named after the port the address shows, unless it shows none or 3500 (so a test server beside the live one on the same host keeps its own sign-in): a move to or from any other port has everyone sign in again; one between no port shown and 3500 does not. The Address card of the server's settings does the same.

### `polybius self-test`

Runs the agents' self-test: an agent's life through the code that runs it (a request, its turn, its tools, its commits coming in, a restart…), with a stand-in for its harness, so no model is called. Every update runs it on the new version first, and refuses a version that fails it.

### `polybius rehearse-migration`

Starts this version on copies of the installation's databases (its accounts and every workspace's), never on the databases themselves: it migrates each copy, reads every row of it, says what it found (and, for each workspace, which channels' short names its first start would bring in line with their names, without moving them), and removes the copies. Every update runs it on the new version first, with copies it makes while it holds each database, and refuses a version that fails it. Run by hand while the server runs, it copies the files as they are and tries a second copy before failing, as the server may have been writing one meanwhile. `--copies FOLDER` rehearses on copies already made (a folder marked as a rehearsal's: never the data folder). Without it, it refuses while a rollback stopped in the middle is in the data folder; with it (an update's own copies), it does not.

### `polybius help`

Shows the command line's help: every command in one line or a few.

## People, admins and workspaces

### `polybius invite`

Prints a link that makes one account, valid for a week; or that brings someone who already has an account on the server into the workspace. With several workspaces, `--workspace SLUG` says which. The first person invited into a new workspace is its head. The Workspace card of the workspace's settings makes links too.

### `polybius admin`

Lists the admins: those with access to the server from the web app (its terminals, updates, backups, address). There is always one at least.

### `polybius admin grant USERNAME`

Makes a person an admin. As root only (`sudo polybius admin grant USERNAME`), never from the web app.

### `polybius admin revoke USERNAME`

Takes that back, as root too. Never from the last admin.

### `polybius workspaces`

Lists the server's workspaces: each one's short name, name, heads and people.

### `polybius workspace create NAME`

Makes a workspace called `NAME`. Its short name in addresses follows its name, and follows it again as it is renamed. The first person invited into it (`polybius invite --workspace SLUG`, its short name as it says) is its head.

### `polybius workspace`

Lists the workspace's heads, who run it. There is always one at least.

### `polybius workspace head USERNAME`

Makes a person a head of the workspace. Someone with an account in another workspace of the server joins this one so.

### `polybius workspace unhead USERNAME`

Takes that back. Never from the last head.

### `polybius commits`

Lists the name and address each person's commits carry: what agents' commits in their name are authored by.

### `polybius commits USERNAME NAME ADDRESS`

Sets them for a person: the name may be several words, the address comes last. As root only (`sudo polybius commits …`): what the person would set in their own settings (In your name).

### `polybius keys`

Lists everyone's public signing keys. Polybius signs the commits it brings in from an agent's work: each person's with their own key, the agent's own with its key.

### `polybius keys show USERNAME`

Prints one person's or agent's public signing key, to add to GitHub as a signing key; made first if they sign and have none yet.

## Channels and their repositories

### `polybius channels`

Lists the channels, with their identifiers (what the commands below take, besides names; the number a channel had before identifiers still finds it).

### `polybius channel archive CHANNEL`

Archives a channel, by identifier or name: it keeps everything, but everyone is taken out of it and no one sees it listed. Who was in it is kept.

### `polybius channel unarchive CHANNEL`

Brings an archived channel back, with only the first head in it, as its lead: the others are invited back from its settings.

### `polybius channel delete CHANNEL [--yes]`

Deletes a channel for good: its messages, files and repository. It asks first, unless `--yes`. The backups made before still hold it.

### `polybius import CHANNEL PATH`

Brings a project into a channel, by identifier or name (a name no channel has makes the channel): a git repository's folder or a bundle file (`git bundle create x.bundle --all`), with its history and branches, or a plain folder's files. Imported again, the channel's branches follow the project.

### `polybius export CHANNEL FILE`

Writes a channel's repository, its branches and tags, to a git bundle (`FILE`), which `git clone` reads.

## Backups and the archive

### `polybius backup`

Backs up the whole workspace now: its database, files, repositories and data folders, into the backups' folder.

### `polybius backups`

Lists the backups, newest first, and where they go.

### `polybius backups folder DIR|none`

Sets where backups go: a full path, to a folder of Polybius's own, empty at first. `none`: no backups.

### `polybius backups keep N`

Sets how many backups are kept; older ones go.

### `polybius restore NAME|PATH`

Puts a backup back in place of the workspace, by its name (as `polybius backups` lists it) or its path. The server must be stopped. What was there is set aside in the workspace's folder first, so nothing is lost. A backup of the records alone (an update's where backups go nowhere, or what a rollback set aside) puts back only those: the repositories, the data folders, the agents' homes, the keys and the environment file stay as they are.

### `polybius recover [--as-is]`

Finishes or undoes a rollback stopped in the middle (one Polybius stopped during, see `updates`, Rolling back), as the server's start would: finished if the program running the command is the version the rollback brings back, undone if it is the one it began from, in both cases only when it is in place with the other beside it as `.old`, as the rollback left them. The server must be stopped. Any other build (a local build, or the program beside the one in place) does nothing and says to start the server, whose own start does the same with the version in place. With no rollback stopped in the middle, it removes the copies of a backup a rollback left beside the data, if any.

`--as-is` is for a rollback neither version can end: something stands where no rollback leaves it, or a copy of the backup the rollback had still to put in place is gone and something was written since in what it changed. Otherwise it changes nothing and says which version ends it, but for a rollback that put everything in place and that a version ran on since (a version from before rollback journals, brought back, which never ends one): then it removes the journal and keeps the data as it is, as any later version's start would, and what the rollback replaced is tidied once that version serves. In the first case it keeps the data as it stands. What the rollback set aside goes back where nothing stands now, so no database is made anew empty. The folders made since the update stay aside. Then the rollback's journal and its copies of the backup are removed. It lists, path by path, what is in place with the original aside, what is only aside, and what is missing. What it set aside stays in its folder (`.rolled-back-<moment>/` in the data folder), and the backup it set aside stays too. Look at the data before starting the server.

### `polybius archive`

Says where the archive is: the folder that files and folders taken out of the channels' repositories are kept in (by an agent's `archive` tool).

### `polybius archive folder DIR|none`

Sets where the archive is, a folder of Polybius's own (`none`: no archive, and agents cannot archive).

## Transcription and builds

### `polybius transcription`

Says whether voice messages are transcribed (Parakeet Redux, on the processor), and where that stands.

### `polybius transcription on|off`

Turns transcription on (the model downloaded if need be, and loaded) or off (it is let go of).

### `polybius builds`

Lists the build folders Polybius cleans (the agents' and the updates'), what they hold, and the last clean.

### `polybius builds clean [--dry-run]`

Cleans them now: what was not used for a while, and what is over each folder's limit, goes in whole pieces. `--dry-run` only says what would go.

## Publishing

See `publishing` for what publishing is and how it is kept safe.

### `polybius mirror`

Lists the channels whose code is published (to a public repository, without the team's notes), and where each stands. Each is set in its channel's settings.

### `polybius mirror show CHANNEL`

Says how a channel's code is published, and prints its deploy key's public half (to add to the repository, with write access), made first if it has none; the workspace's key's, for a channel that pushes with it.

### `polybius mirror dry-run CHANNEL`

Says exactly what publishing now would push (the commits, the files at the tip) and what the scan before any push finds. Nothing leaves the server.

### `polybius mirror publish CHANNEL [--confirm N]`

Publishes it now. Refused while publishing is off for it. A branch the scan finds anything in is held back, and the others go out (the first publication to a repository goes out whole or not at all). The first publication to a repository needs `--confirm` with the number of commits it pushes, as the dry run says.

### `polybius mirror base [ADDRESS|none]`

Says the workspace's base, or sets it: where its channels' repositories are on a git host (`git@example.com:acme/`). Every channel is then published to the base followed by its repository's name and `.git` (`none`: each has its whole address again). A channel turned on whose repository changes with it is turned off, until it is turned on again and its first publication there confirmed.

### `polybius mirror repository CHANNEL NAME`

Names the channel's repository under the workspace's base. It is turned off if the name changes.

### `polybius mirror host-key [LINE|none]`

Says the host key the channels under the base trust, or sets it: a line of `known_hosts`, for a host other than GitHub.

### `polybius mirror key [new]`

Prints the workspace's key's public half, made first if it has none (`new`: made anew), for an account on the host that may write to the workspace's repositories. The channels under the base push with it.

## Agents and their memory

Every agent command is for the workspace's first agent (the configured one), or for the one `--agent HANDLE` names.

### `polybius agent`

Says how the agent is set up (its harness, model, intelligence, sign-in), and whether it can work in repositories (unrestricted in its container, with no setting).

### `polybius agent list`

Lists the workspace's agents.

### `polybius agent create HANDLE NAME [--harness ID]`

Makes another agent in the workspace, with its own folders, memory, session and rights. `--harness` chooses its harness (`claude-code`, `codex`, `antigravity`, or `polybius`, defaulting to `claude-code`). Sign it in to its harness's account (or set up its API provider for `polybius`) in the settings (Agents), or for Claude Code with `polybius agent sign-in --agent HANDLE`.

### `polybius agent remove HANDLE --yes [--erase-memory]`

Removes an agent made so. Its messages stay; its memory is kept unless `--erase-memory`.

### `polybius agent model ID|default`

Sets the agent's model, or the default. On Claude Code, one of the models its account is offered, as the installed Claude Code lists them (`polybius agent` shows them).

### `polybius agent effort LEVEL|default`

Sets how hard it thinks: `low`, `medium`, `high`, `xhigh` (extra) or `max` (Codex takes `low`, `medium`, `high` or `xhigh`).

### `polybius agent sign-in`

Signs an agent on Claude Code in to its own Claude account (once, in a terminal), so it can work in the workspace's repositories, contained on the server. `--agent HANDLE`: that agent. The settings do it too (Agents, Setup), and only they sign an agent on Codex or Antigravity in to its ChatGPT or Google account.

### `polybius memory`

Says where each agent's memory comes from (Polybius's, or its own file), and how much it keeps.

### `polybius memory import --agent USERNAME [--file PATH] [--dry-run]`

Imports an agent's old memory file (its own, or the one set aside when it moved to Polybius's memory; or `PATH`): one job of the agent, the file read only, sorting it into proposals for the heads to accept in the settings. `--dry-run` only says what it would do.

## Updates

See `updates` for how an update goes, step by step.

### `polybius update`

Checks Polybius's source for an update, and says what runs, what is out (the commits not in it yet), and how the last update went.

### `polybius update apply`

Gets the update (from releases, downloads the release and checks its signature; in developer mode, builds it on the server), then installs it and restarts into it (the server running). It runs the self-test and the migration's rehearsal on the new version (a version that fails is not installed), and at the restart, once the calls and the agents are done, backs the installation's records up for a rollback to put back. Polybius never installs an update by itself: this, or an agent's `update` tool, is how one starts.

### `polybius update source releases [--follow NAME] [--repository URL|default]`

Polybius updates from its releases (the default for a new installation): the newest release of the version followed (`v1`, the default: the version it runs; or one tag, `v1-alameda.0`), signed, downloaded for this machine; nothing is built on the server. `--repository`: another repository's releases on GitHub (`default`: the project's own).

### `polybius update source local PATH|URL [BRANCH]`

Developer mode: Polybius builds `BRANCH` (or a tag; without one, the version it runs) of a git repository, a folder on the server or an address (https, ssh), on the server: each new commit of it is an update.

### `polybius update follow NAME|default`

Sets what is followed: a version (`v1`) or a tag (`v1-alameda.0`), and in developer mode `dev` or any other branch.

### `polybius update allow USERNAME`

Lets a member, or an agent, update Polybius and roll it back. An admin always may; an agent updates only for someone who may too.

### `polybius update deny USERNAME`

Takes that back.

### `polybius rollback`

Puts the version before back, with the data as the last update's backup holds it (the accounts and every workspace's database, the attachments, the pictures, the instructions), and restarts into it once the agents are done. It answers from when the data comes back and what goes so far (messages, tickets, channels, files, accounts made or changed since); at the restart, what was written since is set aside first, in a backup of its own (never removed by itself, nor counted among the backups kept: only an admin removes it). The repositories, the data folders and the agents' homes stay as they are. See `updates`, Rolling back.
