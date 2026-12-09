# Publishing code

How a channel's code is published to a public repository as a filtered copy: turning it on, what goes out and what is left out, address rewrites and replacements, the scan before any push, keys, the dry run, the first publication, and a workspace's publishing base.

## What it is

Polybius can publish a channel's code to a public repository (on GitHub, say), as a filtered copy, by itself after each change to a branch it publishes and by hand (a channel's settings, Publish to GitHub). It is off until a head of the workspace, or an admin, turns it on for the channel, and nothing leaves the server before.

## What goes out

- Only the branches chosen (`dev` and the version branches by default: no other branch, no tag). Adding `candidate/*` publishes the candidate branches agents bring in (changes on their way to going live), so that the project's CI runs on them before they reach the main branch; what the scan refuses in one of them holds back the whole publication, as for any branch, and adding it is a change of the rules (below).
- In each commit, the files but those left out: by default the team's notes and whiteboards (the `.polybius/` folder, `Base.md`, `Blueprint.md`, `Log.md`, `Development/` and `*.excalidraw`, at any depth). Patterns are written as a `.gitignore`'s; a branch's own `.internal` file leaves out more, and is itself never published.
- The author and committer by name and date, their addresses rewritten (the server's own become GitHub's address for the person whose it was when the commit was made, if they linked their GitHub account, else a neutral one; rules per pattern: `github`, `github:username` or an address; a `github:username` names whoever had that username when the rule was saved (a rule left as it was keeps naming them; one typed or changed names whoever has the username then), and follows them through renames, never whoever takes the one they gave up; one naming a username no one had then names whoever has it, and follows them once the server has started again; a rule saved before rules followed people through renames names whoever had its username when the server first started with this version), and so are the addresses in the message.
- The texts the heads ask to replace, replaced in every text file and message (each a text or a regular expression, `re:`, and what it becomes).

A commit that changed only what is left out does not go out; the others become new commits, the same every time from the same commit, so each push adds only what is new and what was published never changes. A signed commit is signed again, so GitHub still shows it as Verified.

## The scan

Before any push, a scan reads everything it would send and refuses it all if it finds a path left out, an internal address or host, something shaped like a secret (private keys, tokens, passwords in addresses, values named as secret), or one of the words the heads say must never go out. Files a head or an admin lets through (test data) are not searched for secrets. A branch's own `.mirror-exempt` file, never published, says what the scan lets through for its project: a pattern alone (files not searched for secrets), or `text: pattern` (files that may hold that word). The heads are told when publishing by itself is refused. When the rules change, nothing goes out by itself until a head or an admin publishes by hand once.

## Keys and hosts

It pushes over SSH with a deploy key Polybius makes for the channel (its public half added to the repository with write access: GitHub, Settings, Deploy keys), or the workspace's key (below). It trusts only GitHub's host key, or the one a head or an admin gives for another host, and never forces: what the repository holds that Polybius did not publish stays, and the push is refused.

## Dry run and first publication

**Dry run** shows exactly what would go out (the commits, the files at the tip, the scan). The first publication to a repository is never made by itself: a head or an admin confirms it with the number of commits it pushes. Changing the repository turns publishing off.

## A workspace's base

The heads may give the workspace a base (Publishing card): the address its channels' repositories are under, up to a repository's name (`git@example.com:acme/`). A channel with no address of its own is then published to the base followed by its repository's name and `.git`. Changing the base, or a channel's repository name, turns the channels concerned off until each is turned on again and its first publication confirmed. Polybius makes no repository on the host: each must exist. The workspace may have a key of its own, for an account that may write to all its repositories; the base has its own host key for a host other than GitHub.

## From the command line

`polybius mirror`, `mirror show`, `mirror dry-run`, `mirror publish [--confirm N]`, `mirror base`, `mirror repository`, `mirror host-key`, `mirror key` (see `cli`).
