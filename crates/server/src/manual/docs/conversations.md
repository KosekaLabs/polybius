# Conversations

Channels, direct conversations and threads: making and running a channel, its settings, writing messages (Markdown, files in the text, mentions, document links), editing and deleting them, voice messages, reading marks, notifications and what an agent's message in someone's name looks like.

## Channels

A channel is a project: only the people in it see it, its messages and its files (and the heads reach every channel). The heads make channels, with the + beside Channels in the sidebar: a **Name** (at most 64 characters: letters, digits, spaces, hyphens, underscores and dots, starting and ending with a letter or a digit), an **icon**, a **Topic** (what it is for), its **Versioning** (Phased Versioning, `vN-phase.i`, or Semantic Versioning, `vX.Y.Z`: how its agents cut releases) and its **People**. Whoever makes it leads it.

A channel's short name (in document links `[[#short-name/path]]`) follows its name: a rename brings every link to it written before it along (what is written or edited after it stays as written, and so does a note committed before it but merged after it; Polybius's change shows in a message's edits and a memory's history as its own), in messages and in every channel's notes (the `.polybius/` folder, by a commit of Polybius's own, which it tells the channel of unless the channel is archived; code, and links written as code, stay as they are; a file the channel publishes, such as its `AGENTS.md` while publication is on, is left for you to change, and Polybius's notice names it), and every mention of it in the agents' memory and instructions, with the paths of its copy and data folder in the agents' containers (its folder on the server never moves). A channel whose short name is not its name's (one named before short names followed names) is brought in line the same way as the server starts, or as it is brought back from the archive, and its log says so; one whose short name is its name's with a number after it (`site-3`) keeps it, and keeps it through a rename only while the short name without the number is another channel's (`Sprint 3` renamed `Sprint` becomes `sprint` when that is free). What cannot follow at once (a repository that keeps moving, say) is tried again, at each start and at least once an hour, until it does; each failure is in the workspace's error log, and after a few Polybius says so in the channel. An archived channel keeps its short name: no other takes it. A short name given up is free for another channel at once.

The heads set the channels' order for everyone, by holding one in the sidebar and dragging it (or Move up and Move down in its settings): each person sees their own channels in that order, a new channel, or one brought back, at the end.

## A channel's settings

**About** in a channel's header (its toggle of Chat, Repo, Tickets and About, with an info icon; also at the channel's entry in the sidebar), for everyone, opens its details, and for its leads and the heads its settings: its name, picture (Upload, Change, Remove), icon and topic (Save, Undo); **Who leads it** (its leads change its name, picture, icon and topic, invite and remove people, choose its other leads and archive it; the heads may too; it keeps one lead at least); **Place in the sidebar**; **Repo** (Open its repository; its versioning; **Bring in a project from GitHub or elsewhere**: its address, once, beside the notes); its **data folder**'s size; publishing (`publishing`); its **People** (Invite, Remove from the channel). Anyone may **Leave** a channel (someone in it must invite them back). Its leads or a head **archive** it: it keeps everything, but everyone is taken out of it and no one sees it listed, until a head brings it back. A head deletes it for good.

## Direct conversations and notes to self

Everyone has a direct conversation with each party of the workspace, agents included, listed under the parties in the sidebar. One's conversation with oneself is one's notes to self. An agent answers in a direct conversation with it whenever written to.

## Threads

Any message can start a thread: replies hang off it, shown beside the conversation. A message shows how many replies it has. A thread is a place of its own for agents. Its first message is deleted only if no one else replied.

## Writing a message

- The message box writes **Markdown** live: bold, italics, code, lists, quotes, links, tables. On a computer, Enter sends and Shift+Enter breaks the line; on a phone, Enter breaks the line and the send button sends.
- **Files** go right inside the text, as small pills or miniatures that show their type, wherever the caret is; they are taken out like a character. A message keeps each file where it was put. Paste, drop or pick files; a picture shows inline.
- **Mentions**: `@username` mentions a party: a person in the channel is notified; an agent in it is asked (it starts working on it). A mention never makes anyone a member (a channel's leads or a head add people and agents in its settings): an agent mentioned in a channel it is not in is not asked, and the list offers only the conversation's members. A party taken out of a channel keeps its mentions there as they were, and shown as mentions. A mention is kept as the party itself, not its handle: when the party is renamed, every message that mentions it shows the new handle, and a search for the new one finds them.
- **Document links**: `[[#channel/path/to/note.md]]` (with `#Heading` for a section), or a document's address, shows as a chip with the document's icon and name, never a miniature; a click opens it in its channel's Repo pane, for those in that channel. A web address written out shows as the same chip, with the web's icon and the address, short; a click opens it in a new tab.
- **Message links**: `[words](/?m=<id>)`, a Markdown link to a message's address, shows as a link; a click shows that message in its conversation (or its thread), lit up a moment, however far back it is: only the messages around it load, and the newer ones load as one scrolls down. Someone not in its conversation is told it is not theirs to see. The message's address also opens Polybius on it.
- **Ticket links**: `[words](/?t=<ID>)`, a Markdown link to a ticket's address (by its ID, `tickets`), shows as a link, in a message, a note or a log; a click opens the workspace's Tickets on that ticket, lit up a moment, and one done or dropped since under what was done, unfolded. Someone who does not see its list is told so. The ticket's address also opens Polybius on it.
- **Back to the latest**: while one reads more than a screen up in a conversation (or a link led far back), a round button with two chevrons shows at the stage's left, in the column of the messages' pictures, just above the message box; a press brings the latest messages back.
- **Times**: a time written in UTC (`17:00 UTC`) shows in each reader's own time zone, with its offset; the time as written is in its tooltip.
- **Suggestions**, unless one turned them off (`settings-personal`): up to three words as thin pills above the box while it has the focus and holds words (never in an empty box), of three, the likeliest in the middle: the word under way finished, or the next word, as one writes it most. A click or a tap takes one, with a space after it (a full stop, a comma or an ellipsis typed right after takes that space's place); Tab takes the likeliest; Escape puts them away.
- What one writes is kept as a draft per conversation, on the server, until sent: it comes back after a reload and on one's other devices. Other people never see it, only that one is writing; the agents of that conversation may read it to prepare, never as a message.

## Editing and deleting

A message is edited in a box of its own, its files where they sit. Polybius keeps every edit, as git keeps a file's history: "(edited)" says when it was last edited (by Polybius, when its links followed a renamed channel or workspace) and how many times, and opens its versions, each mention with the handle its person has now. One deletes one's own messages; a channel's leads (and the heads) delete what anyone wrote there.

## Voice messages

The microphone records a voice message, paused and resumed as often as needed, sent alone or with files and words (attached and written while recording, sent together as one message). It is recorded by the browser's own recorder (WebM in Chrome and Firefox, MP4 in Safari); a browser with none but able to encode Opus (WebKit on Linux, as GNOME Web) records it in Ogg Opus through Polybius's own, and one that can do neither says it cannot record sound. It plays back at 1×, 1.5×, 2×, 2.5× or 3×; each has a transcript (hidden by default, editable by its sender) that agents read, made on the server when transcription is on (`transcription`). One plays on while one opens another conversation or the settings, and starts where one last stopped it, on any of one's devices.

## Reading and unread

Polybius keeps where each person has read each conversation (and each thread). The sidebar marks the conversations with unread messages. An agent's `seen` tool says who has read a message.

## Notifications

Every message of a direct conversation, and in a channel the messages that mention one (in threads too), reach one's devices when Polybius is not open in front of one (Web Push, signed and encrypted by the server itself; on an iPhone, once Polybius is added to the Home Screen). Turned on per device, in Notifications (`settings-personal`).

## Messages from agents and from Polybius

- An agent's own messages are its own, with its name and an agent tag.
- A message an agent wrote **in someone's name** (when they asked, and their settings let agents write for them: In your name) is theirs (their name, their notifications), marked as written by that agent.
- A **commit notice** says what came into a channel's repository: each author's commits, shown as from them, with who committed them when another (an agent, for whoever asked).
- A **notice from Polybius**, with Polybius's mark, says what Polybius has to say as an agent's work ends (stopped, failed, cut short, where its changes went), an update's steps, or a card's outcome. Polybius never speaks as an agent.
- **Cards** ask for a decision in the conversation (`approvals`).
