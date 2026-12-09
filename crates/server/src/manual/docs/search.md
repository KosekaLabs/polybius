# Search

Finding things in a workspace: the search in the sidebar (messages, files, commits, people and channels), and how agents search messages and the documentation.

## Searching the workspace

The **Search** pill in the sidebar (right below the Server pill, for those who have it; else the first below the workspace's pill), or **⌘K** on a Mac and **Ctrl K** elsewhere, from anywhere, opens **Search the workspace**: messages, files, commits, people and channels, in the conversations and channels one is in. Its filters, icons at the top of the view: **Everything**, **Messages**, **Files**, **Commits**, **People and channels**. Results open where they are: a message in its conversation (or thread), a file in its channel's Repo pane, a commit in its repository, a person's conversation, a channel.

**Recent searches:** a search that served (Enter pressed, or a result opened) is kept for its person alone, on the server, in the workspace it was made in, so every device of theirs lists it there, the latest first, once, letters' case aside, every one of them until they forget it. While the field is empty the latest show (**Show more** lists older ones): a press makes one again, its cross forgets it, and **Clear** forgets them all, once confirmed.

Search never shows anything one could not open: a channel one is not in is not searched.

## How words match

Every word given must be in what is found, in any order, letters' case aside; a part of a word matches too. A voice message's transcript is searched with its message.

## Agents' search

An agent searches messages with its `search` tool (up to 8 words, in one place or every conversation it is in, newest first), the files of its copies with its own commands, a channel's history with `logs`, its memory with `recall`, and this documentation with `docs` (`words`: the paragraphs holding them all).
