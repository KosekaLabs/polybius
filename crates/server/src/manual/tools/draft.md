Use it to write your answer where you were asked: the place's members see your draft live, as a faded bubble, while you write it, and nothing is posted until you `send` it.

`to` is the place (`@username` for your direct conversation with that party, opened if needed; `#channel` for a channel the person you work for is in), `thread` a thread's first message id. `text` sets the draft's text (Markdown, 16,000 characters in all at most); with `append` true it is added to the end instead, so you can write as you go. Its files (`attach`) stay when you change its text. An empty draft with no files is gone; `discard` true drops it whole, files included.

Your draft outlives a Stop or a restart: a session that runs again is told its draft, words and files, and goes on from it. A draft is one per place: setting it again replaces its text.

It answers `to`, `thread`, `draft` (`kept, not sent yet`, or `empty, so gone`), `characters` (how many it holds) and `files` (their names). A draft that would pass 16,000 characters is refused: send it, then write the rest in another.

Example: `draft` `to` "@ada" `text` "Done: the header now…", then `attach` a picture, then `send` `to` "@ada".
