Use it to go back to the page before (after a link led somewhere unwanted), forward again, or to load a page again (to see its latest state, or after it got stuck).

`tab` is the tab's number; `way` is `back`, `forward` or `reload`. It answers the page as text after, its elements numbered anew. With no page to go back or forward to in that tab, it is refused.

Going back in a form may lose what was typed in it, as it does for people; a page loaded again may ask to send a form again: read what it says before you click anything.

Example: a link opened the wrong article: `browser_go` with `tab` 4 and `way` "back".
