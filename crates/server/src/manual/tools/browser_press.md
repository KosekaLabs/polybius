Use it to press a key in a page: Enter to submit, Tab to move to the next field, Escape to close a dialog or a menu, the arrows to move in a list or a map, Page Up and Page Down, Backspace, Delete, Home, End or Space.

`tab` is the tab's number; `key` one of `Enter`, `Escape`, `Tab`, `Backspace`, `Delete`, `ArrowUp`, `ArrowDown`, `ArrowLeft`, `ArrowRight`, `PageUp`, `PageDown`, `Home`, `End`, `Space`. It goes to what has the focus: the field you last typed in or clicked, else the page. Any other key is refused, with the list. It answers the page as text after, its elements numbered anew.

To type text, use `browser_type`, which fills a field in one call. To scroll, `browser_scroll` says where you are after.

Example: a suggestions list opened under a field: `browser_press` with `key` "ArrowDown", then "Enter".
