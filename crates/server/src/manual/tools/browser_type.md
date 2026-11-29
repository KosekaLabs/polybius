Use it to fill in a field of a page: a search box, a form, a login (with what the person gave you for it), a message box.

`tab` is the tab's number; `element` the field's number as the page's latest text shows it (`[4 field (text) "Search": ]` → 4); `text` what to type. What the field held is replaced, unless `keep` true (then it is added after). `submit` true presses Enter after, as one does to search or sign in. It answers the page as text after, its elements numbered anew.

Text is put in as if typed, so the page's own scripts see it (suggestions, checks as you type). For keys that are not text (Tab to the next field, arrows in a list, Escape to close a menu), use `browser_press`.

Never type a person's password, a key or a secret unless they asked you to and gave it for that, and never repeat it anywhere.

Example: `browser_type` with `tab` 4, `element` 4, `text` "invoice 2026-11" and `submit` true → the search's results.
