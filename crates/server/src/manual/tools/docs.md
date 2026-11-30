Use it whenever someone asks how something in Polybius works, where a setting is, what a command of the `polybius` command line does, or what a limit is: answer from the documentation rather than from memory or a guess. It is the same in every workspace and changes only with Polybius's updates.

With no arguments, it answers the contents: `pages`, each with `topic` (its name for this tool), `title`, `covers` (what it is about) and `sections` (its headings), and how to read further. `topic` gives one page whole (`text`): its topic as the contents name it (`cli`, `updates`, `settings-workspace`), or words of its title (`command line`). With `section` too, only that section: words of its heading (`update apply`, `Notifications`), with what follows up to the next heading of the same level. `words` gives the paragraphs of every page that hold all those words, case aside, each with its `topic` and `section`: 20 at most, with how many more there are (`more`); give more words, or read the page whole.

A topic or a section that does not exist is refused, listing those that do.

The documentation says how Polybius works for the people who use it. How you work in it as an agent (places, your session, commits, memory) is in your own instructions, and your workspace's rules in its `AGENTS.md`.

Example: someone asks how to roll back an update: `docs` with `words` "rollback" → the paragraph in `updates`; then `docs` with `topic` "updates" and `section` "Rolling back" for the whole of it.
