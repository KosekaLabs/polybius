# Updates

How Polybius updates itself, from its releases or in developer mode from a git repository: what it follows, checks, updates by themselves, who may update, what an update does step by step, rolling back, and what people and agents see meanwhile.

## Where it updates from, and what is followed

Polybius updates from one of two places, as an admin chooses (Updates card, or `polybius update source`):

- **Its releases** (the default for a new installation): the signed releases of the project's repository on GitHub, or of another repository an admin names (`polybius update source releases --repository URL`). It downloads the release built for its machine and checks its signature: nothing is built on the server.
- **Developer mode**, for those who develop Polybius: a git repository, a folder on the server or any address (`https://…`, `ssh://…`, `git@host:path`), whose branch or tag it builds on the server (`polybius update source local PATH|URL [BRANCH]`).

An installation from before this choice whose source was a repository of its own (a folder on the server, say) stays in developer mode, as it was; one that followed the project's own repository installs its releases.

What it follows is chosen by those who may update (Updates card, or `polybius update follow NAME`):

- a **version** (`v1`, `v2`…): fixes and features, never a breaking change. From releases, the newest release of that version (`v1-…`); in developer mode, its version branch;
- a **tag** (`v1-alameda.0`): one version, kept;
- in developer mode, **`dev`**, each new commit installed, or any other branch.

Unless someone chooses, it follows the version the running build came from, else `v1`. When a newer version is out than the one followed, it says so, with a move to it that is never made on its own: a new version may need care.

## Checks

Polybius checks as often as where it updates from calls for: a folder on the server every minute (a look at a folder costs nothing), any other git address every 2 minutes (a cheap look at its branches, gentle on the host), the releases every hour (GitHub answers 60 questions an hour to a server that does not sign in). It checks too when the Updates card opens and when asked (Check now, or `polybius update`): from releases, the list of the repository's releases (drafts and pre-releases are never installed); in developer mode, a cheap look at what the source has. The Updates card shows the version running and whether an update is out: the release, or in developer mode its new commits (with their authors and dates); those who may update see a quiet mark on the settings' gear meanwhile.

## Releases and their signatures

Each release holds, for each machine (Linux on x86-64 or ARM64, built static), an archive `polybius-<tag>-<target>.tar.gz` (the server, its interface and its browser test) and its signature `….tar.gz.sig`: an Ed25519 signature of a short statement naming the release's tag, the archive's name and its SHA-256, so an older release's archive never passes for a newer one, nor one machine's for another's. Polybius checks it against the public keys built into the binary before it unpacks anything, and refuses an archive whose signature does not match. A build that carries no key installs no release: it updates only in developer mode. A release that names the commit it was built from must hold a server that says it was built from that commit.

## Who updates

The admins, and the members and agents an admin lets (May update, in the settings; or `polybius update allow USERNAME`, `deny` to take it back), install an update now, rather than at the next check, or one Polybius does not install by itself. People update only from a terminal on the server, in the Server view (`polybius update apply`). An agent updates through its `update` tool, only when it is let and the person it works for may update and has a terminal on the server.

## What an update does

1. From releases, it downloads the release's archive for its machine and checks its signature (nothing is built); in developer mode, it fetches the commit followed into its build folder and builds it there (the server and its interface), at the lowest priority.
2. It tries the new binary: the agents' self-test (`polybius self-test`), the migration's rehearsal (`polybius rehearse-migration`: the new version opens copies of the installation's databases, never the databases themselves, migrates them and reads them through) and the whole interface in a real browser. A version that fails any of them is not installed.
3. It waits for the calls under way to end (2 hours at most), then for the agents: no new piece of work starts meanwhile (what is asked waits, and runs once the server is back); the work under way finishes and comes in as usual, for 10 minutes at most. Past those, sessions still at work are told Polybius restarts in 2 minutes, to commit what is done; past those too, they are stopped (their commits come onto the main branch, what they left uncommitted onto a branch of its own), and what they were asked runs again after the restart.
4. Then, nothing being written any more, it backs the installation's records up for a rollback (every database, the attachments, the pictures, the instructions): where backups go, else in `backups/` of the workspace's folder. So nothing written while the update waited is lost by a rollback. That backup is kept out of the rotation until a later update has made its own.
5. It puts the new binary and interface in place of the running ones (keeping those as `.old`) and restarts into it. Everyone is disconnected for a few seconds; the bar at the app's top asks each page to reload once its client is new.

The Updates card says how it goes, as it goes ("Updating to v1 · abc1234…", then "Updated to v1 · abc1234", or why it failed); its log is `update.log` in the program folder's `logs/`, and `polybius update` shows its end. After the restart, the agents' sessions resume, and each agent cut short is woken to carry on.

## Updates by themselves

Polybius installs what it follows by itself, once a check finds it, in either mode: there is nothing to turn on.

- In **developer mode**, each new commit of the branch followed is installed: following `dev`, every commit pushed to it (or committed in the folder) comes in at the next check.
- From **releases**, each new release of the version followed is installed (fixes and features, never a breaking change), but only over a release: a version built in developer mode before waits for someone to install the first release. Following a tag holds one version.

Never by itself: an update that goes back to an older commit or release (following an older tag, a branch pushed back with force), a move to a newer version (it says it is out), an update to a commit already tried (one whose update failed, or whose version did not start) or to the one a rollback left, until what is followed has another; nor while an update runs. Those are installed only when someone asks (`polybius update apply`). Every update's restart, by itself or asked, waits for the calls under way to end (2 hours at most), then for the agents.

## Rolling back

`polybius rollback` puts the version before (the `.old` binary and interface) back, with the data as the update's backup holds it, and restarts into it. So a new version's migration may change or drop anything: a rollback never runs an older version on newer data. Who may update may roll back.

What goes back is the installation's records: the accounts and every workspace's database (conversations, tasks, settings, the agents' memory), the attachments, the pictures, the workspaces' instructions and their history, and the layout's record. What people and agents make stays as it is: the channels' repositories, their data folders and the agents' homes (no migration touches them, and programs that outlive the restart write in them). Polybius's keys and its environment file stay too. The folders of the workspaces, channels and agents made since the update are set aside whole. The channels and workspaces deleted since come back with their records alone, without their repositories, data folders and agents' homes, which no backup of the records holds (a whole backup made before they were deleted may): the rollback says which when it is asked and when it is done.

What was written since the update is not lost, but it leaves Polybius. When the rollback is asked, it says from when the data comes back and what goes so far (new messages, messages edited, tasks added or changed, new channels, files and accounts, and, when they changed since, that the workspace's instructions go back as they were, undoing what was approved since), in its answer, the Updates card, the update's log, every workspace's log and a notice to the agents. At the restart, once the agents are done and nothing is being written, it first sets the records as they are aside, in a backup of their own (where backups go, else in `backups/` of the workspace's folder), not counted among the backups kept, and never removed by itself once the rollback is done (it holds what the rollback discarded: only an admin removes it, by hand); then it puts the update's backup back. What it replaced goes beside the data meanwhile (`.rolled-back-<moment>/` in the data folder); once the version before serves, what of it a backup holds (the records: the backup set aside, or the update's own when the version rolled back from never served) is removed, the update's log saying so (Polybius looks at every start, so a version before that does not do it leaves it to the next one that does), and only the folders of the workspaces, channels and agents made since the update stay there, held nowhere else (the folder goes too when there are none). If anything fails, the data and the version stay as they were, and the backup set aside goes with the undo (it then holds nothing the data does not). If the data cannot all be put back as it was, or the version that ran cannot be put back in place, Polybius stops, so nothing is written where it would be lost. Its next start then makes the data follow the version in place before it opens anything: it finishes the rollback (the version it brings back is in place), or undoes it (the version it began from is, and nothing was written since in what the rollback changed), or, when another version ran on the data since, drops the rollback's journal and keeps the data as it is. It does that only when every part of the rollback was taken: everything it set aside went aside, and every copy of the backup went into place. Otherwise it does not start, and says why in the update's log. A command on the command line does the same before it opens the data, and so does `polybius restore` before it replaces it (keeping the backup set aside, which may be the one restored). It does so only when its program is one of the two the rollback names, in place with the other beside it: any other build says to start the server. A version from before rollback journals, brought back, ignores a journal left there: once the rollback put everything in place and that version ran, the next update's version drops the journal at its start, the data kept as it is (the update's rehearsal of the migration, on its own copies, is not held back by it), and `polybius recover --as-is`, run from any later build, does the same at once. When neither version can end it (something stands where no rollback leaves it, or a copy it had still to put in place is gone and something was written since), `polybius recover --as-is` (the server stopped) keeps the data as it stands. What the rollback set aside goes back where nothing stands now (but for the folders made since), the journal goes, and what is in place, aside or missing is listed. The rest of what the rollback set aside stays beside the data, as does the backup set aside. Polybius never makes the accounts anew while a rollback's journal or its folder is in the data folder. A folder made again where one was set aside whole (a job of a channel made since, still writing in it) goes aside beside it, held nowhere else, and nothing removes it. `polybius restore` brings a backup set aside back by hand (the server stopped): only its records come back.

An update made by a version from before this kept no backup for its rollback: rolling it back brings the program back alone, on the data as it is, and says so. A rollback of a rollback brings the newer version back on the data as it is (it migrates it again).

A version just installed that does not start is rolled back by itself when the service manager starts it again, with its data as the update's backup holds it (it never served, so nothing was written since). The data goes back first: when it cannot (the update made no backup, or its backup cannot be read), the version before is not put back, as it may not read the data the new version migrated, and Polybius stays on the new version, the update's log and the Updates card saying why.

## Installed by a package manager

When the folder of Polybius's program is not its user's to change, or with `POLYBIUS_UPDATES=notify`, Polybius does not update itself: it still checks, and says when an update is out and how to get it.
