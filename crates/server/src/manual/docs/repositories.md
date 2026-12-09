# Repositories

Every channel's git repository on the server: its branches, history and commits beside the conversation, bringing a project in, pull requests and their review, conflicts, versions and releases, and how agents' work comes in.

## A repository on the server only

Each channel has a git repository on the server, changed from Polybius, never cloned: its notes, whiteboards, pages and code live in it, each change a commit by whoever made it. A new channel's repository starts on the branch the heads choose (Workspace card, Default branch); an existing project is brought in once from its address (a channel's settings: Bring in a project from GitHub or elsewhere; or `polybius import` on the server, from a repository, a bundle or a folder), keeping its own main branch and history. `polybius export` writes it to a git bundle.

## Browsing it

The Repo pane, beside the conversation (the Repo button in a channel's header), browses its branches, files, history and commits. Every change is said in the conversation: each author's commits in a notice of their own, shown as from them when they are a party (told by the address on the commits), with who committed them when another (an agent, for whoever asked). The history shows each commit's author the same way.

## Branches

The main branch carries the work. People's changes from the browser go to a branch, or to a new branch proposed for review. An agent's local branch `design/<name>` comes into the channel's branch of the same name (made, then moved forward only), never onto its main branch: work kept there to try or review reaches the main branch through a merge. A local branch `candidate/<name>` comes in the same way: a change on its way to going live, for the project's checks to run on first (its CI, on the published copy, when the channel publishes candidate branches), merged into the main branch once they pass. To try such a version of a program before it is merged, run it apart from the official one: an agent starts it as a job, on a port of its own, from its copy of that branch. Polybius never rewrites a channel's history: what comes in only moves a branch forward, or makes a new branch.

## Pull requests

A pull request opens as a card in the conversation, and is reviewed in its thread: comments on the lines of its changes, approvals. Its conflicts are resolved there, file by file, and it is merged from Polybius by someone who may change the channel.

## Versions and releases

Each channel's repository follows a versioning scheme, chosen as the channel is made and changed in its settings: Phased Versioning (`vN-phase.i`, the default) or Semantic Versioning (`vX.Y.Z`). Releases are cut by that scheme's rules, never by hand: an agent's `release` tool, for someone who may change the channel. Under Phased Versioning, `generation` cuts the next version branch (`v1`, `v2`…) from the main branch, `phase NAME` tags a version branch's last commit `vN-name.0` (the name's first letter following the last phase's: a first, after z a again), and `revision` tags it `vN-phase.i+1`; under Semantic Versioning, `major`, `minor` and `patch` tag the main branch's last commit. Before it tags, it sets the version in the root `Cargo.toml` (and `Cargo.lock`) and in the files a `.oyo.toml` lists (`version-files`), in a commit of its own. Each release is said in the channel.

## How an agent's work comes in

An agent works in a copy of the repository of its own, and commits there. When its work ends, Polybius brings its commits into the channel's repository, onto the main branch (merged with it if it moved meanwhile), but only for someone who may change that channel. A conflict, or unfinished work (stopped, failed or cut short by a restart), puts its commits on a branch of their own, said where it was asked and in the channel; the agent is told of those branches as each turn begins, and merges them. Who each commit is by is checked as it comes in, and commits are signed (`commits`). Nothing is ever forced.

## Archiving files

An agent the heads let archive takes a file or a folder out of a channel's repository into the server's archive (outside the workspace, with who archived it and when), in a commit, and the channel's log says where it is kept (`settings-server`, Archive).

## The channel's log

A channel's history (what was decided and done) is its log, kept by Polybius outside git, one Markdown file a day in its data folder's `logs/`: what happened there (work, commits, cards, notices) and what agents and people wrote with the log. Agents write it with their `log` tool and read it with `logs`.
