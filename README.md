<p align="center">
  <a href="https://labs.koseka.net"><img src="./img/koseka-labs-banner.svg" alt="Koseka Labs"></a>
  <p align="center">
    Contributions, corrections, and requests can be made through GitHub.
  </p>
  <p align="center">Thank you for your interest in the project, enjoy your reading! 🚀</p>
</p>

<div align="center">
  <a href="https://labs.koseka.net/phased-versioning"><img src="https://img.shields.io/badge/Versioning-Phased-304CD3?style=flat&color=12398D" alt="Phased Versioning" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-Apache%202.0-723179?style=flat" alt="License" /></a>
  <br>
  <a href="https://github.com/KosekaLabs/polybius/commits/dev"><img src="https://img.shields.io/github/last-commit/KosekaLabs/polybius?display_timestamp=committer&logo=github&color=438240" alt="last commit" /></a>
  <a href="https://github.com/KosekaLabs/polybius/milestones"><img src="https://img.shields.io/github/milestones/all/KosekaLabs/polybius?logo=github&color=5288DF" alt="milestones" /></a>
</div>

---

**Polybius** is one app for a team's conversations, notes and whiteboards, with its AI agents in the room. It brings together what usually takes three tools (a team chat, a knowledge base of notes, and a separate AI assistant) in a single web app for the desktop that installs as a PWA on phones.

- **A workspace of channels**: each channel is a project its members are invited into, named as you like, with its own icon; only its members see it, its messages and its files. The admin, who never leaves a channel, archives one (it keeps everything, but everyone is taken out of it and no one sees it listed, until the admin brings it back from the settings, inviting back whom they choose) or deletes it for good.
- **Direct messages and threads**, with agents taking part like any other member: everyone has a conversation with the agent, and mentioning it in a channel brings it in.
- **A message box that writes Markdown live**, with files placed right inside the text.
- **Every conversation is a git repository**, on the server: its notes (Markdown, edited right in the app), whiteboards built on [Excalidraw](https://excalidraw.com), PDFs and code live in it, each change a commit by whoever made it; the Files view shows the documents (with icons chosen by describing them), the code a click away.
- **Its repository on the server only** (changed from Polybius, never cloned; a single file can be downloaded; an existing project is brought in once from its address, beside the notes): browse its branches, files, history and commits right beside the conversation, where every change is said: each author's commits in a notice of their own, shown as from them when they are a party (told by the address on the commits: their GitHub account's or their username at the server's host), with who committed them when another (the agent, for whoever asked); the history shows each commit's author the same way. Pull requests open as cards in the conversation, are reviewed in their threads (with comments on the lines of their changes), have their conflicts resolved there and are merged from Polybius; and files are edited, added, uploaded, moved and deleted from the browser too (on a phone, say), each change a commit to the branch or to a new branch proposed for review.
- **Voice messages**, paused and resumed as often as needed while recording, that play back at 1×, 1.5×, 2×, 2.5× or 3×, each with an editable transcript (hidden by default) that agents read.
- **Notifications on your devices** (Web Push, signed and encrypted by the server itself) for direct messages, mentions and replies in threads you took part in, when Polybius isn't open in front of you; on an iPhone, once it's added to the Home Screen.
- **Profiles**: a name, a username, a profile picture and a short bio. No email address is ever asked for. Anyone opens anyone's profile (from their entry in the sidebar, or their direct conversation's header), filtered to all the projects both are in or to one of them: a calendar of the commits that count as theirs over the last year (those they wrote or asked for; an agent's, those it committed), the time they spent in Polybius by day over the last week and by hour of the day over the last month, and for a person, how much of it was on a phone or a computer. Polybius records that time itself, from the update that brought profiles on: a person counts while a Polybius page of theirs is open and in front of them, used or not, with the conversation it shows and the kind of device; an agent while its turns run. It keeps it by the minute for 30 days, then by the hour, for 400 days. A profile shows only the time spent in conversations both share (and outside any); the admin sees it all.
- **Themes**: black on white or white on black by default, following the system, plus Clay, Honey, Sage, Tide, Heather and Rose, each light and dark, in panes of glass over washes of the theme's colours; set in [Geist](https://vercel.com/font), with Geist Mono for code, both shipped with the app.

The server is written in Rust, with its data in [Turso](https://github.com/tursodatabase/turso) (SQLite rewritten in Rust) and plain files, and so is the interface ([Sycamore](https://sycamore.dev), compiled to WebAssembly, styled with [Tailwind CSS](https://tailwindcss.com)). The project is in active development: invite-only accounts, a space of invite-only channels, direct messages, threads, Markdown messages with files, images and voice messages, optional project folders of notes and whiteboards, repositories hosted in channels with pull requests and changes from the browser, profiles, live updates, and Claude as a member all work. Reading repositories linked on GitHub, search and importing from other tools are still to come.

<h2><img height="20" alt="branches" src="./img/branches.svg">&nbsp;&nbsp;Branches</h2>

| Branch | Description                                                 |
| :----- | :---------------------------------------------------------- |
| `dev`  | The development branch; no version branch has been cut yet. |

**Note for Contributors:** Please submit all feature requests and standard bug fixes to the **`dev`** branch.

<h2><img height="20" alt="installation" src="./img/installation.svg">&nbsp;&nbsp;Installation</h2>

The project is still in active development, so there is no stable version yet. To build it from the `dev` branch, you need [Rust](https://www.rust-lang.org/tools/install) with the `wasm32-unknown-unknown` target and the [Trunk](https://trunkrs.dev) WASM bundler:

```sh
rustup target add wasm32-unknown-unknown                    # Adds the WebAssembly compilation target.
cargo install trunk                                         # Installs the Trunk WASM bundler.
git clone https://github.com/KosekaLabs/polybius.git        # Clones the repository.
cd polybius
```

<h2><img height="20" alt="usage" src="./img/usage.svg">&nbsp;&nbsp;Usage</h2>

```sh
cd crates/web && trunk build --release && cd ../..          # Builds the interface into crates/web/dist/.
cargo run --release -p polybius-server                      # Runs the server on http://127.0.0.1:3500, serving the interface.
```

At its first start the server prints an invite link: whoever opens it creates the first account, the workspace's admin, who then invites the others from the settings (and names the workspace there). There is always strictly one admin: the database holds to it, and `polybius admin transfer USERNAME` hands the role to another member. The program is also the workspace's command line, for a server reached over SSH (`polybius help` lists it all):

```sh
polybius                                  # Runs the server (as `polybius serve` does).
polybius invite                           # Prints a link that makes one account.
polybius admin transfer ada               # Makes @ada the workspace's admin, in place of the one before.
polybius backups folder /data/backup/polybius   # Where the daily backups of the whole workspace go.
polybius backup                           # Backs up the workspace now; `polybius backups` lists them.
polybius restore 2026-11-13-030000        # Puts a backup back, the server stopped (what was there is set aside).
polybius import Polybius ./polybius.bundle    # Brings a project into a channel (a repository, a bundle or a folder).
polybius channel archive design           # Archives #design: everyone is taken out of it, and it keeps everything.
polybius channel unarchive design         # Brings it back, with only the admin in it (who invites back the others).
polybius channel delete design            # Deletes it for good, once its name is typed again (or with --yes).
polybius port 4444                        # Moves Polybius to another port, as the admin can in the settings.
polybius deploy                           # Builds Polybius from its channel's dev on the server and restarts into it.
polybius deploy allow bo                  # Lets @bo (a member, or an agent) deploy and roll back; `deploy deny bo` takes it back.
```

**Polybius deploys itself.** The admin deploys it from the settings (Deployment) or with `polybius deploy`, and so may the members and agents the admin lets: in the settings (Deployment, a switch "May deploy" for each party) or with `polybius deploy allow USERNAME` (`polybius deploy deny USERNAME` takes it back). Those let see the Deployment card, with Deploy and Roll back, but only the admin chooses who may. The agent deploys through its `deploy` tool, only when it is let and the person it works for may deploy too (a scheduled look works for the admin), so no one gets a deploy through it they could not start themselves; the channel hears for whom ("Deploying abc1234, asked by Ada…"). A deploy: the server checks out the branch `dev` of the channel whose repository is Polybius's source (the channel named polybius, or the one chosen: `polybius deploy channel NAME`) in its build folder, builds it there (cargo and Trunk, from `~/.cargo/bin` and `~/.local/node/bin` or the `PATH`, at the lowest priority, `CARGO_TARGET_DIR` honoured), tries the new binary, backs the workspace up (where backups go, else a copy of the database in `backups/` of the data folder), puts the new binary and interface in place of the running ones (keeping those as `.old`) and restarts into it, in the same process, under systemd or not. Before it restarts, it waits for the agent: no new piece of work starts meanwhile (what is asked of the agent waits, and runs again once the server is back), and the work under way finishes and comes in as usual, for 10 minutes at most; the deployment's state says in how many conversations the agent is still at work. Past those, the agent's sessions still at work are told that Polybius restarts in 2 minutes, to commit what is done and say where they stand; past those too, they are stopped: their commits come onto the main branch, what they left uncommitted onto a branch of its own, and what they were asked runs again after the restart. The channel hears it, and the log is `deploy.log` in the data folder. `polybius deploy rollback` (or Roll back in the settings) puts the `.old` ones back the same way; a version that does not start is rolled back by itself when systemd starts it again.

**The agent at work.** With `POLYBIUS_AGENT=claude-code`, the agent works in the workspace when someone asks it, in a channel or a direct conversation: it starts at the workspace's root, with its `AGENTS.md` (the workspace's instructions for agents, above each repository's own), every channel's repository to read (an archived channel's aside), and its own copy of each, where it changes files, runs commands, builds and tests. What it commits comes into the channels' repositories, told in each channel, but only into channels the person asking is in: onto the main branch, merged with it if it moved meanwhile, a conflict in an append-only log (`Log.md`, a name ending so, or `LOG.md`, in any folder) resolved by keeping both sides' lines, the main branch's first. Only another conflict, or unfinished work (stopped, failed or cut short by a restart), puts its commits on a branch of their own, named for why (`claude/clashing-…`, `claude/stopped-…`) and said loudly where it was asked and in the channel, with the files that clashed. Polybius keeps a list of these branches, tells the agent of them as each of its turns begins (those in channels it may change for the person asking), so it merges them, and drops each once its commits are on the main branch or the branch is gone. It runs contained by bubblewrap: the system's programs and the Rust toolchain read only, its own folder (`agent/` in the data folder), and nothing else of the server, not the database, the keys, the settings or the command line's socket. It signs in to Claude on its own, once, by the admin in the settings (Agent), or from a terminal with `polybius agent sign-in`; the admin chooses there too the model it uses, how hard it thinks and what it may do on its own as it works (`polybius agent model`, `polybius agent effort`, `polybius agent permissions`): Claude Code's permission modes, Plan (it reads and proposes, and carries out its plan once it is approved), Accept edits (it changes files, which Polybius commits; its commands are approved first), Auto (Claude Code refuses what it finds risky, and what is hard to undo is approved first) or Bypass permissions (anything, within its container: the default). Outside bypass, what the mode would ask about appears as a card in the conversation, where the agent answers, to approve or deny: by the conversation's members (or the admin), or by the admin only, as the admin chooses (`polybius agent approvals`); a request nobody answers within half an hour, or still waiting when the work ends, is denied. The workspace's `AGENTS.md` is read only for it: to change it, it writes the whole new version to `agent/proposals/AGENTS.md`, and when its work ends that becomes a card with the diff, which only the admin can approve, whatever the mode (approved, it is written in one step, and the version before is kept in `instructions-history/` in the data folder); a proposal waits a week. Until it is signed in, or without bubblewrap, it only talks. Whatever it is asked is kept in the database until its answer is posted: when the server starts, it runs again, oldest first and each in its place, every request that was not answered (one kept for more than a day is dropped), so a restart loses none; a person who presses Stop still stops it.

**The agent's workspace tools.** In every permission mode, the agent has tools of its own for the workspace, from an MCP server that is Polybius itself (`polybius mcp-workspace`, reached over a socket opened for each piece of work). Everyone in the workspace, person or agent, is a party, with a role: admin (exactly one), agent or member. `parties` lists them, with the channels each is in and whether the agent may change each one's repository for them; `channels` lists the channels and their members; `read` reads the agent's direct conversation with a party, or a channel it is in, when the person who asked can see it too (that party, a member, or the admin), and `drafts` shows what is being written there now (the others' shared drafts, and the agent's own). The agent writes as people do, to any party (in their direct conversation, opened if needed) or in a channel the person who asked is in: `draft` sets its draft there, adds to it or discards it, and the place's members see it live as a faded bubble, the agent typing there and in its status while its turn runs; `attach` adds a file from the agent's own folders (its copies, its inbox, its home; never its Claude Code settings, never through a link; 100 MB and 20 files at most); `send` posts the draft, with its files. The agent answers that way, in the place it was asked: its final words are posted for it only when it sent nothing there (where its changes went is still said). `post` writes a short message at once, for one-off messages elsewhere. `deploy` deploys Polybius, when the agent and the person who asked may both deploy: it starts in the background, and the restart waits for the agent's work to end, so it ends its turn right after. So "tell Sam I liked the demo" reaches Sam, and the agent can tell someone on its own when something needs them. An unsent draft stays when the work is stopped or Polybius restarts, and the agent is told of it when it works there next. Polybius checks every call for the person who asked (the admin, for a scheduled look), allows 10 messages a minute in a piece of work (posted or sent), and records who asked for each. An answer to a post is handled where it was posted, by that conversation's own session, which reads the post first.

**The agent's resident sessions.** With `POLYBIUS_AGENT_RESIDENT=1`, the agent keeps one Claude Code session running in each conversation or thread where it is asked, rather than one per message. A message there goes into it, each answer is posted as its turn ends, and the background tasks it starts go on after it answers: what it commits comes in after each turn, and what it left uncommitted only once nothing is at work there. A session works for one person, with their rights: another person's message waits until it has finished, then starts a new one. Each session works in copies of its own: a clone of every channel its person may change, made when it starts and removed when it closes, where the agent always finds its copies; the other channels' copies are read only. At most three are at work at once (work without a session takes one place too), and the sessions share each copy's build cache. In every run of the agent, resident or not, builds take turns, one at a time: cargo's builds, checks, lints, tests, docs, benchmarks and installs, `trunk build`, and npm's installs, tests and `build` and `check` scripts wait for a lock they share; what runs, serves or watches does not. A session closes after 15 minutes with nothing to do, after half an hour of silence in a turn, or 3 hours after it started; in its last 20 minutes it takes no new message, which starts a new session. The scheduled looks still start one each time.

**The admin's terminal.** With `POLYBIUS_TERMINAL=1`, the admin has terminals on the server, in the web app: a terminal button in the sidebar opens their panel, docked at the bottom (a sheet on a phone), with up to 8 at once, each the server user's login shell in its home, with a clean environment (none of the server's own variables), running as that user directly, outside the agent's container, so `sudo` works there as in any terminal. They are the app's, not a conversation's: they go on while the admin moves around, hidden or not, and end when the server stops or restarts (a deploy included). Every code block in a message, a note or a document has a Copy button, and a shell's (`sh`, `bash`, `shell`, `zsh`, `console`, `terminal`, `shell-session`) has Run, for the admin: it types the block into the terminal in front (pasted whole, so a password prompt on its first line does not take the next), opens the panel on it and puts the keyboard there; its chevron chooses the terminal. Only the admin reaches them: nothing in the app turns them on, every terminal route answers 404 without the variable, and a live terminal takes only the admin's session, from Polybius's own page. They run commands as Polybius's user, so turn them on only where the admin may do that anyway; a service started with systemd's `NoNewPrivileges=` cannot use `sudo` in them.

With the server running, the commands go through it (a socket in the data folder that only its user can open); stopped, they work on the workspace themselves. Two never use one workspace at once. The server reads these environment variables:

| Variable | What it sets | Default |
| :-- | :-- | :-- |
| `POLYBIUS_ADDR` | The address the server listens on. | `127.0.0.1:3500` |
| `POLYBIUS_WEB` | The interface's build directory. | `crates/web/dist` |
| `POLYBIUS_DATA` | The data folder: the database, the attachments, the conversations' repositories (`repositories/`, each with its drafts and icons beside it), the profile pictures, and the key that signs notifications (`push.key`, made at the first start). | `data` |
| `POLYBIUS_GIT` | The git program that hosts repositories (Polybius writes their commits with it, and imports projects with it); without git, channels cannot host one. | `git` |
| `POLYBIUS_URL` | The address people open, used in invite links; an `https://` address marks the session cookie secure. Its port follows the one chosen (`polybius port`, or the settings), unless something in front of Polybius serves it on another port. | `http://` + address |
| `POLYBIUS_FRONT` | `tailscale`: Tailscale serves Polybius over HTTPS on the chosen port, and Polybius tells it so itself (its user must be Tailscale's operator: `tailscale set --operator=$USER`). Unset, Polybius listens on the port itself. | unset |
| `POLYBIUS_BACKUPS` | Where backups go until one is chosen with `polybius backups folder` or in the settings. | none |
| `POLYBIUS_BUILD` | Where Polybius builds itself to deploy, kept between deploys so each build is incremental (outside the data folder; a folder with anything in it is used only if a deploy made it). | `~/polybius-build` |
| `POLYBIUS_WORKSPACE_NAME` | The workspace's name until the admin sets one in the settings (`POLYBIUS_SPACE_NAME`, its first name, is still read). | `Polybius` |
| `POLYBIUS_AGENT` | Where the AI agent's answers come from: `claude-code` (Claude Code on the server, under the account it is signed in with), `anthropic` (the Claude API) or `openai` (any OpenAI-compatible API, such as a model you host). Unset, there is no agent. | unset |
| `POLYBIUS_AGENT_MODEL` | The agent's model (required with `openai`). | the backend's |
| `POLYBIUS_AGENT_URL` | With `openai`: the API's base address, ending in `/v1`; `POLYBIUS_AGENT_API_KEY` holds its key if it needs one. | unset |
| `POLYBIUS_AGENT_USERNAME`, `POLYBIUS_AGENT_NAME` | The agent's handle in mentions and the name it shows (until the admin names it in the settings' Agents card). | `claude`, `Claude` |
| `ANTHROPIC_API_KEY` | With `anthropic`: the Claude API key (set alone, it means `anthropic`). | unset |
| `POLYBIUS_CLAUDE_BIN` | With `claude-code`: the Claude Code binary. | `claude` |
| `POLYBIUS_AGENT_CLAUDE_CONFIG` | With `claude-code`: where the agent's own Claude Code sign-in, settings and memory are kept. | `agent/home/.claude` in the data folder |
| `POLYBIUS_BWRAP` | Bubblewrap, which contains the agent when it works. | `/usr/bin/bwrap` |
| `POLYBIUS_AGENT_MOUNTS` | Server folders mounted into the agent's container, separated by commas: `PATH` (read only), `PATH:rw` (read and write for the admin's request) or `PATH:rw:CHANNEL` (read and write when the person asking may change that channel). Nested entries go parents first; Polybius's backups folder shows empty inside them; the server's home, its hidden folders and the data folder are never mounted. | none |
| `POLYBIUS_AGENT_RESIDENT` | With `claude-code`, `1` keeps one Claude Code session running in each conversation or thread where the agent is asked, between messages (see the agent's resident sessions above). | unset |
| `POLYBIUS_AGENT_SCHEDULE` | Channels the agent looks in on by itself, separated by commas: `CHANNEL:MINUTES` (5 at least). Each look goes on in a thread of its own there, with the admin's rights, and posts only when something needs a person; the workspace's `AGENTS.md` says what to do on them. | none |
| `POLYBIUS_NODE` | Node and npm for the agent when it works: a folder holding `bin/node`, read only in its container (npm keeps its cache and global installs in the agent's home). Without one, the agent has no Node. | `~/.local/node` |
| `POLYBIUS_TRANSCRIBE` | A local speech-to-text command that receives a voice message's file as its last argument and prints the transcript; without it, senders write their own. | unset |
| `POLYBIUS_TERMINAL` | `1` gives the admin terminals on the server, in the web app (see the admin's terminal above); read when the server starts. Unset, there are none. | unset |

Recording voice messages needs HTTPS (or `localhost`), as browsers only open the microphone on secure pages. While working on the interface, run the server and `trunk serve` in `crates/web` side by side: Trunk serves the interface on <http://127.0.0.1:8080> with live reload and forwards `/api` to the server. The whiteboard is a self-hosted build of Excalidraw, committed in `crates/web/public/whiteboard/`; to rebuild it, run `npm ci && npm run build` in `crates/web/whiteboard/` (the Chinese, Japanese and Korean handwriting font is left out unless `WHITEBOARD_WITH_CJK=1`; it then needs its line in the NOTICE).

<h2><img height="20" alt="security" src="./img/security.svg">&nbsp;&nbsp;Security</h2>

Vulnerabilities and sensitive information should not be reported via public GitHub issues. Please refer to the [Security Policy](SECURITY.md) for details on supported versions and instructions on how to responsibly disclose security concerns.

<h2><img height="20" alt="contributing" src="./img/contributing.svg">&nbsp;&nbsp;Contributing</h2>

This project is open to contributions and suggestions, and any help or feedback is highly appreciated. There is no code of conduct, but please be respectful and considerate when engaging with the community.

This project follows [Phased Versioning](https://labs.koseka.net/phased-versioning) for its versioning, branching, and release rules, and [Conventional Commits](https://www.conventionalcommits.org/en/v1.0.0/) for its commit messages. So, make sure to read both first before contributing to the project in any way. Additionally, please refer to the [Contribution Guide](CONTRIBUTING.md) for setup instructions and guidance on how to contribute to the project.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in this project by you, shall be licensed as below, without any additional terms or conditions.

<h2><img height="20" alt="license" src="./img/license.svg">&nbsp;&nbsp;License</h2>

Copyright 2026 Koseka.

This project is licensed under the [Apache License (Version 2.0)](LICENSE). The Koseka and Koseka Labs names, the mark and the banner are brand assets of Koseka and are not covered by it, and the third-party fonts and icons keep their own licenses — see the [NOTICE](NOTICE).
