Use it to move in a page: for what a page loads only as one scrolls (endless lists, pictures loaded late), to bring an element into view before a screenshot, or to see the part of a page the window does not show.

`tab` is the tab's number. `to` is `down` (a window's height down, the default), `up`, `top` or `bottom`; or give `element` (its number in the page's text) to bring that element into view instead. It answers where the page is after (`scrolled`: which pixels of how many show), so you know whether there is more below.

The page's text (`browser_read`) holds the whole page, not only what shows: scroll for what loads as one scrolls, or before a picture of the window (`browser_screenshot` with `whole` false), not to read on.

Example: a list that loads more as one scrolls: `browser_scroll` with `to` "bottom", then `browser_read` for the new items.
