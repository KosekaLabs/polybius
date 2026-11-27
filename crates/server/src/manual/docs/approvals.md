# Cards and approvals

The cards Polybius puts in a conversation for a person's decision: what an agent asks to do under its permission mode, its proposals for the workspace's instructions, held commits, reads of a terminal, memories proposed for the whole workspace; who decides each, how long they wait, and the Waiting for you view.

## Permission modes

The heads set each agent's permission mode (Agents, Setup; or `polybius agent permissions`):

- **Plan**: it reads and proposes a plan, and carries it out once the plan is approved in the conversation.
- **Accept edits**: it changes files (which Polybius commits); its commands are approved first.
- **Auto**: its harness refuses what it finds risky, and what is hard to undo is approved first.
- **Bypass**: anything, within its container: the default.

Outside bypass, what the mode would ask about appears as a card in the conversation where the agent works.

## Kinds of cards

- **A command, a file change or a plan** the agent asks to make: approved by the conversation's members (or a head), or by the heads only, as the heads choose (Approvals; `polybius agent approvals`).
- **A proposal for the workspace's `AGENTS.md`**: the agent writes the whole new version in its home's `proposals/`; when its work ends, a card shows the change as a diff, and only a head approves it. Approved, it is written in place (merged with what changed meanwhile, or set aside if the two clash), every session under way is told to read it again, and the version before is kept.
- **Held commits**, whose authorship needs a head (`commits`): only a head decides.
- **A read of an admin's terminal** (`server-access`): only an admin decides, with a warning that a terminal may show secrets.
- **A memory for the whole workspace**, written while working for someone who is not a head: a proposal, which a head accepts or rejects in the settings (Agents, Memory).

## How a card waits

No card expires: each waits, with its Approve and Deny, until someone who may decide does, through the end of the work and restarts, and the decision takes effect at once. The agent's call waits a few minutes for a quick answer; with none by then, it is told the request stays open and goes on with other work. Approved later, the agent is told where it asked, and that exact request (the same tool, the same input, in the same place) goes through once when asked again. Denied, it is told too. An agent's `requests` tool lists its requests and what became of them.

## Waiting for you

Every open card a person may decide shows in their **Waiting for you** view, a pill in the sidebar under the Server pill while one waits, so nothing waits unseen in a conversation they have not opened.
