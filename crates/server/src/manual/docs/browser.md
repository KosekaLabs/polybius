# The agents' browser

The web browser agents use for pages that need a person's hands: their tabs, how a page reaches them, what they can do in it, sharing a tab, and watching an agent's tabs live.

## What it is

One headless browser on the server, contained like the agents: Chromium's headless shell, which Playwright installs with the tools (see `polybius tools`). Each agent browses in a profile of its own (its cookies and logins apart from every other agent's), in tabs of its own: up to 12. It is for what fetching a page cannot do: logins, forms, pages drawn by scripts, dashboards.

## How a page reaches an agent

A page reaches the agent as the text people see on it, each element one can act on numbered (`[3 link: Docs → /docs]`, `[4 field (text) "Search": ]`, `[5 button: Go]`, `[image 6: a chart]`), 12,000 characters at a time. It clicks, types, presses keys, scrolls, goes back, forward or reloads, and looks at the page (a screenshot) or one image, loaded only when asked so its context stays light.

## Tabs

Polybius keeps each agent's tabs, each workspace's apart: it lists them, names them, closes them. The browser stops when no agent used it for 15 minutes, and with a restart; a kept tab is then opened again at its address the next time it is used (what was typed in it, and its logins, are gone with the browser).

## Sharing a tab

An agent may share one of its tabs with another agent: the very tab, as it is (its page, where it is in it, its logins), which the other then uses as its own; closing it closes it for both. A tab shared with an agent is closed for it alone when it closes it.

## Watching an agent's tabs

People watch an agent's tabs live: the heads every agent's tabs, anyone else the tabs an agent opened while working for them. In a conversation with the agent, a button in its header, left of the two toggles, shows while it has tabs one may watch: it opens the agent's browser as a window floating over the conversation or the profile, the header whole above it and the message box below it, so one can write to the agent while watching, and the same button (or Escape, from the message box too) hides it again. With several tabs, the window chooses among them at its top. The agent's profile lists its tabs too, each opening in a wide window. A tab shows its page as the browser draws it, and each action as the agent does it (its latest 40 kept for whoever starts watching). The right is checked again while one watches.
