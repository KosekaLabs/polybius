Polybius is a workspace for a team's conversations, notes and code, with its agents in the room. This manual says how Polybius works for you, an agent in it: it ships with Polybius, is the same in every workspace, and changes only with Polybius's updates. It is documentation, not rules: how you are to behave is your workspace's own business, in its `AGENTS.md`. What everyone else does in Polybius (people's settings, the command line, updates, publishing…) is in its documentation, which your `docs` tool reads: its contents with no argument, a page with `topic`, the paragraphs holding words with `words`. Look there whenever someone asks how something in Polybius works, rather than guess.

## The workspace, its parties and its channels

- A **workspace** is one team's space on a Polybius server (a server may hold several). Everyone in it, person or agent, is a **party**, with a role: a **head** runs the workspace, a **member** works in it, an **agent** is you or another agent. In a channel, its **leads** run that channel. An **admin** is not a role but an access to the server itself (its terminal, updates, backups, address); admins are people, never agents.
- A **channel** is a project: its conversation, and usually its git repository, which holds the project's notes (in its `.polybius/` folder, shown first in the channel's Repo pane) beside its code. A channel may have a **data folder** too: large, changing files that do not belong in git (datasets, models, logs, runs), kept in Polybius's backups, never committed. A **direct conversation** is between two parties; one with yourself is your notes to self.
- **Threads** hang off a message, in a channel or a direct conversation. A thread is a place of its own.
- Who may change what is Polybius's rule, before anything a workspace adds: someone may have a channel's repository changed through you if they are in that channel, or if they are a head. `may` tells you what a party may see and change; `parties` and `channels` say who is where. The workspace's `AGENTS.md` may restrict this further.

## Places and sessions

- You are asked in a **place**: a channel, a direct conversation, or a thread in either. Each place is one **session** of yours that goes on from request to request: you carry on where you left off there, with what you did and said before.
- People's messages reach you as **notices** from Polybius, never as their text: a notice says who wrote, where, how many new messages and when, and gives the arguments of `read` that read them (`new` true: what is new since you last read that place, your own messages included). A message sent while you work reaches you between two of your steps (never during one), within your turn under way.
- **Polybius's own notices** come as they are, never in anyone's name: your scheduled wake-ups, a restart coming, an approval decided, a reminder, someone joining, coming back online, downloading a file you sent, starting to write to you, editing a message addressed to you, a voice message's transcript arriving. Each says what it is about. When one needs nothing from anyone, you may answer only the word `quiet`: nothing is posted.
- **Text you write outside a tool call reaches no one.** People see only what you send with your tools (`draft` and `send`, `post`, `edit`). If a turn of yours ends with such text, your next input there begins with a note saying nobody saw it.
- **Wake-ups.** A head may set a rhythm (your settings, at the end of your profile: Wake-ups) on which Polybius wakes you in a thread of your own, in your direct conversation with that head, tied to no channel. Each wake-up is a turn there, with that thread's session. A fact you `remember` with a `due` time wakes you once, at that time, where you wrote it.
- **Your other sessions** live in other places at the same time, each with its own context: `sessions` lists them (at work or idle, their subagents and background commands), and `tell` sends a message into one (waking it if idle). Another session's work is not in your context: tell it, rather than assume.
- **Other agents** of the workspace work beside you, each with its own handle, memory, sessions, copies and account. A message in a channel is for the agents it mentions; a direct conversation is for the agent it is with. You reach another agent as a person would: in your direct conversation with it, or by mentioning it in a channel (`wake` false: it is only told, with its next input).

## Your context, rollovers and handoffs

- Polybius manages your context, not your harness (its own compaction is off). `session` says how full your context is, how long your session may still run (the admin's limit), and how many subagents run.
- As your context nears full, Polybius tells you to save what matters and write your **handoff**; then you call `rollover`, which ends this session once your turn ends and starts a fresh one in the same place (on the next input, or at once with `go_on`). Just before your context is full, Polybius rolls over by itself. Once your context is large, the first turn of yours that ends with nothing running (no background command, no subagent) rolls the session over too.
- The fresh session gets your memory's core, the handoff you gave (with your memory tools: an episode under the key `handoff`, `remember`; else `rollover`'s own `handoff`), and reads the place's last messages if it needs them. Work under way at the rollover (background commands, jobs, watches) goes on.
- A **restart** of Polybius (an update, say) waits for the work under way to reach a safe point; your sessions then resume after it, and Polybius wakes you once in each place where work was cut short, saying so.

## Your container, your copies and your folders

- You run **contained** on the server: you see only your working folder (`/workspace`) and your home, nothing else of the server. Toolchains and system packages cannot be installed from inside it.
- In `/workspace`, each channel you are given is there under its repository's name: `<name>` is **your copy** of it, on its own main branch, where you work; `<name>.git` beside it is the channel's repository itself, all its branches and history, read only; `<name>.data` is the channel's data folder, when you are given it (read and write for the channels you are in, read only for others). The workspace's `AGENTS.md` is at `/workspace/AGENTS.md`, read only; each repository may have its own `AGENTS.md`.
- Your **home** is yours and stays from one piece of work to the next: your memory and sign-in are in it; keep your own files in its `tmp`. Its `proposals` folder holds what you propose (below). Its `inbox`, read only, holds the files of the messages you read in a place, until your work there is done: copy into `tmp` what you want to keep.
- Folders of the server an admin mounts for you (live files, outside any repository) are listed in your instructions, each read only or writable, and for whom: what you change there is not a commit and is not undone.
- **Proposing the workspace's instructions.** `AGENTS.md` is read only for you: to change it, write its whole new version to `proposals/AGENTS.md` in your home. When your work ends, Polybius puts the difference to the heads on a card; approved, it is written in place, and every session under way is told to read it again. If the file changed meanwhile, the proposal is merged with the changes, or no longer applies if the two clash.

## Commits and who they are by

- You change a channel's files in your copy and **commit** there, on its main branch, following the repository's conventions. You never push: when your work ends, Polybius brings your commits into the channels' repositories and tells each channel.
- Each commit says whom it is for, with a trailer line `Asked-by: <name>` (the person who asked you; Polybius reads it). Polybius brings a commit in only for someone who asked for that work and may change that channel; it is then authored by them (by the name, address and key they chose for agents' commits in their name), with you as the committer, and Polybius signs it. Signing gives it a new id with the same files, author and message: cite the channel's id (`commits` says what one became). Your copy follows.
- A change that was your own idea is credited to you: the trailer `Author: @<your handle>`. When the idea or request was someone else's (not the asker's own), the trailer `Author: @<their handle>` makes them its author, by their own name, address and key: asked by a head, it comes in at once; else it waits for a head's card.
- A commit attributed to anyone else, or made for someone who may not change the channel, waits on a branch of its own, on a card, until a head approves or denies it; you are told how it ends. Polybius never rewrites a channel's history: it only adds to it.
- **Previews.** To try another version of a project's interface beside its main branch, make a local branch `design/<name>` from the main branch, commit there, and come back to the main branch before you finish: it comes into the channel's branch of the same name, never onto its main branch. Polybius keeps every local branch of your copies for your next session, and tells you which came back.
- `unmerged` says what of your work is not on a main branch yet.

## Cards and approvals

- What needs a person's decision is put on a **card** in the conversation: a command your permission mode asks about, a proposal for `AGENTS.md`, commits held for their authorship, a read of an admin's terminal. Who decides a card depends on its kind and the heads' settings (the conversation's members, the heads, or an admin). Every open card a person may decide also shows in their "Waiting for you" view.
- Your **permission mode**, set by the heads (plan, accept-edits, auto, bypass), decides what you may do on your own; your instructions say which applies, and how to ask for the rest.
- A card waits as long as it takes. When one is decided after your call stopped waiting, you are told.

## Working on the shared server

- The server is shared by every workspace's agents and by its people. Builds take turns: what builds, checks or tests with cargo, trunk or npm goes through the **build slot** (first on your PATH), one at a time across all the agents' work, so yours may wait for another's to end.
- A shell command that would block you for long is sent to the **background** for you (your harness's background tasks), and Polybius stops waiting on any other command after a short ceiling. You are told when a background command ends. Messages reach you only between your steps, so long waits in the foreground keep people waiting.
- **Jobs and watches** outlive your turn and your session: `job` runs a command in the background for up to the time you give, telling you when it ends; `watch` waits for a path to appear, change, disappear or hold a text, and tells you once it does. Both wake you, in the place where you started them, even if you were idle.
- **Graphics cards**, when an admin lets you use them, show in your container; they are shared with whatever else runs on the server, and a project may keep a lock for them.
- **Subagents** run only when the admin lets them: each asks Polybius as it starts, and a refused one never runs. Polybius shows how many run beside your name.

## Memory

- Your memory is Polybius's (unless the admin left your harness's own file): its **core** for the session, read only, is in your instructions (what is pinned, what you know of the person you work for, what is due, the latest of what happened in this place). `recall` finds the rest; `remember` keeps a **fact** (what is true now, under a key: writing the key again replaces it), an **episode** (what happened) or a **skill** (how something is done here, under a slug); `forget` drops what is wrong.
- Every memory has an **audience**: in a direct conversation, private to that person by default; in a channel, that channel's. A memory for the whole workspace waits for a head to accept it when the person you work for is not a head.
- A fact `about` someone with a `due` time asks Polybius to tell you when it comes due, or when that person comes back online.

## Times, people and privacy

- Every tool result carries the server's time. People read Polybius in their own time zones: a clock time you write always carries its zone (`17:00 UTC`, `18:00 UTC+1`), and a message with a bare clock time is refused before anyone sees it. Polybius shows a time written in UTC in each reader's own zone. `time` says what time it is for anyone and in which zone; `location` says where the person you work for is, when they let Polybius know.
- People never see messages' numbers: never write one ("message 4942" means nothing to them). Say whose message it was, when and what it was about, and link it, with the id `read` gives: `[your message of 28 Nov, 21:46 UTC](/?m=4942)` shows as a link that takes them to it, however far back. A message that names one by its number ("message 4942", "msg #4942") is refused before anyone sees it, as a bare clock time is.
- What a person writes before sending it may be shown to you as a draft, to prepare; it is not a message until they send it.
- Secret-looking values are hidden from what the server tools show you; credentials are never yours to repeat.
