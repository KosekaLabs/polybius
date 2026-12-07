# Tickets

What people ask to be done, kept as ranked lists, one for each channel and one for the workspace: how a request becomes a ticket, the order, who may add, edit, order and close them, where people see them, and what an agent does before closing one.

## The lists

Every request a person makes, to an agent or in the app, becomes a ticket, or several when it is large. Each channel has its list (the work of its project) and the workspace has one more, for what is tied to no channel. A list's open tickets are ranked from 1, the first to be done, to its last, with no gap; the agents do them in that order, the first first. A ticket is **open** (waiting its turn), **under way** (an agent is on it) or **waiting** (on a person's answer, a card, another agent: it says on what). It leaves its list **done**, once its work landed, or **dropped**, no longer to be done, and is kept with how it ended, by whom, when, and what was said: what landed, or why it was dropped.

A ticket may also be **patched**: a temporary solution landed (a fix for a bug, a partial version of a feature) while its final, clean solution is still to come. It stays in its list, marked patched, with what landed for now and what the final solution is, until that final one is done.

Each ticket has an **ID**: a short run of letters and digits (`k3j9x0aq2m7b`), given when the ticket is made and never changed. It is not a number, so it is never mistaken for the ticket's rank, which changes as the list moves. A ticket's link, `/?t=<ID>`, opens the workspace's Tickets on that ticket wherever it is followed (a message, a note, a log): the ticket comes into view, lit up a moment, and one done or dropped since shows under what was done, unfolded.

Every change (a ticket added, moved, edited, under way, waiting, patched, done, dropped) is written in the list's log, the channel's or the workspace's, as the kind `ticket`, each ticket named by its ID as a link: the history of what was asked and done.

## Where people see them

- A channel's **Tickets**, in the toggle at the end of its header (beside Chat, Repo and About): its open tickets in order, the box to add one, and, at the bottom, what was done lately.
- The sidebar's **Tickets**, under the workspace's pill, with how many tickets are open: every list one sees, the workspace's first, then each channel's with open tickets, each with a way to its channel.

Each ticket shows its ID, discreetly, at the end of its row: a click copies its link. A ticket opens to show what is asked in full, who put it in (an agent, for the person who asked), and what one may do with it: mark it done, move it first, edit it, drop it, or go to the message it was asked in.

## Who may do what

- **See a list:** a channel's, those who may see the channel (its members, and the heads); the workspace's, everyone.
- **Add a ticket:** to a channel's list, whoever may have the channel changed (its members, and the heads); to the workspace's, any person. A ticket added goes last. An agent adds tickets for the person it works for, who is then the one who asked.
- **Set the order:** only the workspace's heads, and in a channel's list its leads too: by dragging a ticket by its rank (held a moment with a mouse, longer with a finger), or with "Move first". Anyone else's tickets are stacked in the order they are asked. The workspace's list is ordered by the heads alone.
- **Edit or drop a ticket:** whoever asked for it, and those who may set the order.
- **Mark a ticket under way, waiting or done:** whoever may add to its list (an agent does, as it works).

## What an agent does

The way the agents work with tickets is part of Polybius's own instructions, the same in every workspace (no workspace changes it): every request goes in as a ticket at once; the tickets are done in their order; a list is done whole, and a compaction or a restart drops none. Before an agent closes a ticket as done, one of its subagents reviews the work with a fresh eye and runs every test an agent can run (the browser tests, the rehearsal and the review the project asks for); the agent fixes what it finds, then closes the ticket saying what landed and what the review found. Polybius refuses to close it until such a subagent of that agent ran to its end since the ticket began (one that failed or was stopped counts as none), in the place the agent closes it from, and counts each review for one ticket only (a restart keeps the reviews of the session it carries on). An agent on Polybius's own harness, which has no subagents yet, runs its review with that harness's `Agent` tool: a reviewer with the same model, a fresh context and tools that only read (it reads the change and runs only commands that change nothing, so the tests it cannot run are the agent's to run before it asks), counted as a subagent alike. That is why an agent's subagent limit (`settings-workspace`, Agents) is never below one.

An agent always builds the final solution. Only when it cannot come now does it ask whoever asked for the ticket whether a temporary one will do, saying what each would be; it patches the ticket only once they agree, and the patch keeps the message in which they did.

The agents use two tools: `ticket` (add, edit, move, start, wait, open, patch, done, drop) and `tickets` (the lists, or what was done lately). An agent names a ticket by its ID, and cites it to people as its ID, always with its rank in its list and its title, the ID as a link to the ticket.
