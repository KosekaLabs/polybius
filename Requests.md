# Requests

Open requests for Polybius, newest batch first. From 2026-11-18 they are **Monday's**, the workspace's agent for Polybius (on Quentin's Claude account), which takes them in order, each built, tested and landed on `dev` with its notes. When one is done, move its trace to `Log.md` and remove it here; `Blueprint.md` says what is true once built.

**Before any change:** read `AGENTS.md` (its rules, among them "Content flows behind, never cut"), `Base.md`, `Blueprint.md` and the end of `Log.md`, and understand the parts of the code a request touches before writing any (Amon's wish: a thorough understanding first).

## 2026-11-20, from Amon (12:58 UTC, msg 2566, from his phone; screenshots in Monday's inbox 2566)

0. **Writing apart from executing** in the live activity: writing or creating a file (with content) is writing, never executing.
1. **Voice messages' times:** the countdown on the play button's left, the length on its right. The length measured right (it went wrong before), and kept from the recording's creation; the lengths kept wrong before, corrected.
2. **A loud click at the start, and 1–2 s before it plays:** preload the audio (or its beginning) when it comes into view, or earlier.
3. **No voice message plays on his phone:** an error right after play (his IMG_2708).
4. **Actions on press, undone:** the record button (and anything else) acts on a click again, not as the finger goes down; remove the press mechanism everywhere.
5. **The caret** in the message box sometimes jumps and disappears when moved to the box's edge.
6. **The send bar** (phones only) shows only while the keyboard is up; tapping it sends the message. Some words hide in the box and sentences show cut, until one writes on.
7. **Changing the theme on a phone:** the header's blur vanishes for a second and the screen freezes meanwhile (maybe on a computer too).
8. **The terminal's plus button** (his IMG_2702): like the code blocks' Copy and Run buttons; as far from the right edge as from the top.
9. **An attachment's preview** on a phone does not always open next to it.
10. **Agents see people's devices** through their tools.
11. **Everything put into an agent's context is timestamped**, in the server's local time: every notice, every tool result.
12. **A message read by an agent** carries its content, its time (when sent) and the device it was sent from; a message's notice too.
13. **The idle rollover, a setting per agent** (1K steps, 100K–1000K, 250K by default), as the context window.
14. **Tables on a phone** (his IMG_2706): made for swiping sideways.
15. **Scrolling stays in its element:** at its edge it never carries on into the parent or a neighbour.
16. **Controls never resize as their value changes** (the settings' choice buttons): a size fitting every value, or another clean design.
17. **Pages in a channel's Files** have no header and fill their pane; on a phone, pulled down from the pane's top to put them away.
18. **Files' history on a phone** has no way back out.
19. **A swipe from the screen's left edge** still goes back like a browser (his IMG_2704), maybe the right one too.

## 2026-11-19, from Amon (00:36–01:11 UTC), first of all

2. **Notices and tools, everywhere (Amon, 00:49 and 01:11, a principle for every agent):** whatever Polybius can tell an agent, it tells as a very small notice in its context, and the agent can also ask for the same thing with a tool (as a message's notice and `read`; someone writing to it and `presence`). His three ideas are built (`Log.md`, 14:35: its sessions' ends across sessions, a branch of its merged by someone, a card it waits on decided). Keep expanding it, and build any other tool that makes agents more capable.
3. **Usage (Amon, 01:00): his Ultra plan drains fast** with three agents at most (Opus 5.5, extra high effort). Done: the notices that need no turn no longer start one. Left to look at: how large sessions grow before they roll over (each turn reads the whole context: a lower window, a heads' setting per agent, would cut each turn's cost), scheduled wake-ups' frequency and size, idle subagents.
4. **A browser for agents (Amon's idea, 01:00).** **Built 2026-11-20** (`Log.md`): the browser on the server, the page as text with ids, the actions, screenshots and images, and the agents' tabs (Amon, 2026-11-20: listed, renamed, closed, shared with another agent). Left: a browser view in Polybius where people watch what the agent does there (the page, where it clicks, what it types).

## 2026-11-18, from Amon (21:49–21:51 UTC), for phones and computers

15. **(Amon's 18) The microphone on an iPhone:** it said "The microphone is not available…" after a flash (it works on a computer). Since 2026-11-19 the notice says the browser's actual cause and sits above the message box (`Log.md`, 15:05): left, to find the cause once Amon tries again and reads it.
17. **(Amon's 18) Voice in the message box, like files (Amon's direction, details to work out):** each recording becomes an element inside the text, where it was made, as files are: several recordings in one message, mixed freely with text and files; delete removes it as it removes characters; a tap shows its transcript. Then **transcription on the server:** a small speech-to-text model kept in memory and run on the server's processor as soon as a recording is made (a handful of seconds), the audio still playable, the transcript editable. **Built 2026-11-20** (Whisper in Rust, `transcribe.rs`; Settings → Transcription); the voice elements inside the text are still to do. Propose how playing, pausing and editing work; Amon corrects what needs it.

Amon's 10 (Monday's setup), 12 (the data disk) and 13 (an agent's server folders) were his and Claude's, not Polybius's code.

### The design rule behind 3, 4, 8 and 10

Amon, 2026-11-18: *content has to flow behind elements that are higher on the z-axis, and in a way that blurs them when they go behind it, always.* Never an opaque band or a block of the background's colour that cuts content at a hard line. It is in `AGENTS.md`'s rules.
