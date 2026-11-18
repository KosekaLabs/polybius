# Requests

Open requests for Polybius, newest batch first. From 2026-11-18 they are **Monday's**, the workspace's agent for Polybius (on Quentin's Claude account), which takes them in order, each built, tested and landed on `dev` with its notes. When one is done, move its trace to `Log.md` and remove it here; `Blueprint.md` says what is true once built.

**Before any change:** read `AGENTS.md` (its rules, among them "Content flows behind, never cut"), `Base.md`, `Blueprint.md` and the end of `Log.md`, and understand the parts of the code a request touches before writing any (Amon's wish: a thorough understanding first).

## 2026-11-18, from Amon (22:21 UTC), on a computer

1. **The terminal draws garbage after a pasted block.** Pasting a multi-line block of commands into a terminal leaves the screen garbled: lines drawn over each other, fragments of earlier lines left behind (`/datata/…`, `-agent monday`), and the pasted text shown in inverse video. The commands themselves ran fine. Likely the shell's idea of the terminal's width differs from the drawn one (send the size on every fit and resize, before the first prompt), plus readline's highlight of pasted text (bracketed paste's "active region"), which can be turned off or themed. The screen must stay clean.
2. **Copy and Run on a one-line code block** sit too big and too low: on a single line they look far apart and close to the block's bottom edge (on blocks of several lines they look right). Centre them vertically on one-line blocks, with the same inset as on taller ones.
3. **Number fields show the browser's up/down arrows and no value** (Settings → Agents → an agent's subagents field, and other number fields in Settings on a computer): the + and − beside it seem to do nothing visible, so nobody can tell how many subagents an agent may run. Hide the browser's spin arrows everywhere, always show the value (and a word such as "No limit" where that applies), and make + and − change it visibly.
4. **A new agent starts with every setting filled in.** Adding Monday left the model unchosen (a choice to make before it could work). Every setting of a new agent gets its default at creation (the model, the effort, the permissions, the subagents, the session limit, the memory, and the rest), so it can be talked to at once, then changed.

5. **(22:23) One look for a recording, before and after sending.** The recording as it looks in the message box once finished is the design Amon likes, but it cannot be replayed there, nor scrubbed to a point. Once sent, it looks quite different (a design he likes much less) but can be played, paused and scrubbed. Make them one: the unsent recording's look, with all of the sent one's controls (play, pause, scrub to any point), the same before and after sending, as attached pictures and files already are. Goes with the earlier request to make recordings elements of the message box.

6. **(22:31) No commit notices in direct conversations.** "Claude's 2 commits went onto dev in #polybius" was posted in Amon's direct conversation with Claude, because the work was asked there. Commit notices belong only in the channel the commits land in; a direct conversation gets none (the agent says what it did in its own answer).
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
