# Requests

Open requests for Polybius, newest batch first. From 2026-11-18 they are **Monday's**, the workspace's agent for Polybius (on Quentin's Claude account), which takes them in order, each built, tested and landed on `dev` with its notes. When one is done, move its trace to `Log.md` and remove it here; `Blueprint.md` says what is true once built.

**Before any change:** read `AGENTS.md` (its rules, among them "Content flows behind, never cut"), `Base.md`, `Blueprint.md` and the end of `Log.md`, and understand the parts of the code a request touches before writing any (Amon's wish: a thorough understanding first).

## 2026-11-21, from Quentin (09:58–10:18 UTC, msgs 2849–2855, in his DM)

1. **Test versions of the interface beside the official one (previews):** try designs that change Polybius's interface a lot (new features, looks, styles) without making them live, for the team to agree before one goes into the official version. Quentin chose previews built from branches `design/<name>`, served beside the official client and opened per device (Amon agreed, 10:28). **Built 2026-11-21** (Blueprint 3, "Previews"; `Log.md`), on `dev`, not live until an update. Left: once live, a step-by-step guide for Quentin, simple, on making and opening test versions, offered to the rest of the team.

## 2026-11-20, from Amon (21:58 UTC, msg 2734)

9. **No command ever blocks an agent (a rule for every agent, and Polybius's to enforce):** every command or script an agent runs that is not instant runs in the background, so the agent is never stuck waiting on it and always answers; and the agent keeps track of what runs in the background, to stop what is dead and see what came out. **Proposed 2026-11-21** (to Amon, in the DM): a gate on Claude Code's shell tool (`polybius bash-gate`, a `PreToolUse` hook beside the subagent gate) that sends long commands and every wait to the background by itself and gives the rest a short ceiling; a notice of what still runs at each turn, and of a background command gone quiet; what every agent runs, in Settings → Agents, with a stop for the admin. **The gate built 2026-11-21** (`bash_gate.rs`, Settings → Agents "Foreground commands", the turn's note of what still runs; `Log.md`, 01:07), on `dev` but not live until Amon says yes. Built since: the note for a background command gone quiet, the one for those a session's end cut, and "What runs" with a Stop (Settings → Agents). Left: OpenCode (when an agent runs on it, see `Log.md`), and the conduct line (a card to Amon).

## 2026-11-19, from Amon (00:36–01:11 UTC), first of all

2. **Notices and tools, everywhere (Amon, 00:49 and 01:11, a principle for every agent):** whatever Polybius can tell an agent, it tells as a very small notice in its context, and the agent can also ask for the same thing with a tool (as a message's notice and `read`; someone writing to it and `presence`). His three ideas are built (`Log.md`, 14:35: its sessions' ends across sessions, a branch of its merged by someone, a card it waits on decided). Keep expanding it, and build any other tool that makes agents more capable.

## 2026-11-18, from Amon (21:49–21:51 UTC), for phones and computers

17. **(Amon's 18) Voice in the message box, like files (Amon's direction, details to work out):** each recording becomes an element inside the text, where it was made, as files are: several recordings in one message, mixed freely with text and files; delete removes it as it removes characters; a tap shows its transcript. Then **transcription on the server:** a small speech-to-text model kept in memory and run on the server's processor as soon as a recording is made (a handful of seconds), the audio still playable, the transcript editable. **Built 2026-11-20** (Whisper in Rust, `transcribe.rs`; Settings → Transcription), and the voice elements inside the text too, as proposed (Blueprint 2.4, "Voice inside the text"). The transcript is corrected from its pill too (its preview's **Correct it**, 2026-11-20). Left: whatever Amon corrects once he has tried it.

Amon's 10 (Monday's setup), 12 (the data disk) and 13 (an agent's server folders) were his and Claude's, not Polybius's code.

### The design rule behind 3, 4, 8 and 10

Amon, 2026-11-18: *content has to flow behind elements that are higher on the z-axis, and in a way that blurs them when they go behind it, always.* Never an opaque band or a block of the background's colour that cuts content at a hard line. It is in `AGENTS.md`'s rules.
