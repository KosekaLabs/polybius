# Cards and approvals

The cards Polybius puts in a conversation for a person's decision: an agent's proposals for an `AGENTS.md` (the workspace's or a channel's), held commits, memories proposed for the whole workspace; who decides each, how long they wait, and where each shows.

## Agents work unrestricted

Every agent works unrestricted in its container on the server, whatever its harness, with no setting: nothing it does there is asked of anyone first, and its container is its limit. What it cannot do there (a command that needs the server itself, outside its container), it sends as a runnable code block: people copy it, and an admin runs it in a terminal with the block's ▶ button. The only thing an agent asks people for is a change to an `AGENTS.md`.

## Kinds of cards

- **A proposal for the workspace's `AGENTS.md`**: the agent writes the whole new version in its home's `proposals/`; when its work ends, a card shows the change as a diff in each head's direct conversation with the agent, and every head decides. When the file begins with Polybius's default rules (`settings-workspace`), only the workspace's own part is proposed and changed: the card shows the change to it, and the default part stays as Polybius keeps it. The copies are one card: whoever decides first decides for all, and each copy says who did. Approved, it is written in place (merged with what changed meanwhile, or set aside if the two clash), every session under way is told to read it again, and the version before is kept.
- **A proposal for a channel's `AGENTS.md`** (at its repository's root): the agent writes the whole new version in its home's `proposals/<repository>/AGENTS.md`; when its work ends, a card in that channel shows the change as a diff, for the channel's leads and the workspace's heads to decide. Approved, Polybius commits it on the channel's main branch, by whoever approved it (merged with what changed meanwhile, or set aside if the two clash).
- **Held commits**, whose authorship needs a head (`commits`): only a head decides.
- **Commits that change an agent's instructions** (an `AGENTS.md`, a `CLAUDE.md` or a `CLAUDE.local.md`, at a repository's root or in any folder, anything in a `.claude` folder, or the root's `.mcp.json`, whatever their case), which an agent made instead of proposing it (`commits`): held on a card in the channel, which its leads and the workspace's heads decide, as a proposal for its `AGENTS.md`. Held for their authorship too, theirs is the heads' card above.
- **A memory for the whole workspace**, written while working for someone who is not a head: a proposal, which a head accepts or rejects in the settings (Agents, Memory).

Cards from before agents worked unrestricted (a command, a file change or a plan an agent asked to make, a read of a terminal) stay as they were decided; those still waiting were retired, saying so.

## How a card waits

No card expires: each waits, with its Approve and Deny, until someone who may decide does, through the end of the work and restarts, and the decision takes effect at once. One exception: an agent that proposes a new version of a file while its own proposal for that same file still waits replaces it. The waiting card says "Replaced" and links straight to the newer card in the same conversation, and the new one carries both changes, merged as git merges them: where the two clash, the newer stands, every other change of the older one is kept, and the new card says so (and whether anything clashed). So one agent never has two cards waiting for one file, which approved one after the other could clash. Another agent's proposal for the same file stays its own card; approved after the first, it is merged into what the first wrote. The agent is told what became of its card, where it was asked (approved, denied, or no longer applying because the file or branch changed since), and woken for it if it is idle, so it acts on the decision then; one taken out of that conversation since is not told there. An agent's `requests` tool lists its requests and what became of them.

## Where cards show

A card shows in the conversation it concerns, and stays there until it is decided. One only a head decides (commits held for their authorship), in a conversation no head is in, is also copied into each head's direct conversation with the agent, so nothing waits unseen where they never look; deciding any copy decides them all, and each copy says who did.
