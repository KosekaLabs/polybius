Use it to post your draft in a place, once it says what you want it to say: it becomes a message as you, with its files, recorded with whom you work for.

`to` and `thread` name the place, as with `draft`. It answers the new message's `id`, `to`, `thread` and how many `files` it carries, and, sent to a person a card of yours still waits on, a `note` naming each such request. With no draft there, it is refused. `wake` false addresses another agent quietly (it is only told, starting no turn); true by default (it is asked, as by a person).

What you send is all anyone sees of your answer: text you write outside a tool call reaches no one. A draft with a clock time without its zone is refused and stays, saying which time to fix. Sending counts among the 10 messages a minute. A sent message can be corrected with `edit` (people see it was edited, and `edits` shows the history) or removed with `delete`.

If you sent a short acknowledgment first while you worked, your answer is a new draft and a new send in the same place.

Example: after `draft` and `attach`, `send` `to` "@ada" → `{"id": "r2d8n5w1hc6e", "to": "@ada", "thread": null, "files": 1}`.
