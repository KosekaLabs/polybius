# Backups

The daily backups of a whole workspace: where they go, how many are kept, what they hold and leave out, backing up now, and restoring one.

## Where they go

Backups go to a folder an admin chooses (Backups card in the server's settings, or `polybius backups folder DIR`): a full path on the server, to a folder of Polybius's own, empty at first (`polybius` in one's backups' folder, say). Empty, or `none`: no backups. **Keep** (or `polybius backups keep N`) is how many are kept; older ones go.

## What a backup holds

A copy of the whole workspace, once a day: its database (conversations, people, settings, memories), its files, its channels' repositories and data folders (without their build caches: folders marked with a `CACHEDIR.TAG`), and the keys Polybius keeps (signing and deploy keys, sealed provider keys). Unchanged files are shared between copies (linked to the last one's), so each takes little room. What cannot be read is left out, with a word in the log, rather than fail. Admins' terminals are never in a backup.

## Backing up now

**Back up now** in the Backups card, or `polybius backup`. Every update also backs the installation's records up at its restart, for its rollback (see `updates`, Rolling back), and a rollback sets what was written since aside in a backup of its own. Those two hold the records only (the databases, the attachments, the pictures, the instructions), where backups go or, when they go nowhere, in the workspace's own `backups/` folder, the update's kept out of the rotation until a later update has made its own. A backup a rollback set aside holds what the rollback discarded, held nowhere else: once the rollback is done it is never removed by itself, only by an admin, by hand, and it does not count among the backups kept, so it never pushes an ordinary one out. It goes only if the rollback is undone (its restart failed), the data then being as it was. `polybius backups` lists the backups, newest first.

## Restoring

`polybius restore NAME|PATH` puts a backup back in place of the workspace, by its name (as `polybius backups` lists it, such as `2026-11-13-030000`) or its path. The server must be stopped. What was there is set aside in the workspace's folder first, so nothing is lost. A backup of the records alone puts back only those. Restoring is done only on the server, never from the web app.

## A deleted channel

Deleting a channel removes it for good from the workspace, but the backups made before still hold it.
