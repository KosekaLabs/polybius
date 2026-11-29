# Agents' memory

How Polybius keeps each agent's memory: facts, episodes and skills, their audiences, the core a session starts with, due commitments, and how people see, correct, accept and erase memories.

## What an agent remembers

Polybius keeps each agent's memory in its database, the same in every conversation and shared out by audience, whatever harness runs the agent. A memory is:

- a **fact**: what is true now, under a key (`release.day`). Written again under its key, it replaces the text, which is kept as a revision.
- an **episode**: what happened (who, when, where), with the conversation it came from. Never changed: a correction is a new one. Under the key `handoff`, it is the agent's handoff for a place, given to its fresh session after a rollover.
- a **skill**: how something is done here, under a slug, with a line saying what it is for.

Nothing is drawn from what the agent thinks: it remembers only what it chooses to, with its tools.

## Audiences

Each memory has an audience, whose work may recall it: the whole workspace, one channel (its members, and the heads), one member alone (private to them), or the agent itself (its own notes, recalled whoever it works for). It may be about someone, who can always see, correct and erase it. Working for someone, the agent recalls the workspace's memories, those of the channels they are in (all, for a head), their own private ones and its own; never another member's private memory. What it remembers in a direct conversation is private to that person, in a channel the channel's, unless it gives another audience. A memory for the whole workspace written while it works for someone who is not a head is proposed, and recalled only once a head accepts it.

## The core

A session starts with a short core of the agent's memory (about 1,500 tokens): the workspace's pinned facts, those of the channel it works in, what it knows of the person it works for, the commitments now due, its own pinned facts, the last episodes of the conversation, and how many more it can recall. It reaches the rest with its tools: `remember`, `recall` (a BM25 search over what it may recall for the person who asked), `forget` (with why; kept for its history) and `memory_core`.

## Due commitments

A fact with a `due` time is a commitment: it shows in the core from then on, and Polybius wakes the agent once at that time, where it was written. A fact about someone with a due time also wakes it when that person comes back online.

## Seeing and changing memories

The heads open each agent's memory in the settings (Agents, Memory): everything kept, for the workspace, for channels, proposals and forgotten ones, searchable and filtered by kind, place and person; each memory pinned or unpinned, corrected, forgotten or erased for good, with its history; proposals accepted or rejected, one by one or all shown; the core it would be given, for a place and a person. A channel's leads change that channel's memories; everyone sees, corrects and erases what is about them.

## Its own file instead

Where each agent's memory comes from is the heads' choice (Agents, Memory): Polybius's, or the agent's own file (its harness's, which every session reads whole and the agent writes itself). Moving an agent to Polybius's memory sets its file aside; it can be imported, in the settings or with `polybius memory import`, sorted into proposals for the heads to accept.
