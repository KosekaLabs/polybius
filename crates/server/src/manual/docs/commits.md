# Commits and authorship

Who the commits agents make are by, how Polybius checks and signs them as they come in, crediting someone else's idea, held commits, and the commit identity and signing key each person sets.

## Commits made for someone

An agent commits in its copy of a channel's repository, with a trailer line `Asked-by:` naming the person who asked. When its work ends, Polybius checks each new commit and brings it in only for someone who asked for that work and may change that channel. Such a commit comes in authored by that person (by the name, address and key they chose for agents' commits in their name: In your name, `settings-personal`), committed by them when Polybius signs it for them, with the agent visible in its trailers; the channel's notice says "Ada, with <agent>". A person who turned off **Let agents commit for me** gets the agent's commit in its own name instead, with `Asked-by`.

What an agent does on its own initiative (a scheduled wake-up, say) comes in as the agent's, with the trailer `Author: @<agent's handle>`.

## Crediting someone else

A commit may credit someone else with the work, the person whose idea or request it carries, by a trailer line `Author: @username`. Asked by a head, it comes in as that party's (a person or an agent of the workspace), authored and committed by them, with their own name, address and key, the line and `Asked-by` kept: the agent never writes anyone's address. Asked by anyone else, it waits for a head's card.

## Held commits

Anything else (a commit attributed to someone who did not ask, made for someone who may not change that channel, naming no party of the workspace, or dated later than now, by even a second: an address here names whoever holds its handle at a commit's date) does not land: the commits go onto a branch of their own, are not told as pushed, and Polybius puts them to the heads on a card where the work was asked (and in each head's own conversation with the agent, if no head is in that one), naming each commit (short hash, subject, author) and who asked. Only a head decides, and the card waits until one does: approved, the commits come in as they would have; denied, they stay on their branch, which the agent is told to leave.

A commit that changes an agent's instructions (an `AGENTS.md`, a `CLAUDE.md` or a `CLAUDE.local.md`, at its repository's root or in any folder, anything in a `.claude` folder, or the root's `.mcp.json`, whatever their case) is held the same way, whoever it is for: with the rest of that work, on a branch of its own, for a card that its leads and the workspace's heads decide (in each one's direct conversation with the agent), as they decide a proposal for its `AGENTS.md`. Approved, it comes in; denied, it stays out, and the agent is told. (Held for its authorship too, the card is the heads'.)

## Signing

Polybius signs the commits it brings in from an agent's work, so that GitHub shows them as Verified once they reach it. Each person and each agent has one ed25519 signing key, made on the server when first needed and never in an agent's container. As commits come in, they are made again with the same files, author, dates and message, signed: those for a person with that person's key, those of the agent's own initiative with its key. Signing gives each commit a new id: the agent cites the channel's id (its `commits` tool says what one became).

For GitHub to show them as Verified, add your public signing key (In your name: Copy, Open GitHub; or `polybius keys show USERNAME`) to your GitHub account: Settings, SSH and GPG keys, New SSH key, with Signing key as its type; the address on your commits must be one of your GitHub account's. A key can be rotated (Make a new key): the old one is listed as retired, and what it signed still verifies.

## Never rewritten

Polybius never rewrites a channel's history: it only moves a branch forward, to commits that build on it or a merge with it; otherwise it makes a new branch. People's own pushes, imports, merges from the web and pull requests keep their own rules.
