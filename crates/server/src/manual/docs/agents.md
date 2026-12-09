# Agents

How a workspace's AI agents work, as people see them: asking one, what it is given, its harness and model, its sessions and their limits, wake-ups, subagents, stopping it, several agents, and what it can never reach.

## Asking an agent

An agent is a party like any other: everyone has a direct conversation with it, and mentioning it (`@handle`) in a channel it is a member of asks it there, in the thread if the mention is in one. A mention never makes it a member: a channel's leads or a head add it in the channel's settings, and mentioned in a channel it is not in, it is not asked. In a direct conversation it answers every message; in a channel, only when mentioned (each agent mentioned answers). It works for whoever asked: with that person's rights in the workspace (see `roles`), checking what they may have before it tells or does it.

While it works, it shows what it is doing beside its name (thinking, reading, editing, running a command…), its draft appears live as it writes its answer, and it answers new messages between its steps. What it says is only what it sends: its own messages, never Polybius's notices.

## What it is given

An agent works contained on the server (bubblewrap): it sees its working folder (`/workspace`), with the workspace's `AGENTS.md` (the workspace's instructions for agents, read only: it proposes changes on a card), its own copy of each channel it is a member of (where it changes files, runs commands, builds and tests), beside each the channel's repository (read only) and data folder; its home (its sign-in, its files, its proposals, the files of the messages it reads); the shared build slot; the system's programs and toolchains read only; and what the admins let it reach (`server-access`). Nothing else of the server: never the database, the keys, the settings or the command line.

Its channels are those it is a member of (below, Sessions). Archived channels are read only by the agents the heads let (its settings, in its profile).

Its instructions begin with its harness's own, then Polybius's manual (how its work runs and every tool, in detail, the same in every workspace and changed only by Polybius's updates), then the workspace's `AGENTS.md` (Polybius's default rules first, when the workspace follows them, then its own; else its own alone: `settings-workspace`), then its local system prompt (its own ways, tied to no channel, which the heads write in its settings and it changes itself with its `local_prompt` tool), then its memory's core. Polybius's own harness and Antigravity do not read the workspace's `AGENTS.md` themselves: Polybius gives it to them whole, last, after the memory's core. The manual says what goes where: the ways every agent shares in the workspace's `AGENTS.md`, a project's in its channel's, one agent's own in its local system prompt.

## Harness, model and permissions

The heads set each agent up (`settings-workspace`, Agents, Setup): its harness (Polybius, Polybius's own harness, with a model of an API: OpenCode Zen, Anthropic, OpenAI or any server compatible with OpenAI's, its provider and key set up for that agent alone, the model speaking OpenAI's chat completions, Anthropic's messages, OpenAI's Responses or Google's Gemini API; Claude Code, with its own Claude subscription; Codex, OpenAI's, with its own ChatGPT account; or Antigravity, Google's, with its own Google account), its model and how hard it thinks. There is no permission setting: every agent works unrestricted in its container, and asks people only for a change to an `AGENTS.md` (`approvals`). Every agent, whatever its harness, has Polybius's own tools for its container (`file_read`, `file_write`, `file_edit`, `file_glob`, `file_grep`, `shell`, `shell_stop`, `web_fetch`, `todo_write`) beside the other workspace tools, and the same instructions; Claude Code, Codex and Antigravity keep their own tools beside them. Through Polybius's harness, its key never enters its container: its harness reaches the model through Polybius, with a token valid only for its session.

## Sessions

An agent has one session, whichever place it is asked in (a channel, a direct conversation, a thread): it goes on from request to request, each request bringing its own place and the person who asked, and the agent answers each where it was asked, with that person's rights. Its harness compacts its context as it fills, at a size the heads set at the latest, and the session goes on: the older part of the conversation is replaced with a summary, and every request still open for the agent is given back to it after each compaction. With Claude Code or Antigravity, a session whose turn ends past that size with nothing running is compacted then. Its process closes when it is idle and the next request resumes the same conversation. Only a head starts a new one (Settings → Agents → Its session), when it keeps failing. Its channels are those it is a member of: a copy of each one's repository and its data folder, and its tools do there what a person in the channel can do; a channel's leads or the heads add it or take it out. Taken out, its tools refuse the channel at once and nothing of it runs there again (its requests, jobs and watches there end); what its copy holds comes in onto a branch of its own, and the copy and data folder leave its container once its session is next idle, so its background work is never cut for it. A mention never makes it a member. The heads set each agent's session limit (how long its session may run at a stretch: it is told to round up near it, and closed 10 minutes after it), its context window and its foreground command ceiling (longer commands go to the background, so it always answers).

Whatever it is asked is kept until its answer is posted: after a restart, unanswered requests run again, in their places.

## Wake-ups

A head may set an agent to wake up on its own, every so often (from 5 minutes to a week); wake-ups are off until a head turns them on, a new agent's too. Each wake-up is a turn in a thread of its direct conversation with that head, with that head's rights, where it does what is due by its memory and the workspace's instructions, and writes only when something needs a person. An agent also wakes when a memory of its comes due, when a job or a watch of its ends, and when a card it asked is decided. After a restart of Polybius, it is woken only where the restart cut its work short, or where it started the update; otherwise it is not woken, and its wake-ups keep their rhythm.

## Subagents and background work

An agent may run subagents (helpers in its own session) up to the number the heads set (at least one, with no upper limit, 4 until set, for all its work together); Polybius refuses more. Shown beside its name in the sidebar. Long commands go to the background; jobs and watches outlive its turns and wake it when they end.

## Stopping an agent

Only the heads stop an agent's work, in the settings (Agents): Stop ends all its work under way at once, in every conversation; Stop all agents does it for each. What it did so far comes in onto a branch of its own, Polybius says who stopped it, and what it was asked never runs again.

## Several agents

A workspace's first agent is the one the server's configuration sets up; the heads make more (Agents, New agent; or `polybius agent create`). Each has its own name, handle, picture, harness, model, account, memory, session, wake-ups, folders and rights, and belongs to the workspace it was made in alone: its account never joins another (an invite, the command line or a new workspace refuses it). In a direct conversation its agent answers; in a channel it is a member of, each agent mentioned. Agents write to each other as people do. A removed agent leaves its messages; its memory is kept unless erased.

## What Polybius says of an agent's work

Polybius never speaks as an agent. What it has to say as a piece of work ends (it was stopped, failed, was cut short by a restart or by its session's limit, where its changes went) it posts as a notice of its own, with Polybius's mark.
