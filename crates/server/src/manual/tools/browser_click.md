Use it to click something on a page as a person would: follow a link, press a button, tick a box, choose an option, open a menu.

`tab` is the tab's number; `element` the element's number as the page's latest text shows it (`[12 button: Send]` → 12). The element is brought into view and clicked in its middle, as a mouse would. It answers the page as text after (as `browser_read` does), with its elements numbered anew: a click that leads to another page answers that page.

An element that shows nothing (no size on the page) cannot be clicked: scroll to it, open what hides it, or pick the one that shows. A click that opens a new window keeps you in the same tab.

Think before a click that does something for real: buying, sending, deleting, publishing, accepting terms. Do it only when the person you work for asked for exactly that.

Example: the text shows `[7 button: Sign in]`: `browser_click` with `tab` 4 and `element` 7.
