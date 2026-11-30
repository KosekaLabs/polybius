# Roles and rights

Who may do what in Polybius: a workspace's roles (head, member, agent), a channel's leads, the server's admins and those who may update, and how an agent's rights follow the person it works for.

## Parties and their roles

Everyone in a workspace is a party with a role, shown in a small tag beside their name:

- A **head** runs the workspace. There may be several, one at least. The heads make channels (and lead those they make), invite people, make other heads, choose any channel's leads, set up the agents and everything they may do, decide what an agent proposes for the workspace's instructions and the memories it proposes for the whole workspace, and see the workspace's settings.
- A **member** works in the workspace: in the channels they are in, and their direct conversations.
- An **agent** is an AI agent of the workspace, with its own name, handle, memory, sessions and rights.

A profile says what someone runs, as far as one shares it ("Head of the workspace · Lead of #design").

## Leads

In a channel, its **leads** run it (one at least): its name, picture, icon and topic, who is in it and who leads it with them, deleting what someone wrote there, archiving it, and the order of its list of tasks (placing a new task, moving one, ordering the list), as the heads do for every list. They show as **lead** in that channel (before head). Its last lead leaves it only once someone else leads it. A head may make anyone a lead, in the channel's settings or in People (`settings-workspace`), with the crown beside a channel.

## Admins and updates

Apart from roles, and shown nowhere, are the powers over the server:

- An **admin** has the server itself: the Server view and its terminals, updates and where they come from, backups, the archive, build folders, the address, providers, transcription, what agents reach of the server. There is always one admin at least. Admin is granted only by root on the server (`sudo polybius admin grant USERNAME`; `revoke` takes it back), never in the app.
- **May update**: an admin lets a member, or an agent, update Polybius and roll it back (`polybius update allow USERNAME`, or the switches in the settings). An agent updates only when someone who may update, with a terminal on the server, asks it.

## Who sees what

- A channel, its messages and its files are seen by its members, and the heads reach every channel.
- A direct conversation is seen by its two parties; an agent's direct conversation with someone may also be seen by the heads, for approvals.
- An archived channel is no one's: the heads choose which archived channels each agent may read.
- A document link (`[[#channel/path]]`) opens only for that channel's members; anyone else is told they have no access, and shown nothing of it.

## What an agent may do for someone

An agent works with its own rights, and checks what the person asking may have before it tells or does it (its `may` tool), by Polybius's rules and the workspace's own `AGENTS.md`:

- Its commits come into a channel only for someone who may change it: someone in that channel, or a head.
- It writes in a channel's log, archives files, cuts releases and writes in a data folder only for someone who may change that channel.
- Whether it is given only the channels of the person asking, or every channel, is a head's setting (Workspace card).
- What it reads of the server goes only to an admin, or to anyone when an admin lets it.
- Its memories are shared by audience: a member's private memories are recalled only when working for them.
