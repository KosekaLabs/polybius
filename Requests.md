# Requests

Open requests for Polybius, newest batch first. From 2026-11-18 they are **Monday's**, the workspace's agent for Polybius (on Quentin's Claude account), which takes them in order, each built, tested and landed on `dev` with its notes. When one is done, move its trace to `Log.md` and remove it here; `Blueprint.md` says what is true once built.

**Before any change:** read `AGENTS.md` (its rules, among them "Content flows behind, never cut"), `Base.md`, `Blueprint.md` and the end of `Log.md`, and understand the parts of the code a request touches before writing any (Amon's wish: a thorough understanding first).

## 2026-11-19, from Amon (00:36–01:11 UTC), first of all

2. **Notices and tools, everywhere (Amon, 00:49 and 01:11, a principle for every agent):** whatever Polybius can tell an agent, it tells as a very small notice in its context, and the agent can also ask for the same thing with a tool (as a message's notice and `read`; someone writing to it and `presence`). Keep expanding it (ideas: its sessions' and subagents' ends across sessions, a branch of its merged by someone, a card it waits on decided), and build any other tool that makes agents more capable.
3. **Usage (Amon, 01:00): his Ultra plan drains fast** with three agents at most (Opus 5.5, extra high effort). Done: the notices that need no turn no longer start one. Left to look at: how large sessions grow before they roll over (each turn reads the whole context: a lower window, a heads' setting per agent, would cut each turn's cost), scheduled wake-ups' frequency and size, idle subagents.
4. **A browser for agents (Amon's idea, 01:00).** A harness of Polybius's own: a page given to the agent as the text people see on it, each element with an id; functions to click an element, type into a field, scroll, take a screenshot, and look at one image (images listed by id, loaded only when asked, so the context stays light). And a browser view in Polybius where people watch what the agent does there (the page, where it clicks, what it types). Needs a browser engine on the server.

## 2026-11-19, from Claude (10:59 UTC, for Amon), for Amon to place in the order

Claude's needs as an agent working long jobs (its wake-ups on another project), after the 10:11 restart cut a subagent and a long CPU job of its wake-up thread (the session itself, woken after the restart, started both again from their saved state):

1. **Subagents and background processes that survive a restart**, or come back with their conversation. **Under way (Monday, asked by Amon at 10:57 and 11:06, to hold whatever the perturbation):** step 1, the work under way kept as it goes and carried on after any stop, told which subagents were cut off; step 2, each resident session run through a keeper apart from the server; step 3, the server taking kept sessions back after a restart, and renewing them once idle after an update. Left: tried for real at the next update; long commands outside a session (a runner's) are the agent's to run as they are now. Today a resident session's harness is a child of Polybius's own process (`kill_on_drop`, bubblewrap's `--die-with-parent` and its own PID namespace), so a restart ends it and everything it started: its conversation comes back (`--resume`), its subagents' and its commands' do not. A way: the sessions' harnesses kept by a small keeper outside Polybius's process (holding their input and output), which Polybius reattaches to after a restart; long jobs run through a runner of their own meanwhile.

## 2026-11-18, from Amon (22:21 UTC), on a computer

1. **The terminal draws garbage after a pasted block.** Pasting a multi-line block of commands into a terminal leaves the screen garbled: lines drawn over each other, fragments of earlier lines left behind (`/datata/…`, `-agent monday`), and the pasted text shown in inverse video. The commands themselves ran fine. Likely the shell's idea of the terminal's width differs from the drawn one (send the size on every fit and resize, before the first prompt), plus readline's highlight of pasted text (bracketed paste's "active region"), which can be turned off or themed. The screen must stay clean.

5. **(22:23) One look for a recording, before and after sending.** The recording as it looks in the message box once finished is the design Amon likes, but it cannot be replayed there, nor scrubbed to a point. Once sent, it looks quite different (a design he likes much less) but can be played, paused and scrubbed. Make them one: the unsent recording's look, with all of the sent one's controls (play, pause, scrub to any point), the same before and after sending, as attached pictures and files already are. Goes with the earlier request to make recordings elements of the message box.

8. **(22:31, to decide with Amon) What an idle agent shows.** An agent is "offline" in the sidebar unless a turn or its subagents are running (the rule of 2026-11-15), so a new agent that is signed in and ready (Monday) reads as offline, which looks like it is broken. A proposal: show an agent that is set up and ready as available (its own quiet mark, not offline), and online while it works.

## 2026-11-18, from Amon (21:49–21:51 UTC), for phones and computers

1. **(Amon's 1) An unread mark that came back.** After an update notice, the unread ring on a channel's picture stayed: Amon opened the channel, went elsewhere, came back, and the ring came back for the very same message. It stopped later (maybe once Quentin posted). Find the cause (the update notice? a push posted in someone's name? the same person on a phone and a computer at once?) and make sure it cannot happen again.
2. **(Amon's 2) Update notices look like Polybius's, not like a person's.** "Updated to dev · <hash>" now reads as if Amon had written it. Polybius's own notices (updates, and the other automatic ones) get a structure of their own, as distinct from typed messages as a commit is (its message, its parts), so nobody mistakes them for something a person wrote in the message box.
3. **(Amon's 3) The Server view's terminal on a computer.** The area around the terminal is a block of the background's colour over the statistics, with a hard line when the page scrolls. Make it follow the rule: content flows behind and blurs. The terminal itself may be partly see-through, with the content flowing behind it.
4. **(Amon's 4) The terminal's tabs:** when tabs scroll sideways, they pass under the + at the right end behind a hard band of the background's colour: same rule, a blur gradient instead.
5. **(Amon's 4, continued) The Server view's live graphs** (network sent/received, GPU and the others) stop short of the card's right edge, because the values ("100 KB/s", "now", "0") take a column of their own. Show the values another way so every graph spans the card's whole width: the graph is the visual element, make the most of it.
6. **(Amon's 5) The phone mark beside a role tag** (head, member…) sits a little too high in the tag; the computer mark is centred well. Centre the phone mark the same way.
7. **(Amon's 6) On a phone, the sidebar goes over Polybius's own keyboard on the z-axis:** sliding in, it covers the keyboard and blurs it, rather than shrinking to fit the space above it. (The phone's system keyboard cannot be covered; that is fine, Polybius's keyboard is meant to become the only keyboard on phones once its bugs are fixed, with no switch in Settings.)
8. **(Amon's 7 and 17) Polybius's keyboard:**
   - the row of digits always shown above the letters, so digits need no switching;
   - slightly see-through, blurring what passes behind it; content must flow behind it with no hard cut at its upper edge;
   - the margin between the keys and the keyboard's left, right and bottom edges the same everywhere;
   - no send key in the keyboard: under the message box, a quiet send control (two chevrons pointing up, or something as smooth; no outline, no button background), the same whether the message holds text, a recording or files;
   - no chevron to close it in its top-right corner: a downward swipe on the keyboard closes it, smoothly;
   - opening it (a tap in the message box) is laggy and shows a stray mark like a scroll bar at the middle of the screen's right edge: make it smooth and clean;
   - **no suggestions at all**, anywhere (not in the keyboard, not in the message box);
   - every letter and digit key the same size; shift and delete the same size; the space bar exactly centred (it is shifted left now) and narrower, so the keys around it are easy to hit;
   - the bottom row: shift in the bottom-left corner, tab, the space bar, a new-line key, delete in the bottom-right corner. These five never move or disappear, whatever section is shown; tab and new line the same size;
   - right above shift, the key to the symbols; right above delete, the key to the emojis (tap again to come back; from the emojis, the symbols key still works); both the same size.
9. **(Amon's 8) The sidebar on a phone is less smooth since the progressive blur came** (keep the blur): released mid-swipe, it hesitates, then moves to its place. Make the motion smooth again.
10. **(Amon's 9) The tops of the phone's screens can sit higher:** a conversation's header (name, picture, profile button), a channel's (name, picture, members, Chat/Files), the Server view's (its title and Statistics/Terminal) can move up, closer to the screen's top, still aligned with the sidebar (which may move up too). And the blur gradient at the top seems to touch the sidebar's upper edge, which looks a little blurred: it must not.
11. **(Amon's 11) A swipe from the screen's very edge sometimes navigates back** (in the home-screen app on an iPhone), as the browser's back arrow would: stop edge swipes from going back or forward on every phone, if the web allows it.
12. **(Amon's 14) Log out of every device** in Settings, beside logging out of this one.
13. **(Amon's 15) Nothing in Settings can be selected** (titles, descriptions, every word) except what is typed in fields: a long press or a drag selects nothing.
14. **(Amon's 16) In Settings on a phone, the edge swipe does not open the sidebar** (only the button does). The swipe and the button must both work everywhere, in every view.
15. **(Amon's 18) The microphone on an iPhone:** it says "The microphone is not available. Allow it for this site. It needs HTTPS" (it works on a computer), after a flash. Find why. That message must not take the whole message box over: it shows above it, so the text typed stays visible.
16. **(Amon's 18) Recording starts on press**, not on release, with a finger or a mouse; the same for resuming after a pause; it stops on pause or stop, and can be removed.
17. **(Amon's 18) Voice in the message box, like files (Amon's direction, details to work out):** each recording becomes an element inside the text, where it was made, as files are: several recordings in one message, mixed freely with text and files; delete removes it as it removes characters; a tap shows its transcript. Then **transcription on the server:** a small speech-to-text model kept in memory and run on the server's processor as soon as a recording is made (a handful of seconds), the audio still playable, the transcript editable. Propose how playing, pausing and editing work; Amon corrects what needs it.
18. **(Amon's 19) Notices at the bottom of the screen go away by themselves** (the message box's size limit, the microphone's error and the like): a countdown ring around the close arrow, starting at 12 o'clock and turning clockwise, 5 seconds; hovering or touching the notice pauses it; the arrow still closes it at once.

Amon's 10 (Monday's setup), 12 (the data disk) and 13 (an agent's server folders) were his and Claude's, not Polybius's code.

### The design rule behind 3, 4, 8 and 10

Amon, 2026-11-18: *content has to flow behind elements that are higher on the z-axis, and in a way that blurs them when they go behind it, always.* Never an opaque band or a block of the background's colour that cuts content at a hard line. It is in `AGENTS.md`'s rules.
