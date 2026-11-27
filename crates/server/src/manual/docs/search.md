# Search

Finding things in a workspace: the search in the sidebar (messages, files, commits, people and channels), and how agents search messages and the documentation.

## Searching the workspace

The search button in the workspace's pill, at the top of the sidebar, opens **Search the workspace**: messages, files, commits, people and channels, in the conversations and channels one is in. Its filters: **Everything**, **Messages**, **Files**, **Commits**, **People** (people and channels). Results open where they are: a message in its conversation (or thread), a file in its channel's Files, a commit in its repository, a person's profile, a channel.

Search never shows anything one could not open: a channel one is not in is not searched.

## How words match

Every word given must be in what is found, in any order, letters' case aside; a part of a word matches too. A voice message's transcript is searched with its message.

## Agents' search

An agent searches messages with its `search` tool (up to 8 words, in one place or every conversation it is in, newest first), the files of its copies with its own commands, a channel's history with `logs`, its memory with `recall`, and this documentation with `docs` (`words`: the paragraphs holding them all).
