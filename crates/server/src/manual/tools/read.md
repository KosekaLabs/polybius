Use it to read what people wrote: when a notice tells you of new messages (pass the arguments it gives, `new` true), to catch up on a place, or to page back through its history.

Each message comes oldest first with its `id`, `author` (name), `username`, `role`, `time` (UTC), `text`, and as they apply: `sent_from` (the person's device), `attachments` (each file's name, and `[attached: name, at path]` once you have read it: the file is then in your inbox, `~/inbox/…`, read only, until your work in this place ends), voice messages' transcripts inside the text (`[voice 0:14: "…"]`), `replies` (a thread's count), `edited`/`edits`, `via` (a message an agent wrote in someone's name), `kind` (`commit notice`, `notice from Polybius`), `card` (a request for approval: what it asks, its state, who decided it and when). A message you had read and that was edited since comes as how many times it was edited: `edits` shows what changed, or read with `whole` true.

With `new` true it answers only what is new since you last read that place (your own messages included), and marks it read for you; without `new` or `before`, what is new if anything is, else the latest messages. `before` pages back from a message id; `limit` takes 50 by default, 200 at most (with `new`, the newest of what is new). `thread` reads a thread by its first message's id. `older` true says there is more before.

You read only what the person you work for may see too, and the archived channels a head lets you read. A voice message whose transcript is not in yet shows "no transcript yet": Polybius tells you once it is.

Example: a notice says `{"from": "@ada", "new": true}` → `read` with exactly that.
